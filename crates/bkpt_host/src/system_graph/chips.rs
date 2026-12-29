// SPDX-License-Identifier: GPL-3.0-or-later
use super::SystemGraphView;
use super::inside;
use super::links_file::{self, LinksFile};
use crate::capability_graph::{self, ChipTarget, Listing};
use bkpt_firmware_client::graph::Target;
use gpui::{AppContext as _, Context, Task};
use serde_json::{Map, Value};
use std::{
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, atomic::AtomicBool},
};
use util::ResultExt as _;

/// The build record the design engine reads beside a firmware project.
const BUILD_RECORD: &str = "bkpt-project.json";
const MAX_RECORD_BYTES: u64 = 1024 * 1024;

/// A chip the workspace says it uses, and the module it is bound to when a
/// firmware binding of the links file names one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Chip {
    pub(crate) part: String,
    pub(crate) occurrence: Option<String>,
}

/// The chips of the build settings (`build.project.processors[].device`)
/// and of the debug setup (`debug.sessionLocal.hardware.device`), which Setup
/// no longer writes but keeps in files that have it.
pub(crate) fn chips_from_settings(merged: &Map<String, Value>) -> Vec<Chip> {
    let processors = merged
        .get("build")
        .and_then(|build| build.pointer("/project/processors"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|processor| processor.get("device").and_then(Value::as_str));
    let debug = merged
        .get("debug")
        .and_then(|debug| debug.pointer("/sessionLocal/hardware/device"))
        .and_then(Value::as_str);
    processors
        .chain(debug)
        .filter(|part| !part.trim().is_empty())
        .map(|part| Chip { part: part.trim().to_owned(), occurrence: None })
        .collect()
}

/// The chips the firmware bindings of the links file build for, each bound
/// to its module: the part of the build record in the binding's project.
pub(crate) fn chips_from_firmware(file: &LinksFile, record: impl Fn(&str) -> Option<Value>) -> Vec<Chip> {
    file.firmware
        .iter()
        .filter_map(|binding| {
            let occurrence = binding.get("occurrence").and_then(Value::as_str)?;
            let project = binding.get("project").and_then(Value::as_str)?;
            let part = record(project)?.pointer("/plan/board/part")?.as_str()?.trim().to_owned();
            (!part.is_empty()).then(|| Chip { part, occurrence: Some(occurrence.to_owned()) })
        })
        .collect()
}

/// The letters of a part name that tell parts apart: case and punctuation
/// do not.
fn normalized(part: &str) -> Vec<char> {
    part.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

/// The letters of a catalog part name, `None` where the catalog writes a
/// lowercase `x`: its own mark for a letter left open, such as the package.
/// Only the catalog, which is data, says where a letter is open.
fn catalog_letters(part: &str) -> Vec<Option<char>> {
    part.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| (character != 'x').then(|| character.to_ascii_uppercase()))
        .collect()
}

/// The shortest name a prefix match accepts, so a vendor or family name
/// alone never stands for a part.
const MIN_PREFIX: usize = 4;

/// How a part name the workspace records fits a catalog part.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fit {
    /// The same part, letter for letter or where the catalog leaves one open.
    Exact,
    /// One name is the start of the other, such as `STM32G474RE` and the
    /// catalog's `STM32G474RET6`. It counts only when one catalog target fits.
    Prefix,
}

pub(crate) fn part_fit(workspace: &str, catalog: &str) -> Option<Fit> {
    let (workspace, catalog) = (normalized(workspace), catalog_letters(catalog));
    if workspace.is_empty() || catalog.is_empty() {
        return None;
    }
    let same = workspace
        .iter()
        .zip(&catalog)
        .all(|(letter, open)| open.is_none_or(|catalog| catalog == *letter));
    if !same {
        return None;
    }
    match workspace.len().cmp(&catalog.len()) {
        std::cmp::Ordering::Equal => Some(Fit::Exact),
        _ if workspace.len().min(catalog.len()) >= MIN_PREFIX => Some(Fit::Prefix),
        _ => None,
    }
}

/// Whether a workspace part and a catalog part are the same part.
#[cfg(test)]
pub(crate) fn parts_match(workspace: &str, catalog: &str) -> bool {
    part_fit(workspace, catalog).is_some()
}

/// What the catalogs have for the name of a part.
enum Named<'a> {
    Nothing,
    One(&'a (String, Target)),
    /// They fit equally well, so the name does not say which of them it is.
    Several(Fit, Vec<&'a (String, Target)>),
}

/// `targets` without those that an earlier catalog has too. The tools name
/// their catalogs in the order of their routes, and the first one is used.
fn different<'a>(targets: impl Iterator<Item = &'a (String, Target)>) -> Vec<&'a (String, Target)> {
    let mut different: Vec<&(String, Target)> = Vec::new();
    for entry in targets {
        let same = |(_, known): &&(String, Target)| known.id == entry.1.id && normalized(&known.part) == normalized(&entry.1.part);
        if !different.iter().any(same) {
            different.push(entry);
        }
    }
    different
}

/// The catalog target of one workspace part: the one with that very id, or
/// the only one that fits exactly, else the only one that fits as a prefix.
fn target_for<'a>(part: &str, targets: &'a [(String, Target)]) -> Named<'a> {
    if let [only] = different(targets.iter().filter(|(_, target)| target.id == part)).as_slice() {
        return Named::One(only);
    }
    let fit = |target: &Target| {
        [part_fit(part, &target.part), part_fit(part, &target.id)]
            .into_iter()
            .flatten()
            .min_by_key(|fit| *fit != Fit::Exact)
    };
    for wanted in [Fit::Exact, Fit::Prefix] {
        let fitting = different(targets.iter().filter(|(_, target)| fit(target) == Some(wanted)));
        match fitting.as_slice() {
            [] => {}
            [only] => return Named::One(only),
            _ => return Named::Several(wanted, fitting),
        }
    }
    Named::Nothing
}

/// Why none of `targets` is the one of a part.
fn several(targets: &[&(String, Target)]) -> String {
    let named = targets.iter().map(|(route, target)| {
        let same = targets.iter().filter(|(_, other)| other.id == target.id).count();
        if same > 1 { format!("{} in {route}", target.id) } else { target.id.clone() }
    });
    format!("{} targets fit this name: {}", targets.len(), named.collect::<Vec<_>>().join(", "))
}

/// A catalog target of a chip the workspace uses, with the modules it is
/// bound to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Match {
    pub(crate) chip: ChipTarget,
    pub(crate) occurrences: Vec<String>,
}

/// The catalog targets of the workspace's chips, one per target, in the
/// order the chips are recorded. Where several are exactly the part, each is
/// offered to the engineer and none is bound to a module.
pub(crate) fn matches(chips: &[Chip], targets: &[(String, Target)]) -> Vec<Match> {
    let mut found: Vec<Match> = Vec::new();
    for chip in chips {
        let (fitting, occurrence) = match target_for(&chip.part, targets) {
            Named::One(only) => (vec![only], chip.occurrence.as_ref()),
            Named::Several(Fit::Exact, all) => (all, None),
            Named::Several(Fit::Prefix, _) | Named::Nothing => continue,
        };
        for (route, target) in fitting {
            let index = match found.iter().position(|known| known.chip.route == *route && known.chip.target == target.id) {
                Some(index) => index,
                None => {
                    found.push(Match {
                        chip: ChipTarget {
                            route: route.clone(),
                            target: target.id.clone(),
                            part: if target.part.is_empty() { chip.part.clone() } else { target.part.clone() },
                        },
                        occurrences: Vec::new(),
                    });
                    found.len() - 1
                }
            };
            if let (Some(occurrence), Some(known)) = (occurrence, found.get_mut(index))
                && !known.occurrences.contains(occurrence)
            {
                known.occurrences.push(occurrence.clone());
            }
        }
    }
    found
}

/// The chips as their modules show them: those with one catalog target, and
/// those without, with the reason. `error` is why nobody knows.
fn shown(chips: &[Chip], targets: &[(String, Target)], error: Option<&str>) -> Vec<inside::Chip> {
    let (certain, others): (Vec<Chip>, Vec<Chip>) =
        chips.iter().cloned().partition(|chip| matches!(target_for(&chip.part, targets), Named::One(_)));
    let found = matches(&certain, targets).into_iter().map(|found| inside::Chip {
        part: found.chip.part,
        route: found.chip.route,
        target: found.chip.target,
        modules: found.occurrences,
        catalog: inside::Reading::Waiting,
    });
    let mut shown: Vec<inside::Chip> = found.collect();
    let with_catalog = shown.len();
    for chip in others {
        let missing = shown.get_mut(with_catalog..).unwrap_or_default();
        if let Some(known) = missing.iter_mut().find(|known| known.part == chip.part) {
            known.modules.extend(chip.occurrence.filter(|module| !known.modules.contains(module)));
            continue;
        }
        let several = match target_for(&chip.part, targets) {
            Named::Several(_, all) => Some(several(&all)),
            Named::One(_) | Named::Nothing => None,
        };
        shown.push(inside::Chip {
            part: chip.part,
            route: String::new(),
            target: String::new(),
            modules: chip.occurrence.into_iter().collect(),
            catalog: inside::Reading::Missing(several.or_else(|| error.map(str::to_owned))),
        });
    }
    shown
}

/// What the Capability catalog tab does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Choice {
    /// No chip of the workspace has a catalog: there is no tab.
    Hidden,
    /// Open this one of the matches.
    Open(usize),
    /// Several chips and none bound to the module in context: the engineer
    /// picks among them.
    Pick,
}

/// The catalog to open: the only chip with one, or the chip bound to the
/// module in context (`inside(context, occurrence)`: the module is the
/// bound one or lies inside it).
pub(crate) fn choice(matches: &[Match], context: Option<&str>, inside: impl Fn(&str, &str) -> bool) -> Choice {
    match matches {
        [] => Choice::Hidden,
        [_] => Choice::Open(0),
        _ => context
            .and_then(|context| {
                matches
                    .iter()
                    .position(|found| found.occurrences.iter().any(|occurrence| inside(context, occurrence)))
            })
            .map_or(Choice::Pick, Choice::Open),
    }
}

fn read_record(root: &Path, project: &str) -> Option<Value> {
    let root = std::fs::canonicalize(root).ok()?;
    let path = std::fs::canonicalize(record_path(&root, project)?).ok()?;
    if !path.starts_with(&root) {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_RECORD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The build record of a firmware binding's project: `.` is the project
/// folder itself, as the design engine reads it.
fn record_path(root: &Path, project: &str) -> Option<PathBuf> {
    if project == "." {
        return Some(root.join(BUILD_RECORD));
    }
    links_file::checked_path(project).ok()?;
    Some(root.join(project).join(BUILD_RECORD))
}

/// Every chip the workspace records: the build settings, the debug setup
/// and the firmware bindings beside `design`. Reads the disk.
fn workspace_chips(root: &Path, design: Option<&Path>) -> Vec<Chip> {
    let mut chips = bkpt_toolkit_client::configuration::load_settings(root)
        .log_err()
        .map(|merged| chips_from_settings(&merged))
        .unwrap_or_default();
    if let Some(design) = design {
        let loaded = links_file::load(&links_file::links_path(design));
        chips.extend(chips_from_firmware(&loaded.file, |project| read_record(root, project)));
    }
    chips
}

#[derive(Clone, Debug, PartialEq)]
struct Key {
    root: PathBuf,
    design: Option<PathBuf>,
    links: Option<String>,
    /// Changes of the project's settings files and build records seen so far.
    settings: u64,
}

/// The chips of the workspace that have a capability catalog. The catalog
/// is listed once a chip is found, never for a workspace without one.
#[derive(Default)]
pub(super) struct State {
    key: Option<Key>,
    /// While the chips are read.
    task: Option<Task<()>>,
    listing: Option<Arc<Listing>>,
    /// The catalogs themselves are to be listed again.
    anew: bool,
    pub(super) matches: Rc<[Match]>,
    settings: u64,
    /// Why the catalog could not be read for the workspace's chips.
    error: Option<String>,
}

impl State {
    /// A settings file of the project changed: its chips are read again.
    pub(super) fn settings_changed(&mut self) {
        self.settings = self.settings.wrapping_add(1);
    }

    /// Files of the project changed. Whether its chips are read again.
    pub(super) fn touched<'a>(&mut self, mut changed: impl Iterator<Item = &'a str>) -> bool {
        let names_chips = changed.any(|relative| is_settings_file(relative) || is_build_record(relative));
        if names_chips {
            self.settings_changed();
        }
        names_chips
    }

    /// Lists the catalogs again though nothing changed.
    pub(super) fn list_again(&mut self) {
        self.key = None;
    }

    /// Lists the catalogs again as the tools have them now. Nothing tells of a
    /// catalog that something else than Studio replaces.
    pub(super) fn list_anew(&mut self) {
        self.list_again();
        self.listing = None;
        self.anew = true;
    }

    /// Whether the chips are to be read for `key` now. `given` is whether the
    /// open design has the chips that were listed last: it has not when it
    /// was opened after that, also when it is the same design.
    fn is_due(&self, key: &Key, given: bool) -> bool {
        self.key.as_ref() != Some(key) || (!given && self.task.is_none())
    }
}

/// Only the project document can record the workspace's chips.
pub(super) fn is_settings_file(relative: &str) -> bool {
    relative.replace('\\', "/") == ".bkpt/bkpt.json"
}

/// Whether a firmware binding can name the project of this build record. Any
/// of them counts, also one that no binding names yet: reading the chips
/// again costs a few small files.
fn is_build_record(relative: &str) -> bool {
    relative.replace('\\', "/").rsplit('/').next() == Some(BUILD_RECORD)
}

impl SystemGraphView {
    /// Reads the workspace's chips off the UI thread when the project
    /// folder, the design or its links file changed.
    pub(super) fn refresh_chips(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.project_folder(cx) else {
            let settings = self.chips.settings;
            self.chips = State { settings, ..State::default() };
            self.list_chips(Vec::new());
            return;
        };
        let key = Key {
            root: root.clone(),
            design: self.document.source_path().map(Path::to_path_buf),
            links: self.projected_links(),
            settings: self.chips.settings,
        };
        if !self.chips.is_due(&key, self.has_listed_chips()) {
            return;
        }
        let design = key.design.clone();
        let known = self.chips.listing.clone();
        let is_known = known.is_some();
        self.chips.key = Some(key);
        self.chips.task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let chips = workspace_chips(&root, design.as_deref());
                    if chips.is_empty() {
                        return (chips, known.ok_or_else(String::new));
                    }
                    let listing = known.map_or_else(|| capability_graph::list_catalogs(&AtomicBool::new(false)).map(Arc::new), Ok);
                    (chips, listing)
                })
                .await;
            this.update(cx, |this, cx| {
                this.chips.task = None;
                let (chips, listing) = found;
                let (listing, warning) = match listing {
                    Ok(listing) => (Some(listing.clone()), listing.problems.clone()),
                    Err(error) => (None, Some(error)),
                };
                this.chips.error = if chips.is_empty() { None } else { warning };
                let targets = listing.as_ref().map_or(&[][..], |listing| listing.targets.as_slice());
                this.list_chips(shown(&chips, targets, this.chips.error.as_deref()));
                if let Some(listing) = listing.as_ref().filter(|_| !is_known) {
                    this.identify_catalogs(&listing.digests);
                }
                let found = matches(&chips, targets);
                // Retry failed routes on the next refresh instead of caching a partial list.
                this.chips.listing = if this.chips.error.is_none() { listing } else { None };
                // The tab in which a bundle was chosen says what is wrong with
                // that bundle, and is where to choose another.
                let stays = std::mem::take(&mut this.chips.anew) && this.show_chip && found.is_empty();
                if !stays {
                    this.chips.matches = found.into();
                }
                if this.chips.matches.is_empty() {
                    this.show_chip = false;
                    this.silicon = None;
                } else if let Some(silicon) = &this.silicon {
                    let choices = this.chip_targets();
                    silicon.update(cx, |view, cx| view.update_catalog_choices(choices, cx));
                } else if this.show_chip {
                    this.open_chip_catalog(cx);
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    /// Why the catalog of the workspace's chips could not be read, if so.
    pub(super) fn chip_catalog_error(&self) -> Option<&str> {
        self.chips.error.as_deref()
    }

    /// Whether the Capability catalog tab is shown.
    pub(super) fn has_chip_catalog(&self) -> bool {
        !self.chips.matches.is_empty()
    }

    /// The catalog choice for the module in context now.
    pub(super) fn chip_choice(&self) -> Choice {
        let topology = self.topology.latest();
        let context = self.current_instance();
        choice(&self.chips.matches, context, |module, bound| {
            topology.path(module).is_some_and(|path| path.iter().any(|step| step == bound)) || module == bound
        })
    }

    pub(super) fn chip_targets(&self) -> Vec<ChipTarget> {
        self.chips.matches.iter().map(|found| found.chip.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{Chip, Choice, Match, chips_from_firmware, chips_from_settings, choice, matches, parts_match};
    use crate::capability_graph::ChipTarget;
    use crate::system_graph::links_file::LinksFile;
    use bkpt_firmware_client::graph::Target;
    use serde_json::json;

    fn target(id: &str, part: &str) -> Target {
        Target { id: id.into(), board: String::new(), part: part.into(), package: String::new(), sdk: String::new() }
    }

    fn chip(part: &str, occurrence: Option<&str>) -> Chip {
        Chip { part: part.into(), occurrence: occurrence.map(str::to_owned) }
    }

    #[test]
    fn the_workspace_records_its_chips_in_build_settings_debug_setup_and_firmware_bindings() {
        let merged = json!({
            "build": {"project": {"processors": [
                {"id": "app", "device": "STM32G474RETx"}, {"id": "radio"}, {"id": "blank", "device": " "}
            ]}},
            "debug": {"sessionLocal": {"hardware": {"device": "STM32G474RE"}}}
        });
        let merged = merged.as_object().cloned().unwrap_or_default();
        assert_eq!(chips_from_settings(&merged), [chip("STM32G474RETx", None), chip("STM32G474RE", None)]);
        assert!(chips_from_settings(&serde_json::Map::new()).is_empty(), "a software project records none");

        let file: LinksFile = serde_json::from_value(json!({
            "schema": "bkpt.system-links.v1",
            "firmware": [
                {"id": "app", "occurrence": "root/controller/mcu", "project": "firmware", "evidence": "e"},
                {"id": "other", "occurrence": "root/panel", "project": "panel-fw", "evidence": "e"}
            ]
        }))
        .unwrap_or_default();
        let record = |project: &str| (project == "firmware").then(|| json!({"plan": {"board": {"part": "STM32G564RET3"}}}));
        assert_eq!(chips_from_firmware(&file, record), [chip("STM32G564RET3", Some("root/controller/mcu"))]);
    }

    #[test]
    fn a_firmware_project_at_the_project_folder_is_read() {
        let root = std::path::Path::new("/work");
        assert_eq!(super::record_path(root, "."), Some(root.join("bkpt-project.json")));
        assert_eq!(super::record_path(root, "firmware"), Some(root.join("firmware").join("bkpt-project.json")));
        assert_eq!(super::record_path(root, "../elsewhere"), None);
    }

    #[test]
    fn a_change_of_a_settings_layer_reads_the_chips_again() {
        assert!(super::is_settings_file(".bkpt/bkpt.json"));
        assert!(!super::is_settings_file(".bkpt/settings.local.win.json"));
        assert!(!super::is_settings_file(".va/settings.json"));
        assert!(!super::is_settings_file("firmware/settings.json"));
        assert!(!super::is_settings_file(".bkpt/settings.lock"));
        let mut state = super::State::default();
        let before = state.settings;
        state.settings_changed();
        assert_ne!(state.settings, before, "the key changes, so the chips are read again");
    }

    #[test]
    fn part_names_match_ignoring_case_and_punctuation_with_open_letters_only_where_the_catalog_has_them() {
        assert!(parts_match("STM32G474RET6", "STM32G474RETx"), "the catalog leaves the last letter open");
        assert!(!parts_match("STM32G474RETx", "stm32g474ret6"), "an x the workspace writes is a letter");
        assert!(!parts_match("CH32X035", "CH32V035"));
        assert!(!parts_match("CH32V035", "CH32X035"), "an uppercase X in a catalog name is a letter");
        assert!(!parts_match("PIC32MX", "PIC32MZ"));
        assert!(parts_match("STM32-G474RET6", "STM32G474RET6"));
        assert_eq!(super::part_fit("STM32G474RE", "STM32G474RET6"), Some(super::Fit::Prefix));
        assert!(!parts_match("STM32C562RE", "STM32G474RE"));
        assert!(!parts_match("STM", "STM32G474RET6"), "a vendor name alone is no part");
        assert!(!parts_match("", ""));
    }

    #[test]
    fn a_shorter_name_finds_its_part_only_when_one_catalog_target_starts_with_it() {
        let g474 = ("stm32".to_owned(), target("g474-nucleo", "STM32G474RET6"));
        let g431 = ("stm32".to_owned(), target("g431-nucleo", "STM32G431KBT6"));
        let both = vec![g474.clone(), g431.clone()];
        let found = |part: &str, targets: &[(String, Target)]| {
            matches(&[chip(part, None)], targets).first().map(|found| found.chip.target.clone())
        };
        assert_eq!(found("STM32G474RE", &both).as_deref(), Some("g474-nucleo"));
        assert_eq!(found("STM32G4", &both), None, "a family name fits two targets: no guess");
        assert_eq!(found("STM32G4", std::slice::from_ref(&g474)).as_deref(), Some("g474-nucleo"), "the only target");
        let exact_first = vec![("stm32".to_owned(), target("g474-long", "STM32G474RET6TR")), g474.clone()];
        assert_eq!(found("STM32G474RET6", &exact_first).as_deref(), Some("g474-nucleo"), "an exact fit wins over a prefix");
    }

    #[test]
    fn only_the_workspaces_chips_with_a_catalog_are_offered() {
        let targets = vec![
            ("stm32".to_owned(), target("c5-dk", "STM32C562RET6")),
            ("stm32".to_owned(), target("g474-nucleo", "STM32G474RET6")),
            ("riscv".to_owned(), target("ch569", "CH569W")),
        ];
        assert!(matches(&[], &targets).is_empty(), "no chip, no catalog");
        assert!(matches(&[chip("NRF52840", None)], &targets).is_empty(), "a chip without a catalog");
        let found = matches(
            &[chip("STM32G474RE", None), chip("STM32G474RET6", Some("root/mcu")), chip("CH569W", Some("root/probe"))],
            &targets,
        );
        assert_eq!(
            found.iter().map(|found| (found.chip.target.as_str(), found.occurrences.clone())).collect::<Vec<_>>(),
            [("g474-nucleo", vec!["root/mcu".to_owned()]), ("ch569", vec!["root/probe".to_owned()])]
        );
    }

    #[test]
    fn a_bound_chip_without_a_catalog_says_so_or_why_it_is_not_known() {
        use crate::system_graph::inside::Reading;
        let targets = vec![("lab".to_owned(), target("one", "PART100A")), ("lab".to_owned(), target("two", "PART100B"))];
        let chips = [
            chip("PART100B", Some("root/b")),
            chip("PART100A", Some("root/a")),
            chip("PART100B", Some("root/c")),
            chip("OTHER9", Some("root/d")),
            chip("OTHER9", Some("root/e")),
            chip("UNBOUND7", None),
            chip("PART100", Some("root/f")),
            chip("PART100", None),
        ];
        let said = |error: Option<&str>| {
            let shown = super::shown(&chips, &targets, error).into_iter().map(|chip| {
                let reason = match chip.catalog {
                    Reading::Missing(reason) => Some(reason.unwrap_or_default()),
                    _ => None,
                };
                (chip.target, chip.modules.join(" "), reason)
            });
            shown.collect::<Vec<_>>()
        };
        let row = |target: &str, modules: &str, reason: Option<&str>| (target.to_owned(), modules.to_owned(), reason.map(str::to_owned));
        let several = "2 targets fit this name: one, two";
        assert_eq!(
            said(None),
            [
                row("two", "root/b root/c", None),
                row("one", "root/a", None),
                row("", "root/d root/e", Some("")),
                row("", "", Some("")),
                row("", "root/f", Some(several)),
            ]
        );
        let failed = said(Some("no tool"));
        assert_eq!(failed.get(2), Some(&row("", "root/d root/e", Some("no tool"))));
        assert_eq!(failed.get(3), Some(&row("", "", Some("no tool"))), "also of a chip that no module is bound to");
        assert_eq!(failed.get(4), Some(&row("", "root/f", Some(several))), "what was listed fits more than once whatever else failed");
    }

    #[test]
    fn a_part_that_two_targets_have_is_bound_to_neither_in_any_order() {
        use crate::system_graph::inside::Reading;
        let first = ("lab".to_owned(), target("x-core0", "PART100"));
        let second = ("lab".to_owned(), target("x-core1", "PART100"));
        let elsewhere = ("shop".to_owned(), target("kit", "PART-100"));
        let listed = |chips: &[Chip], targets: &[(String, Target)]| {
            let shown = super::shown(chips, targets, None).into_iter().map(|chip| {
                let reason = if let Reading::Missing(reason) = chip.catalog { reason } else { None };
                (chip.target, chip.modules, reason)
            });
            shown.collect::<Vec<_>>()
        };
        let bound = [chip("PART100", Some("root/mcu"))];
        for (targets, reason) in [
            (vec![first.clone(), second.clone()], "2 targets fit this name: x-core0, x-core1"),
            (vec![second.clone(), first.clone()], "2 targets fit this name: x-core1, x-core0"),
            (vec![first.clone(), elsewhere.clone()], "2 targets fit this name: x-core0, kit"),
            (vec![elsewhere.clone(), first.clone()], "2 targets fit this name: kit, x-core0"),
        ] {
            assert_eq!(listed(&bound, &targets), [(String::new(), vec!["root/mcu".to_owned()], Some(reason.to_owned()))]);
            let offered = matches(&bound, &targets);
            assert_eq!(offered.len(), 2, "the tab lets the engineer choose");
            assert!(offered.iter().all(|found| found.occurrences.is_empty()), "and opens neither for the module");
            assert_eq!(choice(&offered, Some("root/mcu"), |module, bound| module == bound), Choice::Pick);
        }
        for targets in [vec![first.clone(), second.clone()], vec![second, first.clone()]] {
            let named = [chip("x-core1", Some("root/mcu"))];
            assert_eq!(listed(&named, &targets), [("x-core1".to_owned(), vec!["root/mcu".to_owned()], None)], "its own id names one");
        }
        // Two parts with one id: the id alone does not say which.
        let other = ("shop".to_owned(), target("x-core0", "PART200"));
        let named = [chip("x-core0", Some("root/mcu"))];
        let reason = "2 targets fit this name: x-core0 in lab, x-core0 in shop";
        assert_eq!(listed(&named, &[first, other]), [(String::new(), vec!["root/mcu".to_owned()], Some(reason.to_owned()))]);
    }

    #[test]
    fn a_target_that_two_catalogs_have_is_one_target() {
        let targets = ["lab", "shop"].map(|route| (route.to_owned(), target("board", "PART100")));
        for part in ["PART100", "PART1", "board"] {
            let found = matches(&[chip(part, Some("root/mcu"))], &targets);
            let found: Vec<(&str, &str)> = found.iter().map(|found| (found.chip.route.as_str(), found.chip.target.as_str())).collect();
            assert_eq!(found, [("lab", "board")], "{part}: the one of the first catalog, as before");
        }
    }

    #[test]
    fn another_part_in_a_build_record_alone_is_read_again() -> anyhow::Result<()> {
        let folder = tempfile::tempdir()?;
        let (root, design) = (folder.path(), folder.path().join("board.json"));
        let links = json!({
            "schema": "bkpt.system-links.v1",
            "firmware": [{"id": "app", "occurrence": "root/mcu", "project": "firmware", "evidence": "e"}]
        });
        std::fs::write(crate::system_graph::links_file::links_path(&design), links.to_string())?;
        std::fs::create_dir(root.join("firmware"))?;
        let record = root.join("firmware").join("bkpt-project.json");
        let key = |state: &super::State| super::Key {
            root: root.to_path_buf(),
            design: Some(design.clone()),
            links: Some("same".to_owned()),
            settings: state.settings,
        };
        let mut state = super::State::default();
        let read = |state: &mut super::State| -> anyhow::Result<Option<Vec<Chip>>> {
            let now = key(state);
            if !state.is_due(&now, true) {
                return Ok(None);
            }
            state.key = Some(now);
            Ok(Some(super::workspace_chips(root, Some(&design))))
        };
        std::fs::write(&record, json!({"plan": {"board": {"part": "PART100"}}}).to_string())?;
        assert_eq!(read(&mut state)?, Some(vec![chip("PART100", Some("root/mcu"))]));
        std::fs::write(&record, json!({"plan": {"board": {"part": "PART200"}}}).to_string())?;
        assert!(!state.touched(["firmware/main.c", "firmware/bkpt-project.json.tmp"].into_iter()));
        assert_eq!(read(&mut state)?, None, "nothing says that a chip changed");
        assert!(state.touched(["firmware/main.c", "firmware/bkpt-project.json"].into_iter()));
        assert_eq!(read(&mut state)?, Some(vec![chip("PART200", Some("root/mcu"))]));
        Ok(())
    }

    #[test]
    fn the_same_design_opened_again_is_given_its_chips_again() {
        let mut state = super::State::default();
        let key = super::Key { root: "work".into(), design: Some("board.json".into()), links: None, settings: 0 };
        assert!(state.is_due(&key, false), "the first time");
        state.key = Some(key.clone());
        state.task = Some(gpui::Task::ready(()));
        assert!(!state.is_due(&key, false), "they are being read, and given to what is open then");
        state.task = None;
        assert!(!state.is_due(&key, true), "nothing changed");
        assert!(state.is_due(&key, false), "opening a design forgets what its modules show");
    }

    #[test]
    fn listing_anew_asks_the_tools_and_listing_again_does_not() {
        let mut state = super::State { listing: Some(Default::default()), ..super::State::default() };
        state.list_again();
        assert!(state.listing.is_some());
        state.list_anew();
        assert!(state.listing.is_none() && state.key.is_none() && state.anew);
    }

    fn found(target: &str, occurrences: &[&str]) -> Match {
        Match {
            chip: ChipTarget { route: "r".into(), target: target.into(), part: target.into() },
            occurrences: occurrences.iter().map(|occurrence| (*occurrence).to_owned()).collect(),
        }
    }

    #[test]
    fn the_tab_opens_the_only_chip_or_the_one_bound_to_the_module_in_context() {
        let inside = |module: &str, bound: &str| module == bound || module.starts_with(&format!("{bound}/"));
        assert_eq!(choice(&[], Some("root"), inside), Choice::Hidden);
        assert_eq!(choice(&[found("a", &[])], None, inside), Choice::Open(0));
        let two = [found("a", &["root/mcu"]), found("b", &["root/probe"])];
        assert_eq!(choice(&two, Some("root/probe/core"), inside), Choice::Open(1));
        assert_eq!(choice(&two, Some("root/mcu"), inside), Choice::Open(0));
        assert_eq!(choice(&two, Some("root"), inside), Choice::Pick, "the engineer picks");
        assert_eq!(choice(&two, None, inside), Choice::Pick);
    }
}
