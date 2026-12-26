// SPDX-License-Identifier: GPL-3.0-or-later
//! Compares the linked files with what they were when they were read. The
//! project tells nothing of a change in a folder that is ignored or excluded
//! from it, so whatever is shown next is looked at again.

use super::{SystemGraphView, code::{Stat, stat}, confined};
use gpui::{AppContext as _, Context, Task};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use util::ResultExt as _;

/// How long the files are left alone after each look.
const PAUSE: Duration = Duration::from_secs(1);

/// What the linked files were when they were read, by their paths. One that
/// was not there has nothing.
#[derive(Default)]
pub(super) struct Seen(HashMap<String, Option<Stat>>);

fn stat_of(root: &Path, path: &str) -> Option<Stat> {
    stat(&confined(root, path).ok()?)
}

impl Seen {
    pub(super) fn new<'a>(root: &Path, paths: impl Iterator<Item = &'a str>) -> Self {
        let mut seen = HashMap::new();
        for path in paths {
            if !seen.contains_key(path) {
                seen.insert(path.to_owned(), stat_of(root, path));
            }
        }
        Self(seen)
    }

    /// The files that are not what they were.
    fn changed(&self, root: &Path) -> Vec<String> {
        self.0.iter().filter(|(path, before)| stat_of(root, path) != **before).map(|(path, _)| path.clone()).collect()
    }
}

/// What is on screen: the open layer, the cards in view, and whether the
/// window is the one in use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct Shown {
    pub(in super::super) layer: String,
    pub(in super::super) cards: Vec<String>,
    pub(in super::super) active: bool,
}

#[derive(Default)]
pub(super) struct Look {
    seen: Arc<Seen>,
    shown: Shown,
    /// Something else is shown since the last look.
    due: bool,
    looking: Option<Task<()>>,
}

impl Look {
    pub(super) fn read(&mut self, seen: Seen) {
        self.seen = Arc::new(seen);
    }

    /// Whether to look at the files now that `shown` is on screen. While a
    /// look or its pause lasts, the next one waits for the end of it.
    fn wants(&mut self, shown: Shown) -> bool {
        if self.shown != shown {
            let left = !shown.active && self.shown.layer == shown.layer && self.shown.cards == shown.cards;
            self.due |= !left;
            self.shown = shown;
        }
        self.due && self.looking.is_none() && !self.seen.0.is_empty()
    }
}

impl SystemGraphView {
    /// Looks at the linked files again when something else is on screen than
    /// in the last frame, off the UI thread and at most once a second.
    pub(in super::super) fn look_again(&mut self, shown: Shown, cx: &mut Context<Self>) {
        if !self.inside.look.wants(shown) {
            return;
        }
        let Some(root) = self.design_root(cx) else { return };
        let look = &mut self.inside.look;
        look.due = false;
        let seen = look.seen.clone();
        look.looking = Some(cx.spawn(async move |this, cx| {
            let folder = root.clone();
            let changed = cx.background_spawn(async move { seen.changed(&folder) }).await;
            if !changed.is_empty() {
                let whole: Vec<PathBuf> = changed.iter().filter_map(|path| confined(&root, path).ok()).collect();
                this.update(cx, |this, cx| {
                    this.inside.touched.extend(changed);
                    this.code_changed(whole.iter().map(PathBuf::as_path), cx);
                    this.compare_when_settled(cx);
                })
                .log_err();
            }
            cx.background_executor().timer(PAUSE).await;
            this.update(cx, |this, cx| {
                this.inside.look.looking = None;
                if this.inside.look.due {
                    cx.notify();
                }
            })
            .log_err();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_no_event_told_of_is_found_changed() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let write = |path: &str, text: &str| std::fs::write(folder.path().join(path), text);
        write("same.c", "int a;")?;
        write("longer.c", "int a;")?;
        write("gone.c", "int a;")?;
        write("again.c", "int a;")?;
        let paths = ["same.c", "longer.c", "gone.c", "again.c", "new.c", "never.c", "../away.c"];
        let seen = Seen::new(folder.path(), paths.into_iter());
        assert!(seen.changed(folder.path()).is_empty());
        write("longer.c", "int a, b;")?;
        std::fs::remove_file(folder.path().join("gone.c"))?;
        write("new.c", "int a;")?;
        let later = std::time::SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options().write(true).open(folder.path().join("again.c"))?.set_modified(later)?;
        let mut changed = seen.changed(folder.path());
        changed.sort();
        assert_eq!(changed, ["again.c", "gone.c", "longer.c", "new.c"], "of the same length too");
        Ok(())
    }

    #[test]
    fn the_files_are_looked_at_when_something_else_is_shown() {
        let mut look = Look::default();
        let shown = |layer: &str, active| Shown { layer: layer.to_owned(), cards: Vec::new(), active };
        assert!(!look.wants(shown("root", true)), "nothing is linked");
        look.read(Seen(HashMap::from([("a.c".to_owned(), None)])));
        assert!(look.wants(shown("root", true)));
        look.due = false;
        assert!(!look.wants(shown("root", true)), "the same picture drawn again");
        assert!(!look.wants(shown("root", false)), "another window came to the front");
        assert!(look.wants(shown("root", true)), "and this one again");
        look.due = false;
        assert!(look.wants(shown("root/b", false)), "it is on screen beside another window");
        look.due = false;
        look.looking = Some(Task::ready(()));
        assert!(!look.wants(shown("root/a", true)));
        look.looking = None;
        assert!(look.wants(shown("root/a", true)), "it is not forgotten");
    }
}
