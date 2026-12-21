// SPDX-License-Identifier: GPL-3.0-or-later

use crate::ThreadId;
use agent_client_protocol::v2::schema as acp;
use gpui::{App, Global, SharedString, Task, WeakEntity};
use std::path::{Path, PathBuf};
use workspace::Workspace;

/// The graph stays with its host. The composer reads its selection and asks
/// for the line that names it only when the engineer submits a message. An
/// empty reply attaches nothing.
pub struct GraphContextProvider {
    pub selection: fn(&WeakEntity<Workspace>, &App) -> Option<GraphSelection>,
    pub resolve: fn(
        &WeakEntity<Workspace>,
        ThreadId,
        &GraphSelection,
        &mut App,
    ) -> Task<anyhow::Result<String>>,
}

impl Global for GraphContextProvider {}

#[derive(Clone)]
pub struct GraphSelection {
    pub folder: PathBuf,
    pub revision: u64,
    pub chips: Vec<(SharedString, SharedString)>,
    /// The draft goes out after another turn, so it must not rely on what
    /// the thread holds now.
    pub deferred: bool,
    /// The graph is in edit mode: the host may attach its edit lines to a
    /// message that names no selected item.
    pub editing: bool,
}

const SELECTION_META: &str = "bkpt.studio/graph-selection";
const LABEL_META: &str = "bkpt.studio/graph-selection-label";

impl GraphSelection {
    pub(crate) fn attachment(&self, text: String) -> acp::ContentBlock {
        let label = if self.chips.is_empty() {
            "edit mode".to_owned()
        } else {
            self.chips
                .iter()
                .map(|(_, label)| label.as_ref())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let meta = serde_json::Map::from_iter([
            (SELECTION_META.to_owned(), serde_json::json!(self.folder)),
            (LABEL_META.to_owned(), label.into()),
        ]);
        acp::ContentBlock::Text(acp::TextContent::new(text).meta(meta))
    }
}

pub(crate) fn attachment_folder(block: &acp::ContentBlock) -> Option<&Path> {
    let acp::ContentBlock::Text(text) = block else {
        return None;
    };
    text.meta
        .as_ref()?
        .get(SELECTION_META)?
        .as_str()
        .map(Path::new)
}

pub(crate) fn restore_user_blocks(blocks: &mut Vec<acp::ContentBlock>) {
    blocks.retain(|block| attachment_folder(block).is_none());
}

/// A queued editor is read-only. Keep the evidence in the submission and show what it refers to.
pub(crate) fn queued_preview(blocks: &[acp::ContentBlock]) -> Vec<acp::ContentBlock> {
    blocks
        .iter()
        .map(|block| {
            if let acp::ContentBlock::Text(text) = block
                && attachment_folder(block).is_some()
            {
                let label = text
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get(LABEL_META))
                    .and_then(|name| name.as_str())
                    .unwrap_or("selection");
                acp::ContentBlock::Text(acp::TextContent::new(format!("\n\nSystem Graph: {label}")))
            } else {
                block.clone()
            }
        })
        .collect()
}
