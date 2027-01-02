// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{config::Setup, launch::{LaunchArtifacts, resolve_image}};
use bkpt_debug_model::config::ImageTarget;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs::File, path::{Path, PathBuf}, sync::atomic::AtomicBool};

const PROBE_SERIAL: &str = "${probeSerial}";
const IMAGE: &str = "${image:";

enum Piece<'a> {
    Text(&'a str),
    ProbeSerial,
    Image { reference: &'a str, core: &'a str, image: &'a str },
}

/// Programmers expect a serial or a file also inside an argument, as in `sn=SERIAL`.
fn pieces(argument: &str) -> Result<Vec<Piece<'_>>, String> {
    let mut pieces = Vec::new();
    let mut rest = argument;
    while let Some(start) = [PROBE_SERIAL, IMAGE].iter().filter_map(|mark| rest.find(mark)).min() {
        let (text, placeholder) = rest.split_at(start);
        if !text.is_empty() {
            pieces.push(Piece::Text(text));
        }
        if let Some(after) = placeholder.strip_prefix(PROBE_SERIAL) {
            pieces.push(Piece::ProbeSerial);
            rest = after;
            continue;
        }
        let (reference, after) = placeholder
            .strip_prefix(IMAGE)
            .and_then(|placeholder| placeholder.split_once('}'))
            .ok_or("Write an image placeholder as ${image:CORE/IMAGE}")?;
        let (core, image) = reference
            .split_once('/')
            .filter(|(core, image)| {
                bkpt_debug_model::config::valid_id(core) && bkpt_debug_model::config::valid_id(image)
            })
            .ok_or("Write an image placeholder as ${image:CORE/IMAGE}")?;
        pieces.push(Piece::Image { reference, core, image });
        rest = after;
    }
    if !rest.is_empty() {
        pieces.push(Piece::Text(rest));
    }
    Ok(pieces)
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlashProfile {
    pub name: String,
    pub executable: String,
    pub arguments: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe: Option<FlashProbe>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlashProbe {
    pub kind: String,
    pub serial: String,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FlashImage {
    #[serde(flatten)]
    pub target: ImageTarget,
    pub path: PathBuf,
    pub security: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FlashPlan {
    pub profile: FlashProfile,
    pub root: PathBuf,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
    pub images: Vec<FlashImage>,
    pub kind: String,
    pub serial: String,
    pub build: Option<LaunchArtifacts>,
    /// A different target behind the same adapter requires a fresh review.
    pub target_key: [u8; 32],
}

pub fn profiles(setup: &Setup) -> Result<Vec<FlashProfile>, String> {
    let Some(value) = setup.local.extra.get("flashProfiles") else {
        return Ok(Vec::new());
    };
    let profiles: Vec<FlashProfile> = serde_json::from_value(value.clone())
        .map_err(|error| format!("Invalid flash profiles: {error}"))?;
    let mut names = BTreeSet::new();
    if profiles
        .iter()
        .any(|profile| !names.insert(profile.name.as_str()))
    {
        return Err("Flash commands need unique names in the project settings".into());
    }
    Ok(profiles)
}

/// Chooses the flash command an unattended caller may run: the named one, or
/// the only one configured. It never guesses between several.
pub fn select_profile(
    profiles: Vec<FlashProfile>,
    requested: Option<&str>,
) -> Result<FlashProfile, String> {
    let names = || {
        profiles
            .iter()
            .map(|profile| profile.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if profiles.is_empty() {
        return Err("Nothing is configured to flash. Add a flash command in Setup under Firmware & flash settings".into());
    }
    match requested {
        Some(name) => profiles
            .iter()
            .find(|profile| profile.name == name)
            .cloned()
            .ok_or_else(|| format!("No flash command is named '{name}'. Configured: {}", names())),
        None if profiles.len() > 1 => Err(format!(
            "Several flash commands are configured ({}). Name one with profile",
            names()
        )),
        None => profiles
            .into_iter()
            .next()
            .ok_or_else(|| "Nothing is configured to flash".to_owned()),
    }
}

impl FlashProfile {
    pub fn image_references(&self) -> impl Iterator<Item = &str> {
        self.arguments.iter().filter_map(|argument| pieces(argument).ok()).flatten().filter_map(|piece| match piece {
            Piece::Image { reference, .. } => Some(reference),
            Piece::Text(_) | Piece::ProbeSerial => None,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.name.trim().is_empty() || self.executable.trim().is_empty() {
            return Err("Enter a flash profile name and executable".into());
        }
        if let Some(probe) = &self.probe {
            if probe.kind.trim().is_empty()
                || probe.serial.trim().is_empty()
                || probe.serial.trim().eq_ignore_ascii_case("auto")
            {
                return Err("Enter a probe type and an explicit serial, or leave both empty to use Debug setup".into());
            }
        }
        for arg in &self.arguments {
            if arg.contains(char::from(0)) {
                return Err("Command arguments cannot contain NUL".into());
            }
            pieces(arg)?;
        }
        if self.arguments.len() > 4096 {
            return Err("Too many command arguments".into());
        }
        Ok(())
    }

    pub fn plan(
        &self,
        setup: &Setup,
        offer: Option<&LaunchArtifacts>,
    ) -> Result<FlashPlan, String> {
        self.validate()?;
        let offer = offer.or(setup.launch_artifacts.as_ref());
        if let Some(build) = offer {
            build.check_project(&setup.root)?;
        }
        if setup.uses_simulator() {
            return Err("Flashing is unavailable for simulators".into());
        }
        let hardware = &setup.local.hardware;
        let (kind, serial) = self
            .probe
            .as_ref()
            .map(|probe| (&probe.kind, &probe.serial))
            .unwrap_or((&hardware.probe_kind, &hardware.serial));
        if serial.trim().is_empty() || serial.trim().eq_ignore_ascii_case("auto") {
            return Err(
                "Enter a probe serial in the flash command or select one in Debug setup".into(),
            );
        }
        use sha2::{Digest, Sha256};
        let endpoints: Vec<_> = setup.local.cores.iter()
            .filter(|(_, core)| core.endpoint.is_some() || core.cpuid.is_some())
            .map(|(role, core)| (role, &core.endpoint, core.cpuid))
            .collect();
        let target = serde_json::to_vec(&(&hardware.architecture, &hardware.board, endpoints))
            .map_err(|error| error.to_string())?;
        let mut plan = FlashPlan {
            target_key: Sha256::digest(target).into(),
            profile: self.clone(),
            root: setup.root.clone(),
            executable: if is_bare_name(&self.executable) { PathBuf::from(&self.executable) } else { setup.path(&self.executable) },
            kind: kind.clone(),
            serial: serial.clone(),
            arguments: Vec::new(),
            images: Vec::new(),
            build: None,
        };
        let mut effective = setup.bound_config()?;
        let mut seen = BTreeSet::new();
        for argument in &self.arguments {
            let mut resolved = String::new();
            for piece in pieces(argument)? {
                let (reference, role, id) = match piece {
                    Piece::Text(text) => {
                        resolved.push_str(text);
                        continue;
                    }
                    Piece::ProbeSerial => {
                        resolved.push_str(serial);
                        continue;
                    }
                    Piece::Image { reference, core, image } => (reference, core, image),
                };
                let core = effective
                    .cores
                    .iter_mut()
                    .find(|core| core.role.0 == role)
                    .ok_or_else(|| format!("Unknown flash core {role}"))?;
                let image = core
                    .images
                    .iter_mut()
                    .find(|image| image.id.0 == id)
                    .ok_or_else(|| format!("Unknown flash image {reference}"))?;
                let target = ImageTarget {
                    core_role: core.role.clone(),
                    image_id: image.id.clone(),
                };
                let first = seen.insert(target.clone());
                if first {
                    if let Some(build) = resolve_image(offer, &core.role, image)? {
                        plan.build = Some(build.clone());
                    }
                }
                let path: PathBuf = setup.path(&image.elf).components().collect();
                if first {
                    plan.images.push(FlashImage {
                        target,
                        path: path.clone(),
                        security: image.extra.get("security").and_then(|value| value.as_str()).map(str::to_owned),
                    });
                }
                resolved.push_str(&path.to_string_lossy());
            }
            plan.arguments.push(resolved);
        }
        effective.validate()?;
        Ok(plan)
    }
}

fn is_bare_name(executable: &str) -> bool {
    Path::new(executable).components().count() == 1
}

impl FlashPlan {
    /// The program to start. A bare name is a file in the project folder or, like in a
    /// terminal, a program on the PATH. This reads the disk: call it off the UI thread.
    pub fn program(&self) -> Result<PathBuf, String> {
        let path = self.root.join(&self.executable);
        let name = self.executable.to_string_lossy();
        if path.is_file() || !is_bare_name(&name) {
            return Ok(path);
        }
        crate::config::find_executable(&name, &self.root).map_err(|_| {
            format!("{name} is neither in the project folder nor on the PATH. Enter its full path in Setup > Tools > Flash commands.")
        })
    }

    /// Local confirmation applies to this recipe and target. Prepared copies can
    /// move between builds, so identify those images by their source artifacts.
    pub fn confirmation_key(&self) -> Option<String> {
        use sha2::{Digest, Sha256};
        let mut images = self.images.clone();
        if let Some(build) = &self.build {
            for image in &mut images {
                if let Some(built) = build.source().images().iter()
                    .find(|item| item.target == image.target && item.path == image.path)
                {
                    image.path = built.source_path.clone();
                }
            }
        }
        let bytes = serde_json::to_vec(&(
            &self.root, &self.profile, &self.executable, &self.kind, &self.serial, self.target_key, images,
            self.build.as_ref().map(|build| build.source().configuration_id()),
        )).ok()?;
        Some(format!("{:x}", Sha256::digest(bytes)))
    }

    pub fn verify(&self, cancelled: &AtomicBool) -> Result<(), String> {
        if let Some(build) = &self.build {
            build.source().verify(cancelled)?;
        }
        for image in &self.images {
            if !image.path.is_file() {
                return Err(format!(
                    "Missing ELF for {}/{}: {}",
                    image.target.core_role.0,
                    image.target.image_id.0,
                    image.path.display()
                ));
            }
        }
        Ok(())
    }
}

// Studio's debug sessions share the read side. A standalone programmer takes
// the write side for its entire process tree. OS locks release on process exit.
pub fn canonical_probe_serial<'a>(requested:&str, serials:impl IntoIterator<Item=&'a str>) -> Result<String,String> {
    let ids:std::collections::BTreeSet<_>=serials.into_iter().filter(|s|!s.trim().is_empty()).collect();
    let key=requested.trim().to_ascii_lowercase();
    if let Some(id)=ids.iter().find(|id|id.eq_ignore_ascii_case(&key)) {return Ok((*id).to_owned());}
    let mut matches=ids.iter().filter(|id|{
        let id=id.to_ascii_lowercase();
        key=="auto" || (!key.is_empty() && (id.ends_with(&key) || id.trim_start_matches('0')==key.trim_start_matches('0')))
    });
    match (matches.next(),matches.next()) {
        (Some(id),None)=>Ok((*id).to_owned()),
        _=>Err(format!("Select the full serial of one connected probe for {requested}")),
    }
}

pub fn reserve_probe(kind: &str, serial: &str, programming: bool) -> Result<File, String> {
    use sha2::{Digest, Sha256};
    if kind.trim().is_empty() || serial.trim().is_empty() {
        return Err("Select a probe serial before flashing".into());
    }
    let directory = dirs::cache_dir()
        .ok_or("Cannot locate the user cache for the probe reservation")?
        .join("BKPT-Studio-Zed")
        .join("probe-locks");
    std::fs::create_dir_all(&directory).map_err(|e| e.to_string())?;
    // Standalone tools let the user name their adapter. A spelling such as
    // "ST-Link" must contend with the debug adapter's "stlink" for this serial.
    let name = format!(
        "{:x}.lock",
        Sha256::digest(serial.trim().to_ascii_lowercase().as_bytes())
    );
    let file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join(name))
        .map_err(|e| e.to_string())?;
    if programming {
        file.try_lock()
    } else {
        file.try_lock_shared()
    }
    .map_err(|error| format!("Probe {kind} {serial} is unavailable: {error}"))?;
    Ok(file)
}

fn reservation_family(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "st-link" => "stlink".to_owned(),
        "j-link" => "jlink".to_owned(),
        family => family.to_owned(),
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub enum ProbeClient { Debug, Flash, ViewAlyzer }

/// Debuggers may name an adapter by suffix or by "auto". Captures know the
/// full enumerated serial. Shared marker locks admit multiple readers of each
/// kind while excluding the other kind for every spelling of this probe.
/// The admission lock covers only this transaction, never the capture.
pub fn reserve_streaming_probe(kind: &str, serial: &str, client: ProbeClient) -> Result<Vec<File>,String> {
    let capture=client==ProbeClient::ViewAlyzer;
    use sha2::{Digest,Sha256};
    let kind=reservation_family(kind);
    let serial=serial.trim().to_ascii_lowercase();
    if serial.is_empty() || (capture && serial=="auto"){return Err("Select a physical probe before recording".into());}
    let dir=dirs::cache_dir().ok_or("Cannot locate probe reservations")?.join("BKPT-Studio-Zed").join("probe-locks");
    std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
    let open=|role:&str, key:&str| -> Result<File,String> {
        let name=format!("va-{:x}.lock",Sha256::digest(format!("{role}/{key}").as_bytes()));
        File::options().read(true).write(true).create(true).truncate(false).open(dir.join(name)).map_err(|e|e.to_string())
    };
    let gate=open("admission","")?;
    gate.lock().map_err(|e|e.to_string())?;
    let mut held=vec![reserve_probe(&kind,&serial,client!=ProbeClient::Debug)?];
    let (own,peer)=if capture {("capture","debug")} else {("debug","capture")};
    let mut aliases=if serial=="auto" {
        std::collections::BTreeSet::from([format!("auto/{kind}")])
    } else {
        std::collections::BTreeSet::from([format!("serial/{serial}"),format!("number/{}",serial.trim_start_matches('0'))])
    };
    if capture {
        aliases.insert(format!("auto/{kind}"));
        aliases.extend(serial.char_indices().map(|(i,_)|format!("serial/{}",&serial[i..])));
    }
    for alias in aliases {
        let other=open(peer,&alias)?;
        other.try_lock().map_err(|_|format!("Probe {kind} {serial} is in use by {peer}"))?;
        let ours=open(own,&alias)?;
        File::lock_shared(&ours).map_err(|e|e.to_string())?;
        held.push(ours);
    }
    Ok(held)
}

pub fn retain_unconfirmed_probe(probe: File) {
    // A supervisor that could not establish process-tree termination cannot safely
    // admit another programmer. The OS releases this reservation at Studio exit.
    static UNCONFIRMED: std::sync::Mutex<Vec<File>> = std::sync::Mutex::new(Vec::new());
    UNCONFIRMED.lock().unwrap_or_else(|error| error.into_inner()).push(probe);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_excludes_debug_and_flash_aliases_in_both_orders() {
        assert_eq!(reservation_family("ST-Link"),reservation_family("stlink"));
        assert_eq!(reservation_family("J-Link"),reservation_family("jlink"));
        let kind=format!("unique-stream-test-{}",std::process::id());
        let full=format!("1000{}85539",std::process::id());
        let independent=format!("2000{}92047",std::process::id());
        for alias in ["85539","auto"] {
            for peer in [ProbeClient::Debug,ProbeClient::Flash] {
                let peer_kind=if alias=="auto" {kind.as_str()} else {"custom STLINK-V3 programmer"};
                let debug=reserve_streaming_probe(peer_kind,alias,peer).unwrap();
                assert!(reserve_streaming_probe(&kind,&full,ProbeClient::ViewAlyzer).is_err());
                drop(debug);
                let capture=reserve_streaming_probe(&kind,&full,ProbeClient::ViewAlyzer).unwrap();
                assert!(reserve_streaming_probe(peer_kind,alias,peer).is_err());
                assert!(reserve_streaming_probe(&kind,&independent,ProbeClient::ViewAlyzer).is_ok());
                assert!(reserve_streaming_probe(&kind,&independent,peer).is_ok());
                assert!(reserve_streaming_probe(&kind,"000085539",peer).is_ok());
                drop(capture);
            }
        }
    }

    #[test]
    fn aliases_reserve_only_one_enumerated_identity() {
        let serials = ["001122AB3344556677889900", "0671ABCDEF"];
        for alias in ["9900", "1122ab3344556677889900", serials[0]] {
            assert_eq!(canonical_probe_serial(alias,serials).unwrap(),serials[0]);
        }
        assert!(canonical_probe_serial("auto",serials).is_err());
        assert_eq!(canonical_probe_serial("auto",[serials[1]]).unwrap(),serials[1]);
        assert!(canonical_probe_serial("unused",serials).is_err());
    }

    #[test]
    fn a_programmer_excludes_debug_and_other_programmers_until_drop() {
        let serial = format!("flash-test-{}", std::process::id());
        let first = reserve_probe("fixture", &serial, false).unwrap();
        let second = reserve_probe("fixture", &serial, false).unwrap();
        assert!(reserve_probe("alternate spelling", &serial.to_uppercase(), true).is_err());
        drop(first);
        assert!(reserve_probe("fixture", &serial, true).is_err());
        drop(second);
        let flash = reserve_probe("fixture", &serial, true).unwrap();
        assert!(reserve_probe("fixture", &serial, true).is_err());
        assert!(reserve_probe("fixture", &serial, false).is_err());
        drop(flash);
        assert!(reserve_probe("fixture", &serial, false).is_ok());
    }

    #[test]
    fn an_unattended_flash_runs_only_the_named_or_single_command() {
        let profile = |name: &str| FlashProfile {
            name: name.into(),
            executable: "programmer".into(),
            ..FlashProfile::default()
        };
        let nothing = select_profile(Vec::new(), None).unwrap_err();
        assert!(nothing.starts_with("Nothing is configured to flash"));
        assert_eq!(select_profile(vec![profile("app")], None).unwrap().name, "app");
        let several = vec![profile("app"), profile("both cores")];
        let ambiguous = select_profile(several.clone(), None).unwrap_err();
        assert!(ambiguous.contains("app, both cores"), "{ambiguous}");
        assert_eq!(
            select_profile(several.clone(), Some("both cores")).unwrap().name,
            "both cores"
        );
        let unknown = select_profile(several, Some("bootloader")).unwrap_err();
        assert!(unknown.contains("'bootloader'") && unknown.contains("app, both cores"));
        assert!(select_profile(vec![profile("app")], Some("other")).is_err());
    }

    #[test]
    fn command_supplies_its_own_probe_without_a_debug_installation() {
        let mut setup = Setup::draft(std::env::temp_dir());
        let mut profile = FlashProfile {
            name: "programmer".into(),
            executable: "record".into(),
            arguments: vec!["${probeSerial}".into()],
            probe: Some(FlashProbe {
                kind: "custom".into(),
                serial: "fixture".into(),
            }),
        };
        let plan = profile.plan(&setup, None).unwrap();
        assert!(plan.images.is_empty());
        assert_eq!(plan.arguments, ["fixture"]);
        profile.arguments = vec!["${image:missing/app}".into()];
        assert!(profile.plan(&setup, None).is_err());
        for incomplete in ["${image:app}", "file=${image:app}", "${image:cpu/app", "${image:/app}"] {
            profile.arguments = vec![incomplete.into()];
            assert!(profile.validate().unwrap_err().contains("${image:CORE/IMAGE}"), "{incomplete}");
        }
        profile.arguments.clear();
        setup.local.hardware.probe_kind = "simulator".into();
        assert!(profile.plan(&setup, None).is_err());
    }

    #[test]
    fn placeholders_also_work_inside_an_argument_for_both_cpus() {
        let mut setup = Setup::draft(std::env::temp_dir().join("flash project"));
        setup.local.hardware.serial = "0039".into();
        let mut second = setup.session.cores[0].clone();
        second.role = "radio".into();
        setup.session.cores[0].images[0].elf = "first.elf".into();
        second.images[0].elf = "second.elf".into();
        setup.session.cores.push(second);
        for (role, endpoint) in [("application", "ap0:0xe000e000"), ("radio", "ap3:0xe000e000")] {
            setup.local.cores.entry(role.into()).or_default().endpoint = Some(endpoint.into());
        }
        let profile = FlashProfile {
            name: "Both".into(),
            executable: "programmer".into(),
            arguments: [
                "sn=${probeSerial}", "--write=${image:radio/app}@${probeSerial}", "${image:application/app}", "${other}", "",
            ].map(String::from).to_vec(),
            probe: None,
        };
        assert_eq!(profile.image_references().collect::<Vec<_>>(), ["radio/app", "application/app"]);
        let plan = profile.plan(&setup, None).unwrap();
        let file = |name: &str| setup.path(name).to_string_lossy().into_owned();
        assert_eq!(plan.arguments, [
            "sn=0039".to_owned(), format!("--write={}@0039", file("second.elf")), file("first.elf"), "${other}".into(), String::new(),
        ]);
        assert_eq!(plan.images.iter().map(|image| image.target.core_role.0.as_str()).collect::<Vec<_>>(), ["radio", "application"]);
    }

    #[test]
    fn a_bare_program_name_is_looked_up_in_the_project_and_then_on_the_path() {
        let project = tempfile::tempdir().unwrap();
        let mut setup = Setup::draft(project.path().to_owned());
        setup.local.hardware.serial = "0039".into();
        let plan = |executable: &str| FlashProfile {
            name: "Flash".into(), executable: executable.into(), arguments: Vec::new(), probe: None,
        }.plan(&setup, None).unwrap();

        // Cargo is on the PATH of every test run.
        let found = plan("cargo").program().unwrap();
        assert!(found.is_absolute() && found.is_file(), "{}", found.display());
        assert!(!found.starts_with(project.path()));
        let error = plan("no-such-programmer").program().unwrap_err();
        assert!(error.contains("no-such-programmer") && error.contains("PATH"), "{error}");

        std::fs::write(project.path().join("cargo"), "").unwrap();
        assert_eq!(plan("cargo").program().unwrap(), project.path().join("cargo"));
        assert_eq!(plan("tools/cargo").program().unwrap(), setup.path("tools/cargo"));
    }
}
