// SPDX-License-Identifier: GPL-3.0-or-later

use bkpt_build::{ImageKey, handoff::PreparedImages};
use bkpt_debug_model::config::ImageTarget;
use bkpt_debug_runtime::launch::{ImageSet, LaunchArtifacts, LaunchImage};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

#[derive(Debug)]
struct DebugImages {
    prepared: Arc<PreparedImages>,
    images: Vec<LaunchImage>,
    label: String,
}

pub(super) fn artifacts(
    prepared: PreparedImages,
    project: &bkpt_build::BuildProject,
) -> Result<LaunchArtifacts, String> {
    let label = project
        .configurations
        .iter()
        .find(|configuration| configuration.id == prepared.configuration())
        .map(|configuration| configuration.label.clone())
        .unwrap_or_else(|| prepared.configuration().to_owned());
    let images = prepared
        .images()
        .iter()
        .map(|(key, image)| LaunchImage {
            target: ImageTarget {
                core_role: key.core_role.as_str().into(),
                image_id: key.image_id.as_str().into(),
            },
            path: PathBuf::from(bkpt_debug_runtime::launch::tool_path(&image.path)),
            source_path: image.source_path.clone(),
            core_label: project.processors.iter().find(|core| core.id == key.core_role).map(|core| core.label.clone()).unwrap_or_else(|| "Core".into()),
            image_label: image.image.label.clone(),
            security: image.image.security_domain.clone(),
        })
        .collect();
    LaunchArtifacts::new(Arc::new(DebugImages {
        prepared: Arc::new(prepared),
        images,
        label,
    }))
}

impl ImageSet for DebugImages {
    fn root(&self) -> &Path {
        self.prepared.root()
    }
    fn label(&self) -> &str {
        &self.label
    }
    fn configuration_id(&self) -> Option<&str> { Some(self.prepared.configuration()) }
    fn images(&self) -> &[LaunchImage] {
        &self.images
    }
    fn verify(&self, cancelled: &AtomicBool) -> Result<(), String> {
        self.prepared
            .verify(cancelled)
            .map_err(|error| format!("{error:#}"))
    }
    fn editor_path(&self, compiled: &Path) -> Option<PathBuf> {
        self.prepared
            .editor_source(compiled)
            .map(|mapping| PathBuf::from(bkpt_debug_runtime::launch::tool_path(mapping.original())))
    }
    fn compiled_path(
        &self,
        target: &ImageTarget,
        original: &Path,
    ) -> Result<Option<PathBuf>, String> {
        let key = ImageKey {
            core_role: target.core_role.0.clone(),
            image_id: target.image_id.0.clone(),
        };
        Ok(self
            .prepared
            .compiled_source(&key, original)
            .map(|mapping| {
                PathBuf::from(bkpt_debug_runtime::launch::tool_path(mapping.compiled()))
            }))
    }
}
