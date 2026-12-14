// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::collections::BTreeSet;

pub(super) struct CopySettings {
    pub source: String,
    pub core: Option<String>,
    pub destinations: BTreeSet<String>,
    pub fields: BTreeSet<String>,
    pub replace: bool,
}

const COPY_FIELDS: [(&str, &str); 5] = [
    ("sources", "Source selection and per-file options"),
    ("includes", "Header search paths"),
    ("defines", "Preprocessor definitions"),
    ("compiler", "Compiler flags"),
    ("linker", "Linker script, flags and libraries"),
];

fn copy_configuration_groups(
    project: &BuildProject,
    copy: &CopySettings,
) -> Result<(BuildProject, usize, Vec<String>)> {
    let mut result = project.clone();
    let source = project
        .configurations
        .iter()
        .find(|configuration| configuration.id == copy.source)
        .context("Source configuration was removed")?;
    let mut count = 0;
    let mut kept = BTreeSet::new();
    for binding in source.images.iter().filter(|binding| {
        copy.core
            .as_ref()
            .is_none_or(|core| core == &binding.image.core_role)
    }) {
        let source_settings = bkpt_build::includes::settings(project, &source.id, &binding.unit)?;
        let source_group = source
            .units
            .iter()
            .find(|unit| unit.id == binding.unit)
            .and_then(|unit| bkpt_build::native_cmake::Settings::from_provider(&unit.provider).ok())
            .and_then(|settings| {
                settings
                    .targets
                    .into_iter()
                    .find(|target| target.name == binding.artifact)
            })
            .and_then(|target| target.include_group);
        let source_target = source_settings
            .targets
            .iter()
            .find(|target| target.name == binding.artifact)
            .context("Source application was removed")?;
        for configuration in result.configurations.iter_mut().filter(|configuration| {
            copy.destinations.contains(&configuration.id) && configuration.id != copy.source
        }) {
            let Some(destination) = configuration
                .images
                .iter()
                .find(|destination| destination.image == binding.image)
            else {
                continue;
            };
            let unit = configuration
                .units
                .iter_mut()
                .find(|unit| unit.id == destination.unit)
                .context("Destination application was removed")?;
            let mut settings = bkpt_build::native_cmake::Settings::from_provider(&unit.provider)?;
            let target = settings
                .targets
                .iter_mut()
                .find(|target| target.name == destination.artifact)
                .context("Destination target was removed")?;
            let effective = bkpt_build::includes::settings(project, &configuration.id, &unit.id)?;
            let effective_target = effective
                .targets
                .iter()
                .find(|target| target.name == destination.artifact)
                .context("Destination headers are unavailable")?;
            let seed: Vec<String> = unit
                .extra
                .get("bkptCompilerProfile")
                .and_then(|label| {
                    native::PROFILES.as_ref().ok().and_then(|profiles| {
                        profiles["profiles"]
                            .as_array()?
                            .iter()
                            .find(|profile| &profile["label"] == label)
                    })
                })
                .and_then(|profile| profile["flags"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|flag| flag.as_str().map(str::to_owned))
                .collect();
            let compiler_unconfigured = target.compile_options.is_empty()
                || (!seed.is_empty() && target.compile_options.iter().flatten().eq(seed.iter()));
            let linker_unconfigured = target.link_options.is_empty()
                || (!seed.is_empty() && target.link_options.iter().flatten().eq(seed.iter()));
            let same_include_group =
                target.include_group.is_some() && target.include_group == source_group;
            if copy.fields.contains("includes") && same_include_group {
                kept.insert(format!(
                    "{} / {} / already shared headers",
                    configuration.label, unit.label
                ));
            }
            for (key, configured) in [
                (
                    "sources",
                    !target.sources.files.is_empty()
                        || target.sources.rules.values().any(|include| *include),
                ),
                ("includes", !effective_target.include_directories.is_empty()),
                ("defines", !target.defines.is_empty()),
                ("compiler", !compiler_unconfigured),
            ] {
                if copy.fields.contains(key) && !copy.replace && configured {
                    kept.insert(format!("{} / {} / {key}", configuration.label, unit.label));
                }
            }
            if copy.fields.contains("sources")
                && (copy.replace
                    || (target.sources.files.is_empty()
                        && target.sources.rules.get(".") == Some(&false)
                        && !target.sources.rules.values().any(|include| *include)))
            {
                target.sources = source_target.sources.clone();
                count += 1;
            }
            if copy.fields.contains("includes")
                && !same_include_group
                && (copy.replace || effective_target.include_directories.is_empty())
            {
                target.include_group = None;
                target.include_directories = source_target.include_directories.clone();
                count += 1;
            }
            if copy.fields.contains("defines") && (copy.replace || target.defines.is_empty()) {
                target.defines = source_target.defines.clone();
                count += 1;
            }
            if copy.fields.contains("compiler") && (copy.replace || compiler_unconfigured) {
                target.compile_options = source_target.compile_options.clone();
                count += 1;
            }
            if copy.fields.contains("linker") {
                if !copy.replace {
                    for (label, configured) in [
                        ("linker script", target.linker_script.is_some()),
                        ("linker flags", !linker_unconfigured),
                        ("libraries", !target.libraries.is_empty()),
                        ("linker dependencies", !target.linker_inputs.is_empty()),
                    ] {
                        if configured {
                            kept.insert(format!(
                                "{} / {} / {label}",
                                configuration.label, unit.label
                            ));
                        }
                    }
                }
                if copy.replace || target.linker_script.is_none() {
                    target.linker_script = source_target.linker_script.clone();
                    count += 1;
                }
                if copy.replace || linker_unconfigured {
                    target.link_options = source_target.link_options.clone();
                    count += 1;
                }
                if copy.replace || target.libraries.is_empty() {
                    target.libraries = source_target.libraries.clone();
                    count += 1;
                }
                if copy.replace || target.linker_inputs.is_empty() {
                    target.linker_inputs = source_target.linker_inputs.clone();
                    count += 1;
                }
            }
            unit.provider.settings = serde_json::to_value(settings)?
                .as_object()
                .context("Native settings object")?
                .clone();
            unit.provider.schema_version = unit.provider.schema_version.max(3);
        }
    }
    Ok((result, count, kept.into_iter().collect()))
}

pub(super) fn synchronize_output_names(project: &mut BuildProject) {
    for configuration in &mut project.configurations {
        for binding in &configuration.images {
            let Some(image) = project
                .images
                .iter()
                .find(|image| image.key == binding.image)
            else {
                continue;
            };
            let Some(unit) = configuration.units.iter_mut().find(|unit| {
                unit.id == binding.unit
                    && unit.provider.id == "native-cmake"
                    && unit.extra.contains_key("bkptImage")
            }) else {
                continue;
            };
            let name = output_paths::folder_name(&image.label).replace([';', '$'], "_");
            let previous = unit
                .extra
                .get("bkptDefaultOutputName")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned);
            if let Some(targets) = unit
                .provider
                .settings
                .get_mut("targets")
                .and_then(serde_json::Value::as_array_mut)
            {
                for target in targets
                    .iter_mut()
                    .filter(|target| target["name"] == binding.artifact)
                {
                    if previous.is_some() && target["outputName"].as_str() == previous.as_deref() {
                        target["outputName"] = name.clone().into();
                        unit.extra
                            .insert("bkptDefaultOutputName".into(), name.clone().into());
                        unit.provider.schema_version = unit.provider.schema_version.max(4);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BuildProject, COPY_FIELDS, CopySettings, copy_configuration_groups,
        synchronize_output_names,
    };
    use serde_json::json;

    fn fixture() -> BuildProject {
        serde_json::from_value(json!({"schemaVersion":4,"id":"test","label":"Test","processors":[{"id":"core","label":"Custom core","architecture":"arm"}],"images":[{"key":{"coreRole":"core","imageId":"app"},"label":"Application"}],"configurations":[
            {"id":"debug","label":"Debug","units":[{"id":"unit","label":"Application","sourceRoot":".","bkptImage":{"coreRole":"core","imageId":"app"},"provider":{"id":"native-cmake","schemaVersion":3,"settings":{"cmake":{"cacheVariables":{"CMAKE_BUILD_TYPE":"Debug"}},"targets":[{"name":"application","kind":"executable","sources":{"folders":["."],"rules":{".":false,"src":true}},"defines":["DEBUG"],"compileOptions":[["-Og"]],"linkerScript":"flash.ld"}]}}}],"images":[{"image":{"coreRole":"core","imageId":"app"},"unit":"unit","artifact":"application"}]},
            {"id":"release","label":"Release","units":[{"id":"unit","label":"Application","sourceRoot":".","bkptImage":{"coreRole":"core","imageId":"app"},"provider":{"id":"native-cmake","schemaVersion":3,"settings":{"cmake":{"cacheVariables":{"CMAKE_BUILD_TYPE":"Release"}},"targets":[{"name":"application","kind":"executable","sources":{"folders":["."],"rules":{".":false}},"defines":["NDEBUG"],"compileOptions":[["-O2"]],"linkOptions":[["-mcpu=cortex-m4"]]}]}}}],"images":[{"image":{"coreRole":"core","imageId":"app"},"unit":"unit","artifact":"application"}]}
        ]})).unwrap()
    }

    #[test]
    fn copy_fills_missing_fields_without_overwriting_release_choices() {
        let project = fixture();
        let mut copy = CopySettings {
            source: "debug".into(),
            core: Some("core".into()),
            destinations: ["release".into()].into(),
            fields: COPY_FIELDS.iter().map(|(key, _)| (*key).into()).collect(),
            replace: false,
        };
        let (result, _, kept) = copy_configuration_groups(&project, &copy).unwrap();
        assert!(kept.iter().any(|group| group.contains("compiler")));
        let settings = &result.configurations[1].units[0].provider.settings;
        assert_eq!(settings["targets"][0]["defines"], json!(["NDEBUG"]));
        assert_eq!(settings["targets"][0]["compileOptions"], json!([["-O2"]]));
        assert_eq!(
            settings["targets"][0]["linkOptions"],
            json!([["-mcpu=cortex-m4"]])
        );
        assert_eq!(settings["targets"][0]["linkerScript"], "flash.ld");
        assert_eq!(settings["targets"][0]["sources"]["rules"]["src"], true);
        assert_eq!(
            settings["cmake"]["cacheVariables"]["CMAKE_BUILD_TYPE"],
            "Release"
        );
        copy.fields = ["defines".into()].into();
        copy.replace = true;
        let (result, _, _) = copy_configuration_groups(&project, &copy).unwrap();
        assert_eq!(
            result.configurations[1].units[0].provider.settings["targets"][0]["defines"],
            json!(["DEBUG"])
        );
        assert_eq!(
            result.configurations[1].units[0].provider.settings["targets"][0]["sources"]["rules"],
            json!({".":false})
        );
    }

    #[test]
    fn copying_initializes_profile_seeded_flags_without_detaching_shared_headers() {
        let mut project = fixture();
        project.configurations[0].units[0].provider.settings["targets"][0]["compileOptions"] =
            json!([["-mcpu=cortex-m4"], ["-mthumb"], ["-ffunction-sections"]]);
        project.configurations[0].units[0].provider.settings["targets"][0]["linkOptions"] =
            json!([["-mcpu=cortex-m4"], ["-mthumb"], ["--specs=nosys.specs"]]);
        let unit = &mut project.configurations[1].units[0];
        unit.extra
            .insert("bkptCompilerProfile".into(), "Cortex-M4".into());
        unit.provider.settings["targets"][0]["compileOptions"] =
            json!([["-mcpu=cortex-m4"], ["-mthumb"]]);
        unit.provider.settings["targets"][0]["linkOptions"] =
            json!([["-mcpu=cortex-m4"], ["-mthumb"]]);
        let mut copy = CopySettings {
            source: "debug".into(),
            core: None,
            destinations: ["release".into()].into(),
            fields: ["compiler".into(), "linker".into()].into(),
            replace: false,
        };
        let (result, _, kept) = copy_configuration_groups(&project, &copy).unwrap();
        for key in ["compileOptions", "linkOptions"] {
            assert_eq!(
                result.configurations[1].units[0].provider.settings["targets"][0][key],
                project.configurations[0].units[0].provider.settings["targets"][0][key]
            );
        }
        assert!(kept.is_empty());
        project.include_settings.groups.insert(
            "shared".into(),
            serde_json::from_value(json!({"sourceRoot":".","directories":[]})).unwrap(),
        );
        for configuration in &mut project.configurations {
            configuration.units[0].provider.settings["targets"][0]["includeGroup"] =
                "shared".into();
        }
        copy.fields = ["includes".into()].into();
        copy.replace = true;
        let (result, _, kept) = copy_configuration_groups(&project, &copy).unwrap();
        assert_eq!(
            result.configurations[1].units[0].provider.settings["targets"][0]["includeGroup"],
            "shared"
        );
        assert!(
            kept.iter()
                .any(|message| message.contains("already shared"))
        );
    }

    #[test]
    fn automatic_filenames_follow_labels_and_preserve_explicit_names() {
        let mut project = fixture();
        synchronize_output_names(&mut project);
        assert!(
            project.configurations[0].units[0].provider.settings["targets"][0]["outputName"]
                .is_null()
        );
        assert_eq!(
            project.configurations[0].units[0].provider.schema_version,
            3
        );
        project.configurations[0].units[0]
            .extra
            .insert("bkptDefaultOutputName".into(), "Application".into());
        project.configurations[0].units[0].provider.settings["targets"][0]["outputName"] =
            "Application".into();
        synchronize_output_names(&mut project);
        assert_eq!(
            project.configurations[0].units[0].provider.settings["targets"][0]["outputName"],
            "Application"
        );
        project.configurations[1].units[0].provider.settings["targets"][0]["outputName"] =
            "shipping-name".into();
        project.images[0].label = "Renamed application".into();
        synchronize_output_names(&mut project);
        assert_eq!(
            project.configurations[0].units[0].provider.settings["targets"][0]["outputName"],
            "Renamed application"
        );
        assert_eq!(
            project.configurations[1].units[0].provider.settings["targets"][0]["outputName"],
            "shipping-name"
        );
        project.configurations[0].units[0].provider.settings["targets"][0]["outputName"] =
            serde_json::Value::Null;
        synchronize_output_names(&mut project);
        assert!(
            project.configurations[0].units[0].provider.settings["targets"][0]["outputName"]
                .is_null()
        );
    }
}
