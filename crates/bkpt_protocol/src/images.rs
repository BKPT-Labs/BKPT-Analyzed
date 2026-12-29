// SPDX-License-Identifier: GPL-3.0-or-later
//! Image identity is independent of physical core and observed security state.
use crate::{CoreConfig, Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ImageSecurity {
    #[default]
    Unspecified,
    Secure,
    NonSecure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageConfig {
    #[schemars(length(min = 1, max = 64), regex(pattern = r"^[A-Za-z0-9_-]+$"))]
    pub id: String,
    pub elf: PathBuf,
    /// Declared association, never evidence of current state or debug access.
    #[serde(default)]
    pub security: ImageSecurity,
}

/// Empty for a core that is only watched and has no ELF.
#[derive(Debug, Default, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ImageSet {
    pub primary_image: String,
    #[schemars(length(max = 16))]
    pub images: Vec<ImageConfig>,
}

impl ImageSet {
    pub fn single(elf: PathBuf) -> Self {
        Self {
            primary_image: "application".into(),
            images: vec![ImageConfig {
                id: "application".into(),
                elf,
                security: ImageSecurity::Unspecified,
            }],
        }
    }

    pub fn validate(&self) -> Result<()> {
        if serde_json::to_vec(self)
            .map_err(|_| Error::new("bad_arguments", "Image paths must be valid UTF-8"))?
            .len()
            > 16 * 1024
        {
            return Err(Error::new(
                "resource_limit",
                "Image metadata exceeds 16 KiB per core",
            ));
        }
        let mut ids = BTreeSet::new();
        if self.images.is_empty() || self.images.len() > 16 {
            return Err(Error::new(
                "bad_arguments",
                "Configure 1..16 images per core",
            ));
        }
        for image in &self.images {
            if image.id.is_empty()
                || image.id.len() > 64
                || !image
                    .id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
                || !ids.insert(&image.id)
                || image.elf.as_os_str().is_empty()
            {
                return Err(Error::new("bad_arguments", "Images need distinct IDs of 1..64 letters, digits, underscore or hyphen, and nonempty ELF paths"));
            }
        }
        if !ids.contains(&self.primary_image) {
            return Err(Error::new(
                "bad_arguments",
                "primary_image must identify a configured image",
            ));
        }
        Ok(())
    }

    /// None only for an empty set.
    pub fn primary(&self) -> Option<&ImageConfig> {
        self.images.iter().find(|i| i.id == self.primary_image)
    }
}

impl CoreConfig {
    pub fn has_images(&self) -> bool {
        self.elf.is_some() || !self.images.is_empty() || self.primary_image.is_some()
    }

    pub fn image_set(&self) -> Result<ImageSet> {
        let set = match (&self.elf, self.images.is_empty(), &self.primary_image) {
            (Some(elf), true, None) => ImageSet::single(elf.clone()),
            (None, false, Some(primary)) => ImageSet {
                primary_image: primary.clone(), images: self.images.clone(),
            },
            _ => return Err(Error::new("bad_arguments", "Use either elf for one image, or images with an explicit primary_image; do not mix them")),
        };
        set.validate()?;
        Ok(set)
    }

    pub fn set_images(&mut self, set: ImageSet) {
        self.elf = None;
        self.images = set.images;
        self.primary_image = Some(set.primary_image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oversized_image_metadata_is_rejected_before_use() {
        let set = ImageSet::single("x".repeat(16 * 1024).into());
        assert_eq!(set.validate().unwrap_err().code, "resource_limit");
    }

    #[test]
    fn images_belong_to_one_core_with_explicit_primary() {
        let value = json!({"id":"default","cpuid":1,"primary_image":"boot","images":[
            {"id":"app","elf":"app.elf","security":"non_secure"},
            {"id":"boot","elf":"boot.elf","security":"secure"}]});
        let cfg: CoreConfig = serde_json::from_value(value.clone()).unwrap();
        let set = cfg.image_set().unwrap();
        assert_eq!(set.primary().unwrap().elf, PathBuf::from("boot.elf"));
        for mutated in [
            {
                let mut v = value.clone();
                v["elf"] = json!("other.elf");
                v
            },
            {
                let mut v = value.clone();
                v["primary_image"] = json!("missing");
                v
            },
            {
                let mut v = value.clone();
                v["images"][1]["id"] = json!("app");
                v
            },
            {
                let mut v = value.clone();
                v["images"] = json!([]);
                v
            },
            {
                let mut v = value.clone();
                v["images"][0]["id"] = json!("bad\nid");
                v
            },
        ] {
            assert!(serde_json::from_value::<CoreConfig>(mutated)
                .unwrap()
                .image_set()
                .is_err());
        }
    }
}
