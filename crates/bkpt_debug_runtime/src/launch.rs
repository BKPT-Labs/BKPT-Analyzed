// SPDX-License-Identifier: GPL-3.0-or-later

use crate::config::Setup;
use bkpt_debug_model::config::{CoreRole, ImageConfig, ImageTarget, valid_id};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Debug,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

#[derive(Clone, Debug)]
pub struct LaunchImage {
    pub target: ImageTarget,
    pub path: PathBuf,
    pub source_path: PathBuf,
    pub core_label: String,
    pub image_label: String,
    pub security: Option<String>,
}

/// The host supplies build provenance. The debugger does not depend on a build
/// system, and retaining this owner pins the files used by an existing session.
pub trait ImageSet: Debug + Send + Sync {
    fn root(&self) -> &Path;
    fn label(&self) -> &str;
    fn configuration_id(&self) -> Option<&str> { None }
    fn images(&self) -> &[LaunchImage];
    fn verify(&self, cancelled: &AtomicBool) -> Result<(), String>;
    /// Pure lookup; no filesystem work on rendering paths.
    fn editor_path(&self, compiled: &Path) -> Option<PathBuf>;
    /// Pure lookup qualified by both core and image; reply reconciliation must
    /// not perform I/O.
    fn compiled_path(
        &self,
        target: &ImageTarget,
        original: &Path,
    ) -> Result<Option<PathBuf>, String>;
}

#[derive(Clone, Debug)]
pub struct LaunchArtifacts(Arc<dyn ImageSet>);

impl PartialEq for LaunchArtifacts {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Setup {
    /// Probe and programmer settings do not define a CPU. Check dependencies
    /// on the draft separately when replacing its firmware identifiers.
    pub fn has_draft_firmware(&self) -> bool {
        self.session.breakpoints.is_empty()
            && self.session.cores.len() == 1
            && self.session.cores == Self::draft(self.root.clone()).session.cores
            && self.local.cores.values().all(|binding| {
                binding.image_paths.is_empty() && binding.svd.is_none() && binding.extra.is_empty()
            })
    }
}

impl LaunchArtifacts {
    pub fn new(images: Arc<dyn ImageSet>) -> Result<Self, String> {
        if !images.root().is_absolute() || images.images().is_empty() || images.images().len() > 512
        {
            return Err("Prepared build needs a project root and 1..512 images".into());
        }
        let mut targets = BTreeSet::new();
        for image in images.images() {
            if !valid_id(&image.target.core_role.0)
                || !valid_id(&image.target.image_id.0)
                || !image.path.is_absolute()
                || !image.source_path.is_absolute()
                || !targets.insert(image.target.clone())
            {
                return Err(
                    "Prepared build contains an invalid or duplicate core/image mapping".into(),
                );
            }
            if image.security.as_deref().is_some_and(|security| {
                !matches!(security, "secure" | "non_secure" | "unspecified")
            }) {
                return Err(
                    "This debugger does not support the build image's security domain".into(),
                );
            }
        }
        Ok(Self(images))
    }

    pub fn source(&self) -> &dyn ImageSet {
        self.0.as_ref()
    }

    pub fn needs_draft_connection_choice(&self, setup: &Setup) -> bool {
        let images = self.source().images();
        setup.has_draft_firmware()
            && setup.local.cores.values().any(|binding| binding.endpoint.is_some() || binding.cpuid.is_some())
            && images.iter().any(|image| image.target.core_role != images[0].target.core_role)
    }

    pub fn follow_guidance(&self, setup: &Setup) -> String {
        if self.needs_draft_connection_choice(setup) {
            return "Multiple build CPUs could use the saved connection. Choose the CPU in Setup > Debug > CPUs & firmware before following this build.".into();
        }
        let targets = self.source().images().iter()
            .map(|image| format!("{}/{}", image.target.core_role.0, image.target.image_id.0))
            .collect::<Vec<_>>().join(", ");
        format!("Run bkpt_setup follow_build using the exact core_role and image_id from prepared_build. Available outputs: {targets}.")
    }

    /// Follow a different ID only when the button represents the untouched
    /// draft and there is exactly one possible output. Never match display names.
    pub fn follow_target<'a>(&'a self, setup: &Setup, requested: &ImageTarget) -> Option<&'a ImageTarget> {
        let images = self.source().images();
        if let Some(image) = images.iter().find(|image| &image.target == requested) {
            return Some(&image.target);
        }
        let [only] = images else { return None };
        (setup.has_draft_firmware()
            && setup.session.core(&requested.core_role).is_some_and(|core| core.primary_image == requested.image_id))
            .then_some(&only.target)
    }

    pub fn additional_images(&self, setup: &Setup) -> Vec<&LaunchImage> {
        self.0
            .images()
            .iter()
            .filter(|built| {
                setup
                    .session
                    .core(&built.target.core_role)
                    .is_none_or(|core| {
                        !core
                            .images
                            .iter()
                            .any(|image| image.id == built.target.image_id)
                    })
            })
            .collect()
    }

    /// Adding a build must not discard independently configured firmware or probe bindings.
    pub fn adopt(&self, setup: &Setup) -> Result<Setup, String> {
        self.adopt_with_reuse(setup, &BTreeMap::new())
    }

    pub fn adopt_with_reuse(
        &self,
        setup: &Setup,
        reuse: &BTreeMap<bkpt_debug_model::config::CoreRole, ImageTarget>,
    ) -> Result<Setup, String> {
        self.adopt_selection(setup, reuse, None)
    }

    pub fn follow_image(&self, setup: &Setup, target: &ImageTarget) -> Result<Setup, String> {
        if !self.source().images().iter().any(|built| &built.target == target) {
            return Err(format!("Build did not produce {}/{}", target.core_role.0, target.image_id.0));
        }
        self.adopt_selection(setup, &BTreeMap::new(), Some(target))
    }

    fn adopt_selection(
        &self,
        setup: &Setup,
        reuse: &BTreeMap<bkpt_debug_model::config::CoreRole, ImageTarget>,
        selected: Option<&ImageTarget>,
    ) -> Result<Setup, String> {
        use bkpt_debug_model::config::{CoreConfig, ImageConfig};
        self.check_project(&setup.root)?;
        let mut adopted = setup.clone();
        adopted.launch_artifacts = None;
        let mut destinations = BTreeSet::new();
        let draft = setup.has_draft_firmware();
        if draft {
            let previous = &setup.session.cores[0].role;
            if let Some(binding) = adopted.local.cores.remove(previous).filter(|b| b.endpoint.is_some() || b.cpuid.is_some()) {
                let role = if let Some(target) = reuse.get(previous) {
                    if !self.source().images().iter().any(|image| image.target == *target) {
                        return Err("Choose an existing build output for the connection".into());
                    }
                    &target.core_role
                } else if self.needs_draft_connection_choice(setup) {
                    return Err("Choose which build CPU should reuse the existing connection in CPUs & firmware.".into());
                } else {
                    &self.source().images()[0].target.core_role
                };
                adopted.local.cores.insert(role.clone(), binding);
            }
            adopted.session.cores.clear();
        }
        for (old_role, target) in reuse.iter().filter(|_| !draft) {
            if setup.session.core(&target.core_role).is_some()
                || !destinations.insert(target.core_role.clone())
                || !self.0.images().iter().any(|image| &image.target == target)
            {
                return Err(
                    "Choose a different new build core for each reused debug configuration".into(),
                );
            }
            let core = adopted
                .session
                .cores
                .iter_mut()
                .find(|core| &core.role == old_role)
                .ok_or("The existing debug core was removed")?;
            if core.images.len() != 1 {
                return Err("Reuse is available for single-image cores. Keep multi-image cores separate or edit their mappings under Configure.".into());
            }
            let old_image = core.images[0].id.clone();
            core.role = target.core_role.clone();
            core.primary_image = target.image_id.clone();
            core.images[0].id = target.image_id.clone();
            if core.label == old_role.0
                || Setup::draft(setup.root.clone())
                    .session
                    .core(old_role)
                    .is_some_and(|draft| draft.label == core.label)
            {
                core.extra
                    .insert("bkptBuildLabel".into(), core.label.clone().into());
            }
            if let Some(run_to) = &mut core.run_to {
                run_to.image_id = target.image_id.clone();
            }
            if let Some(mut binding) = adopted.local.cores.remove(old_role) {
                if let Some(path) = binding.image_paths.remove(&old_image) {
                    binding.image_paths.insert(target.image_id.clone(), path);
                }
                adopted
                    .local
                    .cores
                    .insert(target.core_role.clone(), binding);
            }
            for breakpoint in &mut adopted.session.breakpoints {
                for previous in &mut breakpoint.targets {
                    if &previous.core_role == old_role && previous.image_id == old_image {
                        *previous = target.clone();
                    }
                }
            }
        }
        for core in &mut adopted.session.cores {
            for image in &mut core.images {
                let present = self.0.images().iter().any(|built| {
                    built.target.core_role == core.role && built.target.image_id == image.id
                });
                if !present
                    && image
                        .extra
                        .get("bkptBuildManaged")
                        .and_then(serde_json::Value::as_bool)
                        != Some(true)
                {
                    image
                        .extra
                        .insert("bkptManualWithBuild".into(), true.into());
                }
            }
        }
        for built in self.0.images().iter().filter(|built| selected.is_none_or(|target| target == &built.target)) {
            let role = &built.target.core_role;
            if adopted.session.core(role).is_none() {
                adopted.session.cores.push(CoreConfig {
                    role: role.clone(),
                    label: built.core_label.clone(),
                    primary_image: built.target.image_id.clone(),
                    run_to: None,
                    images: vec![],
                    extra: Default::default(),
                });
            }
            let core = adopted
                .session
                .cores
                .iter_mut()
                .find(|core| &core.role == role)
                .ok_or("The build core is unavailable")?;
            if core.label == role.0
                || core.label == built.core_label
                || core
                    .extra
                    .get("bkptBuildLabel")
                    .and_then(serde_json::Value::as_str)
                    == Some(core.label.as_str())
            {
                core.label.clone_from(&built.core_label);
                core.extra
                    .insert("bkptBuildLabel".into(), built.core_label.clone().into());
            }
            // The actual machine path is stored locally. Project-relative paths remain portable.
            let relative = portable_source_path(&adopted.root, &built.source_path)
                .unwrap_or_else(|| format!("bkpt-build:{}/{}", role.0, built.target.image_id.0));
            if !core
                .images
                .iter()
                .any(|image| image.id == built.target.image_id)
            {
                core.images.push(ImageConfig {
                    id: built.target.image_id.clone(),
                    elf: relative.clone(),
                    extra: Default::default(),
                });
            }
            let image = core
                .images
                .iter_mut()
                .find(|image| image.id == built.target.image_id)
                .ok_or("The build image is unavailable")?;
            if selected.is_none() && image.extra.get("bkptManualWithBuild").and_then(serde_json::Value::as_bool) == Some(true) {
                continue;
            }
            if let (Some(previous), Some(next)) = (image.extra.get("security").and_then(serde_json::Value::as_str), built.security.as_deref()) {
                if previous != next { return Err(format!("Build and debug security domains differ for {} / {}", role.0, image.id.0)); }
            }
            image.elf = relative;
            image.extra.remove("bkptManualWithBuild");
            image.extra.insert("bkptBuildManaged".into(), true.into());
            let current_label = image.extra.get("label").and_then(serde_json::Value::as_str);
            if current_label.is_none()
                || current_label == Some(built.image_label.as_str())
                || current_label
                    == image
                        .extra
                        .get("bkptBuildLabel")
                        .and_then(serde_json::Value::as_str)
            {
                image
                    .extra
                    .insert("label".into(), built.image_label.clone().into());
                image
                    .extra
                    .insert("bkptBuildLabel".into(), built.image_label.clone().into());
            }
            if let Some(security) = &built.security {
                image
                    .extra
                    .insert("security".into(), security.clone().into());
            }
            adopted
                .local
                .cores
                .entry(role.clone())
                .or_default()
                .image_paths
                .insert(built.target.image_id.clone(), tool_path(&built.source_path));
        }
        // Reject a dangling command instead of keeping a phantom CPU or
        // silently changing which firmware a programmer would write.
        if draft || !reuse.is_empty() {
            for profile in crate::flash::profiles(setup)? {
                for reference in profile.image_references() {
                    let Some((role, id)) = reference.split_once('/') else { continue };
                    let exists = |config: &Setup| config.session.core(&role.into())
                        .is_some_and(|core| core.images.iter().any(|image| image.id.0 == id));
                    if exists(setup) && !exists(&adopted) {
                        return Err(format!(
                            "Flash command '{}' still uses {reference}. Edit or remove it in Setup > Tools > Flash commands before replacing this mapping. No firmware settings changed.",
                            profile.name,
                        ));
                    }
                }
            }
        }
        if selected.is_none() { self.apply(&adopted)?; } else { adopted.effective_config()?; }
        Ok(adopted)
    }

    pub(crate) fn check_project(&self, root: &Path) -> Result<(), String> {
        if !same_project_root(root, self.0.root()) {
            return Err("Prepared build belongs to a different project".into());
        }
        Ok(())
    }

    pub fn apply(&self, setup: &Setup) -> Result<Setup, String> {
        self.check_project(&setup.root)?;
        let mut launch = setup.clone();
        launch.launch_artifacts = Some(self.clone());
        launch.effective_config()?;
        Ok(launch)
    }

    pub fn selected_image(&self, role: &CoreRole, image: &ImageConfig) -> Result<Option<&LaunchImage>, String> {
        if manual_image(image) { return Ok(None); }
        let built = self.source().images().iter().find(|built| &built.target.core_role == role && built.target.image_id == image.id);
        if let Some(security) = built.and_then(|built| built.security.as_deref()) {
            if image.extra.get("security").and_then(serde_json::Value::as_str).is_some_and(|current| current != security) {
                return Err(format!("Build and debug security domains differ for {} / {}", role.0, image.id.0));
            }
        }
        Ok(built)
    }

    pub(crate) fn overlay(
        &self,
        config: &mut bkpt_debug_model::config::SessionConfig,
    ) -> Result<(), String> {
        for core in &mut config.cores {
            for image in &mut core.images {
                resolve_image(Some(self), &core.role, image)?;
            }
        }
        Ok(())
    }
}

fn manual_image(image: &ImageConfig) -> bool {
    image.extra.get("bkptManualWithBuild").and_then(serde_json::Value::as_bool) == Some(true)
}

pub fn follows_build(image: &ImageConfig) -> bool {
    image.extra.get("bkptBuildManaged").and_then(serde_json::Value::as_bool) == Some(true)
        && !manual_image(image)
}

/// Apply a prepared output to an already locally bound image. The caller must
/// retain the returned owner while the frozen ELF is in use.
pub(crate) fn resolve_image<'a>(
    offer: Option<&'a LaunchArtifacts>,
    role: &CoreRole,
    image: &mut ImageConfig,
) -> Result<Option<&'a LaunchArtifacts>, String> {
    if let Some(build) = offer {
        if let Some(built) = build.selected_image(role, image)? {
            if let Some(security) = &built.security {
                image.extra.insert("security".into(), security.clone().into());
            }
            image.elf = tool_path(&built.path);
            return Ok(Some(build));
        }
    }
    if follows_build(image) {
        return Err(format!("Build for debug to prepare {}/{}", role.0, image.id.0));
    }
    if offer.is_some() && !manual_image(image) {
        return Err(format!(
            "The build did not produce {}/{}. Choose a file for this image or include it in the build.",
            role.0, image.id.0
        ));
    }
    if image.elf.starts_with("bkpt-build:") {
        return Err(format!("Choose an ELF for {}/{}", role.0, image.id.0));
    }
    Ok(None)
}

fn portable_source_path(root: &Path, source: &Path) -> Option<String> {
    let root = PathBuf::from(tool_path(root));
    let source = PathBuf::from(tool_path(source));
    let root_parts: Vec<_> = root.components().collect();
    let source_parts: Vec<_> = source.components().collect();
    if source_parts.len() <= root_parts.len()
        || !root_parts.iter().zip(&source_parts).all(|(left, right)| {
            if cfg!(windows) {
                left.as_os_str().to_string_lossy().to_lowercase()
                    == right.as_os_str().to_string_lossy().to_lowercase()
            } else {
                left == right
            }
        })
    {
        return None;
    }
    Some(
        source_parts[root_parts.len()..]
            .iter()
            .collect::<PathBuf>()
            .to_string_lossy()
            .replace('\\', "/"),
    )
}

pub fn same_project_root(left: &Path, right: &Path) -> bool {
    crate::source_index::source_path(&tool_path(left)) == crate::source_index::source_path(&tool_path(right))
}

pub fn tool_path(path: &Path) -> String {
    let value = path.to_string_lossy();
    if let Some(unc) = value.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else {
        value.strip_prefix(r"\\?\").unwrap_or(&value).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bkpt_debug_model::config::CoreRole;

    #[derive(Debug)]
    struct Fake {
        root: PathBuf,
        images: Vec<LaunchImage>,
    }
    impl ImageSet for Fake {
        fn root(&self) -> &Path {
            &self.root
        }
        fn label(&self) -> &str {
            "Production"
        }
        fn images(&self) -> &[LaunchImage] {
            &self.images
        }
        fn verify(&self, _: &AtomicBool) -> Result<(), String> {
            Ok(())
        }
        fn editor_path(&self, _: &Path) -> Option<PathBuf> {
            None
        }
        fn compiled_path(&self, _: &ImageTarget, _: &Path) -> Result<Option<PathBuf>, String> {
            Ok(None)
        }
    }
    fn fake(setup: &Setup) -> Arc<Fake> {
        Arc::new(Fake {
            root: setup.root.clone(),
            images: setup
                .session
                .cores
                .iter()
                .flat_map(|core| {
                    core.images.iter().map(move |image| LaunchImage {
                        target: ImageTarget {
                            core_role: core.role.clone(),
                            image_id: image.id.clone(),
                        },
                        path: setup
                            .root
                            .with_file_name("launches")
                            .join(format!("{}-{}.elf", core.role.0, image.id.0)),
                        source_path: setup.root.join(&image.elf),
                        core_label: core.label.clone(),
                        image_label: image.id.0.clone(),
                        security: None,
                    })
                })
                .collect(),
        })
    }

    #[test]
    fn scan_and_follow_in_either_order_keep_one_project_cpu_and_its_real_image() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        let scan = crate::discovery::scan_fixture();
        setup.local.hardware.serial = scan.probe.serial.clone();
        let mut images = fake(&setup);
        let built = &mut Arc::get_mut(&mut images).unwrap().images[0];
        built.target = ImageTarget { core_role: "cpu".into(), image_id: "application".into() };
        built.core_label = "Flight controller".into();
        built.source_path = setup.root.join("build/example.elf");
        let target = built.target.clone();
        let artifacts = LaunchArtifacts::new(images).unwrap();
        // Both operation orders start from the same scan, including its timestamp.
        setup.remember_discovery(&scan).unwrap();
        let before = crate::configure_discovered(&setup, &scan).unwrap();
        let placeholder = ImageTarget { core_role: "application".into(), image_id: "app".into() };
        assert_eq!(artifacts.follow_target(&before, &placeholder), Some(&target));
        let followed = artifacts.follow_image(&before, &target).unwrap();
        let built_first = artifacts.follow_image(&setup, &target).unwrap();
        assert_eq!(crate::configure_discovered(&built_first, &scan).unwrap(), followed);
        assert_eq!(artifacts.adopt(&before).unwrap(), followed);
        assert_eq!(followed.session.cores.len(), 1);
        let core = followed.session.core(&target.core_role).unwrap();
        assert_eq!(core.label, "Flight controller");
        assert_eq!(core.images.len(), 1);
        assert_eq!(core.primary_image, target.image_id);
        let binding = &followed.local.cores[&core.role];
        assert_eq!(binding.endpoint.as_deref(), Some("ap0:0xe000e000"));
        assert_eq!(binding.cpuid, scan.attach_candidates[0].cpuid);
        assert!(binding.image_paths[&core.primary_image].ends_with("example.elf"));
        assert_eq!(artifacts.apply(&followed).unwrap().effective_config().unwrap().cores.len(), 1);
        let mut custom = before;
        custom.session.cores[0].label = core.label.clone();
        assert_eq!(artifacts.follow_target(&custom, &placeholder), None);
        assert_eq!(artifacts.adopt(&custom).unwrap().session.cores.len(), 2);
    }

    #[test]
    fn flash_commands_cannot_turn_the_draft_into_an_extra_cpu() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        setup.local.cores.entry("application".into()).or_default().endpoint = Some("default".into());
        let mut images = fake(&setup);
        let target = ImageTarget { core_role: "cpu".into(), image_id: "application".into() };
        Arc::get_mut(&mut images).unwrap().images[0].target = target.clone();
        let build = LaunchArtifacts::new(images).unwrap();
        let command = |argument| serde_json::json!([{
            "name":"Application", "executable":"programmer", "arguments":[argument]
        }]);
        for arg in ["${probeSerial}", "${image:cpu/application}"] {
            setup.local.extra.insert("flashProfiles".into(), command(arg));
            let followed = build.follow_image(&setup, &target).unwrap();
            assert_eq!(followed.session.cores.len(), 1);
            assert_eq!(followed.local.cores[&target.core_role].endpoint.as_deref(), Some("default"));
            assert_eq!(followed.local.extra, setup.local.extra);
            assert_eq!(build.adopt(&setup).unwrap(), followed);
        }
        setup.local.extra.insert("flashProfiles".into(), command("${image:application/app}"));
        let error = build.follow_image(&setup, &target).unwrap_err();
        assert!(error.contains("Application") && error.contains("application/app"), "{error}");
        assert!(build.adopt(&setup).is_err());
    }

    #[test]
    fn dual_core_firmware_preserves_routes_and_rejects_ambiguous_reuse() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        setup.local.extra.insert("flashProfiles".into(), serde_json::json!([
            {"name":"Both", "executable":"recorder", "arguments":["${image:beta/app}", "${image:alpha/app}"]}
        ]));
        let image = |id: &str| {
            let mut image = fake(&setup).images[0].clone();
            image.target.core_role = id.into();
            image.core_label = "Identical CPU".into();
            image.source_path = setup.root.join(format!("{id}.elf"));
            image.path = image.source_path.clone();
            image
        };
        let alpha = image("alpha");
        let beta = image("beta");
        let build = LaunchArtifacts::new(Arc::new(Fake { root: setup.root.clone(), images: vec![beta.clone(), alpha.clone()] })).unwrap();
        let previous = setup.session.cores[0].role.clone();
        let binding = setup.local.cores.entry(previous.clone()).or_default();
        binding.endpoint = Some("ap3".into());
        binding.cpuid = Some(0x410fc241);
        assert!(build.follow_image(&setup, &beta.target).is_err());
        assert!(build.adopt(&setup).is_err());
        let mut mapped = build.adopt_with_reuse(&setup, &[(previous, alpha.target.clone())].into()).unwrap();
        let other = mapped.local.cores.get_mut(&beta.target.core_role).unwrap();
        other.endpoint = Some("ap1".into());
        other.cpuid = Some(0x410fc241);
        mapped.local.hardware.serial = "fixture".into();
        mapped.session.cores.reverse();
        mapped.session.cores[0].label = "New first".into();
        mapped.session.cores[1].label = "New second".into();
        let followed = build.follow_image(&mapped, &beta.target).unwrap();
        assert_eq!(followed, mapped);
        let profile = crate::flash::profiles(&followed).unwrap().remove(0);
        let plan = profile.plan(&followed, Some(&build)).unwrap();
        for (i, (expected, endpoint)) in [(&beta, "ap1"), (&alpha, "ap3")].into_iter().enumerate() {
            assert_eq!(plan.images[i].target, expected.target);
            assert_eq!(plan.images[i].path, expected.path);
            assert_eq!(followed.local.cores[&expected.target.core_role].endpoint.as_deref(), Some(endpoint));
        }
    }

    #[test]
    fn a_draft_connection_requires_a_choice_between_real_build_roles() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        setup.local.cores.entry("application".into()).or_default().endpoint = Some("ap3".into());
        let mut images = fake(&setup);
        let first = images.images[0].clone();
        let mut other = first.clone();
        other.target.core_role = "peer".into();
        Arc::get_mut(&mut images).unwrap().images.insert(0, other.clone());
        let artifacts = LaunchArtifacts::new(images).unwrap();
        assert!(artifacts.adopt(&setup).is_err());
        for image in [first, other] {
            let reuse = [(CoreRole::from("application"), image.target.clone())].into();
            let adopted = artifacts.adopt_with_reuse(&setup, &reuse).unwrap();
            assert_eq!(adopted.session.cores.len(), 2);
            assert_eq!(adopted.local.cores[&image.target.core_role].endpoint.as_deref(), Some("ap3"));
            assert_eq!(adopted.local.cores.values().filter(|binding| binding.endpoint.is_some()).count(), 1);
        }
    }

    #[test]
    fn adoption_keeps_user_choices_and_persists_original_outputs() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        setup.session.cores[0].label = "My controller".into();
        setup
            .local
            .cores
            .entry("application".into())
            .or_default()
            .endpoint = Some("chosen-endpoint".into());
        let mut images = fake(&setup);
        let mut peer = images.images[0].clone();
        peer.target.core_role = "peer".into();
        peer.core_label = "My radio".into();
        peer.image_label = "Radio firmware".into();
        peer.source_path = setup.root.join("build/Radio firmware/radio.elf");
        Arc::get_mut(&mut images).unwrap().images.push(peer);
        let artifacts = LaunchArtifacts::new(images).unwrap();
        assert_eq!(artifacts.additional_images(&setup).len(), 1);
        let adopted = artifacts.adopt(&setup).unwrap();
        assert!(adopted.launch_artifacts.is_none());
        assert_eq!(adopted.session.cores.len(), 2);
        assert_eq!(
            adopted.session.core(&"peer".into()).unwrap().label,
            "My radio"
        );
        assert_eq!(
            adopted.local.cores[&"application".into()]
                .endpoint
                .as_deref(),
            Some("chosen-endpoint")
        );
        assert!(
            adopted.local.cores[&"peer".into()].image_paths[&"app".into()]
                .contains("Radio firmware")
        );
        let restored: crate::config::LocalBindings =
            serde_json::from_str(&serde_json::to_string(&adopted.local).unwrap()).unwrap();
        assert_eq!(restored, adopted.local);
        assert!(
            !adopted.effective_config().unwrap().cores[1].images[0]
                .elf
                .contains("launches")
        );
        assert_eq!(artifacts.adopt(&adopted).unwrap(), adopted);
    }

    #[test]
    fn adoption_keeps_manual_firmware_and_only_removes_pristine_placeholder() {
        let setup = Setup::draft(std::env::temp_dir().join("project"));
        let mut images = fake(&setup);
        Arc::get_mut(&mut images).unwrap().images[0]
            .target
            .core_role = "peer".into();
        let artifacts = LaunchArtifacts::new(images).unwrap();
        let adopted = artifacts.adopt(&setup).unwrap();
        assert_eq!(adopted.session.cores.len(), 1);
        assert_eq!(adopted.session.cores[0].role.0, "peer");
        let mut customized = setup.clone();
        customized.session.cores[0].label = "Bootloader".into();
        let adopted = artifacts.adopt(&customized).unwrap();
        assert_eq!(adopted.session.cores.len(), 2);
        assert_eq!(adopted.session.cores[0].label, "Bootloader");
        assert!(artifacts.apply(&adopted).is_ok());
        assert!(
            artifacts
                .apply(&adopted)
                .unwrap()
                .for_core(Some(&"peer".into()))
                .is_ok()
        );
    }

    #[test]
    fn reuse_moves_existing_core_bindings_and_keeps_manual_selections() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        setup.session.cores[0].label = "Existing debug title".into();
        setup
            .local
            .cores
            .entry("application".into())
            .or_default()
            .endpoint = Some("mapped-port".into());
        setup
            .local
            .cores
            .get_mut(&"application".into())
            .unwrap()
            .svd = Some("local-device.svd".into());
        let mut images = fake(&setup);
        let built = &mut Arc::get_mut(&mut images).unwrap().images[0];
        built.target = ImageTarget {
            core_role: "controller".into(),
            image_id: "firmware".into(),
        };
        built.core_label = "Main controller".into();
        built.image_label = "Control application".into();
        let target = built.target.clone();
        let artifacts = LaunchArtifacts::new(images).unwrap();
        let mut adopted = artifacts
            .adopt_with_reuse(&setup, &[("application".into(), target)].into())
            .unwrap();
        assert_eq!(adopted.session.cores.len(), 1);
        assert_eq!(adopted.session.cores[0].label, "Existing debug title");
        assert_eq!(
            adopted.local.cores[&"controller".into()]
                .endpoint
                .as_deref(),
            Some("mapped-port")
        );
        assert_eq!(
            adopted.local.cores[&"controller".into()].svd.as_deref(),
            Some("local-device.svd")
        );
        assert!(!adopted.local.cores.contains_key(&"application".into()));
        adopted.session.cores[0].label = "My custom debug name".into();
        adopted.session.cores[0].images[0]
            .extra
            .insert("label".into(), "My symbols".into());
        let mut adopted = artifacts.adopt(&adopted).unwrap();
        assert_eq!(adopted.session.cores[0].label, "My custom debug name");
        assert_eq!(
            adopted.session.cores[0].images[0].extra["label"],
            "My symbols"
        );
        adopted.session.cores[0].images[0]
            .extra
            .insert("bkptManualWithBuild".into(), true.into());
        adopted
            .local
            .cores
            .get_mut(&"controller".into())
            .unwrap()
            .image_paths
            .insert("firmware".into(), "my-chosen.elf".into());
        assert_eq!(
            artifacts
                .apply(&adopted)
                .unwrap()
                .effective_config()
                .unwrap()
                .cores[0]
                .images[0]
                .elf,
            "my-chosen.elf"
        );
    }

    #[test]
    fn external_build_outputs_require_a_binding_on_each_machine() {
        let setup = Setup::draft(std::env::temp_dir().join("project"));
        let mut images = fake(&setup);
        let built = &mut Arc::get_mut(&mut images).unwrap().images[0];
        built.target.core_role = "controller".into();
        built.source_path = setup.root.with_file_name("outputs").join("controller.elf");
        let artifacts = LaunchArtifacts::new(images).unwrap();
        let mut adopted = artifacts.adopt(&setup).unwrap();
        assert!(
            adopted.session.cores[0].images[0]
                .elf
                .starts_with("bkpt-build:")
        );
        assert!(adopted.effective_config().is_ok());
        adopted.local.cores.clear();
        assert!(adopted.effective_config().is_ok());
        assert!(
            adopted
                .open_config(crate::SessionMode::Start)
                .unwrap_err()
                .contains("Build")
        );
        assert!(artifacts.apply(&adopted).is_ok());
        let mut bound = Setup::draft(setup.root.clone()).session.cores.remove(0);
        bound.role = "bound".into();
        adopted.session.cores.push(bound);
        let selected = adopted.for_core(Some(&"bound".into())).unwrap();
        assert_eq!(selected.effective_config().unwrap().cores.len(), 1);
        assert!(
            !selected.effective_config().unwrap().cores[0].images[0]
                .elf
                .starts_with("bkpt-build:")
        );
    }

    #[test]
    fn following_one_image_preserves_the_peer_and_bootloader() {
        let mut setup = Setup::draft(std::env::temp_dir().join("flash-contract"));
        let mut peer = setup.session.cores[0].clone();
        peer.role = "radio".into();
        let mut boot = setup.session.cores[0].images[0].clone();
        boot.id = "boot".into();
        setup.session.cores[0].images.push(boot);
        setup.session.cores.push(peer);
        let images = LaunchArtifacts::new(fake(&setup)).unwrap();
        let mut setup = images.adopt(&setup).unwrap();
        for core in &mut setup.session.cores {
            for image in &mut core.images {
                image.extra.remove("bkptBuildManaged");
                image.extra.insert("bkptManualWithBuild".into(), true.into());
                setup.local.cores.get_mut(&core.role).unwrap().image_paths
                    .insert(image.id.clone(), format!("alternate/{}/{}.elf", core.role.0, image.id.0));
            }
        }
        let target = ImageTarget { core_role: "application".into(), image_id: "app".into() };
        let changed = images.follow_image(&setup, &target).unwrap();
        assert_eq!(changed.session.cores[1], setup.session.cores[1]);
        assert_eq!(changed.session.cores[0].images[1], setup.session.cores[0].images[1]);
        let effective = images.apply(&changed).unwrap().effective_config().unwrap();
        assert_eq!(effective.cores[0].images[0].elf, tool_path(&images.source().images()[0].path));
        assert_eq!(effective.cores[0].images[1].elf, "alternate/application/boot.elf");
        assert_eq!(effective.cores[1].images[0].elf, "alternate/radio/app.elf");
        let imported = images.adopt(&changed).unwrap();
        assert_eq!(images.apply(&imported).unwrap().effective_config().unwrap(), effective);
        let mut setup = changed;
        setup.local.hardware.serial = "fixture".into();
        let profile = crate::flash::FlashProfile { name: "boot and both applications".into(), probe: None, executable: "record".into(),
            arguments: ["${image:application/boot}", "${image:radio/app}", "${image:application/app}"].map(String::from).to_vec() };
        let plan = profile.plan(&setup, Some(&images)).unwrap();
        assert_eq!(plan.arguments, [setup.root.join("alternate").join("application").join("boot.elf"), setup.root.join("alternate").join("radio").join("app.elf"), images.source().images()[0].path.clone()].map(|p| p.to_string_lossy().into_owned()));
        assert_eq!(plan.images[2].target, target);
        assert!(profile.plan(&setup, None).is_err());
        let mut single = profile;
        single.arguments.truncate(1);
        assert!(single.plan(&setup, None).unwrap().build.is_none());
        setup.local.hardware.probe_kind = "simulator".into();
        assert!(single.plan(&setup, Some(&images)).is_err());
    }

    #[test]
    fn project_images_resolve_identically_for_debug_and_ordered_flash() -> Result<(), String> {
        let mut setup = Setup::draft(std::env::temp_dir().join("project-images"));
        setup.local.hardware.serial = "fixture".into();
        let mut peer = setup.session.cores[0].clone();
        peer.role = "peer".into();
        let mut boot = peer.images[0].clone();
        boot.id = "boot".into();
        setup.session.cores[0].images.push(boot);
        setup.session.cores.push(peer);
        let mut outputs = fake(&setup);
        let prepared = Arc::get_mut(&mut outputs).ok_or("Shared fixture")?;
        prepared.images[0].security = Some("non_secure".into());
        prepared.images[1].security = Some("secure".into());
        let artifacts = LaunchArtifacts::new(outputs)?;
        for core in &mut setup.session.cores {
            for image in &mut core.images {
                image.elf = format!("bkpt-build:{}/{}", core.role.0, image.id.0);
                image.extra.insert("bkptBuildManaged".into(), true.into());
            }
        }
        let peer = &mut setup.session.cores[1];
        peer.images[0].extra.insert("bkptManualWithBuild".into(), true.into());
        setup.local.cores.entry(peer.role.clone()).or_default()
            .image_paths.insert("app".into(), "manual.elf".into());
        setup.session.cores.reverse();
        let mut command = crate::flash::FlashProfile {
            name: "Program".into(),
            executable: "record".into(),
            arguments: [
                "${image:application/boot}", "${image:peer/app}",
                "${image:application/app}", "${image:application/boot}",
            ].map(String::from).to_vec(),
            probe: None,
        };
        assert!(command.plan(&setup, None).is_err());
        let mut launched = artifacts.apply(&setup)?;
        let effective = launched.effective_config()?;
        let plan = command.plan(&setup, Some(&artifacts))?;
        assert_eq!(plan, command.plan(&launched, None)?);
        let frozen = setup.root.with_file_name("launches");
        let app = frozen.join("application-app.elf");
        let boot = frozen.join("application-boot.elf");
        let manual = setup.root.join("manual.elf");
        assert_eq!(plan.arguments, [tool_path(&boot), tool_path(&manual), tool_path(&app), tool_path(&boot)]);
        assert_eq!(plan.images.len(), 3);
        assert_eq!(plan.images[0].security.as_deref(), Some("secure"));
        assert_eq!(plan.images[2].security.as_deref(), Some("non_secure"));
        for flashed in &plan.images {
            let core = effective.core(&flashed.target.core_role).ok_or("Missing debug core")?;
            let image = core.images.iter().find(|image| image.id == flashed.target.image_id)
                .ok_or("Missing debug image")?;
            assert_eq!(setup.path(&image.elf), flashed.path);
            assert_eq!(image.extra.get("security").and_then(|value| value.as_str()), flashed.security.as_deref());
        }

        launched.session.cores[1].images[0].extra.insert("security".into(), "secure".into());
        assert!(launched.effective_config().is_err());
        assert!(command.plan(&launched, None).is_err());
        command.arguments.truncate(2);
        let subset = command.plan(&launched, None)?;
        assert_eq!(subset.arguments, [tool_path(&boot), tool_path(&manual)]);
        assert_eq!(subset.build.as_ref(), Some(&artifacts));
        Ok(())
    }

    #[test]
    fn following_application_keeps_legacy_bootloader_outside_the_build() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        let artifacts = LaunchArtifacts::new(fake(&setup)).unwrap();
        let mut boot = setup.session.cores[0].images[0].clone();
        boot.id = "boot".into();
        boot.elf = "manual/boot.elf".into();
        setup.session.cores[0].images.push(boot);
        assert!(artifacts.apply(&setup).is_err());
        let core = &setup.session.cores[0];
        assert!(artifacts.selected_image(&core.role, &core.images[0]).unwrap().is_some());
        assert!(artifacts.selected_image(&core.role, &core.images[1]).unwrap().is_none());
        let adopted = artifacts.follow_image(&setup, &artifacts.source().images()[0].target).unwrap();
        let launch = artifacts.apply(&adopted).unwrap().effective_config().unwrap();
        assert_eq!(launch.cores[0].images[1].elf, "manual/boot.elf");
        assert_eq!(launch.cores[0].primary_image.0, "app");
    }

    #[cfg(windows)]
    #[test]
    fn portable_outputs_normalize_canonical_windows_paths() {
        assert_eq!(
            portable_source_path(
                Path::new(r"\\?\D:\Projects\App"),
                Path::new(r"d:\projects\app\build\Application.elf")
            )
            .as_deref(),
            Some("build/Application.elf")
        );
        assert_eq!(
            portable_source_path(
                Path::new(r"\\?\UNC\server\share\app"),
                Path::new(r"\\server\share\app\build\app.elf")
            )
            .as_deref(),
            Some("build/app.elf")
        );
        assert!(
            portable_source_path(
                Path::new(r"D:\Projects\App"),
                Path::new(r"C:\Outputs\app.elf")
            )
            .is_none()
        );
    }

    #[test]
    fn applying_launch_is_unsaved_and_keeps_machine_and_session_choices() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        let role = CoreRole("application".into());
        setup.local.hardware.serial = "chosen-probe".into();
        setup.local.cores.entry(role.clone()).or_default().endpoint =
            Some("chosen-endpoint".into());
        setup.local.cores.get_mut(&role).unwrap().svd = Some("device.svd".into());
        let original = setup.clone();
        let artifacts = LaunchArtifacts::new(fake(&setup)).unwrap();
        let launch = artifacts.apply(&setup).unwrap();
        assert_eq!(setup, original);
        assert_eq!(launch.session, original.session);
        assert_eq!(launch.local.hardware, original.local.hardware);
        assert_eq!(
            launch.local.cores[&role].endpoint,
            original.local.cores[&role].endpoint
        );
        assert_eq!(
            launch.local.cores[&role].svd,
            original.local.cores[&role].svd
        );
        assert_eq!(launch.local, original.local);
        assert!(
            launch.effective_config().unwrap().cores[0].images[0]
                .elf
                .contains("launches")
        );
        let mut reconstructed = launch.clone();
        reconstructed.launch_artifacts = None;
        assert_eq!(reconstructed, original);
        assert_eq!(launch.launch_artifacts.as_ref(), Some(&artifacts));
        assert!(setup.launch_artifacts.is_none());
    }

    #[test]
    fn single_core_projection_pins_overlay_and_replay_drops_it() {
        let mut setup = Setup::draft(std::env::temp_dir().join("project"));
        let mut peer = setup.session.cores[0].clone();
        peer.role = "peer".into();
        setup.session.cores.push(peer);
        let artifacts = LaunchArtifacts::new(fake(&setup)).unwrap();
        let launch = artifacts.apply(&setup).unwrap();
        let single = launch.for_core(Some(&"peer".into())).unwrap();
        assert_eq!(single.session.cores.len(), 1);
        assert_eq!(single.effective_config().unwrap().cores[0].role.0, "peer");
        assert_eq!(single.launch_artifacts.as_ref(), Some(&artifacts));
        let playback: crate::recordings::Playback = serde_json::from_value(serde_json::json!({
            "schema_version":1,"recording":{"recording_id":"recording","format":"bkpt-session-v1","metadata":{},"finalized":true,"complete":true,"committed_seq":0,"dropped_at_finalize":0,"error":null},
            "cursor_ns":"0","cursor_seq":0,"cores":[],"halted":[],"observations":[],"samples":[],"warnings":[]
        })).unwrap();
        let replay = crate::replay::setup(&playback, Some(&launch));
        assert!(replay.launch_artifacts.is_none());
        assert_eq!(replay, setup);
    }

    #[test]
    fn exact_roles_and_security_are_required_and_tool_paths_preserve_unc() {
        let setup = Setup::draft(std::env::temp_dir().join("project"));
        let mut images = fake(&setup);
        Arc::get_mut(&mut images).unwrap().images[0]
            .target
            .core_role = "other".into();
        assert!(LaunchArtifacts::new(images).unwrap().apply(&setup).is_err());
        let mut images = fake(&setup);
        Arc::get_mut(&mut images).unwrap().images[0].security = Some("secure".into());
        let artifacts = LaunchArtifacts::new(images).unwrap();
        let mut different = setup.clone();
        different.session.cores[0].images[0]
            .extra
            .insert("security".into(), serde_json::json!("non_secure"));
        assert!(artifacts.apply(&different).is_err());
        assert_eq!(
            tool_path(Path::new(r"\\?\C:\cache\image.elf")),
            r"C:\cache\image.elf"
        );
        assert_eq!(
            tool_path(Path::new(r"\\?\UNC\server\share\image.elf")),
            r"\\server\share\image.elf"
        );
    }
}
