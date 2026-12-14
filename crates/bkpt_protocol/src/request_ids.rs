// SPDX-License-Identifier: GPL-3.0-or-later
//! Lifetime duplicate detection with compact storage for sequential decimal IDs.
//! Entries are never evicted: a delayed/repeated request cannot become valid again.
use crate::Error;
use std::collections::{BTreeMap, HashSet};

const MAX_RECORDS: usize = 100_000;
const MAX_TEXT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Default)]
pub struct RequestIds {
    ranges: BTreeMap<u64, u64>,
    text: HashSet<String>,
    text_bytes: usize,
}

impl RequestIds {
    /// `request_limit` is terminal for this connection. Its ID was not retained;
    /// callers must send the refusal and close, without admitting more requests.
    pub fn admit(&mut self, id: &str) -> Result<(), Error> {
        let numeric = id.parse::<u64>().ok().filter(|n| n.to_string() == id);
        if let Some(n) = numeric {
            let left = self.ranges.range(..=n).next_back().map(|(&a, &b)| (a, b));
            if left.is_some_and(|(_, end)| n <= end) {
                return Err(duplicate());
            }
            let right = self.ranges.range(n..).next().map(|(&a, &b)| (a, b));
            let joins_left = left.is_some_and(|(_, end)| end.checked_add(1) == Some(n));
            let joins_right = right.is_some_and(|(start, _)| n.checked_add(1) == Some(start));
            match (joins_left, joins_right) {
                (true, true) => {
                    let (start, end) = right.unwrap();
                    self.ranges.remove(&start);
                    self.ranges.insert(left.unwrap().0, end);
                }
                (true, false) => {
                    self.ranges.insert(left.unwrap().0, n);
                }
                (false, true) => {
                    let (start, end) = right.unwrap();
                    self.ranges.remove(&start);
                    self.ranges.insert(n, end);
                }
                (false, false) => {
                    self.reserve(0)?;
                    self.ranges.insert(n, n);
                }
            }
        } else {
            if self.text.contains(id) {
                return Err(duplicate());
            }
            self.reserve(id.len())?;
            self.text_bytes += id.len();
            self.text.insert(id.to_owned());
        }
        Ok(())
    }

    fn reserve(&self, bytes: usize) -> Result<(), Error> {
        if self.ranges.len() + self.text.len() >= MAX_RECORDS
            || bytes > MAX_TEXT_BYTES.saturating_sub(self.text_bytes)
        {
            return Err(Error::new("request_limit",
                "Request ID history is full; this connection will close. Use increasing decimal IDs for long-lived connections"));
        }
        Ok(())
    }
}

fn duplicate() -> Error {
    Error::new("duplicate_id", "IDs must be unique for this connection")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequential_ids_never_forget_early_requests_or_grow_with_poll_count() {
        let mut ids = RequestIds::default();
        for n in 0..1_000_000 {
            ids.admit(&n.to_string()).unwrap();
        }
        assert_eq!(ids.ranges.len(), 1);
        for n in [0, 1, 65_536, 99_999, 999_999] {
            assert_eq!(ids.admit(&n.to_string()).unwrap_err().code, "duplicate_id");
        }
    }

    #[test]
    fn out_of_order_intervals_merge_without_burning_unseen_ids() {
        let mut ids = RequestIds::default();
        for n in [3, 5, 2, 4, 0, 1, u64::MAX, u64::MAX - 2, u64::MAX - 1] {
            ids.admit(&n.to_string()).unwrap();
        }
        assert_eq!(
            ids.ranges,
            BTreeMap::from([(0, 5), (u64::MAX - 2, u64::MAX)])
        );
        for id in [
            "00",
            "+1",
            " 1",
            "1 ",
            "18446744073709551616",
            "",
            "opaque-1",
        ] {
            ids.admit(id).unwrap();
            assert_eq!(ids.admit(id).unwrap_err().code, "duplicate_id");
        }
        assert_eq!(
            ids.admit(&u64::MAX.to_string()).unwrap_err().code,
            "duplicate_id"
        );
    }

    #[test]
    fn fragmented_history_reports_exhaustion_without_evicting_any_id() {
        let mut ids = RequestIds::default();
        for n in 0..MAX_RECORDS {
            ids.admit(&(n * 2).to_string()).unwrap();
        }
        assert_eq!(ids.admit("opaque").unwrap_err().code, "request_limit");
        assert_eq!(ids.admit("0").unwrap_err().code, "duplicate_id");
        ids.admit("1").unwrap(); // filling a gap reduces the retained range count
        ids.admit("opaque").unwrap();
        assert_eq!(ids.admit("opaque").unwrap_err().code, "duplicate_id");
    }

    #[test]
    fn invalid_envelopes_cannot_store_unbounded_text_ids() {
        let mut ids = RequestIds::default();
        assert_eq!(
            ids.admit(&"x".repeat(MAX_TEXT_BYTES + 1)).unwrap_err().code,
            "request_limit"
        );
        assert!(ids.text.is_empty());
        assert_eq!(ids.text_bytes, 0);
    }
}
