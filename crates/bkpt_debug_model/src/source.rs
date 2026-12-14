// SPDX-License-Identifier: GPL-3.0-or-later
//! Stop-driven navigation, separate from inspection revision and editing caret.
use crate::{config::CoreRole, Connection, RunState, SourceLocation};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceCursor {
    pub source: SourceLocation,
    pub frame: u32,
    /// Changes only on source navigation. Also fences asynchronous file loads.
    pub navigation: u64,
}
#[derive(Clone, Debug, Default)]
pub struct CoreSource {
    pub state: Option<RunState>,
    pub pending: bool,
    pub halt: Option<SourceLocation>,
    pub cursor: Option<SourceCursor>,
    stop: Option<u64>,
    source_revision: u64,
}
#[derive(Default)]
pub struct Sources {
    pub cores: BTreeMap<CoreRole, CoreSource>,
    session: Option<(String, u64)>,
    next: u64,
}
impl Sources {
    pub fn pending(&mut self, role: CoreRole, pending: bool) {
        self.cores.entry(role).or_default().pending = pending;
    }
    pub fn observe(
        &mut self,
        connection: Option<&Connection>,
        locations: &BTreeMap<CoreRole, SourceLocation>,
    ) {
        let session = connection.map(|c| (c.session_id().to_owned(), c.incarnation()));
        if self.session != session {
            if session.is_some() { self.cores.clear(); }
            self.session = session;
        }
        let Some(connection) = connection else {
            // Source browsing and pending gutter intent remain useful offline.
            // Preserve the document, but discard every execution/frame claim.
            self.cores.retain(|_, core| core.cursor.is_some());
            for core in self.cores.values_mut() {
                let cursor = core.cursor.take().map(|mut c| { c.frame = 0; c });
                *core = CoreSource { cursor, ..Default::default() };
            }
            return;
        };
        if !connection.synchronized() {
            for core in self.cores.values_mut() {
                core.state = Some(RunState::Unknown);
                core.halt = None;
                core.cursor = None;
            }
            return;
        }
        self.cores.retain(|r, _| connection.cores().contains_key(r));
        for (role, core) in connection.cores() {
            let view = self.cores.entry(role.clone()).or_default();
            // Toolkit invalidates source reads before execution is observed. Keep
            // the last viewport while its command is pending, without live marks.
            if view.pending {
                view.state = Some(core.state);
                continue;
            }
            let source = locations.get(role);
            let new_halt = core.state == RunState::Halted
                && (view.state != Some(RunState::Halted)
                    || view.stop != Some(core.stop_id)
                    || view.source_revision != core.source_revision
                    || (source.is_some() && view.halt.as_ref() != source));
            view.state = Some(core.state);
            if new_halt {
                view.stop = Some(core.stop_id);
                view.source_revision = core.source_revision;
                view.halt = source.cloned();
                self.next += 1;
                view.cursor = source.map(|source| SourceCursor {
                    source: source.clone(),
                    frame: 0,
                    navigation: self.next,
                });
            } else if core.state == RunState::Unknown {
                view.halt = None;
                view.cursor = None;
            }
        }
    }
    /// Explicit frame/source navigation affects only the requested logical core.
    pub fn select(&mut self, role: &CoreRole, source: SourceLocation, frame: u32) {
        let Some(view) = self.cores.get_mut(role) else {
            return;
        };
        if view.pending || view.state != Some(RunState::Halted) {
            return;
        }
        self.next += 1;
        view.cursor = Some(SourceCursor {
            source,
            frame,
            navigation: self.next,
        });
    }
    pub fn browse(&mut self, role: &CoreRole, source: SourceLocation) {
        self.next += 1;
        self.cores.entry(role.clone()).or_default().cursor = Some(SourceCursor {
            source,
            frame: 0,
            navigation: self.next,
        });
    }
}

/// DWARF paths can use either separator, independently of the host OS.
pub fn source_label(source: &SourceLocation) -> String {
    format!(
        "{}:{}",
        source
            .path
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&source.path),
        source.line
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CoreState, InspectionCapabilities};
    fn connection() -> Connection {
        Connection {
            incarnation: 1,
            session_id: "target".into(),
            sequence: 1,
            synchronized: true,
            cores: ["app", "radio"]
                .into_iter()
                .map(|r| {
                    let role: CoreRole = r.into();
                    (
                        role.clone(),
                        CoreState {
                            role,
                            endpoint: r.into(),
                            state: RunState::Halted,
                            stop_id: 1,
                            state_revision: 1,
                            source_revision: 1,
                            artifacts: Default::default(),
                            capabilities: InspectionCapabilities::default(),
                        },
                    )
                })
                .collect(),
        }
    }
    fn location(line: u32) -> SourceLocation {
        SourceLocation {
            path: "shared/main.c".into(),
            line,
        }
    }
    #[test]
    fn cores_share_a_file_but_never_a_navigation_context() {
        let mut sources = Sources::default();
        let mut c = connection();
        let a: CoreRole = "app".into();
        let b: CoreRole = "radio".into();
        let locations = [(a.clone(), location(15)), (b.clone(), location(300))].into();
        sources.observe(Some(&c), &locations);
        sources.select(&b, location(400), 2);
        let radio = sources.cores[&b].cursor.clone();
        let app = sources.cores[&a].cursor.clone();
        c.cores.get_mut(&a).unwrap().state_revision += 1; // breakpoint edit / inspection refresh
        sources.observe(Some(&c), &locations);
        assert_eq!(sources.cores[&a].cursor, app);
        assert_eq!(sources.cores[&b].cursor, radio);
        sources.pending(a.clone(), true);
        let peer_only = [(b.clone(), location(300))].into();
        sources.observe(Some(&c), &peer_only);
        assert_eq!(sources.cores[&a].cursor, app); // command pending, source reads invalidated
        assert!(sources.cores[&a].pending);
        sources.pending(a.clone(), false);
        c.cores.get_mut(&a).unwrap().stop_id += 1; // a new step at the SAME source line
        sources.observe(Some(&c), &locations);
        assert_ne!(sources.cores[&a].cursor, app);
        assert_eq!(sources.cores[&b].cursor, radio);
        c.cores.get_mut(&a).unwrap().state = RunState::Running;
        sources.observe(Some(&c), &locations);
        assert!(sources.cores[&a].cursor.is_some());
        assert_eq!(sources.cores[&b].cursor, radio);
        c.incarnation += 1;
        sources.observe(Some(&c), &locations);
        assert!(sources.cores[&a].cursor.is_none());
        assert_eq!(sources.cores[&b].cursor.as_ref().unwrap().frame, 0);
        sources.observe(None, &locations);
        assert!(sources.cores.values().all(|c| c.halt.is_none() && c.state.is_none() && !c.pending));
        assert!(sources.cores.values().all(|c| c.cursor.as_ref().is_some_and(|c| c.frame == 0)));
    }
    #[test]
    fn delayed_source_and_unavailable_source_do_not_reuse_old_stop() {
        let mut sources = Sources::default();
        let mut c = connection();
        let role: CoreRole = "app".into();
        sources.pending(role.clone(), false);
        sources.observe(None, &BTreeMap::new());
        assert!(sources.cores.is_empty());
        let locations = [(role.clone(), location(1))].into();
        sources.observe(Some(&c), &locations);
        let first = sources.cores[&role].cursor.clone();
        c.cores.get_mut(&role).unwrap().stop_id += 1;
        sources.observe(Some(&c), &BTreeMap::new());
        assert!(sources.cores[&role].cursor.is_none());
        sources.observe(Some(&c), &locations);
        assert_ne!(sources.cores[&role].cursor, first);
    }
    #[test]
    fn stack_labels_are_host_independent() {
        assert_eq!(
            source_label(&SourceLocation {
                path: r"D:\src\app\main.c".into(),
                line: 42
            }),
            "main.c:42"
        );
        assert_eq!(
            source_label(&SourceLocation {
                path: "/src/app/main.c".into(),
                line: 8
            }),
            "main.c:8"
        );
    }
    #[test]
    fn offline_browsing_survives_discovery_updates_without_execution_markers() {
        let mut sources = Sources::default();
        let role: CoreRole = "app".into();
        sources.browse(&role, location(7));
        sources.observe(None, &BTreeMap::new());
        sources.observe(None, &BTreeMap::new());
        let core = &sources.cores[&role];
        assert_eq!(core.cursor.as_ref().unwrap().source.line, 7);
        assert!(core.halt.is_none() && core.state.is_none());
    }
}
