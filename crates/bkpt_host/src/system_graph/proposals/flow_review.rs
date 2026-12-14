// SPDX-License-Identifier: GPL-3.0-or-later
use super::{FlowReview, Key, SelectedFlow, SystemGraphView, links_file};
use anyhow::{Result, ensure};
use gpui::{App, AppContext, Context};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, rc::Rc, sync::Arc};
use util::ResultExt as _;

pub(super) const FLOW_PAGE_SIZE: usize = 16;

#[derive(Clone, Deserialize)]
pub(in crate::system_graph) struct FlowRow {
    pub(in crate::system_graph) id: usize,
    pub(in crate::system_graph) from: String,
    pub(in crate::system_graph) to: String,
    pub(in crate::system_graph) source: String,
    pub(in crate::system_graph) locator: String,
    pub(in crate::system_graph) condition: Option<String>,
    pub(in crate::system_graph) owner: String,
    pub(in crate::system_graph) relation: String,
    pub(in crate::system_graph) from_endpoint: super::super::model::Endpoint,
    pub(in crate::system_graph) to_endpoint: super::super::model::Endpoint,
}

#[derive(Deserialize)]
pub(super) struct FlowPage {
    snapshot: String,
    links_snapshot: Option<String>,
    fingerprint: String,
    pending: usize,
    pub(super) rows: Vec<FlowRow>,
    pub(super) next_offset: Option<usize>,
}

impl FlowPage {
    pub(super) async fn load(
        source: Arc<str>,
        key: &Key,
        offer: &FlowReview,
        offset: usize,
    ) -> Result<Self> {
        let mut args = vec![
            "flow-review".into(),
            format!("--offset={offset}"),
            format!("--limit={FLOW_PAGE_SIZE}"),
        ];
        if key.projected.is_some() {
            args.push(format!(
                "--links={}",
                links_file::links_path(&key.design_path).display()
            ));
        }
        let bytes = crate::system_graph::system_engine(&args, &source).await?;
        let page: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            page.snapshot == key.design
                && page.links_snapshot == key.projected
                && page.fingerprint == offer.fingerprint
                && page.pending == offer.pending,
            "The graph changed while reading its proposed flows."
        );
        let end = offset + page.rows.len();
        ensure!(
            !page.rows.is_empty()
                && page.rows.len() <= FLOW_PAGE_SIZE
                && end <= page.pending
                && page.next_offset == (end < page.pending).then_some(end),
            "Invalid flow review page."
        );
        Ok(page)
    }
}

pub(super) enum Approval {
    All(String),
    One { fingerprint: String, id: usize },
}

impl Approval {
    pub(super) fn apply(&self, file: &mut links_file::LinksFile, design: &str) -> Result<()> {
        let fingerprint = match self {
            Self::All(fingerprint) | Self::One { fingerprint, .. } => fingerprint,
        };
        let mut record = json!({"design_sha256": design, "fingerprint": fingerprint});
        if let Self::One { id, .. } = self {
            let mut accepted = BTreeSet::new();
            if let Some(prior) = file
                .rest
                .get("flow_review")
                .filter(|prior| prior["design_sha256"].as_str() == Some(design))
            {
                if let Some(existing) = prior.get("accepted") {
                    // The IDs belong to this design even when a dispute changes which flows are eligible.
                    accepted = serde_json::from_value::<BTreeSet<usize>>(existing.clone())?;
                } else if prior["fingerprint"].as_str() == Some(fingerprint) {
                    anyhow::bail!("All flows in this review have already been accepted.");
                }
            }
            accepted.insert(*id);
            record["accepted"] = Value::from_iter(accepted);
        }
        file.rest.insert("flow_review".into(), record);
        Ok(())
    }
}

impl SystemGraphView {
    pub(super) fn refresh_flow_page(&mut self, key: &Key, cx: &mut Context<Self>) {
        let offer = self.pending_flow_review().cloned();
        let matching = self
            .proposals
            .shown
            .as_ref()
            .is_some_and(|shown| shown.key == *key);
        if !self.proposals.menu_open || !matching || offer.is_none() {
            self.proposals.flow_read = None;
            self.proposals.flow_read_for = None;
            self.proposals.flow_page = None;
            self.proposals.flow_error = None;
            return;
        }
        let Some(offer) = offer else { return };
        while self.proposals.flow_offset >= offer.pending {
            self.proposals.flow_offset = self.proposals.previous_flow_pages.pop().unwrap_or(0);
        }
        let offset = self.proposals.flow_offset;
        let request = (key.clone(), offset);
        if self.proposals.flow_read_for.as_ref() == Some(&request) {
            return;
        }
        let Some(source) = self.portable_source() else {
            return;
        };
        self.proposals.flow_read_for = Some(request.clone());
        self.proposals.flow_error = None;
        self.proposals.flow_page = None;
        let read = cx.background_spawn({
            let key = key.clone();
            async move { FlowPage::load(source, &key, &offer, offset).await }
        });
        self.proposals.flow_read = Some(cx.spawn(async move |this, cx| {
            let page = read.await;
            this.update(cx, |view, cx| {
                if view.proposals.flow_read_for.as_ref() != Some(&request) {
                    return;
                }
                match page {
                    Ok(page) => view.proposals.flow_page = Some(Rc::new(page)),
                    Err(error) => view.proposals.flow_error = Some(format!("{error:#}")),
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    pub(super) fn change_flow_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        let current = self.proposals.flow_offset;
        if offset < current {
            self.proposals.flow_offset = self.proposals.previous_flow_pages.pop().unwrap_or(offset);
        } else if offset > current {
            self.proposals.previous_flow_pages.push(current);
            self.proposals.flow_offset = offset;
        }
        self.proposals.flow_read_for = None;
        self.proposals.flow_page = None;
        cx.notify();
    }

    fn listed_flow(
        &self,
        key: &Key,
        digest: Option<&str>,
        offer: &FlowReview,
        id: usize,
        cx: &App,
    ) -> Result<&FlowRow, String> {
        self.check_proposal_snapshot(key, digest, Some(offer), cx)?;
        let state = &self.proposals;
        if !state
            .flow_read_for
            .as_ref()
            .is_some_and(|(read, offset)| read == key && *offset == state.flow_offset)
        {
            return Err("The flow list changed. Choose the connection again.".into());
        }
        state
            .flow_page
            .as_ref()
            .and_then(|p| p.rows.iter().find(|row| row.id == id))
            .ok_or_else(|| "This connection is no longer on the page.".to_owned())
    }

    pub(super) fn open_proposed_flow(
        &mut self,
        key: &Key,
        digest: Option<&str>,
        offer: &FlowReview,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let row = self.listed_flow(key, digest, offer, id, cx)?.clone();
        self.navigate_to_proposed_flow(&row, cx)?;
        self.proposals.selected_flow = Some(Rc::new(SelectedFlow {
            key: key.clone(),
            offer: offer.clone(),
            row,
        }));
        cx.notify();
        Ok(())
    }

    pub(super) fn accept_one_flow(
        &mut self,
        key: &Key,
        digest: Option<&str>,
        offer: &FlowReview,
        id: usize,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        self.listed_flow(key, digest, offer, id, cx)?;
        self.write_proposal_review(
            Vec::new(),
            "accepted",
            Some(Approval::One {
                fingerprint: offer.fingerprint.clone(),
                id,
            }),
            cx,
        )
    }

    pub(in crate::system_graph) fn selected_flow_review(&self, cx: &App) -> Option<&FlowRow> {
        let selected = self.proposals.selected_flow.as_ref()?;
        self.check_proposal_snapshot(
            &selected.key,
            selected.key.projected.as_deref(),
            Some(&selected.offer),
            cx,
        )
        .ok()?;
        Some(&selected.row)
    }

    pub(in crate::system_graph) fn selected_flow_action(
        &self,
        cx: &App,
    ) -> Option<Rc<SelectedFlow>> {
        self.selected_flow_review(cx)?;
        self.proposals.selected_flow.clone()
    }

    pub(in crate::system_graph) fn accept_selected_flow(
        &mut self,
        action: &Rc<SelectedFlow>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self
            .proposals
            .selected_flow
            .as_ref()
            .is_some_and(|selected| Rc::ptr_eq(selected, action))
        {
            return Err("The selected flow changed. Choose it again in Proposals.".into());
        }
        self.check_proposal_snapshot(
            &action.key,
            action.key.projected.as_deref(),
            Some(&action.offer),
            cx,
        )?;
        let decision = Approval::One {
            fingerprint: action.offer.fingerprint.clone(),
            id: action.row.id,
        };
        self.write_proposal_review(Vec::new(), "accepted", Some(decision), cx)
    }

    pub(in crate::system_graph) fn clear_flow_selection(&mut self) {
        self.proposals.selected_flow = None;
    }
}
