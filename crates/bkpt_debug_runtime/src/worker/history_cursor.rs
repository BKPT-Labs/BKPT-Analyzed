// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded point queries for historical source navigation, never live inspection.
use super::{failure, query_one};
use crate::{
    HistoryCursor, HistoryPrecision, HistoryRecording,
    trace_history::{HistoryCursorCache, query},
};
use bkpt_client::{Client, Result, protocol::etm_query as q};
use std::sync::Arc;

const PAGE: u32 = 512;
const MAX_PAGE: u32 = 10_000_000 / PAGE;
const MAX_STEPS: u8 = 32;
const CACHE_ENTRIES: usize = 64;

pub(super) fn unavailable(
    recording: &HistoryRecording,
    position: u64,
    ticket: u64,
    reason: &str,
) -> HistoryCursor {
    HistoryCursor {
        recording: recording.path.clone(),
        source: recording.summary.source.clone(),
        ticket,
        position,
        invocation: None,
        function_id: None,
        function: String::new(),
        file: String::new(),
        line: None,
        pc: None,
        precision: HistoryPrecision::Unavailable,
        reason: Some(reason.into()),
    }
}

async fn cached(
    client: &Client,
    recording: &HistoryRecording,
    cache: &mut Arc<HistoryCursorCache>,
    request: q::Request,
    sequence: &mut u64,
) -> Result<Arc<q::Response>> {
    let key = (
        request.part,
        request.invocation.unwrap_or(0),
        request.offset,
    );
    if let Some((_, response)) = cache.entries.iter().find(|(k, _)| *k == key) {
        return Ok(response.clone());
    }
    let (seq, response) = query_one(client, request).await?;
    *sequence = (*sequence).max(seq);
    if !recording.accepts(&response) {
        return Err(failure(
            "Frozen recording identity changed; reopen the recording",
        ));
    }
    let response = Arc::new(response);
    let cache = Arc::make_mut(cache);
    while cache.entries.len() >= CACHE_ENTRIES {
        cache.entries.pop_front();
    }
    cache.entries.push_back((key, response.clone()));
    Ok(response)
}

/// Pages are ordered by instruction position. Exponential bracketing then
/// binary search reaches a distant cursor without loading its whole invocation.
struct BranchSearch {
    position: u64,
    next: u32,
    lower: Option<u32>,
    upper: Option<u32>,
    candidate: Option<q::Branch>,
    steps: u8,
}
impl BranchSearch {
    fn new(position: u64) -> Self {
        Self {
            position,
            next: 0,
            lower: None,
            upper: None,
            candidate: None,
            steps: 0,
        }
    }
    fn offset(&mut self) -> Result<u32> {
        if self.steps >= MAX_STEPS || self.next > MAX_PAGE {
            return Err(failure(
                "Historical branch lookup reached its bounded search limit",
            ));
        }
        self.steps += 1;
        Ok(self.next * PAGE)
    }
    fn accept(&mut self, rows: &[q::Branch], done: bool) -> Result<bool> {
        if rows.len() > PAGE as usize || rows.windows(2).any(|pair| pair[0].t > pair[1].t) {
            return Err(failure(
                "Historical branches are not a bounded ordered page",
            ));
        }
        if rows.first().is_none_or(|row| row.t > self.position) {
            self.upper = Some(self.next);
        } else {
            let index = rows.partition_point(|row| row.t <= self.position);
            self.candidate = rows.get(index - 1).cloned();
            if index < rows.len() || done {
                return Ok(true);
            }
            self.lower = Some(self.next);
        }
        if let Some(upper) = self.upper {
            let lower = self.lower.map_or(0, |lower| lower + 1);
            if lower >= upper {
                return Ok(true);
            }
            self.next = lower + (upper - lower) / 2;
        } else {
            if self.next == MAX_PAGE {
                return Err(failure(
                    "Historical branches exceed the supported 10,000,000-row offset; narrow the recording",
                ));
            }
            self.next = self.next.saturating_mul(2).max(1).min(MAX_PAGE);
        }
        Ok(false)
    }
}

pub(super) async fn resolve(
    client: &Client,
    recording: Arc<HistoryRecording>,
    position: u64,
    ticket: u64,
    mut cache: Arc<HistoryCursorCache>,
) -> Result<(u64, HistoryCursor, Arc<HistoryCursorCache>)> {
    let key = format!(
        "{}\n{}",
        recording.path.display(),
        serde_json::to_string(&recording.summary.source).map_err(failure)?
    );
    if cache.key != key {
        cache = Arc::new(HistoryCursorCache {
            key,
            ..Default::default()
        });
    }
    let mut value = unavailable(
        &recording,
        position,
        ticket,
        "No recorded execution at this position",
    );
    let extent = recording
        .summary
        .summary
        .as_ref()
        .ok_or_else(|| failure("Recording omitted its summary"))?;
    if position < extent.t0 || position >= extent.t1 {
        return Ok((0, value, cache));
    }
    if extent.max_depth > 1024 {
        value.reason =
            Some("Recording depth exceeds the supported historical point-query limit".into());
        return Ok((0, value, cache));
    }
    let mut point = query(recording.path.clone(), q::Part::NodesWindow);
    point.start = Some(position);
    point.end = Some(
        position
            .checked_add(1)
            .ok_or_else(|| failure("History position overflow"))?,
    );
    point.pixels = Some(64);
    point.max_depth = Some(extent.max_depth.min(1024));
    let (mut sequence, response) = query_one(client, point).await?;
    if !recording.accepts(&response) {
        return Err(failure(
            "Frozen recording identity changed; reopen the recording",
        ));
    }
    if !response.supported {
        value.reason = response.reason.clone();
        return Ok((sequence, value, cache));
    }
    if response
        .window
        .as_ref()
        .and_then(|w| w.gaps.as_ref())
        .is_some_and(|gaps| gaps.contains(&position))
    {
        value.precision = HistoryPrecision::Gap;
        value.reason =
            Some("Trace was lost at this position; no historical source is inferred".into());
        return Ok((sequence, value, cache));
    }
    if response
        .window
        .as_ref()
        .is_some_and(|window| window.decimated)
    {
        value.reason = Some(
            "This position still contains grouped calls; zoom in to resolve individual execution"
                .into(),
        );
        return Ok((sequence, value, cache));
    }
    let nodes = response
        .nodes
        .as_ref()
        .ok_or_else(|| failure("History point query omitted nodes"))?;
    let mut deepest: Option<usize> = None;
    for index in 0..nodes.id.len() {
        let (Some(&start), Some(&end), Some(&depth), Some(&weight)) = (
            nodes.t0.get(index),
            nodes.t1.get(index),
            nodes.depth.get(index),
            nodes.weight.get(index),
        ) else {
            return Err(failure("History point query returned mismatched columns"));
        };
        if start <= position && position < end {
            if weight != 1 || nodes.id[index] < 0 {
                value.reason = Some("This position still contains grouped calls; zoom in to resolve individual execution".into());
                return Ok((sequence, value, cache));
            }
            if deepest.is_none_or(|old| nodes.depth[old] < depth) {
                deepest = Some(index);
            } else if deepest
                .is_some_and(|old| nodes.depth[old] == depth && nodes.id[old] != nodes.id[index])
            {
                value.reason =
                    Some("Overlapping historical calls make this position ambiguous".into());
                return Ok((sequence, value, cache));
            }
        }
    }
    let Some(index) = deepest else {
        value.precision = HistoryPrecision::Gap;
        return Ok((sequence, value, cache));
    };
    let id = nodes.id[index] as u32;
    let function_id = *nodes
        .r#fn
        .get(index)
        .ok_or_else(|| failure("History point query omitted a function"))?;
    let mut request = query(recording.path.clone(), q::Part::Invocation);
    request.invocation = Some(id);
    let invocation = cached(client, &recording, &mut cache, request, &mut sequence).await?;
    let invocation = invocation
        .value
        .as_ref()
        .ok_or_else(|| failure("Historical invocation is unavailable"))?;
    if invocation.id != id as i32
        || invocation.r#fn != function_id
        || !(invocation.t0 <= position && position < invocation.t1)
    {
        return Err(failure(
            "Historical invocation does not cover the requested cursor position",
        ));
    }
    value.invocation = Some(id);
    if invocation.gap_reconstructed {
        value.precision = HistoryPrecision::Gap;
        value.reason = Some(
            "This call was reconstructed across lost trace; no exact historical source is inferred"
                .into(),
        );
        return Ok((sequence, value, cache));
    }
    value.function = format!("#{function_id}");
    value.function_id = Some(function_id);
    if let Some(function) = recording.functions.get(&function_id) {
        value.function = function.name.clone();
        value.file = function.file.clone();
        value.line = u32::try_from(function.line).ok().filter(|line| *line > 0);
        value.pc = (function.pc > 0).then_some(function.pc);
        value.precision = HistoryPrecision::FunctionEntry;
    }
    value.reason = Some("Function entry; no recorded branch precedes this position".into());
    if !recording
        .summary
        .meta
        .as_ref()
        .is_some_and(|meta| meta.branches_recorded)
    {
        value.reason = Some("Function entry; this recording has no branch positions".into());
        return Ok((sequence, value, cache));
    }
    let mut search = BranchSearch::new(position);
    loop {
        let offset = search.offset()?;
        let mut request = query(recording.path.clone(), q::Part::Branches);
        request.invocation = Some(id);
        request.offset = offset;
        let response = cached(client, &recording, &mut cache, request, &mut sequence).await?;
        if !response.supported {
            value.reason = response
                .reason
                .clone()
                .or_else(|| Some("Function entry; branch positions are unavailable".into()));
            return Ok((sequence, value, cache));
        }
        let rows = response
            .rows
            .iter()
            .map(|row| match row {
                q::Row::Branch(branch) if branch.invocation == id as i32 => Ok(branch.clone()),
                _ => Err(failure(
                    "Historical branch page belongs to another invocation",
                )),
            })
            .collect::<Result<Vec<_>>>()?;
        let done = match &response.page {
            Some(page)
                if page.offset == offset
                    && page.count as usize == rows.len()
                    && (page.done
                        || (!rows.is_empty()
                            && page.next_offset == Some(offset + rows.len() as u32))) =>
            {
                page.done
            }
            None if rows.len() < PAGE as usize => true,
            _ => return Err(failure("Historical branch page returned an invalid cursor")),
        };
        if search.accept(&rows, done)? {
            break;
        }
    }
    if let Some(branch) = search.candidate {
        value.pc = (branch.pc > 0).then_some(branch.pc);
        value.line = u32::try_from(branch.line).ok().filter(|line| *line > 0);
        value.precision = HistoryPrecision::RecordedBranch;
        value.reason = (value.line.is_none() || value.file.is_empty()).then(|| {
            "Recorded branch has no mapped source line; use its instruction address".into()
        });
    }
    Ok((sequence, value, cache))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn seek(count: u32, position: u64, divisor: u64) -> (Option<q::Branch>, u8) {
        let mut search = BranchSearch::new(position);
        loop {
            let offset = search.offset().unwrap();
            assert!(offset <= 10_000_000);
            let end = count.min(offset + PAGE);
            let rows = (offset..end)
                .map(|index| q::Branch {
                    invocation: 9,
                    t: index as u64 / divisor,
                    pc: index + 1,
                    line: 7,
                })
                .collect::<Vec<_>>();
            if search
                .accept(&rows, end == count || offset >= count)
                .unwrap()
            {
                return (search.candidate, search.steps);
            }
        }
    }
    #[test]
    fn seeks_distant_branch_pages_and_last_equal_timestamp_with_bounded_work() {
        for (count, position, divisor) in [
            (0, 0, 1),
            (511, 400, 1),
            (1025, 1024, 1),
            (9_999_999, 7_765_432, 1),
            (6000, 170, 10),
            (1_048_577, 1_048_576, 1),
        ] {
            let (branch, steps) = seek(count, position, divisor);
            let expected = count
                .checked_sub(1)
                .map(|last| last.min(((position + 1) * divisor - 1) as u32));
            assert_eq!(branch.map(|b| b.pc - 1), expected);
            assert!(steps <= MAX_STEPS);
        }
    }
    #[test]
    fn refuses_unsorted_pages_and_native_offset_overflow() {
        let mut search = BranchSearch::new(u64::MAX);
        let mut error = None;
        for _ in 0..MAX_STEPS {
            let offset = search.offset().unwrap();
            let rows = (offset..offset + PAGE)
                .map(|i| q::Branch {
                    invocation: 1,
                    t: i as u64,
                    pc: i,
                    line: 1,
                })
                .collect::<Vec<_>>();
            match search.accept(&rows, false) {
                Err(e) => {
                    error = Some(e);
                    break;
                }
                Ok(done) => assert!(!done),
            }
        }
        assert!(error.unwrap().message.contains("10,000,000"));
        let mut search = BranchSearch::new(50);
        assert!(
            search
                .accept(
                    &[
                        q::Branch {
                            invocation: 1,
                            t: 20,
                            pc: 1,
                            line: 1
                        },
                        q::Branch {
                            invocation: 1,
                            t: 10,
                            pc: 1,
                            line: 1
                        },
                    ],
                    true
                )
                .is_err()
        );
    }
}
