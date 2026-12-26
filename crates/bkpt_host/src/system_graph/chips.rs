// SPDX-License-Identifier: GPL-3.0-or-later
use super::SystemGraphView;
use super::inside;
use super::links_file::{self, LinksFile};
use crate::capability_graph::{self, ChipTarget};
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
/// and of the debug setup (`debug.sessionLocal.hardware.device`).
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

/// The catalog target of one workspace part: one that fits exactly, else
/// the only one that fits as a prefix.
fn target_for<'a>(part: &str, targets: &'a [(String, Target)]) -> Option<&'a (String, Target)> {
    let fit = |target: &Target| {
        [part_fit(part, &target.part), part_fit(part, &target.id)]
            .into_iter()
            .flatten()
            .min_by_key(|fit| *fit != Fit::Exact)
    };
    if let Some(exact) = targets.iter().find(|(_, target)| fit(target) == Some(Fit::Exact)) {
        return Some(exact);
    }
    let mut prefixed = targets.iter().filter(|(_, target)| fit(target) == Some(Fit::Prefix));
    match (prefixed.next(), prefixed.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// A catalog target of a chip the workspace uses, with the modules it is
/// bound to.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Match {
    pub(crate) chip: ChipTarget,
    pub(crate) occurrences: Vec<String>,
}

/// The catalog targets of the workspace's chips, one per target, in the
/// order the chips are recorded.
pub(crate) fn matches(chips: &[Chip], targets: &[(String, Target)]) -> Vec<Match> {
    let mut found: Vec<Match> = Vec::new();
    for chip in chips {
        let Some((route, target)) = target_for(&chip.part, targets) else {
            continue;
        };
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
        if let (Some(occurrence), Some(known)) = (&chip.occurrence, found.get_mut(index))
            && !known.occurrences.contains(occurrence)
        {
            known.occurrences.push(occurrence.clone());
        }
    }
    found
}

/// The chips as their modules show them: those with a catalog target, and
/// those bound to a module for which there is none, or `error` is why nobody
/// knows.
fn shown(chips: &[Chip], targets: &[(String, Target)], error: Option<&str>) -> Vec<inside::Chip> {
    let found = matches(chips, targets).into_iter().map(|found| inside::Chip {
        part: found.chip.part,
        route: found.chip.route,
        target: found.chip.target,
        modules: found.occurrences,
        catalog: inside::Reading::Waiting,
    });
    let mut shown: Vec<inside::Chip> = found.collect();
    let with_catalog = shown.len();
    for chip in chips.iter().filter(|chip| target_for(&chip.part, targets).is_none()) {
        let Some(module) = &chip.occurrence else { continue };
        let missing = shown.get_mut(with_catalog..).unwrap_or_default();
        if let Some(known) = missing.iter_mut().find(|known| known.part == chip.part) {
            if !known.modules.contains(module) {
                known.modules.push(module.clone());
            }
            continue;
        }
        let fitting = targets.iter().filter(|(_, target)| part_fit(&chip.part, &target.part).or(part_fit(&chip.part, &target.id)).is_some());
        let fitting: Vec<&str> = fitting.map(|(_, target)| target.id.as_str()).collect();
        let several = (!fitting.is_empty()).then(|| format!("{} targets fit this name: {}", fitting.len(), fitting.join(", ")));
        shown.push(inside::Chip {
            part: chip.part.clone(),
            route: String::new(),
            target: String::new(),
            modules: vec![module.clone()],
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
    /// Changes of the project's settings files seen so far.
    settings: u64,
}

/// The chips of the workspace that have a capability catalog. The catalog
/// is listed once a chip is found, never for a workspace without one.
#[derive(Default)]
pub(super) struct State {
    key: Option<Key>,
    task: Option<Task<()>>,
    targets: Option<Arc<[(String, Target)]>>,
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

    /// Lists the catalogs again though nothing changed.
    pub(super) fn list_again(&mut self) {
        self.key = None;
    }
}

/// Only the project document can record the workspace's chips.
pub(super) fn is_settings_file(relative: &str) -> bool {
    relative.replace('\\', "/") == ".bkpt/bkpt.json"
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
        if self.chips.key.as_ref() == Some(&key) {
            return;
        }
        let design = key.design.clone();
        let known = self.chips.targets.clone().map(|targets| (targets, None));
        self.chips.key = Some(key);
        self.chips.task = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let chips = workspace_chips(&root, design.as_deref());
                    if chips.is_empty() {
                        return (chips, known.ok_or_else(String::new));
                    }
                    let targets = match known {
                        Some(targets) => Ok(targets),
                        None => capability_graph::catalog_targets(&AtomicBool::new(false))
                            .map(|(targets, warning)| (Arc::from(targets), warning)),
                    };
                    (chips, targets)
                })
                .await;
            this.update(cx, |this, cx| {
                let (chips, targets) = found;
                let (targets, warning) = match targets {
                    Ok((targets, warning)) => (Some(targets), warning),
                    Err(error) => (None, Some(error)),
                };
                this.chips.error = if chips.is_empty() { None } else { warning };
                this.list_chips(shown(&chips, targets.as_deref().unwrap_or_default(), this.chips.error.as_deref()));
                this.chips.matches = targets
                    .as_deref()
                    .map(|targets| matches(&chips, targets))
                    .unwrap_or_default()
                    .into();
                // Retry failed routes on the next refresh instead of caching a partial list.
                this.chips.targets = if this.chips.error.is_none() { targets } else { None };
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
            [row("two", "root/b root/c", None), row("one", "root/a", None), row("", "root/d root/e", Some("")), row("", "root/f", Some(several))]
        );
        assert_eq!(said(Some("no tool")).get(2), Some(&row("", "root/d root/e", Some("no tool"))));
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
