// SPDX-License-Identifier: GPL-3.0-or-later
use futures::{
    StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{AppContext as _, AsyncApp};
use language::{Buffer, BufferSnapshot, Language, LanguageRegistry, Rope};
use std::{collections::BTreeSet, ops::Range, path::Path, sync::Arc};

pub(super) struct Reader {
    languages: Arc<LanguageRegistry>,
    send: mpsc::UnboundedSender<Request>,
}
pub(super) struct Request {
    languages: Arc<LanguageRegistry>,
    language: Arc<Language>,
    sides: [(Rope, Vec<Range<u32>>); 2],
    reply: oneshot::Sender<BTreeSet<String>>,
}
pub(super) fn channel(
    languages: Arc<LanguageRegistry>,
) -> (Reader, mpsc::UnboundedReceiver<Request>) {
    let (send, receive) = mpsc::unbounded();
    (Reader { languages, send }, receive)
}
impl Reader {
    pub(super) fn supports(&self, path: &Path) -> bool {
        self.languages.language_for_file_path(path).is_some()
    }

    pub(super) async fn symbols(
        &self,
        path: &Path,
        old: &str,
        new: &str,
        hunks: &[(Range<u32>, Range<u32>)],
    ) -> Option<BTreeSet<String>> {
        let language = self
            .languages
            .load_language_for_file_path(path)
            .await
            .ok()?;
        language.grammar()?.outline_config.as_ref()?;
        let side = |text: &str, rows: Vec<Range<u32>>| (Rope::from(text), rows);
        let sides = [
            side(
                old,
                hunks
                    .iter()
                    .map(|(range, _)| range.clone())
                    .filter(|range| !range.is_empty())
                    .collect(),
            ),
            side(
                new,
                hunks
                    .iter()
                    .map(|(_, range)| range.clone())
                    .filter(|range| !range.is_empty())
                    .collect(),
            ),
        ];
        let (reply, response) = oneshot::channel();
        if self
            .send
            .unbounded_send(Request {
                languages: self.languages.clone(),
                language,
                sides,
                reply,
            })
            .is_err()
        {
            return None;
        }
        response.await.ok()
    }
}

// Buffer reserves its identity on the app thread. Its native parser and outline run on the worker.
pub(super) async fn serve(mut requests: mpsc::UnboundedReceiver<Request>, cx: &mut AsyncApp) {
    while let Some(request) = requests.next().await {
        let mut symbols = BTreeSet::new();
        for (text, rows) in request.sides {
            if rows.is_empty() {
                continue;
            }
            let snapshot = cx.update(|cx| {
                Buffer::build_snapshot(
                    text,
                    Some(request.language.clone()),
                    Some(request.languages.clone()),
                    None,
                    cx,
                )
            });
            let found = cx
                .background_spawn(async move { intersections(&snapshot.await, &rows) })
                .await;
            symbols.extend(found);
        }
        let _ = request.reply.send(symbols);
    }
}

fn intersections(snapshot: &BufferSnapshot, rows: &[Range<u32>]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for item in snapshot.outline_items_as_points_containing(0..snapshot.len(), false, None) {
        let start = item.range.start.row;
        let end = item
            .range
            .end
            .row
            .saturating_add(u32::from(item.range.end.column > 0));
        let index = rows.partition_point(|range| range.end <= start);
        if rows.get(index).is_some_and(|range| range.start < end) {
            let name = item
                .name_ranges
                .iter()
                .filter_map(|range| item.text.get(range.clone()))
                .collect::<Vec<_>>()
                .join(" ");
            if !name.is_empty() {
                found.insert(name);
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    async fn changed_rows_find_added_deleted_and_edited_functions_only(cx: &mut TestAppContext) {
        let old = "fn before() {}\nfn gone() {}\nfn middle() {}\nfn edited() {\n    old();\n}\nfn after() {}\n";
        let new = "fn before() {}\nfn middle() {}\nfn edited() {\n    new();\n}\nfn added() {}\nfn after() {}\n";
        let hunks = language::line_diff(old, new);
        let rust = language::rust_lang();
        let old_snapshot = cx
            .update(|app| {
                Buffer::build_snapshot(Rope::from(old), Some(rust.clone()), None, None, app)
            })
            .await;
        let new_snapshot = cx
            .update(|app| Buffer::build_snapshot(Rope::from(new), Some(rust), None, None, app))
            .await;
        let old_rows = hunks
            .iter()
            .map(|hunk| hunk.0.clone())
            .filter(|range| !range.is_empty())
            .collect::<Vec<_>>();
        let new_rows = hunks
            .iter()
            .map(|hunk| hunk.1.clone())
            .filter(|range| !range.is_empty())
            .collect::<Vec<_>>();
        assert_eq!(
            intersections(&old_snapshot, &old_rows),
            BTreeSet::from(["gone".into(), "edited".into()])
        );
        assert_eq!(
            intersections(&new_snapshot, &new_rows),
            BTreeSet::from(["added".into(), "edited".into()])
        );
        assert!(intersections(&new_snapshot, &[]).is_empty());
    }
}
