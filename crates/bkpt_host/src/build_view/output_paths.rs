// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use gpui_component::{Sizable, button::Button};

pub(super) struct FreshFolder {
    previous: String,
    selected: String,
}

fn fresh_path(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .context("Choose a build folder first")?
        .to_string_lossy();
    for index in 1..=100 {
        let suffix = if index == 1 {
            "clean".to_owned()
        } else {
            format!("clean-{index}")
        };
        let next = path.with_file_name(format!("{name}-{suffix}"));
        if !next.try_exists()? {
            return Ok(next);
        }
    }
    anyhow::bail!("Choose a new build folder manually")
}

impl BuildView {
    fn suggest_fresh_folder(&mut self, unit: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self
            .entries
            .iter()
            .find(|entry| matches!(&entry.field, Field::Directory(id) if id == unit))
            .map(|entry| entry.input.clone())
        else {
            return;
        };
        let current = input.read(cx).value();
        let path = PathBuf::from(current.trim());
        if !path.is_absolute() {
            self.error = Some("Choose an absolute build output folder".into());
            cx.notify();
            return;
        }
        let unit = unit.to_owned();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { fresh_path(&path) }).await;
            this.update_in(cx, |this, window, cx| {
                if this.busy
                    || !this.entries.iter().any(|entry| entry.input == input)
                    || input.read(cx).value() != current
                {
                    return;
                }
                match result {
                    Ok(path) => this.change_build_folder(&unit, Some(path), window, cx),
                    Err(error) => {
                        this.error = Some(format!("{error:#}"));
                        cx.notify();
                    }
                }
            })
            .log_err();
        })
        .detach();
    }

    fn change_build_folder(
        &mut self,
        unit: &str,
        fresh: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy || !self.keep_edits(cx) {
            return;
        }
        if !self.draft.as_ref().is_some_and(|project| {
            project.configurations.iter().any(|configuration| {
                configuration.id == self.configuration
                    && configuration.units.iter().any(|entry| entry.id == unit)
            })
        }) {
            return;
        }
        let Some(local) = &mut self.local else {
            return;
        };
        let key = (self.configuration.clone(), unit.to_owned());
        let Some(current) = local
            .build_directories
            .get(&self.configuration)
            .and_then(|units| units.get(unit))
            .cloned()
        else {
            return;
        };
        let selected = if let Some(path) = fresh {
            if self
                .fresh_folders
                .get(&key)
                .is_some_and(|previous| previous.selected == current)
            {
                return;
            }
            let selected = path.display().to_string();
            self.fresh_folders.insert(
                key,
                FreshFolder {
                    previous: current,
                    selected: selected.clone(),
                },
            );
            selected
        } else {
            let Some(previous) = self.fresh_folders.get(&key) else {
                return;
            };
            if current != previous.selected {
                return;
            }
            let selected = previous.previous.clone();
            self.fresh_folders.remove(&key);
            selected
        };
        local
            .build_directories
            .entry(self.configuration.clone())
            .or_default()
            .insert(unit.into(), selected.clone());
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| matches!(&entry.field, Field::Directory(id) if id == unit))
        {
            entry
                .input
                .update(cx, |input, cx| input.set_value(selected, window, cx));
        }
        self.mark_edited(cx);
    }

    pub(super) fn folder_actions(&self, unit: &str, current: &str, cx: &mut Context<Self>) -> Div {
        let selected = self
            .fresh_folders
            .get(&(self.configuration.clone(), unit.into()))
            .filter(|previous| previous.selected == current);
        let unit_id = unit.to_owned();
        let undo_id = unit.to_owned();
        let fresh = format!("new-build-folder-{unit}");
        let undo = format!("undo-build-folder-{unit}");
        let p = current_palette(cx);
        div().flex().flex_col().gap(sp(8.))
            .child(div().text_color(p.text_dim).child("Configure and Build use this folder. Changing it leaves previous files in place. Tasks use the paths in their commands."))
            .when_some(selected, |view, previous| view.child(div().text_color(p.accent).child("New folder selected for the next configure/build. The previous folder is untouched."))
                .child(div().text_color(p.text_dim).child(format!("Previous folder: {}", previous.previous))))
            .child(div().flex().flex_wrap().gap(sp(6.))
                .child(Button::new(SharedString::from(fresh.clone())).debug_selector(move || fresh.clone()).small().label("Use a new build folder").disabled(self.busy || selected.is_some())
                    .on_click(cx.listener(move |this, _, window, cx| this.suggest_fresh_folder(&unit_id, window, cx))))
                .when(selected.is_some(), |controls| controls.child(Button::new(SharedString::from(undo.clone())).debug_selector(move || undo.clone()).small().label("Undo folder change").disabled(self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| this.change_build_folder(&undo_id, None, window, cx))))))
    }
}

// An existing override may already use the entire build tree.
pub(super) fn unbound_folder(mut path: PathBuf, used: &[PathBuf]) -> PathBuf {
    if let Some(parent) = path.parent()
        && used.iter().any(|other| same_setup_path(parent, other))
        && let Some(name) = path.file_name()
    {
        path = parent.with_file_name(format!("build-{}", name.to_string_lossy()));
    }
    let mut candidate = path.clone();
    let mut index = 2;
    while used.iter().any(|other| path_is_within(other, &candidate)) {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        candidate = path.with_file_name(format!("{name}-{index}"));
        index += 1;
    }
    candidate
}

fn unique_name(used: &mut std::collections::BTreeSet<String>, label: &str) -> String {
    let name = folder_name(label);
    let mut folder = name.clone();
    let mut index = 2;
    while !used.insert(folder.to_lowercase()) {
        folder = format!("{name}-{index}");
        index += 1;
    }
    folder
}

// A CMake configure owns one cache, even if it later produces several ELFs.
// Keep variants side by side. Never use internal identifiers as path segments.
pub(super) fn build_folders(
    choices: &[bkpt_build::Configuration],
    hint: Option<&str>,
) -> Vec<String> {
    let mut used = std::collections::BTreeSet::new();
    let preferred = workflow::preferred_choice(choices);
    choices
        .iter()
        .map(|config| {
            let Some(unit) = config.units.first() else {
                return unique_name(&mut used, &config.label);
            };
            let settings = &unit.provider.settings;
            let variant = if hint.is_some() && preferred.is_some_and(|item| item.id == config.id) {
                None
            } else if let Some(preset) = settings.get("configurePreset").and_then(|v| v.as_str()) {
                Some(match settings.get("buildPreset").and_then(|v| v.as_str()) {
                    Some(build) => format!("{preset}-{build}"),
                    None => preset.to_owned(),
                })
            } else if let Some(toolchain) = settings
                .get("cacheVariables")
                .and_then(|v| v.get("CMAKE_TOOLCHAIN_FILE"))
                .and_then(|v| v.as_str())
            {
                Some(
                    toolchain
                        .strip_suffix(".cmake")
                        .unwrap_or(toolchain)
                        .to_owned(),
                )
            } else {
                (choices.len() > 1).then(|| "native".to_owned())
            };
            let label = match (hint, variant) {
                (Some(name), Some(variant)) => format!("{name}-{variant}"),
                (Some(name), None) => name.to_owned(),
                (None, Some(variant)) => variant,
                (None, None) => "default".to_owned(),
            };
            unique_name(&mut used, &label)
        })
        .collect()
}

// Display names can contain separators or Windows device names.
pub(super) fn folder_name(label: &str) -> String {
    let name: String = label
        .trim()
        .chars()
        .take(100)
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*;$".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    let name = name.trim_end_matches(['.', ' ']);
    if name.is_empty() {
        return "Application".into();
    }
    let stem = name.split('.').next().unwrap_or_default().to_uppercase();
    if ["CON", "PRN", "AUX", "NUL", "CLOCK$"].contains(&stem.as_str())
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|tail| {
                matches!(
                    tail,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
    {
        format!("_{name}")
    } else {
        name.into()
    }
}
