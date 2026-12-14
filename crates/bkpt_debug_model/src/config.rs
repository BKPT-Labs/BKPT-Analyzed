// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable project intent. Endpoint bindings and absolute paths live in OS overlays.
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

pub type Extra = Map<String, Value>;

macro_rules! identity {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.into())
            }
        }
    };
}
identity!(CoreRole);
identity!(ImageId);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionConfig {
    pub schema_version: u32,
    pub cores: Vec<CoreConfig>,
    #[serde(default)]
    pub breakpoints: Vec<SourceBreakpoint>,
    /// What the firmware runs on when the target is a simulator. The simulator
    /// itself is registered per computer; only the MCU belongs to the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub simulator: Option<SimulatorTarget>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatorTarget {
    /// MCU model name as the simulator's provider spells it.
    pub mcu: String,
    /// Optional board or scenario file, project-relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoreConfig {
    pub role: CoreRole,
    pub label: String,
    pub images: Vec<ImageConfig>,
    pub primary_image: ImageId,
    /// A browsing/primary image change must not retarget this destination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_to: Option<RunTo>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageConfig {
    pub id: ImageId,
    pub elf: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunTo {
    pub image_id: ImageId,
    pub symbol: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ImageTarget {
    pub core_role: CoreRole,
    pub image_id: ImageId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    pub id: String,
    pub source: String,
    pub line: u32,
    /// Conditions are per core/image target. Keys use `coreRole/imageId`;
    /// identifiers cannot contain `/`, so the mapping is unambiguous.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub conditions: BTreeMap<String, String>,
    pub targets: Vec<ImageTarget>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl SessionConfig {
    pub fn core(&self, role: &CoreRole) -> Option<&CoreConfig> {
        self.cores.iter().find(|core| &core.role == role)
    }

    /// Reject invalid or future settings explicitly; never fall back to one core.
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != 1 {
            return Err(format!(
                "Unsupported debug session settings version {}",
                self.schema_version
            ));
        }
        if self.cores.is_empty() || self.cores.len() > 32 {
            return Err("Configure between 1 and 32 logical cores".into());
        }
        let mut roles = BTreeSet::new();
        for core in &self.cores {
            if !valid_id(&core.role.0) || !roles.insert(&core.role) {
                return Err("Core roles must be unique stable identifiers".into());
            }
            if core.images.is_empty() || core.images.len() > 16 {
                return Err(format!("Core {} needs 1..16 images", core.role.0));
            }
            let mut images = BTreeSet::new();
            for image in &core.images {
                if !valid_id(&image.id.0) || !images.insert(&image.id) || !valid_text(&image.elf) {
                    return Err(format!(
                        "Core {} has an invalid or duplicate image",
                        core.role.0
                    ));
                }
            }
            if !images.contains(&core.primary_image) {
                return Err(format!("Core {} has an unknown primary image", core.role.0));
            }
            if let Some(run_to) = &core.run_to {
                if !images.contains(&run_to.image_id) || !valid_text(&run_to.symbol) {
                    return Err(format!(
                        "Core {} has an invalid run-to destination",
                        core.role.0
                    ));
                }
            }
        }
        if self.breakpoints.len() > 1024 {
            return Err("Too many saved breakpoints".into());
        }
        let mut ids = BTreeSet::new();
        for bp in &self.breakpoints {
            if !valid_id(&bp.id)
                || !ids.insert(&bp.id)
                || !valid_text(&bp.source)
                || bp.line == 0
                || bp.targets.is_empty()
                || bp.conditions.iter().any(|(key, condition)| condition.is_empty() || condition.len() > 1024
                    || condition.chars().any(char::is_control)
                    || !bp.targets.iter().any(|target| key == &format!("{}/{}", target.core_role.0, target.image_id.0)))
            {
                return Err(
                    "A breakpoint needs a unique ID, source, line and explicit image targets"
                        .into(),
                );
            }
            let mut targets = BTreeSet::new();
            for target in &bp.targets {
                if !targets.insert(target)
                    || !self
                        .core(&target.core_role)
                        .is_some_and(|c| c.images.iter().any(|i| i.id == target.image_id))
                {
                    return Err(format!(
                        "Breakpoint {} has an invalid or duplicate image target",
                        bp.id
                    ));
                }
            }
        }
        Ok(())
    }
}

pub fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

pub(crate) fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}
