// SPDX-License-Identifier: GPL-3.0-or-later
use bkpt_protocol::code::{Command, Output, ScopeDirectory};
use bkpt_toolkit_client::code::CodeClient;
use gpui::{prelude::*, *};
use gpui_component::{
    Disableable, IconName, Sizable,
    button::{Button, ButtonVariants},
    checkbox::Checkbox,
};
use std::{collections::BTreeSet, path::PathBuf};
use util::ResultExt as _;
use va_gpui_kit::theme::{current_palette, sp};

fn inside(path: &str, parent: &str) -> bool {
    let (path, parent) = if cfg!(windows) {
        (path.to_lowercase(), parent.to_lowercase())
    } else {
        (path.to_owned(), parent.to_owned())
    };
    parent == "."
        || path == parent
        || path
            .strip_prefix(&parent)
            .is_some_and(|tail| tail.starts_with('/'))
}

#[derive(Default, Clone)]
struct Selection {
    roots: Vec<String>,
    excluded: Vec<String>,
}
fn depth(path: &str) -> usize {
    if path == "." {
        0
    } else {
        path.split('/').count()
    }
}

impl Selection {
    fn selected(&self, path: &str) -> bool {
        let selected = self
            .roots
            .iter()
            .filter(|root| inside(path, root))
            .map(|path| depth(path))
            .max();
        let excluded = self
            .excluded
            .iter()
            .filter(|root| inside(path, root))
            .map(|path| depth(path))
            .max();
        selected.is_some_and(|selected| excluded.is_none_or(|excluded| selected > excluded))
    }
    fn toggle(&mut self, path: &str, selected: bool) {
        self.roots.retain(|root| !inside(root, path));
        self.excluded.retain(|root| !inside(root, path));
        if self.selected(path) != selected {
            if selected {
                self.roots.push(path.into());
            } else {
                self.excluded.push(path.into());
            }
        }
    }
    fn partial(&self, path: &str) -> bool {
        let selected = self.selected(path);
        self.roots
            .iter()
            .chain(&self.excluded)
            .any(|child| child != path && inside(child, path) && self.selected(child) != selected)
    }
    fn totals(&self, directories: &[ScopeDirectory]) -> (usize, u64) {
        let mut files = 0i64;
        let mut bytes = 0i64;
        for directory in directories {
            let parent = directory
                .path
                .rsplit_once('/')
                .map_or(".", |(parent, _)| parent);
            let parent_selected = directory.path != "." && self.selected(parent);
            let selected = self.selected(&directory.path);
            let delta = i64::from(selected) - i64::from(parent_selected);
            files += delta * directory.files as i64;
            bytes += delta * directory.source_bytes as i64;
        }
        (files.max(0) as usize, bytes.max(0) as u64)
    }
}

pub(super) struct CodeScope {
    root: Option<PathBuf>,
    executable: Option<PathBuf>,
    directories: Vec<ScopeDirectory>,
    visible: Vec<usize>,
    expanded: BTreeSet<String>,
    selection: Selection,
    token: Option<String>,
    status: String,
    complete: bool,
    dirty: bool,
    busy: bool,
    confirmed_large: bool,
    generation: u64,
    task: Task<()>,
}

impl CodeScope {
    pub fn new(root: Option<PathBuf>) -> Self {
        Self {
            root,
            executable: None,
            directories: Vec::new(),
            visible: Vec::new(),
            expanded: BTreeSet::from([".".into()]),
            selection: Selection::default(),
            token: None,
            status: "Choose folders to index. Nothing is selected for an unconfigured project."
                .into(),
            complete: false,
            dirty: false,
            busy: false,
            confirmed_large: false,
            generation: 0,
            task: Task::ready(()),
        }
    }
    pub fn token(&self) -> Option<String> {
        self.token.clone()
    }
    pub fn can_index(&self) -> bool {
        self.token.is_some()
            && !self.busy
            && !self.dirty
            && self
                .selection
                .roots
                .iter()
                .any(|root| self.selection.selected(root))
            && (!self.large() || self.confirmed_large)
    }
    fn large(&self) -> bool {
        let (files, bytes) = self.selection.totals(&self.directories);
        !self.complete || files > 2_000 || bytes > 32 * 1024 * 1024
    }
    fn rows(&mut self) {
        self.visible = self
            .directories
            .iter()
            .enumerate()
            .filter_map(|(index, directory)| {
                let mut parent = directory.path.as_str();
                while let Some((ancestor, _)) = parent.rsplit_once('/') {
                    if !self.expanded.contains(ancestor) {
                        return None;
                    }
                    parent = ancestor;
                }
                (directory.path == "." || self.expanded.contains(".")).then_some(index)
            })
            .collect();
    }
    pub fn refresh(&mut self, executable: Option<PathBuf>, cx: &mut Context<Self>) {
        let Some(root) = self.root.clone() else {
            self.status = "Open a local project folder first.".into();
            return;
        };
        self.executable = executable.clone();
        self.busy = true;
        self.generation += 1;
        let generation = self.generation;
        self.status = "Counting source files…".into();
        self.task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let executable = executable
                        .map(Ok)
                        .unwrap_or_else(|| {
                            super::preferences::code_executable(&super::preferences::path(), &root)
                        })
                        .map_err(anyhow::Error::msg)?;
                    let mut service = CodeClient::preview(&executable).await?;
                    let mut directories = Vec::new();
                    loop {
                        let response = service
                            .request(Command::Inventory {
                                root: root.clone(),
                                offset: directories.len(),
                            })
                            .await?;
                        let Some(Output::Inventory {
                            directories: page,
                            total,
                            complete,
                            warnings,
                            config,
                            token,
                        }) = response.result
                        else {
                            anyhow::bail!(
                                response
                                    .error
                                    .unwrap_or_else(|| "Invalid folder preview".into())
                            );
                        };
                        anyhow::ensure!(
                            total <= 20_000 && directories.len() + page.len() <= total,
                            "Invalid folder preview size"
                        );
                        let done = directories.len() + page.len() == total;
                        anyhow::ensure!(
                            done || !page.is_empty(),
                            "Folder preview made no progress"
                        );
                        directories.extend(page);
                        if done {
                            return anyhow::Ok((directories, complete, warnings, config, token));
                        }
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok((directories, complete, warnings, config, token)) => {
                        this.directories = directories;
                        this.complete = complete;
                        this.selection = Selection {
                            roots: config.roots,
                            excluded: config.exclude_directories,
                        };
                        this.token = Some(token);
                        this.dirty = false;
                        this.confirmed_large = false;
                        this.status = if !warnings.is_empty() {
                            warnings.join(" · ")
                        } else if this.selection.roots.is_empty() {
                            "No folders selected. Check only the code you need to analyze.".into()
                        } else {
                            "Saved selection loaded. Choose Index to apply changes.".into()
                        };
                        this.rows();
                    }
                    Err(error) => {
                        this.token = None;
                        this.status = format!("Folder preview failed: {error:#}");
                    }
                }
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }
    fn save(&mut self, cx: &mut Context<Self>) {
        let (Some(root), Some(token)) = (self.root.clone(), self.token.clone()) else {
            return;
        };
        let executable = self.executable.clone();
        let selection = self.selection.clone();
        self.busy = true;
        self.generation += 1;
        let generation = self.generation;
        self.task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let executable = executable
                        .map(Ok)
                        .unwrap_or_else(|| {
                            super::preferences::code_executable(&super::preferences::path(), &root)
                        })
                        .map_err(anyhow::Error::msg)?;
                    let mut service = CodeClient::preview(&executable).await?;
                    let response = service
                        .request(Command::SaveScope {
                            root,
                            roots: selection.roots,
                            exclude_directories: selection.excluded,
                            expected_token: token,
                        })
                        .await?;
                    let Some(Output::ScopeSaved { token }) = response.result else {
                        anyhow::bail!(
                            response
                                .error
                                .unwrap_or_else(|| "Invalid scope save response".into())
                        );
                    };
                    anyhow::Ok(token)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(token) => {
                        this.token = Some(token);
                        this.dirty = false;
                        this.status = "Scope saved. Choose Index to apply it.".into();
                    }
                    Err(error) => this.status = format!("Scope not saved: {error:#}"),
                }
                cx.notify();
            })
            .log_err();
        });
        cx.notify();
    }
    fn row(&mut self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let index = self.visible[row];
        let directory = &self.directories[index];
        let path = directory.path.clone();
        let toggle_path = path.clone();
        let expanded = self.expanded.contains(&path);
        let partial = self.selection.partial(&path);
        let selected = self.selection.selected(&path);
        let depth = if path == "." {
            0
        } else {
            path.matches('/').count() + 1
        };
        let label = if path == "." {
            "Project folder"
        } else {
            path.rsplit('/').next().unwrap_or(&path)
        }
        .to_owned();
        let palette = current_palette(cx);
        div()
            .h(sp(48.))
            .pl(sp(8. + depth.min(12) as f32 * 12.))
            .pr(sp(8.))
            .flex()
            .items_center()
            .gap(sp(4.))
            .child(
                Button::new(("scope-expand", index))
                    .ghost()
                    .small()
                    .label(if expanded { "▾" } else { "▸" })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&path) {
                            this.expanded.insert(path.clone());
                        }
                        this.rows();
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new(("scope-check", index))
                    .checked(selected && !partial)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selection.toggle(&toggle_path, partial || !selected);
                        this.dirty = true;
                        this.confirmed_large = false;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .child(div().truncate().child(format!(
                        "{}{}",
                        if partial { "− " } else { "" },
                        label
                    )))
                    .child(
                        div()
                            .text_size(sp(10.))
                            .text_color(palette.text_dim)
                            .child(format!(
                                "{}{} files · {:.1} MiB{}",
                                if self.complete { "" } else { "≥ " },
                                directory.files,
                                directory.source_bytes as f64 / 1048576.,
                                if directory.large_files > 0 {
                                    format!(" · {} large", directory.large_files)
                                } else {
                                    String::new()
                                }
                            )),
                    ),
            )
            .into_any_element()
    }
}

impl Render for CodeScope {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = current_palette(cx);
        let (files, bytes) = self.selection.totals(&self.directories);
        let view = cx.entity().downgrade();
        div().relative().debug_selector(|| "code-scope-panel".into()).flex().flex_col().size_full().min_w_0().bg(palette.surface).border_l_1().border_color(palette.border)
            .when(cfg!(feature = "automation"), |panel| panel.child(div().absolute().left_0().top_0().w(px(1.)).h_full().debug_selector(|| "code-scope-edge".into())))
            .child(div().p(sp(10.)).child("Folders to index").child(div().text_size(sp(10.)).text_color(palette.text_dim).child("Counts honor ignore files and exclusion patterns. Large means over 1 MiB; counts do not predict parse cost.")))
            .child(div().flex().gap(sp(6.)).px(sp(8.))
                .child(Button::new("scope-refresh").ghost().small().icon(IconName::Redo).tooltip("Refresh folder counts").disabled(self.busy).on_click(cx.listener(|this, _, _, cx| this.refresh(this.executable.clone(), cx))))
                .child(Button::new("scope-cancel").ghost().small().icon(IconName::Close).tooltip("Cancel folder scan").disabled(!self.busy).on_click(cx.listener(|this, _, _, cx| {
                    this.task = Task::ready(()); this.generation += 1; this.busy = false; this.token = None;
                    this.status = "Operation cancelled. Refresh to confirm the saved selection.".into(); cx.notify();
                })))
                .child(Button::new("scope-none").ghost().small().icon(IconName::Delete).tooltip("Clear folder selection").disabled(self.busy).on_click(cx.listener(|this, _, _, cx| { this.selection = Selection::default(); this.dirty = true; this.confirmed_large = false; cx.notify(); }))))
            .child(uniform_list("scope-tree", self.visible.len(), move |range, _, cx| view.update(cx, |this, cx| range.map(|index| this.row(index, cx)).collect::<Vec<_>>()).unwrap_or_default()).flex_1().min_h_0())
            .child(div().p(sp(10.)).flex().flex_col().gap(sp(8.))
                .child(format!("{}{} selected source files · {:.1} MiB", if self.complete { "" } else { "At least " }, files, bytes as f64 / 1048576.))
                .when(self.large() && !self.selection.roots.is_empty(), |panel| panel
                    .child(div().text_color(palette.warn).child("Large or incomplete selection. Include SDKs and generated code only when you need their callers."))
                    .child(Checkbox::new("scope-large-confirm").label("I need this selection").checked(self.confirmed_large).disabled(self.busy).on_click(cx.listener(|this, checked, _, cx| { this.confirmed_large = *checked; cx.notify(); }))))
                .child(div().text_size(sp(10.)).text_color(palette.text_dim).child(self.status.clone()))
                .child(Button::new("scope-save").small().icon(IconName::Check).label("Save").tooltip("Save selected folders").disabled(self.busy || !self.dirty || self.token.is_none() || (self.large() && !self.selection.roots.is_empty() && !self.confirmed_large)).on_click(cx.listener(|this, _, _, cx| this.save(cx)))))
    }
}

#[cfg(test)]
mod tests {
    use super::{CodeScope, ScopeDirectory, Selection};
    #[test]
    fn selection_starts_empty_and_supports_nested_exceptions() {
        let mut selection = Selection::default();
        assert!(!selection.selected("Core"));
        selection.toggle(".", true);
        selection.toggle("Drivers", false);
        selection.toggle("Drivers/Needed", true);
        assert!(selection.selected("Core"));
        assert!(!selection.selected("Drivers/Unused"));
        assert!(selection.selected("Drivers/Needed"));
        assert!(selection.partial("."));
        selection.toggle("Drivers", true);
        assert!(!selection.partial("."));
        selection.toggle(".", false);
        assert!(selection.roots.is_empty());
    }
    #[test]
    fn single_character_directory_can_override_root_exclusion() {
        let selection = Selection {
            roots: vec!["a".into()],
            excluded: vec![".".into()],
        };
        assert!(selection.selected("a/child"));
        assert!(!selection.selected("b"));
    }
    #[test]
    fn empty_dirty_and_unconfirmed_large_selections_cannot_index() {
        let mut scope = CodeScope::new(None);
        scope.complete = true;
        scope.token = Some("preview".into());
        assert!(!scope.can_index());
        scope.selection.toggle(".", true);
        assert!(scope.can_index());
        scope.dirty = true;
        assert!(!scope.can_index());
        scope.dirty = false;
        scope.directories.push(ScopeDirectory {
            path: ".".into(),
            files: 2001,
            ..Default::default()
        });
        assert!(!scope.can_index());
        scope.confirmed_large = true;
        assert!(scope.can_index());
    }
}
