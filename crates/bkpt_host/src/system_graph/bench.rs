// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Assembly, Instrument, SystemGraphView, view_file::ViewFile};
use crate::bench_runtime::{BenchGraph, Device, Placement};
use anyhow::Result;
use gpui::{App, WeakEntity};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::{Arc, Weak};

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Origin {
    #[default]
    Declared,
    Simulated,
    Observed,
}

/// A discovered instrument as the graph saves it.
fn discovered(device: &Device) -> Instrument {
    Instrument {
        id: device.id.clone(),
        label: device.label.clone(),
        origin: Origin::Observed,
        channels: device.channels.iter().map(|c| c.id.clone()).collect(),
    }
}

/// Assembly revisions whose fingerprint is kept: one per open window is
/// enough, and windows never evict each other's at this size.
const FINGERPRINT_LIMIT: usize = 4;

/// The topology fingerprints of the newest assembly revisions read from. One
/// costs a copy and a hash of the whole graph, so every read of an unchanged
/// graph reuses it. Revisions are held weakly, newest last.
struct Fingerprints {
    kept: std::sync::Mutex<Vec<(Weak<Assembly>, String)>>,
    computed: std::sync::atomic::AtomicUsize,
}

impl Fingerprints {
    const fn new() -> Self {
        Self {
            kept: std::sync::Mutex::new(Vec::new()),
            computed: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    fn get(
        &self,
        assembly: &Arc<Assembly>,
        compute: impl FnOnce(&Assembly) -> Result<String>,
    ) -> Result<String> {
        let unusable = || anyhow::anyhow!("The topology fingerprint cache is unusable");
        {
            let mut kept = self.kept.lock().map_err(|_| unusable())?;
            kept.retain(|(revision, _)| revision.strong_count() > 0);
            if let Some((_, fingerprint)) = kept
                .iter()
                .find(|(revision, _)| revision.as_ptr() == Arc::as_ptr(assembly))
            {
                return Ok(fingerprint.clone());
            }
        }
        // Hashing a large graph takes a while; other windows must not wait on it.
        let fingerprint = compute(assembly)?;
        self.computed
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut kept = self.kept.lock().map_err(|_| unusable())?;
        if !kept
            .iter()
            .any(|(revision, _)| revision.as_ptr() == Arc::as_ptr(assembly))
        {
            if kept.len() >= FINGERPRINT_LIMIT {
                kept.remove(0);
            }
            kept.push((Arc::downgrade(assembly), fingerprint.clone()));
        }
        Ok(fingerprint)
    }
}

static FINGERPRINTS: Fingerprints = Fingerprints::new();

pub(super) fn remember_device(saved: &mut Vec<Instrument>, device: Instrument) {
    if let Some(prior) = saved.iter_mut().find(|d| d.id == device.id) {
        // A lead can still reference a previously observed channel after a firmware change.
        for channel in device.channels {
            if !prior.channels.contains(&channel) {
                prior.channels.push(channel)
            }
        }
    } else {
        saved.push(device)
    }
}

/// What a placement taken now depends on. A placement names the document's
/// file, so Save as to another file is a new revision too.
#[derive(Hash)]
struct PlacementRevision<'a> {
    view: usize,
    assembly: Option<usize>,
    session: String,
    source: Option<(&'a std::path::Path, &'a str)>,
    /// A reconfirmed lead is declared, no longer saved_unconfirmed.
    confirmed: u64,
}

impl PlacementRevision<'_> {
    fn value(&self) -> u64 {
        use std::hash::{Hash as _, Hasher as _};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.hash(&mut hasher);
        hasher.finish()
    }
}

/// The document's placement of one channel when a read of it was admitted:
/// the overlay and graph revisions of that moment, described later off the
/// UI thread.
struct PlacementAtRequest {
    assembly: Option<Arc<Assembly>>,
    view: Arc<ViewFile>,
    confirmed: super::test_points::Confirmed,
    document: Value,
    instrument: String,
    channel: String,
}

impl PlacementAtRequest {
    fn describe(&self) -> Result<Value> {
        let mut placement = super::test_points::placement_description(
            &self.view,
            self.assembly.as_deref(),
            &self.confirmed,
            &self.instrument,
            &self.channel,
        );
        placement["document"] = self.document.clone();
        placement["topology_sha256"] = match &self.assembly {
            Some(assembly) => json!(FINGERPRINTS.get(assembly, super::document::topology_sha256)?),
            None => Value::Null,
        };
        Ok(placement)
    }
}
impl BenchGraph for WeakEntity<SystemGraphView> {
    fn opening(&self, cx: &App) -> bool {
        self.upgrade()
            .is_some_and(|view| view.read(cx).document.opening_workspace)
    }

    fn placement(&self, instrument: &str, channel: &str, cx: &App) -> Option<Placement> {
        let view = self.upgrade()?;
        let view = view.read(cx);
        let overlay = view.document.view.clone();
        if view.assembly.is_none() && overlay.assignment(instrument, channel).is_none() {
            return None;
        }
        let placement = PlacementAtRequest {
            assembly: view.assembly.clone(),
            view: overlay,
            confirmed: view.confirmed.clone(),
            document: view.document.observation_origin(),
            instrument: instrument.to_owned(),
            channel: channel.to_owned(),
        };
        Some(Box::new(move || placement.describe()))
    }

    fn placement_revision(&self, cx: &App) -> u64 {
        let Some(view) = self.upgrade() else {
            return 0;
        };
        let view = view.read(cx);
        PlacementRevision {
            view: Arc::as_ptr(&view.document.view) as usize,
            assembly: view.assembly.as_ref().map(|assembly| Arc::as_ptr(assembly) as usize),
            session: view.document.session(),
            source: view.document.source_identity(),
            confirmed: view.confirmed.fingerprint(),
        }
        .value()
    }

    fn instrument_label(&self, instrument: &str, cx: &App) -> Option<String> {
        let view = self.upgrade()?;
        view.read(cx)
            .document
            .view
            .remembered_instruments()
            .find(|saved| saved.id == instrument && !saved.label.is_empty())
            .map(|saved| saved.label.clone())
    }
}

/// The instruments a graph shows: those the view
/// file remembers for a channel on a test point.
pub(super) fn saved_instruments(view: &ViewFile) -> Vec<Instrument> {
    let mut saved = Vec::new();
    for kept in view.remembered_instruments() {
        remember_device(
            &mut saved,
            Instrument {
                id: kept.id.clone(),
                label: kept.label.clone(),
                origin: Origin::Observed,
                channels: kept.channels.clone(),
            },
        );
    }
    saved
}

fn instrument_status(devices: &[Device], instrument: &Instrument) -> &'static str {
    if devices.iter().any(|d| d.id == instrument.id) {
        "identified"
    } else {
        match instrument.origin {
            Origin::Simulated => "simulated",
            Origin::Observed => "saved",
            Origin::Declared => "declared",
        }
    }
}

/// The channels an instrument shows: those the bench offers now, then the
/// saved ones it did not offer, which stay assignable as offline.
pub(crate) fn merged_channels(offered: &[String], saved: &[String]) -> Vec<String> {
    let mut channels = offered.to_vec();
    for channel in saved {
        if !channels.contains(channel) {
            channels.push(channel.clone())
        }
    }
    channels
}

/// The saved instruments with what the bench discovered merged in.
fn instruments(devices: &[Device], saved: &[Instrument]) -> Vec<Instrument> {
    let mut results = saved.to_vec();
    for device in devices {
        let mut current = discovered(device);
        current.label = format!("{} · {}", device.label, device.serial);
        if let Some(saved) = results.iter_mut().find(|i| i.id == device.id) {
            current.channels = merged_channels(&current.channels, &saved.channels);
            *saved = current;
        } else {
            results.push(current)
        }
    }
    results
}

pub(super) fn instrument_page(
    devices: &[Device],
    context: Value,
    saved: &[Instrument],
    offset: usize,
    limit: usize,
) -> Result<Value> {
    let instruments = instruments(devices, saved);
    let rows = instruments.iter().skip(offset).take(limit).map(|instrument| {
        json!({"id":instrument.id,"label":instrument.label,"channels":instrument.channels,"status":instrument_status(devices, instrument)})
    }).collect();
    super::query::page(context, rows, instruments.len(), offset)
}

#[cfg(test)]
mod tests {
    use super::{Assembly, Device, Instrument, Origin, PlacementAtRequest, remember_device};
    use crate::bench_runtime::State;
    use anyhow::Result;
    use serde_json::json;
    use std::sync::Arc;

    #[test]
    fn discovered_channels_are_queryable_before_opening_a_design() -> Result<()> {
        use super::instrument_page;
        let devices: Vec<Device> = serde_json::from_value(json!([{
            "id":"scope","label":"Test scope","serial":"S1","resource":"test",
            "channels":[{"id":"CH2","quantities":["voltage"]}]
        }]))?;
        let blank = instrument_page(&devices, json!({"scope":"workspace_bench"}), &[], 0, 4)?;
        assert_eq!(
            blank["rows"],
            json!([{
                "id":"scope","label":"Test scope · S1","status":"identified","channels":["CH2"]
            }])
        );
        let saved: Vec<Instrument> = serde_json::from_value(json!([
            {"id":"scope","label":"Previously discovered","origin":"observed","channels":["CH1"]},
            {"id":"fixture","label":"Fixture","origin":"declared","channels":["A"]}
        ]))?;
        let first = instrument_page(&devices, json!({"assembly":"Board"}), &saved, 0, 1)?;
        assert_eq!(first["assembly"], "Board");
        assert_eq!(first["rows"][0]["channels"], json!(["CH2", "CH1"]));
        assert_eq!(first["next_offset"], 1);
        let next = instrument_page(&devices, json!({}), &saved, 1, 1)?;
        assert_eq!(next["rows"][0]["status"], "declared");
        assert!(next["next_offset"].is_null());
        Ok(())
    }

    /// A view with one channel's tip on a contact of the controller, as the
    /// Instruments panel places it.
    fn tip_on(contact: &str, net: bool, label: &str) -> Result<super::ViewFile> {
        use super::super::view_file::{Place, TestPointOp, apply_test_points};
        let refused = |error| anyhow::anyhow!("{error}");
        let place = Place { occurrence: "controller".into(), contact: contact.into(), net };
        let view = apply_test_points(&Default::default(), TestPointOp::Add { label: label.into(), at: Some(place) })
            .map_err(refused)?;
        let point = view.known_test_points().next().map(|point| point.id.clone());
        apply_test_points(
            &view,
            TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH1".into(), test_point: point, remember: None },
        )
        .map_err(refused)
    }

    #[test]
    fn opening_a_different_assembly_does_not_relabel_earlier_evidence() -> Result<()> {
        let mut state = State::default();
        let current = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        let first = PlacementAtRequest {
            assembly: Some(current.clone()),
            view: Arc::default(),
            confirmed: Default::default(),
            document: json!({"document_session":"first"}),
            instrument: "demo.scope".into(),
            channel: "CH1".into(),
        };
        let second = PlacementAtRequest {
            assembly: Some(current),
            view: Arc::new(tip_on("tp8", false, "TP8")?),
            confirmed: Default::default(),
            document: json!({"document_session":"second"}),
            instrument: "demo.scope".into(),
            channel: "CH1".into(),
        };
        let old_snapshot = first.describe()?;
        let new_snapshot = second.describe()?;
        assert!(old_snapshot["binding"].is_null());
        assert_eq!(new_snapshot["binding"]["tip"]["contact"], "tp8");
        assert_eq!(
            old_snapshot["topology_sha256"],
            new_snapshot["topology_sha256"]
        );
        for placement in [old_snapshot, new_snapshot] {
            state
                .history
                .push_back(json!({"placement_at_request": placement}));
        }
        let recent = state.observation_page(0, 1)?;
        assert_eq!(recent["scope"], "workspace_bench");
        assert!(recent.get("assembly").is_none());
        assert_eq!(
            recent["rows"][0]["placement_at_request"]["document"]["document_session"],
            "second"
        );
        let older = state.observation_page(recent["next_offset"].as_u64().unwrap() as usize, 1)?;
        assert_eq!(
            older["rows"][0]["placement_at_request"]["document"]["document_session"],
            "first"
        );
        Ok(())
    }

    #[test]
    fn named_net_does_not_identify_a_physical_tip_or_reference() -> Result<()> {
        let mut assembly = Assembly::parse(include_bytes!("drone.json"))?;
        let scene = assembly
            .scenes
            .iter_mut()
            .find(|s| s.id == "controller")
            .unwrap();
        let contact = scene.contacts.iter_mut().find(|c| c.id == "tp8").unwrap();
        contact.kind = super::super::model::ContactKind::Net;
        contact.label = "fixture net".into();
        let packet = PlacementAtRequest {
            assembly: Some(Arc::new(assembly)),
            view: Arc::new(tip_on("tp8", true, "fixture net")?),
            confirmed: Default::default(),
            document: json!({"document_session":"fixture"}),
            instrument: "demo.scope".into(),
            channel: "CH1".into(),
        }
        .describe()?;
        assert_eq!(packet["net_label"], "fixture net");
        assert_eq!(packet["binding"]["reported_net"]["contact"], "tp8");
        assert!(packet["binding"]["tip"].is_null());
        assert!(packet["tip_label"].is_null());
        assert!(packet["binding"]["reference"].is_null());
        Ok(())
    }

    #[test]
    fn a_test_point_names_the_reading_and_moving_it_later_changes_nothing() -> Result<()> {
        use super::super::view_file::{Place, TestPointOp, apply_test_points};
        let refused = |error| anyhow::anyhow!("{error}");
        let assembly = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        let on_pin = apply_test_points(
            &Default::default(),
            TestPointOp::Add {
                label: "Motor PWM".into(),
                at: Some(Place { occurrence: "controller".into(), contact: "tp8".into(), net: false }),
            },
        )
        .map_err(refused)?;
        let point = on_pin.known_test_points().next().map(|point| point.id.clone()).unwrap_or_default();
        let assigned = apply_test_points(
            &on_pin,
            TestPointOp::Assign { instrument: "demo.scope".into(), channel: "CH1".into(), test_point: Some(point.clone()), remember: None },
        )
        .map_err(refused)?;
        let request = PlacementAtRequest {
            assembly: Some(assembly.clone()),
            view: Arc::new(assigned.clone()),
            confirmed: Default::default(),
            document: json!({"document_session":"now"}),
            instrument: "demo.scope".into(),
            channel: "CH1".into(),
        };
        let removed = apply_test_points(&assigned, TestPointOp::Remove { id: point }).map_err(refused)?;
        let later = PlacementAtRequest {
            assembly: Some(assembly),
            view: Arc::new(removed),
            confirmed: Default::default(),
            document: json!({"document_session":"now"}),
            instrument: "demo.scope".into(),
            channel: "CH1".into(),
        };
        let packet = request.describe()?;
        assert_eq!(packet["tip_label"], "Motor PWM");
        assert_eq!(packet["test_point"]["label"], "Motor PWM");
        assert_eq!(packet["binding"]["tip"]["contact"], "tp8");
        // The reading kept what was said when it was asked for.
        assert_eq!(request.describe()?, packet);
        assert!(later.describe()?["test_point"].is_null());
        Ok(())
    }

    #[test]
    fn a_save_to_another_file_is_a_new_placement_revision() {
        use super::PlacementRevision;
        use std::path::Path;
        let at = |path: &'static str, hash: &'static str| PlacementRevision {
            view: 1,
            assembly: Some(2),
            session: "session".into(),
            source: Some((Path::new(path), hash)),
            confirmed: 0,
        };
        assert_eq!(at("board.json", "a").value(), at("board.json", "a").value());
        assert_ne!(at("board.json", "a").value(), at("copy.json", "a").value(), "Save as names another file");
        assert_ne!(at("board.json", "a").value(), at("board.json", "b").value(), "a save changes the revision of the file");
    }

    #[test]
    fn topology_fingerprint_identifies_the_design() -> Result<()> {
        let mut assembly = Assembly::parse(include_bytes!("drone.json"))?;
        let initial = super::super::document::topology_sha256(&assembly)?;
        assert_eq!(initial, super::super::document::topology_sha256(&assembly.clone())?);
        assembly.scenes[0].name = "Revised fixture".into();
        assert_ne!(initial, super::super::document::topology_sha256(&assembly)?);
        Ok(())
    }

    #[test]
    fn an_unchanged_graph_is_fingerprinted_once() -> Result<()> {
        use super::Fingerprints;
        use std::sync::atomic::Ordering;
        let fingerprints = Fingerprints::new();
        let first = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        let compute = |_: &Assembly| Ok("hash".to_owned());
        fingerprints.get(&first, compute)?;
        fingerprints.get(&first, compute)?;
        assert_eq!(fingerprints.computed.load(Ordering::Relaxed), 1);
        let second = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        fingerprints.get(&second, compute)?;
        assert_eq!(fingerprints.computed.load(Ordering::Relaxed), 2);
        Ok(())
    }

    #[test]
    fn two_windows_reading_in_turn_fingerprint_each_graph_once() -> Result<()> {
        use super::Fingerprints;
        use std::sync::atomic::Ordering;
        let fingerprints = Fingerprints::new();
        let first = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        let second = Arc::new(Assembly::parse(include_bytes!("drone.json"))?);
        let compute = |_: &Assembly| Ok("hash".to_owned());
        for _ in 0..3 {
            fingerprints.get(&first, compute)?;
            fingerprints.get(&second, compute)?;
        }
        assert_eq!(fingerprints.computed.load(Ordering::Relaxed), 2);
        Ok(())
    }

    #[test]
    fn a_disappearing_channel_keeps_its_saved_identity() {
        let mut saved = vec![Instrument {
            id: "serial".into(),
            label: "scope".into(),
            origin: Origin::Observed,
            channels: vec!["CH1".into(), "CH3".into()],
        }];
        remember_device(
            &mut saved,
            Instrument {
                id: "serial".into(),
                label: "scope now".into(),
                origin: Origin::Observed,
                channels: vec!["CH1".into(), "CH2".into()],
            },
        );
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].channels, ["CH1", "CH3", "CH2"]);
    }
}
