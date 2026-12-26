// SPDX-License-Identifier: GPL-3.0-or-later
//! Reads the text of the layers that show it, off the UI thread, when one is
//! open or drawn. A text is read again when its file, its declaration or the
//! theme changed, and only the ones shown last are kept.

use super::super::{
    SystemGraphView,
    context_panel::{FileTarget, inside_on_disk},
};
use super::{Atlas, Extract, Known, MOST_BYTES, Place, Stamped, Stop};
use gpui::{AppContext as _, Context, Task, Window};
use language::{Language, LanguageRegistry};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Read,
    path::Path,
    sync::{Arc, Weak},
};
use theme::{ActiveTheme as _, Theme};
use util::ResultExt as _;

/// How many texts are kept at least. A picture that shows more at once keeps
/// as many as it shows.
const KEPT: usize = 32;

/// What a text was read for.
#[derive(Clone)]
struct For {
    known: Weak<Known>,
    /// The styles of a text are numbers in its syntax theme.
    theme: Weak<Theme>,
}

impl PartialEq for For {
    fn eq(&self, other: &Self) -> bool {
        self.known.ptr_eq(&other.known) && self.theme.ptr_eq(&other.theme)
    }
}

#[derive(Default)]
pub(super) struct Texts {
    /// What the last frame wanted that had nothing left to read.
    settled: Option<(Vec<String>, For)>,
    /// The layers wanted, the ones wanted last at the end.
    order: Vec<String>,
    read: HashMap<String, For>,
    reading: Option<Task<()>>,
}

impl Texts {
    /// Of the layers `wanted`, the first ones first, those whose text is not
    /// read for `of`. A picture shows `most` at once, and no more are kept.
    fn missing(&mut self, mut wanted: Vec<String>, most: usize, of: &For) -> Vec<String> {
        let most = most.max(KEPT);
        wanted.truncate(most);
        self.order.retain(|key| !wanted.contains(key));
        self.order.extend(wanted.iter().rev().cloned());
        let over = self.order.len().saturating_sub(most);
        self.order.drain(..over);
        wanted.retain(|key| self.read.get(key) != Some(of));
        wanted
    }

    /// Ends a reading of the layers `made` for `of`, and tells whether they
    /// show what is `known` now. Otherwise they count as not read.
    fn finish<'a>(&mut self, made: impl Iterator<Item = &'a String>, of: &For, known: &Weak<Known>) -> bool {
        // The texts of an earlier frame can have given way to these.
        (self.settled, self.reading) = (None, None);
        let current = of.known.ptr_eq(known);
        if current {
            self.read.extend(made.map(|key| (key.clone(), of.clone())));
            self.read.retain(|key, _| self.order.contains(key));
        }
        current
    }
}

async fn languages_of(registry: &Arc<LanguageRegistry>, wanted: &[(String, Extract)]) -> HashMap<String, Arc<Language>> {
    let paths: HashSet<&String> = wanted.iter().map(|(_, extract)| &extract.path).collect();
    let mut languages = HashMap::new();
    for path in paths {
        // A file without a known language is shown in one colour.
        if let Ok(language) = registry.load_language_for_file_path(Path::new(path)).await {
            languages.insert(path.clone(), language);
        }
    }
    languages
}

fn bytes(root: &Path, path: &str) -> Result<Vec<u8>, String> {
    let file = inside_on_disk(root, path).map_err(|error| error.to_string())?;
    all_of(std::fs::File::open(&file).map_err(unread)?)
}

fn unread(error: std::io::Error) -> String {
    format!("Cannot read the file: {error}")
}

/// Reads no more than a layer takes, however long the file turns out to be.
fn all_of(file: impl Read) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    file.take(MOST_BYTES + 1).read_to_end(&mut bytes).map_err(unread)?;
    if bytes.len() as u64 > MOST_BYTES {
        return Err(format!("The file is larger than {} MiB", MOST_BYTES / (1024 * 1024)));
    }
    Ok(bytes)
}

fn read(root: &Path, atlas: &Atlas, wanted: Vec<(String, Extract)>, languages: &HashMap<String, Arc<Language>>) -> Vec<(String, Stamped)> {
    let mut of_file: BTreeMap<String, Vec<(String, Extract)>> = BTreeMap::new();
    for (key, extract) in wanted {
        of_file.entry(extract.path.clone()).or_default().push((key, extract));
    }
    let mut texts = Vec::new();
    for (path, wanted) in of_file {
        let bytes = bytes(root, &path);
        for (key, extract) in wanted {
            let found = bytes.as_ref().map_err(String::clone).and_then(|bytes| extract.find(bytes)).map(|excerpt| {
                let language = languages.get(&path);
                let styles = language.into_iter().flat_map(|language| language.highlight_text(excerpt.text.as_str(), 0..excerpt.text.len()));
                let styles = styles.map(|(range, style)| (range, usize::from(style))).collect();
                (excerpt, styles)
            });
            texts.extend(atlas.read(&key, found).map(|sheet| (key, sheet)));
        }
    }
    texts
}

impl SystemGraphView {
    /// The layers `wanted` are open or drawn, the ones that matter most
    /// first, and `most` of them at once. Reads the texts among them that are
    /// missing, one batch at a time.
    pub(in super::super) fn want_texts(&mut self, wanted: Vec<String>, most: usize, cx: &mut Context<Self>) {
        let of = For { known: self.inside.atlas.known(), theme: Arc::downgrade(cx.theme()) };
        let asked = (wanted, of);
        if self.inside.texts.reading.is_some() || self.inside.texts.settled.as_ref() == Some(&asked) {
            return;
        }
        let atlas = self.inside.atlas.clone();
        let mut texts = HashSet::new();
        let shown = asked.0.iter().filter(|key| atlas.has_text(key) && texts.insert(key.as_str())).cloned().collect();
        let missing = self.inside.texts.missing(shown, most, &asked.1);
        let wanted: Vec<(String, Extract)> = missing.into_iter().filter_map(|key| atlas.extract(&key).map(|extract| (key, extract))).collect();
        let Some(root) = self.design_root(cx).filter(|_| !wanted.is_empty()) else {
            self.inside.texts.settled = Some(asked);
            return;
        };
        let (_, of) = asked;
        let registry = self.project.read(cx).languages().clone();
        self.inside.texts.reading = Some(cx.spawn(async move |this, cx| {
            let languages = languages_of(&registry, &wanted).await;
            let texts = cx.background_spawn(async move { read(&root, &atlas, wanted, &languages) }).await;
            this.update(cx, |this, cx| {
                this.set_texts(texts, &of);
                cx.notify();
            })
            .log_err();
        }));
    }

    fn set_texts(&mut self, made: Vec<(String, Stamped)>, of: &For) {
        let known = self.inside.atlas.known();
        let texts = &mut self.inside.texts;
        if texts.finish(made.iter().map(|(key, _)| key), of, &known) {
            let atlas = self.inside.atlas.with_texts(made, |key| texts.order.iter().any(|kept| kept == key));
            self.inside.atlas = Arc::new(atlas);
        }
    }

    /// Opens the editor at `place`, that of the card at `stop`. A declaration
    /// can have moved since the index read its file, so it is looked for in
    /// the file, and one that is not found there opens the file alone.
    pub(in super::super) fn open_place_of(&mut self, stop: Stop, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        let declared = self.inside.atlas.declaration(&stop, &place).cloned();
        let line = place.line.and_then(|line| u32::try_from(line).ok());
        let target = FileTarget { path: place.path, line };
        let Some((declared, root)) = declared.zip(self.design_root(cx)) else {
            self.open_context_file(target, window, cx);
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let target = cx.background_spawn(async move {
                match bytes(&root, &target.path) {
                    Ok(bytes) => FileTarget { line: declared.line_in(&bytes), ..target },
                    Err(_) => target,
                }
            });
            let target = target.await;
            this.update_in(cx, |this, window, cx| this.open_context_file(target, window, cx)).log_err();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_read_once_for_what_is_known_and_the_ones_seen_last_are_kept() {
        let (atlas, theme) = (Atlas::default(), Weak::new());
        let of = For { known: atlas.known(), theme };
        let mut texts = Texts::default();
        let key = |at: usize| at.to_string();
        assert_eq!(texts.missing(vec![key(1), key(2)], 1, &of), [key(1), key(2)], "the open layer first");
        texts.read.insert(key(1), of.clone());
        assert_eq!(texts.missing(vec![key(1), key(2)], 1, &of), [key(2)]);
        let other = Atlas::default();
        assert_eq!(texts.missing(vec![key(1)], 1, &For { known: other.known(), ..of.clone() }), [key(1)], "the index or a file changed");
        assert_eq!(texts.missing((10..10 + 2 * KEPT).map(key).collect(), 1, &of).len(), KEPT);
        assert_eq!((texts.order.len(), texts.order.last()), (KEPT, Some(&key(10))));
        texts.missing(vec![key(1)], 1, &of);
        assert_eq!((texts.order.len(), texts.order.contains(&key(10))), (KEPT, true));
        let shown: Vec<String> = (10..10 + 2 * KEPT).map(key).collect();
        assert_eq!(texts.missing(shown.clone(), 2 * KEPT, &of), shown, "a large picture keeps all it shows");
        texts.missing(vec![key(1)], 1, &of);
        assert_eq!(texts.order.len(), KEPT, "and a small one gives the room back");
    }

    #[test]
    fn a_text_read_before_a_file_or_the_index_changed_is_not_taken_for_the_one_now() {
        let (before, now) = (Atlas::default(), Atlas::default());
        let of = |atlas: &Atlas| For { known: atlas.known(), theme: Weak::new() };
        let mut texts = Texts::default();
        let wanted = vec!["a".to_owned()];
        assert_eq!(texts.missing(wanted.clone(), 1, &of(&before)), wanted);
        (texts.settled, texts.reading) = (Some((wanted.clone(), of(&before))), Some(Task::ready(())));
        assert!(!texts.finish(wanted.iter(), &of(&before), &now.known()));
        assert!(texts.settled.is_none() && texts.reading.is_none(), "the next frame asks again");
        for older in [&before, &now] {
            assert_eq!(texts.missing(wanted.clone(), 1, &of(older)), wanted, "it counts as not read");
        }
        assert!(texts.finish(wanted.iter(), &of(&now), &now.known()));
        assert!(texts.missing(wanted, 1, &of(&now)).is_empty());
    }

    #[test]
    fn a_file_that_grows_while_it_is_read_is_not_read_without_end() {
        assert_eq!(all_of(std::io::repeat(b' ')), Err("The file is larger than 2 MiB".to_owned()));
        assert_eq!(all_of(std::io::repeat(b' ').take(MOST_BYTES)).map(|bytes| bytes.len() as u64), Ok(MOST_BYTES));
    }

    #[test]
    fn a_text_is_read_only_inside_the_project_folder_and_up_to_a_size() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        std::fs::write(folder.path().join("a.c"), "int a;")?;
        std::fs::File::create(folder.path().join("large.c"))?.set_len(MOST_BYTES + 1)?;
        assert_eq!(bytes(folder.path(), "a.c").as_deref(), Ok(b"int a;".as_slice()));
        assert_eq!(bytes(folder.path(), "large.c"), Err("The file is larger than 2 MiB".to_owned()));
        for path in ["gone.c", "../a.c", ""] {
            assert!(bytes(folder.path(), path).is_err(), "{path}");
        }
        Ok(())
    }
}
