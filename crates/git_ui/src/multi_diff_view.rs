use anyhow::{Context as _, Result, ensure};
use buffer_diff::BufferDiff;
use editor::{
    Editor, EditorEvent, EditorSettings, HiddenUnstagedDiffHunkRenderer, MultiBuffer,
    SplittableEditor, multibuffer_context_lines,
};
use git_ui_core::file_diff_view::build_buffer_diff;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, FocusHandle, Focusable, Font,
    IntoElement, Render, SharedString, Subscription, Task, Window,
};
use language::{Buffer, Capability, HighlightedText, OffsetRangeExt};
use multi_buffer::PathKey;
use project::{Project, ProjectPath};
use settings::Settings;
use std::{
    any::{Any, TypeId},
    path::{Path, PathBuf},
    sync::Arc,
};
use ui::{Color, Icon, IconName};
use util::paths::PathStyle;
use util::rel_path::RelPath;
use workspace::{
    Item, ItemHandle as _, ItemNavHistory, ToolbarItemLocation, Workspace,
    item::{ItemEvent, SaveOptions},
    searchable::SearchableItemHandle,
};

pub struct MultiDiffView {
    editor: Entity<SplittableEditor>,
    file_count: usize,
    _editor_event_subscription: Subscription,
    _buffer_language_subscription: Subscription,
}

struct Entry {
    index: usize,
    new_path: PathBuf,
    new_buffer: Entity<Buffer>,
    diff: Entity<BufferDiff>,
}

async fn load_entries(
    diff_pairs: Vec<[String; 2]>,
    project: &Entity<Project>,
    cx: &mut AsyncApp,
) -> Result<(Vec<Entry>, Option<PathBuf>)> {
    let mut entries = Vec::with_capacity(diff_pairs.len());
    let mut all_paths = Vec::with_capacity(diff_pairs.len());

    for (ix, pair) in diff_pairs.into_iter().enumerate() {
        let old_path = PathBuf::from(&pair[0]);
        let new_path = PathBuf::from(&pair[1]);

        let old_buffer = project
            .update(cx, |project, cx| project.open_local_buffer(&old_path, cx))
            .await?;
        let new_buffer = project
            .update(cx, |project, cx| project.open_local_buffer(&new_path, cx))
            .await?;

        let diff = build_buffer_diff(&old_buffer, &new_buffer, cx).await?;

        all_paths.push(new_path.clone());
        entries.push(Entry {
            index: ix,
            new_path,
            new_buffer: new_buffer.clone(),
            diff,
        });
    }

    let common_root = common_prefix(&all_paths);
    Ok((entries, common_root))
}

fn register_entry(
    multibuffer: &Entity<MultiBuffer>,
    entry: Entry,
    common_root: &Option<PathBuf>,
    context_lines: u32,
    cx: &mut Context<Workspace>,
) {
    let snapshot = entry.new_buffer.read(cx).snapshot();
    let diff_snapshot = entry.diff.read(cx).snapshot(cx);

    let ranges: Vec<std::ops::Range<language::Point>> = diff_snapshot
        .hunks(&snapshot)
        .map(|hunk| hunk.buffer_range.to_point(&snapshot))
        .collect();

    let display_rel = common_root
        .as_ref()
        .and_then(|root| entry.new_path.strip_prefix(root).ok())
        .map(|rel| {
            RelPath::new(rel, PathStyle::local())
                .map(|r| r.into_owned().into())
                .unwrap_or_else(|_| {
                    RelPath::new(Path::new(MultiBuffer::DEFAULT_TITLE), PathStyle::Unix)
                        .unwrap()
                        .into_owned()
                        .into()
                })
        })
        .unwrap_or_else(|| {
            entry
                .new_path
                .file_name()
                .and_then(|n| n.to_str())
                .and_then(|s| RelPath::new(Path::new(s), PathStyle::Unix).ok())
                .map(|r| r.into_owned().into())
                .unwrap_or_else(|| {
                    RelPath::new(Path::new(MultiBuffer::DEFAULT_TITLE), PathStyle::Unix)
                        .unwrap()
                        .into_owned()
                        .into()
                })
        });

    let path_key = PathKey::with_sort_prefix(entry.index as u64, display_rel);

    multibuffer.update(cx, |multibuffer, cx| {
        multibuffer.set_excerpts_for_path(
            path_key,
            entry.new_buffer.clone(),
            ranges,
            context_lines,
            cx,
        );
        multibuffer.add_diff(entry.diff.clone(), cx);
    });
}

fn common_prefix(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut iter = paths.iter();
    let mut prefix = iter.next()?.clone();

    for path in iter {
        while !path.starts_with(&prefix) {
            if !prefix.pop() {
                return Some(PathBuf::new());
            }
        }
    }

    Some(prefix)
}

impl MultiDiffView {
    pub fn open(
        diff_pairs: Vec<[String; 2]>,
        workspace: &Workspace,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let project = workspace.project().clone();
        let workspace = workspace.weak_handle();
        let context_lines = multibuffer_context_lines(cx);

        window.spawn(cx, async move |cx| {
            let (entries, common_root) = load_entries(diff_pairs, &project, cx).await?;

            workspace.update_in(cx, |workspace, window, cx| {
                let view =
                    Self::show_entries(entries, common_root, context_lines, workspace, window, cx);
                workspace
                    .left_dock()
                    .update(cx, |dock, cx| dock.set_open(false, window, cx));
                view
            })
        })
    }

    /// Open only the supplied paths, with the same Git buffers and hunks as the branch diff.
    pub fn open_git_files(
        base: String,
        paths: std::collections::BTreeSet<String>,
        repo: Entity<project::git_store::Repository>,
        workspace: &Workspace,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let project = workspace.project().clone();
        let store = project.read(cx).git_store().clone();
        let fs = project.read(cx).fs().clone();
        let workspace = workspace.weak_handle();
        let context_lines = multibuffer_context_lines(cx);
        window.spawn(cx, async move |cx| {
            ensure!(!paths.is_empty(), "This module has no changed text files");
            let paths = paths
                .iter()
                .map(git::repository::RepoPath::new)
                .collect::<Result<Vec<_>>>()?;
            let base = base.parse()?;
            let blobs = repo
                .update(cx, |repo, _| repo.blob_ids_at_commit(base, &paths))
                .await??;
            ensure!(
                blobs.len() == paths.len(),
                "Git returned an incomplete file list"
            );
            let mut entries = Vec::with_capacity(paths.len());
            for (path, oid) in paths.into_iter().zip(blobs) {
                let (project_path, new_path) = repo.read_with(cx, |repo, cx| {
                    (
                        repo.repo_path_to_project_path(&path, cx),
                        repo.repo_path_to_abs_path(&path),
                    )
                });
                let project_path = project_path
                    .with_context(|| format!("{} is outside this workspace", path.as_unix_str()))?;
                if let Some(metadata) = fs.metadata(&new_path).await? {
                    ensure!(
                        !metadata.is_symlink && !metadata.is_dir && !metadata.is_fifo,
                        "{} has no regular working-tree file to display",
                        path.as_unix_str()
                    );
                }
                let new_buffer = project
                    .update(cx, |project, cx| project.open_buffer(project_path, cx))
                    .await?;
                let diff = store
                    .update(cx, |store, cx| {
                        store.open_diff_since(oid, new_buffer.clone(), repo.clone(), cx)
                    })
                    .await
                    .with_context(|| format!("Reading the text diff for {}", path.as_unix_str()))?;
                entries.push(Entry {
                    index: entries.len(),
                    new_path,
                    new_buffer,
                    diff,
                });
            }
            let root = repo.read_with(cx, |repo, _| repo.work_directory_abs_path.to_path_buf());
            workspace.update_in(cx, |workspace, window, cx| {
                let mut visible_entries = Vec::with_capacity(entries.len());
                for entry in entries {
                    let buffer = entry.new_buffer.read(cx);
                    ensure!(
                        !buffer.is_dirty(),
                        "{} has unsaved edits. Save or discard them before opening its saved diff.",
                        entry.new_path.display()
                    );
                    ensure!(
                        buffer.is_empty()
                            || buffer.file().is_some_and(|file| file.disk_state().exists()),
                        "{} still has text in an open buffer after deletion. Close that buffer to open the saved deletion.",
                        entry.new_path.display()
                    );
                    let snapshot = buffer.snapshot();
                    if entry
                        .diff
                        .read(cx)
                        .snapshot(cx)
                        .hunks(&snapshot)
                        .next()
                        .is_some()
                    {
                        visible_entries.push(entry);
                    }
                }
                ensure!(
                    !visible_entries.is_empty(),
                    "The selected files have no text hunks against this base after line-ending normalization. Refresh the graph if the files changed."
                );
                Ok(Self::show_entries(
                    visible_entries,
                    Some(root),
                    context_lines,
                    workspace,
                    window,
                    cx,
                ))
            })?
        })
    }

    fn show_entries(
        entries: Vec<Entry>,
        common_root: Option<PathBuf>,
        context_lines: u32,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        let project = workspace.project().clone();
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
            multibuffer.set_all_diff_hunks_expanded(cx);
            multibuffer
        });

        let file_count = entries.len();
        for entry in entries {
            register_entry(&multibuffer, entry, &common_root, context_lines, cx);
        }

        let workspace_handle = cx.entity();
        let diff_view = cx.new(|cx| {
            Self::new(
                multibuffer.clone(),
                project.clone(),
                file_count,
                window,
                workspace_handle,
                cx,
            )
        });

        let pane = workspace.active_pane();
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(diff_view.clone()), true, true, None, window, cx);
        });

        diff_view
    }

    fn new(
        multibuffer: Entity<MultiBuffer>,
        project: Entity<Project>,
        file_count: usize,
        window: &mut Window,
        workspace: Entity<Workspace>,
        cx: &mut Context<Self>,
    ) -> Self {
        let editor = cx.new(|cx| {
            let editor = SplittableEditor::new(
                EditorSettings::get_global(cx).diff_view_style,
                multibuffer.clone(),
                project.clone(),
                workspace,
                window,
                cx,
            );
            editor.set_diff_hunk_renderer(Some(Arc::new(HiddenUnstagedDiffHunkRenderer)), cx);
            editor
        });

        let editor_event_subscription = cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
            if event == &(EditorEvent::SelectionsChanged { local: true }) {
                cx.emit(event.clone())
            }
        });

        // The buffers' languages may load after the diff was built, e.g. when
        // opening the view on startup via `zed --diff`. Propagate them from rhs
        // to the corresponding lhs buffers when they change.
        let buffer_language_subscription =
            cx.subscribe(&multibuffer, |_, multibuffer, event, cx| {
                let &multi_buffer::Event::LanguageChanged(buffer_id, _) = event else {
                    return;
                };
                let Some(rhs_buffer) = multibuffer.read(cx).buffer(buffer_id) else {
                    return;
                };
                let Some(diff) = multibuffer.read(cx).diff_for(buffer_id) else {
                    return;
                };

                let language = rhs_buffer.read(cx).language().cloned();
                let lhs_buffer = diff.read(cx).base_text_buffer().clone();

                lhs_buffer.update(cx, |lhs_buffer, cx| {
                    lhs_buffer.set_language_async(language, cx);
                });
            });

        Self {
            editor,
            file_count,
            _editor_event_subscription: editor_event_subscription,
            _buffer_language_subscription: buffer_language_subscription,
        }
    }

    fn title(&self) -> SharedString {
        let suffix = if self.file_count == 1 {
            "1 file".to_string()
        } else {
            format!("{} files", self.file_count)
        };
        format!("Diff ({suffix})").into()
    }
}

impl EventEmitter<EditorEvent> for MultiDiffView {}

impl Focusable for MultiDiffView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for MultiDiffView {
    type Event = EditorEvent;

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Diff).color(Color::Muted))
    }

    fn tab_tooltip_text(&self, _cx: &App) -> Option<ui::SharedString> {
        Some(self.title())
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title()
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn telemetry_event_text(&self) -> Option<&'static str> {
        Some("Diff View Opened")
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editor
            .update(cx, |editor, cx| editor.deactivated(window, cx));
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        cx: &'a App,
    ) -> Option<gpui::AnyEntity> {
        if type_id == TypeId::of::<Self>() {
            Some(self_handle.clone().into())
        } else {
            self.editor.act_as_type(type_id, cx)
        }
    }

    fn as_searchable(&self, _: &Entity<Self>, _: &App) -> Option<Box<dyn SearchableItemHandle>> {
        Some(Box::new(self.editor.clone()))
    }

    fn active_project_path(&self, cx: &App) -> Option<ProjectPath> {
        self.editor.read(cx).active_project_path(cx)
    }

    fn set_nav_history(
        &mut self,
        nav_history: ItemNavHistory,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.rhs_editor().update(cx, |editor, _| {
                editor.set_nav_history(Some(nav_history));
            });
        });
    }

    fn navigate(
        &mut self,
        data: Arc<dyn Any + Send>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.editor
            .update(cx, |editor, cx| editor.navigate(data, window, cx))
    }

    fn breadcrumb_location(&self, _: &App) -> ToolbarItemLocation {
        ToolbarItemLocation::PrimaryLeft
    }

    fn breadcrumbs(&self, cx: &App) -> Option<(Vec<HighlightedText>, Option<Font>)> {
        self.editor.breadcrumbs(cx)
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.added_to_workspace(workspace, window, cx)
        });
    }

    fn can_save(&self, cx: &App) -> bool {
        self.editor.read(cx).can_save(cx)
    }

    fn save(
        &mut self,
        options: SaveOptions,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<()>> {
        self.editor
            .update(cx, |editor, cx| editor.save(options, project, window, cx))
    }
}

impl Render for MultiDiffView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        self.editor.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::BorrowAppContext;
    use gpui::TestAppContext;
    use language::{Language, LanguageConfig};
    use project::{FakeFs, Project};
    use settings::{DiffViewStyle, SettingsStore};
    use util::path;
    use workspace::MultiWorkspace;

    fn init_test_settings(cx: &mut TestAppContext, diff_style: DiffViewStyle) {
        cx.update(|cx| {
            let settings_store = SettingsStore::test(cx);
            cx.set_global(settings_store);
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |settings| {
                    settings.editor.diff_view_style = Some(diff_style);
                });
            });
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    async fn test_init(
        cx: &mut TestAppContext,
        diff_style: DiffViewStyle,
    ) -> Entity<MultiDiffView> {
        init_test_settings(cx, diff_style);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/test"),
            serde_json::json!({
                "old": {
                    "file.rs": "fn main() {}\n",
                    "old_file.rs": "pub const BAR: usize = 0;\n",
                },
                "new": {
                    "file.rs": "fn main() { unimplemented!() }\n",
                    "new_file.rs": "pub fn foo() {}\n",
                }
            }),
        )
        .await;

        let project = Project::test(fs.clone(), [path!("/test").as_ref()], cx).await;
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        let diff_view = workspace
            .update_in(cx, |workspace, window, cx| {
                MultiDiffView::open(
                    vec![
                        [
                            path!("/test/old/file.rs").into(),
                            path!("/test/new/file.rs").into(),
                        ],
                        [
                            path!("/test/old/old_file.rs").into(),
                            path!("/test/new/old_file.rs").into(),
                        ],
                        [
                            path!("/test/old/new_file.rs").into(),
                            path!("/test/new/new_file.rs").into(),
                        ],
                    ],
                    workspace,
                    window,
                    cx,
                )
            })
            .await
            .unwrap();

        cx.run_until_parked();

        diff_view
    }

    #[gpui::test]
    async fn test_scoped_diff_keeps_edits_beside_normalized_files(cx: &mut TestAppContext) {
        init_test_settings(cx, DiffViewStyle::Unified);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(
            path!("/test"),
            serde_json::json!({ ".git": {}, "a.txt": "old\r\n", "b.txt": "edited\r\n" }),
        )
        .await;
        let base = "1".repeat(40);
        let blob = "2".repeat(40);
        let dot_git = Path::new(path!("/test/.git"));
        fs.set_head_and_index_for_repo(
            dot_git,
            &[("a.txt", "old\n".into()), ("b.txt", "old\n".into())],
        );
        fs.with_git_state(dot_git, true, |state| {
            state
                .refs
                .insert(format!("{base}^{{commit}}"), base.clone());
            state.refs.insert(format!("{base}:a.txt"), blob.clone());
            state.refs.insert(format!("{base}:b.txt"), blob.clone());
            state.oids.insert(blob.parse().unwrap(), b"old\n".to_vec());
        })
        .unwrap();
        let project = Project::test(fs, [Path::new(path!("/test"))], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        let repo = project.read_with(cx, |project, cx| {
            project.repositories(cx).values().next().unwrap().clone()
        });
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let open = |paths, cx: &mut gpui::VisualTestContext| {
            workspace.update_in(cx, |workspace, window, cx| {
                MultiDiffView::open_git_files(
                    base.clone(),
                    paths,
                    repo.clone(),
                    workspace,
                    window,
                    cx,
                )
            })
        };
        let view = open(["a.txt".into(), "b.txt".into()].into(), cx)
            .await
            .unwrap();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.file_count, 1);
            let editor = view.editor.read(cx).rhs_editor().read(cx);
            let mut texts = Vec::new();
            editor.buffer().read(cx).for_each_buffer(&mut |buffer| {
                texts.push(buffer.read(cx).text());
            });
            assert_eq!(texts, ["edited\n"]);
        });
        let no_hunks = open(["a.txt".into()].into(), cx).await.err().unwrap();
        assert!(no_hunks.to_string().contains("no text hunks"));
        let unsaved = project
            .update(cx, |project, cx| {
                project.open_local_buffer(path!("/test/a.txt"), cx)
            })
            .await
            .unwrap();
        unsaved.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "unsaved")], None, cx);
        });
        let dirty = open(["a.txt".into(), "b.txt".into()].into(), cx)
            .await
            .err()
            .unwrap();
        assert!(dirty.to_string().contains("unsaved edits"));
    }

    #[gpui::test]
    async fn test_unified_diff_view(cx: &mut TestAppContext) {
        let diff_view = test_init(cx, DiffViewStyle::Unified).await;

        // Language detection completes only after the diff view was created,
        // as happens on startup with `zed -n --diff old new`.
        let language = Arc::new(Language::new(
            LanguageConfig {
                name: "Rust".into(),
                ..LanguageConfig::default()
            },
            None,
        ));

        diff_view.update(cx, |diff_view, cx| {
            diff_view.editor.update(cx, |editor, cx| {
                editor.rhs_editor().update(cx, |rhs_editor, cx| {
                    rhs_editor.buffer().update(cx, |multibuffer, cx| {
                        multibuffer.for_each_buffer(&mut |buffer| {
                            buffer.update(cx, |buffer, cx| {
                                buffer.set_language(Some(language.clone()), cx);
                            })
                        });
                    });
                });
            });
        });

        cx.run_until_parked();

        diff_view.read_with(cx, |diff_view, cx| {
            let rhs_editor = diff_view.editor.read(cx).rhs_editor().clone();
            let multibuffer = rhs_editor.read(cx).buffer().read(cx);

            multibuffer.for_each_buffer(&mut |buffer| {
                let diff = multibuffer
                    .diff_for(buffer.read(cx).remote_id())
                    .expect("should have diff for each buffer");

                let language = diff
                    .read(cx)
                    .base_text_buffer()
                    .read(cx)
                    .language()
                    .map(|language| language.name());

                assert_eq!(language, Some("Rust".into()));
            });
        });
    }

    #[gpui::test]
    async fn test_split_diff_view(cx: &mut TestAppContext) {
        let diff_view = test_init(cx, DiffViewStyle::Split).await;

        // Language detection completes only after the diff view was created,
        // as happens on startup with `zed -n --diff old new`.
        let language = Arc::new(Language::new(
            LanguageConfig {
                name: "Rust".into(),
                ..LanguageConfig::default()
            },
            None,
        ));

        diff_view.update(cx, |diff_view, cx| {
            diff_view.editor.update(cx, |editor, cx| {
                editor.rhs_editor().update(cx, |rhs_editor, cx| {
                    rhs_editor.buffer().update(cx, |multibuffer, cx| {
                        multibuffer.for_each_buffer(&mut |buffer| {
                            buffer.update(cx, |buffer, cx| {
                                buffer.set_language(Some(language.clone()), cx);
                            })
                        });
                    });
                });
            });
        });

        cx.run_until_parked();

        diff_view.read_with(cx, |diff_view, cx| {
            let lhs_editor = diff_view
                .editor
                .read(cx)
                .lhs_editor()
                .expect("diff view should be split")
                .clone();

            lhs_editor
                .read(cx)
                .buffer()
                .read(cx)
                .for_each_buffer(&mut |buffer| {
                    let lhs_language = buffer.read(cx).language().map(|language| language.name());
                    assert_eq!(lhs_language, Some("Rust".into()));
                });
        });
    }
}
