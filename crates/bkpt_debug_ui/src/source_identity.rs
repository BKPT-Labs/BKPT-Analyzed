// SPDX-License-Identifier: GPL-3.0-or-later
//! File-scoped choices and session-fenced compiled source ownership.
use crate::DebugWorkspace;
use bkpt_debug_model::{config::CoreRole, SourceLocation};
use bkpt_debug_runtime::{source_index::choose_image, SourceContext};
use gpui::*;
use std::path::Path;

impl DebugWorkspace {
    pub(crate) fn image_security_tag(&self, role: &CoreRole, image: &str) -> Option<&'static str> {
        let setup = self.source_setup()?;
        let built = setup.launch_artifacts.as_ref().and_then(|artifacts| artifacts.source().images().iter()
            .find(|built| &built.target.core_role == role && built.target.image_id.0 == image))
            .and_then(|built| built.security.as_deref());
        let image = setup.session.cores.iter().find(|c| &c.role == role)?
            .images.iter().find(|i| i.id.0 == image)?;
        match built.or_else(|| image.extra.get("security").and_then(serde_json::Value::as_str)) {
            Some("secure") => Some("S"), Some("non_secure") => Some("NS"), _ => None,
        }
    }
    pub(crate) fn ensure_source_index(&mut self, cx: &mut Context<Self>) {
        let Some(setup) = self.source_setup().cloned() else {
            return;
        };
        let session = self.live.snapshot.connection.as_ref().map(|c| {
            (
                c.session_id().to_owned(),
                c.incarnation(),
                c.cores()
                    .iter()
                    .map(|(r, c)| (r.clone(), c.artifacts.clone()))
                    .collect::<Vec<_>>(),
            )
        });
        let images = setup.effective_config().map(|s| {
            s.cores
                .into_iter()
                .map(|c| (c.role, c.images))
                .collect::<Vec<_>>()
        });
        let key = format!("{:?}:{images:?}:{session:?}", setup.root);
        if self.code_sources.index_key == key {
            return;
        }
        self.code_sources.index_key = key.clone();
        self.code_sources.index = None;
        self.code_sources.images.clear();
        let generation = self.live.generation;
        cx.spawn(async move |this, cx| {
            let index = cx
                .background_spawn(async move {
                    bkpt_debug_runtime::source_index::SourceIndex::load(&setup)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.live.generation == generation && this.code_sources.index_key == key {
                    this.code_sources.index = Some(index);
                    this.sync_source_markers(cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
    pub(crate) fn source_owners(&self, role: &CoreRole, path: &Path) -> Vec<String> {
        let Some(index) = &self.code_sources.index else {
            return vec![];
        };
        index
            .owners(role, path)
            .into_iter()
            .filter(|image| {
                self.live
                    .snapshot
                    .connection
                    .as_ref()
                    .is_none_or(|connection| {
                        SourceContext::capture(connection, role, image).is_some_and(|context| {
                            index
                                .image(role, image)
                                .is_some_and(|i| i.identity == context.artifact)
                        })
                    })
            })
            .collect()
    }
    pub(crate) fn file_role<'a>(&'a self, preferred: &'a CoreRole, path: &Path) -> &'a CoreRole {
        let Some(setup) = self.source_setup() else { return preferred };
        let Some(index) = &self.code_sources.index else { return preferred };
        if !self.source_owners(preferred, path).is_empty() {
            return preferred;
        }
        let mut owner = None;
        for core in &setup.session.cores {
            // An unread image or an index from another build cannot rule out a shared file.
            for image in &core.images {
                let Some(indexed) = index.image(&core.role, &image.id.0) else { return preferred };
                if self.live.snapshot.connection.as_ref().is_some_and(|connection|
                    SourceContext::capture(connection, &core.role, &image.id.0)
                        .is_none_or(|context| context.artifact != indexed.identity)) {
                    return preferred;
                }
            }
            if !self.source_owners(&core.role, path).is_empty() {
                if owner.is_some() { return preferred; }
                owner = Some(&core.role);
            }
        }
        owner.unwrap_or(preferred)
    }
    pub(crate) fn source_image_at(&self, role: &CoreRole, path: &Path) -> Option<String> {
        #[cfg(feature = "automation")]
        if self.code_sources.preview.is_some() {
            return self
                .code_sources
                .images
                .get(&(role.clone(), path.into()))
                .cloned();
        }
        let owners = self.source_owners(role, path);
        let chosen = self
            .code_sources
            .images
            .get(&(role.clone(), path.into()))
            .map(String::as_str);
        let frame = self
            .code_sources
            .frame_images
            .get(role)
            .filter(|(context, file, navigation)| {
                self.code_sources
                    .state
                    .cores
                    .get(role)
                    .and_then(|c| c.cursor.as_ref())
                    .is_some_and(|c| c.navigation == *navigation)
                    && file == path
                    && context.matches(self.live.snapshot.connection.as_ref())
            })
            .map(|(context, _, _)| context.image.as_str());
        let stop = self
            .live
            .snapshot
            .locations
            .get(role)
            .filter(|_| {
                self.code_sources
                    .state
                    .cores
                    .get(role)
                    .and_then(|c| c.cursor.as_ref())
                    .is_some_and(|c| c.frame == 0)
            })
            .filter(|s| self.source_path(&s.path) == path)
            .and_then(|_| self.live.snapshot.stopped_images.get(role))
            .map(String::as_str);
        choose_image(&owners, chosen.or(frame).or(stop))
    }
    pub(crate) fn breakpoint_image(
        &self,
        role: &CoreRole,
        point: &bkpt_debug_model::Breakpoint,
    ) -> Option<String> {
        if let Some(image) = &point.image_id {
            return Some(image.clone());
        }
        let known = self
            .live
            .snapshot
            .source_breakpoints
            .get(role)
            .and_then(|state| state.confirmed_image(self.live.snapshot.connection.as_ref(), point))
            .map(str::to_owned);
        known.or_else(|| {
            let path = self.source_path(&point.source.as_ref()?.path);
            choose_image(&self.source_owners(role, &path), None)
        })
    }
    pub(crate) fn navigate_frame(
        &mut self,
        role: CoreRole,
        source: SourceLocation,
        frame: u32,
        image: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.navigate_source(role.clone(), source.clone(), frame, cx);
        self.code_sources.frame_images.remove(&role);
        if let Some(context) = image.and_then(|image| {
            SourceContext::capture(self.live.snapshot.connection.as_ref()?, &role, &image)
        }) {
            if let Some(cursor) = self
                .code_sources
                .state
                .cores
                .get(&role)
                .and_then(|c| c.cursor.as_ref())
            {
                self.code_sources.frame_images.insert(
                    role,
                    (context, self.source_path(&source.path), cursor.navigation),
                );
            }
        }
    }
}
