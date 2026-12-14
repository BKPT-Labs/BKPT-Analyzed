// SPDX-License-Identifier: GPL-3.0-or-later

use anyhow::{Context as _, Result, bail, ensure};
use quick_xml::{Reader, events::Event};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub schema_version: u32,
    pub root: PathBuf,
    pub recipes: Vec<Recipe>,
    pub generators: Vec<String>,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Recipe {
    pub source_root: String,
    pub kind: String,
    pub name: String,
    pub configurations: Vec<ImportedConfiguration>,
    pub inputs: BTreeMap<String, String>,
    pub metadata: Value,
    pub issues: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedConfiguration {
    pub id: String,
    pub name: String,
    pub route: String,
    pub hidden: bool,
    pub metadata: Value,
    pub issues: Vec<String>,
}

/// Reads only an inherited scalar needed for identity. CMake still evaluates
/// conditions, environments, cache options and all execution semantics itself.
pub(crate) fn preset_field(
    presets: &BTreeMap<String, Value>,
    name: &str,
    field: &str,
) -> Result<Option<String>> {
    fn visit(
        presets: &BTreeMap<String, Value>,
        name: &str,
        field: &str,
        stack: &mut BTreeSet<String>,
    ) -> Result<Option<String>> {
        ensure!(
            stack.len() < 64 && stack.insert(name.to_owned()),
            "Cyclic or excessive preset inheritance at {name}"
        );
        let preset = presets
            .get(name)
            .with_context(|| format!("Missing inherited preset {name}"))?;
        let result = if let Some(value) = preset.get(field) {
            Some(
                value
                    .as_str()
                    .with_context(|| format!("Preset {field} must be a string"))?
                    .to_owned(),
            )
        } else {
            let parents = match preset.get("inherits") {
                None => Vec::new(),
                Some(Value::String(parent)) => vec![parent.as_str()],
                Some(Value::Array(parents)) => parents
                    .iter()
                    .map(|value| value.as_str().context("Preset parent must be a string"))
                    .collect::<Result<Vec<_>>>()?,
                _ => bail!("Invalid preset inheritance"),
            };
            let mut result = None;
            for parent in parents {
                result = visit(presets, parent, field, stack)?;
                if result.is_some() {
                    break;
                }
            }
            result
        };
        stack.remove(name);
        Ok(result)
    }
    visit(presets, name, field, &mut BTreeSet::new())
}

/// Passive bounded inventory. No tools, generator scripts or hardware are run.
pub fn inspect_cmake(root: &Path) -> Result<Vec<Recipe>> {
    let root = root.canonicalize()?;
    if root.join("CMakeLists.txt").is_file() {
        // A top-level project owns its subdirectories, including vendored dependencies.
        return Ok(vec![cmake(&root, &root)?]);
    }
    let mut inventory = inspect(&root)?;
    inventory.recipes.sort_by_key(|item| Path::new(&item.source_root).components().count());
    let mut projects: Vec<Recipe> = Vec::new();
    for recipe in inventory.recipes.into_iter().filter(|item| item.kind == "cmake") {
        if !projects.iter().any(|parent| Path::new(&recipe.source_root).starts_with(&parent.source_root)) {
            projects.push(recipe);
        }
    }
    if projects.is_empty() && let Some(issue) = inventory.issues.first() {
        bail!("{issue}");
    }
    Ok(projects)
}

/// Passive bounded inventory. No tools, generator scripts or hardware are run.
pub fn inspect(root: &Path) -> Result<Inventory> {
    let root = root.canonicalize()?;
    ensure!(root.is_dir(), "Choose a project folder");
    let mut result = Inventory {
        schema_version: 1,
        root: root.clone(),
        recipes: Vec::new(),
        generators: Vec::new(),
        issues: Vec::new(),
    };
    let mut pending = VecDeque::from([(root.clone(), 0)]);
    let mut entries_seen = 0;
    let mut inventory_bytes = 0;
    while let Some((directory, depth)) = pending.pop_front() {
        let previous_recipes = result.recipes.len();
        let relative = relative(&root, &directory)?;
        if directory.join("CMakeLists.txt").is_file() {
            match cmake(&root, &directory) {
                Ok(recipe) => result.recipes.push(recipe),
                Err(error) => result.issues.push(format!("{relative}: {error:#}")),
            }
        }
        if directory.join(".cproject").is_file() {
            match eclipse(&root, &directory) {
                Ok(recipe) => result.recipes.push(recipe),
                Err(error) => result.issues.push(format!("{relative}: {error:#}")),
            }
        } else if ["Makefile", "makefile", "GNUmakefile"]
            .iter()
            .any(|name| directory.join(name).is_file())
        {
            let mut inputs = BTreeMap::new();
            inputs.insert(
                relative_path(&root, &directory.join(".cproject"))?,
                "absent".into(),
            );
            let mut issues = vec!["Select the Make command, working directory, environment and target; configurations cannot be inferred from filenames.".into()];
            for name in ["Makefile", "makefile", "GNUmakefile"] {
                if directory.join(name).is_file() {
                    if let Err(error) = read_input(&root, &directory.join(name), &mut inputs) {
                        issues.push(format!("Cannot inspect {name}: {error:#}"));
                    }
                }
            }
            result.recipes.push(Recipe {
                source_root: relative.clone(),
                kind: "make".into(),
                name: directory
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
                configurations: Vec::new(),
                inputs,
                metadata: Value::Null,
                issues,
            });
        }
        for recipe in &result.recipes[previous_recipes..] {
            inventory_bytes += serde_json::to_vec(recipe)?.len();
        }
        ensure!(
            inventory_bytes <= 32 * 1024 * 1024,
            "Project inventory exceeded 32 MiB; choose a narrower folder"
        );
        let listing = match fs::read_dir(&directory) {
            Ok(listing) => listing,
            Err(error) => {
                result
                    .issues
                    .push(format!("Cannot inspect {}: {error}", directory.display()));
                continue;
            }
        };
        let mut entries = Vec::new();
        for entry in listing.take(50_001usize.saturating_sub(entries_seen)) {
            match entry {
                Ok(entry) => entries.push(entry),
                Err(error) => {
                    entries_seen += 1;
                    result.issues.push(format!(
                        "Cannot read entry in {}: {error}",
                        directory.display()
                    ));
                }
            }
        }
        ensure!(
            entries.len() + entries_seen <= 50_000,
            "Project inventory exceeded 50,000 entries; choose a narrower project folder"
        );
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            entries_seen += 1;
            ensure!(
                entries_seen <= 50_000,
                "Project inventory exceeded 50,000 entries; choose a narrower project folder"
            );
            let metadata = match fs::symlink_metadata(entry.path()) {
                Ok(metadata) => metadata,
                Err(error) => {
                    result.issues.push(format!(
                        "Cannot inspect {}: {error}",
                        entry.path().display()
                    ));
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                if metadata.file_attributes() & 0x400 != 0 {
                    continue;
                }
            }
            if metadata.is_file()
                && entry
                    .path()
                    .extension()
                    .is_some_and(|extension| extension == "ioc")
            {
                result.generators.push(relative_path(&root, &entry.path())?);
            }
            let name = entry.file_name();
            if metadata.is_dir()
                && ![
                    ".git",
                    ".bkpt",
                    ".va",
                    ".cache",
                    ".metadata",
                    "node_modules",
                    "target",
                ]
                .iter()
                .any(|excluded| name == *excluded)
                && !crate::cmake_driver::is_owned_output_directory(&entry.path())
                && !entry.path().join("CMakeCache.txt").exists()
                && !eclipse_output(root.as_path(), &entry.path())
            {
                if depth < 12 {
                    pending.push_back((entry.path(), depth + 1));
                } else {
                    result
                        .issues
                        .push(format!("Skipped deeper folder {}", entry.path().display()));
                }
            }
        }
        ensure!(
            result.recipes.len() <= 512,
            "Project inventory exceeded 512 recipes; choose a narrower folder"
        );
    }
    Ok(result)
}

impl Recipe {
    /// A plain CMake project may ship a cross-compilation file next to
    /// CMakeLists.txt. Offer it separately so native builds remain available.
    pub fn cmake_choices(&self, root: &Path) -> Result<Vec<crate::Configuration>> {
        let mut choices = self.configurations()?;
        if self.kind != "cmake" || !self.configurations.is_empty() {
            return Ok(choices);
        }
        let root = root.canonicalize()?;
        let directory = root.join(&self.source_root).canonicalize()?;
        ensure!(directory.starts_with(&root), "CMake source is outside the project");
        let mut files = BTreeSet::new();
        for entry in fs::read_dir(&directory)?.take(1024).flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|extension| extension == "cmake")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Ok(name) = entry.file_name().into_string()
                && !name.contains([';', '\n', '\r', '\\'])
            {
                files.insert(name);
            }
        }
        for name in files.into_iter().take(32) {
            let path = directory.join(&name);
            let Ok(bytes) = crate::cmake_driver::read_bounded(&path, 64 * 1024) else {
                continue;
            };
            let contents = String::from_utf8_lossy(&bytes);
            let variables = contents.lines().filter_map(|line| {
                let (command, args) = line.split_once('(')?;
                if !command.trim().eq_ignore_ascii_case("set") {
                    return None;
                }
                args.split_whitespace().next()
            });
            if !variables.clone().any(|key| key == "CMAKE_SYSTEM_NAME")
                || !variables.into_iter().any(|key| matches!(key,
                    "CMAKE_C_COMPILER" | "CMAKE_CXX_COMPILER" | "CMAKE_ASM_COMPILER"))
            {
                continue;
            }
            let mut provider = crate::Provider {
                id: "cmake".into(),
                schema_version: 2,
                settings: Default::default(),
                extra: Default::default(),
            };
            provider.settings.insert("cacheVariables".into(),
                serde_json::json!({"CMAKE_TOOLCHAIN_FILE": name}));
            choices.push(self.configuration_record(&name, "cmake-toolchain", &name, provider));
        }
        Ok(choices)
    }

    pub fn configurations(&self) -> Result<Vec<crate::Configuration>> {
        let build_presets: BTreeMap<_, _> = self
            .configurations
            .iter()
            .filter(|configuration| configuration.route == "cmake-build-preset")
            .map(|configuration| (configuration.id.clone(), configuration.metadata.clone()))
            .collect();
        let records: Vec<_> = self
            .configurations
            .iter()
            .filter(|configuration| !configuration.hidden)
            .collect();
        let mut result = Vec::new();
        for record in records {
            let provider = if self.kind == "cmake" {
                let mut settings = crate::cmake_driver::CmakeSettings::default();
                if record.route == "cmake-build-preset" {
                    settings.configure_preset =
                        preset_field(&build_presets, &record.id, "configurePreset")
                            .ok()
                            .flatten();
                    settings.build_preset = Some(record.id.clone());
                } else {
                    settings.configure_preset = Some(record.id.clone());
                }
                crate::Provider {
                    id: "cmake".into(),
                    schema_version: 2,
                    settings: serde_json::to_value(settings)?
                        .as_object()
                        .context("CMake settings")?
                        .clone(),
                    extra: Default::default(),
                }
            } else {
                crate::Provider { id:self.kind.clone(), schema_version:1, settings:serde_json::json!({"configurationId":record.id, "configurationName":record.name, "route":record.route}).as_object().context("Import settings")?.clone(), extra:Default::default() }
            };
            result.push(self.configuration_record(
                &record.id,
                &record.route,
                &record.name,
                provider,
            ));
        }
        if result.is_empty() && self.configurations.is_empty() {
            let provider = crate::Provider {
                id: self.kind.clone(),
                schema_version: 1,
                settings: Default::default(),
                extra: Default::default(),
            };
            result.push(self.configuration_record("default", &self.kind, &self.name, provider));
        }
        ensure!(
            !result.is_empty(),
            "This recipe contains only hidden presets; add a selectable preset in the source project"
        );
        ensure!(
            result.len() <= 256,
            "This recipe has more than 256 configurations; narrow the import"
        );
        Ok(result)
    }

    fn configuration_record(
        &self,
        id: &str,
        route: &str,
        name: &str,
        provider: crate::Provider,
    ) -> crate::Configuration {
        let namespace = if self.kind == "cmake" {
            route
        } else {
            &self.kind
        };
        let digest = format!(
            "{:x}",
            Sha256::digest(format!(
                "{}\0{}\0{namespace}\0{id}",
                self.source_root, self.kind
            ))
        );
        let mut configuration = crate::Configuration {
            id:format!("import-{}", &digest[..20]),
            label:if self.kind == "cmake" && !self.configurations.is_empty() { format!("{} · {}", if route == "cmake-build-preset" { "Build" } else { "Configure" }, name) } else { name.into() },
            units:vec![crate::BuildUnit {id:"main".into(), label:self.name.clone(), source_root:self.source_root.clone(), provider, depends_on:Vec::new(), hooks:Vec::new(), tool_source:None, extra:Default::default()}],
            images:Vec::new(),
            extra:serde_json::json!({"importOrigin":{"kind":self.kind,"sourceRoot":self.source_root,"configurationId":id,"route":route,"inputs":self.inputs}}).as_object().cloned().unwrap_or_default(),
        };
        let baseline = crate::reconcile::projection(&configuration);
        if let Some(origin) = configuration.extra.get_mut("importOrigin") {
            origin["baseline"] = baseline;
        }
        configuration
    }

    pub fn verify_unchanged(&self, root: &Path) -> Result<()> {
        for (path, expected) in &self.inputs {
            if expected == "absent" {
                ensure!(
                    !root.join(path).exists(),
                    "Import input was added: {path}; inspect again"
                );
                continue;
            }
            let bytes = crate::cmake_driver::read_bounded(&root.join(path), 8 * 1024 * 1024)?;
            ensure!(
                &format!("{:x}", Sha256::digest(bytes)) == expected,
                "Import input changed: {path}; inspect again"
            );
        }
        Ok(())
    }
}

/// A display hint for choosing a folder before the first configure. Only
/// recognize one literal executable. CMake's File API owns actual targets.
fn executable_hint(script: &str) -> Option<&str> {
    fn literal(value: &str) -> Option<&str> {
        let name = value
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(value);
        (!name.is_empty()
            && name.len() <= 100
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            && !name.starts_with('.'))
        .then_some(name)
    }
    let mut project = None;
    let mut target = None;
    let mut output = None;
    for line in script.lines().map(str::trim) {
        if line.starts_with("#[") {
            return None;
        }
        let Some((command, args)) = line.split_once('(') else {
            continue;
        };
        let mut args = args.split([')', '#']).next()?.split_whitespace();
        let command = command.trim();
        let resolve = |name| match name {
            "${PROJECT_NAME}" | "${CMAKE_PROJECT_NAME}" => project,
            _ => literal(name),
        };
        if command.eq_ignore_ascii_case("project") {
            project = args.next().and_then(resolve);
        } else if command.eq_ignore_ascii_case("set") && args.next() == Some("CMAKE_PROJECT_NAME") {
            project = args.next().and_then(literal);
        } else if command.eq_ignore_ascii_case("add_executable") {
            if target.is_some() {
                return None;
            }
            target = Some(resolve(args.next()?)?);
            if matches!(args.next(), Some("IMPORTED" | "ALIAS")) {
                return None;
            }
        } else if command.eq_ignore_ascii_case("set_target_properties")
            && target.is_some()
            && args.next().and_then(resolve) == target
            && args.next() == Some("PROPERTIES")
        {
            while let (Some(key), Some(value)) = (args.next(), args.next()) {
                if key == "OUTPUT_NAME" {
                    output = resolve(value);
                }
            }
        }
    }
    output.or(target)
}

fn cmake(root: &Path, directory: &Path) -> Result<Recipe> {
    let mut recipe = Recipe {
        source_root: relative(root, directory)?,
        kind: "cmake".into(),
        name: directory
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        configurations: Vec::new(),
        inputs: BTreeMap::new(),
        metadata: Value::Null,
        issues: Vec::new(),
    };
    let script = read_input(root, &directory.join("CMakeLists.txt"), &mut recipe.inputs)?;
    if let Ok(text) = std::str::from_utf8(&script)
        && let Some(name) = executable_hint(text)
    {
        recipe.metadata = serde_json::json!({"executableNameHint": name});
    }
    let mut pending = vec![
        directory.join("CMakePresets.json"),
        directory.join("CMakeUserPresets.json"),
    ];
    let mut visited = BTreeSet::new();
    let mut names = BTreeSet::new();
    let mut preset_bytes = 0;
    for name in [".cproject", ".project"] {
        let path = directory.join(name);
        if !path.exists() {
            recipe
                .inputs
                .insert(relative_path(root, &path)?, "absent".into());
        }
    }
    while let Some(path) = pending.pop() {
        if !path.exists() {
            recipe
                .inputs
                .insert(relative_path(root, &path)?, "absent".into());
            continue;
        }
        let path = path.canonicalize()?;
        if !visited.insert(path.clone()) {
            continue;
        }
        ensure!(visited.len() <= 128, "Preset includes exceed 128 files");
        let bytes = read_input(root, &path, &mut recipe.inputs)?;
        preset_bytes += bytes.len();
        ensure!(
            preset_bytes <= 8 * 1024 * 1024,
            "Preset inventory exceeded 8 MiB"
        );
        let document: Value = serde_json::from_slice(&bytes)
            .with_context(|| format!("Invalid preset file {}", path.display()))?;
        for (key, route) in [
            ("configurePresets", "cmake-configure-preset"),
            ("buildPresets", "cmake-build-preset"),
        ] {
            if let Some(presets) = document.get(key) {
                for preset in presets
                    .as_array()
                    .context("Preset collection must be an array")?
                {
                    let name = preset["name"].as_str().context("Preset requires a name")?;
                    ensure!(
                        names.insert((key.to_owned(), name.to_owned())),
                        "Duplicate {key} name {name}"
                    );
                    let mut issues = Vec::new();
                    if preset.get("condition").is_some() {
                        issues.push(
                            "CMake must evaluate this preset's availability on the selected host."
                                .into(),
                        );
                    }
                    if route == "cmake-build-preset" {
                        issues.push("Preserving all build-preset options with a local output folder requires CMake 4.3 or newer.".into());
                    }
                    recipe.configurations.push(ImportedConfiguration {
                        id: name.into(),
                        name: preset["displayName"].as_str().unwrap_or(name).into(),
                        route: route.into(),
                        hidden: preset["hidden"] == true,
                        metadata: preset.clone(),
                        issues,
                    });
                    ensure!(
                        recipe.configurations.len() <= 1024,
                        "Preset inventory exceeds 1024 records"
                    );
                }
            }
        }
        if let Some(includes) = document.get("include") {
            for include in includes
                .as_array()
                .context("Preset includes must be an array")?
            {
                let include = include.as_str().context("Preset include must be a path")?;
                if include.contains('$') {
                    recipe.issues.push(format!("Preset include {include} needs CMake macro resolution; inventory is incomplete until that resolution succeeds."));
                    continue;
                }
                let included = path.parent().context("Preset parent")?.join(include);
                ensure!(
                    included.is_file(),
                    "Missing included preset {}",
                    included.display()
                );
                pending.push(included);
            }
        }
    }
    if recipe.configurations.is_empty() {
        recipe.issues.push("No named presets found. Configure with an explicit generator/toolchain; configuration names come from CMake's reply.".into());
    }
    Ok(recipe)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct XmlNode {
    pub(crate) name: String,
    attributes: BTreeMap<String, String>,
    pub(crate) text: String,
    children: Vec<XmlNode>,
}
impl XmlNode {
    fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes.get(name).map(String::as_str)
    }
    pub(crate) fn descendants<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Self> {
        self.walk().filter(move |node| node.name == name)
    }
    fn walk(&self) -> Box<dyn Iterator<Item = &Self> + '_> {
        Box::new(std::iter::once(self).chain(self.children.iter().flat_map(Self::walk)))
    }
}

pub(crate) fn xml(bytes: &[u8]) -> Result<XmlNode> {
    let text = std::str::from_utf8(bytes).context("Eclipse metadata must be UTF-8")?;
    let mut reader = Reader::from_str(text);
    let mut version = quick_xml::XmlVersion::Implicit1_0;
    let mut stack = vec![XmlNode::default()];
    let mut nodes = 0;
    loop {
        let event = reader.read_event()?;
        let empty = matches!(&event, Event::Empty(_));
        match event {
            Event::Decl(declaration) => {
                version = match declaration.version()?.as_ref() {
                    b"1.0" => quick_xml::XmlVersion::Explicit1_0,
                    b"1.1" => quick_xml::XmlVersion::Explicit1_1,
                    _ => bail!("Unsupported XML version"),
                };
                if let Some(encoding) = declaration.encoding() {
                    ensure!(
                        encoding?.eq_ignore_ascii_case(b"UTF-8"),
                        "Eclipse metadata must declare UTF-8 encoding"
                    );
                }
            }
            Event::Start(element) | Event::Empty(element) => {
                nodes += 1;
                ensure!(
                    nodes <= 100_000 && stack.len() <= 64,
                    "XML inventory exceeds node/depth limit"
                );
                let mut node = XmlNode {
                    name: std::str::from_utf8(element.name().as_ref())?.into(),
                    ..Default::default()
                };
                for attribute in element.attributes() {
                    let attribute = attribute?;
                    node.attributes.insert(
                        std::str::from_utf8(attribute.key.as_ref())?.into(),
                        attribute
                            .decoded_and_normalized_value(version, reader.decoder())?
                            .into_owned(),
                    );
                }
                if empty {
                    stack.last_mut().context("XML parent")?.children.push(node);
                } else {
                    stack.push(node);
                }
            }
            Event::End(_) => {
                ensure!(stack.len() > 1, "Unbalanced XML element");
                let node = stack.pop().context("XML element")?;
                stack.last_mut().context("XML parent")?.children.push(node);
            }
            Event::Text(text) => stack
                .last_mut()
                .context("XML parent")?
                .text
                .push_str(&text.xml_content(version)?),
            Event::CData(text) => stack
                .last_mut()
                .context("XML parent")?
                .text
                .push_str(&text.decode()?),
            Event::GeneralRef(reference) => {
                let reference = reference.decode()?;
                let decoded = quick_xml::escape::unescape(&format!("&{reference};"))?.into_owned();
                stack
                    .last_mut()
                    .context("XML parent")?
                    .text
                    .push_str(&decoded);
            }
            Event::DocType(_) => {
                bail!("XML document types/entities are not supported for project import")
            }
            Event::Eof => break,
            _ => {}
        }
    }
    ensure!(stack.len() == 1, "Unclosed XML elements");
    stack.pop().context("Empty XML")
}

fn eclipse(root: &Path, directory: &Path) -> Result<Recipe> {
    let mut inputs = BTreeMap::new();
    let cproject = xml(&read_input(
        root,
        &directory.join(".cproject"),
        &mut inputs,
    )?)?;
    let project = xml(&read_input(root, &directory.join(".project"), &mut inputs)?)?;
    let description = project
        .descendants("projectDescription")
        .next()
        .context("Missing Eclipse projectDescription")?;
    let name = description
        .children
        .iter()
        .find(|node| node.name == "name")
        .map(|node| node.text.trim())
        .filter(|name| !name.is_empty())
        .context("Missing Eclipse project name")?;
    let mut configurations = Vec::new();
    let mut identifiers = BTreeSet::new();
    for configuration in cproject.descendants("cconfiguration") {
        let id = configuration
            .attribute("id")
            .context("CDT configuration missing ID")?;
        ensure!(
            identifiers.insert(id),
            "Duplicate CDT configuration ID {id}"
        );
        let settings = configuration.children.iter().find(|node| {
            node.name == "storageModule"
                && node.attribute("moduleId") == Some("org.eclipse.cdt.core.settings")
        });
        let build = configuration.descendants("configuration").next();
        let label = settings
            .and_then(|node| node.attribute("name"))
            .or_else(|| build.and_then(|node| node.attribute("name")))
            .context("CDT configuration name requires vendor resolution")?;
        let managed: BTreeSet<_> = configuration
            .descendants("builder")
            .filter_map(|node| node.attribute("managedBuildOn"))
            .collect();
        let (route, mut issues) = match managed.len() {
            1 if managed.contains("true") => ("eclipse-managed", vec!["Use a matching vendor Eclipse installation; plugin/compiler inheritance remains owned by that IDE.".into()]),
            1 if managed.contains("false") => ("eclipse-external", vec!["Review the builder's inherited command, environment and working directory before running an external build.".into()]),
            _ => ("eclipse-unresolved", vec!["Builder mode is inherited or conflicting; select a vendor adapter before enabling Build.".into()]),
        };
        if configuration
            .descendants("option")
            .any(|node| node.attribute("superClass").is_some())
        {
            issues.push("Inherited compiler, linker, per-file and toolchain options remain in the original Eclipse files; no GCC substitution or lossy conversion is applied.".into());
        }
        configurations.push(ImportedConfiguration {
            id: id.into(),
            name: label.into(),
            route: route.into(),
            hidden: false,
            metadata: serde_json::to_value(configuration)?,
            issues,
        });
        ensure!(
            configurations.len() <= 1024,
            "CDT inventory exceeds 1024 records"
        );
    }
    ensure!(
        !configurations.is_empty(),
        "No actual CDT cconfiguration records found"
    );
    Ok(Recipe { source_root: relative(root, directory)?, kind: "eclipse".into(), name: name.into(), configurations, inputs, metadata: serde_json::to_value(project)?, issues: vec!["Linked resources, variables and project references are preserved. Resolve their paths on this machine before building or converting.".into()] })
}

fn read_input(root: &Path, path: &Path, inputs: &mut BTreeMap<String, String>) -> Result<Vec<u8>> {
    let path = path.canonicalize()?;
    let bytes = crate::cmake_driver::read_bounded(&path, 8 * 1024 * 1024)?;
    inputs.insert(
        relative_path(root, &path)?,
        format!("{:x}", Sha256::digest(&bytes)),
    );
    Ok(bytes)
}
fn relative(root: &Path, path: &Path) -> Result<String> {
    if path == root {
        Ok(".".into())
    } else {
        relative_path(root, path)
    }
}

fn eclipse_output(root: &Path, directory: &Path) -> bool {
    use std::io::Read as _;
    if directory.join(".cproject").exists() {
        return false;
    }
    let parent_project = directory
        .ancestors()
        .skip(1)
        .take_while(|parent| parent.starts_with(root))
        .any(|parent| parent.join(".cproject").is_file());
    if !parent_project {
        return false;
    }
    for name in ["makefile", "Makefile"] {
        let mut bytes = Vec::new();
        if let Ok(file) = fs::File::open(directory.join(name))
            && file.take(4096).read_to_end(&mut bytes).is_ok()
        {
            let header = String::from_utf8_lossy(&bytes);
            if header.contains("Automatically-generated file") && header.contains("Do not edit") {
                return true;
            }
        }
    }
    false
}
fn relative_path(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)
        .with_context(|| {
            format!(
                "External import input {} requires an explicit local binding",
                path.display()
            )
        })?
        .to_string_lossy()
        .replace('\\', "/"))
}
