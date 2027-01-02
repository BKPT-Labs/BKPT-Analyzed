// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded, offline compiled-source ownership. Call on a background executor.
//! No target access, address-width assumptions or basename-based attribution.
use crate::config::Setup;
use bkpt_debug_model::config::{CoreRole, ImageId};
use gimli::{EndianSlice, RunTimeEndian};
use object::{Object, ObjectSection, ObjectSymbol};
use std::{
    collections::{hash_map::DefaultHasher, BTreeMap, BTreeSet},
    hash::{Hash, Hasher},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default)]
pub struct SourceIndex {
    pub images: BTreeMap<(CoreRole, ImageId), Result<ImageSources, String>>,
}
#[derive(Clone, Debug)]
pub struct ImageSources {
    pub identity: String,
    pub files: BTreeSet<String>,
    pub functions: BTreeSet<String>,
    pub code: BTreeMap<String, std::sync::Arc<Vec<(u64, u64)>>>,
    pub ambiguous_zero: BTreeSet<String>,
    /// When the ELF was last written: a source saved after it is newer than
    /// the build.
    pub built: Option<std::time::SystemTime>,
}
impl SourceIndex {
    pub fn load(setup: &Setup) -> Self {
        let mut index = Self::default();
        let Ok(config) = setup.effective_config() else {
            return index;
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut paths = Vec::new();
        for core in config.cores {
            for image in core.images {
                let path = setup.root.join(&image.elf);
                paths.push(((core.role.clone(), image.id.clone()), path.clone()));
                let result = ImageSources::load(&path, deadline).map(|mut sources| {
                    if let Some(artifacts) = &setup.launch_artifacts {
                        let editor_path = |file: String| artifacts.source().editor_path(Path::new(&file))
                            .map(|path| source_path(&crate::launch::tool_path(&path))).unwrap_or(file);
                        sources.files = sources.files.into_iter().map(editor_path).collect();
                        sources.ambiguous_zero = sources.ambiguous_zero.into_iter().map(editor_path).collect();
                        let mut mapped = BTreeMap::<String, Vec<_>>::new();
                        for (file, ranges) in sources.code {
                            mapped.entry(editor_path(file)).or_default().extend(ranges.iter().copied());
                        }
                        sources.code = merged_code(mapped);
                    }
                    sources
                });
                index.images.insert((core.role.clone(), image.id), result);
            }
        }
        // A linker may replace an ELF while later ones load: one whose path
        // changed since it was read counts as failed, so it is read again.
        for (key, path) in paths {
            let current = std::fs::metadata(&path).and_then(|metadata| metadata.modified()).ok();
            if index.images.get(&key).is_some_and(|image| image.as_ref().is_ok_and(|image| image.built != current)) {
                index.images.insert(key, Err("The ELF changed while it was read".into()));
            }
        }
        index
    }
    pub fn owners(&self, role: &CoreRole, path: &Path) -> Vec<String> {
        let path = source_path(&path.to_string_lossy());
        self.images
            .iter()
            .filter(|((r, _), image)| {
                r == role && image.as_ref().is_ok_and(|i| i.files.contains(&path))
            })
            .map(|((_, id), _)| id.0.clone())
            .collect()
    }
    pub fn image(&self, role: &CoreRole, image: &str) -> Option<&ImageSources> {
        self.images
            .get(&(role.clone(), ImageId(image.into())))?
            .as_ref()
            .ok()
    }
}
/// Resolve only among compiled owners. An explicit choice/frame disambiguates
/// a shared file, but can never assign an unrelated file to that image.
pub fn choose_image(owners: &[String], hint: Option<&str>) -> Option<String> {
    if owners.len() == 1 {
        return owners.first().cloned();
    }
    hint.filter(|h| owners.iter().any(|i| i == h))
        .map(str::to_owned)
}
pub fn source_path(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = if let Some(rest) = path.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else {
        path.strip_prefix("//?/").unwrap_or(&path).to_owned()
    };
    let windows = path.as_bytes().get(1) == Some(&b':') || path.starts_with("//");
    let mut parts = Vec::new();
    for part in path.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|p| !matches!(*p, "" | "..")) => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let path = parts.join("/");
    if windows {
        path.to_lowercase()
    } else {
        path
    }
}
fn join(directory: &str, path: &str) -> String {
    if path.starts_with(['/', '\\'])
        || path.as_bytes().get(1) == Some(&b':')
        || directory.is_empty()
    {
        path.into()
    } else {
        format!("{}/{path}", directory.trim_end_matches(['/', '\\']))
    }
}
// Linker garbage collection can leave a discarded sequence at address
// zero. GDB itself can then name a removed function for the surviving
// bytes. Keep the other sequences, even in the same translation unit.
#[derive(Default)]
struct ZeroSequences {
    count: usize,
    ranges: BTreeMap<String, Vec<(u64, u64)>>,
}
impl ZeroSequences {
    fn finish(self, code: &mut BTreeMap<String, Vec<(u64,u64)>>) -> BTreeSet<String> {
        if self.count > 1 {
            return self.ranges.into_keys().collect();
        }
        for (path, ranges) in self.ranges {
            code.entry(path).or_default().extend(ranges);
        }
        BTreeSet::new()
    }
}

fn merged_code(code: BTreeMap<String, Vec<(u64, u64)>>) -> BTreeMap<String, std::sync::Arc<Vec<(u64, u64)>>> {
    code.into_iter().map(|(file, mut ranges)| {
        ranges.sort_unstable();
        let mut merged = Vec::<(u64, u64)>::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        (file, std::sync::Arc::new(merged))
    }).collect()
}

type Reader<'a> = EndianSlice<'a, RunTimeEndian>;
fn text(
    dwarf: &gimli::Dwarf<Reader<'_>>,
    unit: &gimli::Unit<Reader<'_>>,
    value: gimli::AttributeValue<Reader<'_>>,
) -> Option<String> {
    let value = dwarf.attr_string(unit, value).ok()?;
    (value.slice().len() <= 4096)
        .then(|| std::str::from_utf8(value.slice()).ok().map(str::to_owned))
        .flatten()
}
impl ImageSources {
    fn load(path: &Path, deadline: Instant) -> Result<Self, String> {
        let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        // Times come from the opened file, so a linker replacing the path while
        // it is read cannot pair one ELF's contents with another's time.
        let stamp = |file: &std::fs::File| {
            file.metadata().and_then(|metadata| Ok((metadata.modified()?, metadata.len()))).ok()
        };
        let before = stamp(&file);
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(64 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 64 * 1024 * 1024 {
            return Err("Image exceeds 64 MiB".into());
        }
        // The path must still name what was read: a linker that replaced it
        // meanwhile leaves a newer ELF for the next read.
        let current = std::fs::metadata(path).ok().and_then(|metadata| Some((metadata.modified().ok()?, metadata.len())));
        if stamp(&file) != before || current != before {
            return Err("The ELF changed while it was read".into());
        }
        Self::parse(&bytes, deadline).map(|sources| Self { built: before.map(|(time, _)| time), ..sources })
    }
    fn parse(bytes: &[u8], deadline: Instant) -> Result<Self, String> {
        // Toolkit 1c046c5 images::identity/recovery::elf_identity contract.
        // Keep this adapter tied to the pinned engine; UI treats it as opaque.
        let mut hash = DefaultHasher::new();
        bytes.hash(&mut hash);
        let identity = format!("{:016x}", hash.finish());
        let file = object::File::parse(bytes).map_err(|e| e.to_string())?;
        let endian = if file.is_little_endian() {
            RunTimeEndian::Little
        } else {
            RunTimeEndian::Big
        };
        let mut budget = 500_000usize;
        let mut check = || -> Result<(), String> {
            if budget == 0 || Instant::now() >= deadline {
                return Err("Source index exceeded its read limit".into());
            }
            budget -= 1;
            Ok(())
        };
        let mut functions = BTreeSet::new();
        for symbol in file.symbols() {
            check()?;
            if symbol.is_definition() && symbol.kind() == object::SymbolKind::Text {
                if let Ok(name) = symbol.name() {
                    if name.len() <= 4096 {
                        functions.insert(name.to_owned());
                    }
                }
            }
        }
        // Reject oversized compressed sections before decompression.
        let mut section_bytes = 0u64;
        for section in file.sections().filter(|s| {
            s.name()
                .is_ok_and(|n| n.starts_with(".debug") || n.starts_with(".zdebug"))
        }) {
            let size = section
                .compressed_data()
                .map_err(|e| e.to_string())?
                .uncompressed_size;
            section_bytes = section_bytes.saturating_add(size);
        }
        if section_bytes > 128 * 1024 * 1024 {
            return Err("Debug sections exceed 128 MiB".into());
        }
        let sections = gimli::DwarfSections::load(|id| -> Result<_, String> {
            let Some(section) = file.section_by_name(id.name()) else {
                return Ok(std::borrow::Cow::Borrowed(&[] as &[u8]));
            };
            let data = section.compressed_data().map_err(|e| e.to_string())?;
            match data.format {
                object::CompressionFormat::None => Ok(std::borrow::Cow::Borrowed(data.data)),
                object::CompressionFormat::Zlib => {
                    let mut decoded = Vec::new();
                    flate2::read::ZlibDecoder::new(data.data)
                        .take(data.uncompressed_size + 1)
                        .read_to_end(&mut decoded)
                        .map_err(|e| e.to_string())?;
                    if decoded.len() as u64 != data.uncompressed_size {
                        return Err("Invalid compressed debug section size".into());
                    }
                    Ok(std::borrow::Cow::Owned(decoded))
                }
                _ => Err(
                    "Use uncompressed or zlib-compressed debug information for source indexing"
                        .into(),
                ),
            }
        })?;
        let dwarf = sections.borrow(|data| EndianSlice::new(data, endian));
        let mut units = dwarf.units();
        let mut files = BTreeSet::new();
        let mut code = BTreeMap::<String, Vec<_>>::new();
        let mut zero = ZeroSequences::default();
        // Discard linker tombstones outside executable sections, including zero
        // only when zero is not actually mapped to code.
        let executable_sections: BTreeMap<_, _> = file.sections().filter(|s| s.kind() == object::SectionKind::Text)
            .filter_map(|s| Some((s.address(), s.address().checked_add(s.size())?))).collect();
        let mut path_bytes = 0usize;
        while let Some(header) = units.next().map_err(|e| e.to_string())? {
            check()?;
            let unit = dwarf.unit(header).map_err(|e| e.to_string())?;
            let Some(program) = unit.line_program.clone() else {
                continue;
            };
            let directory = unit
                .comp_dir
                .and_then(|v| std::str::from_utf8(v.slice()).ok())
                .unwrap_or("");
            let mut paths = BTreeMap::new();
            let mut rows = program.rows();
            let mut previous = None::<(u64, u64)>;
            let mut sequence_start = None;
            while let Some((header, row)) = rows.next_row().map_err(|e| e.to_string())? {
                check()?;
                let end = row.address();
                if let Some((start, index)) = previous.take() {
                    if start < end && executable_sections.range(..=start).next_back().is_some_and(|(_, limit)| end <= *limit) {
                        if let Some(Some(path)) = paths.get(&index) {
                            let ranges = if sequence_start == Some(0) { &mut zero.ranges } else { &mut code };
                            ranges.entry(String::clone(path)).or_default().push((start, end));
                        }
                    }
                }
                if row.end_sequence() {
                    sequence_start = None;
                    continue;
                }
                if sequence_start.is_none() {
                    sequence_start = Some(end);
                    if end == 0 { zero.count += 1; }
                }
                if row.line().is_none() { continue; }
                previous = Some((end, row.file_index()));
                let path = paths.entry(row.file_index()).or_insert_with(|| {
                    let file = row.file(header)?;
                    let name = text(&dwarf, &unit, file.path_name())?;
                    let subdir = file
                        .directory(header)
                        .and_then(|v| text(&dwarf, &unit, v))
                        .unwrap_or_default();
                    Some(source_path(&join(&join(directory, &subdir), &name)))
                });
                if let Some(path) = path {
                    if files.insert(path.clone()) {
                        path_bytes += path.len();
                    }
                    if path_bytes > 2 * 1024 * 1024 {
                        return Err("Source paths exceed 2 MiB".into());
                    }
                }
            }
        }
        Ok(Self {
            identity,
            files,
            functions,
            ambiguous_zero: zero.finish(&mut code),
            code: merged_code(code),
            built: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(version: u16, endian: RunTimeEndian) -> Vec<u8> {
        use gimli::write::{
            Address, AttributeValue, Dwarf, EndianVec, LineProgram, LineString, Sections, Unit,
        };
        let encoding = gimli::Encoding {
            format: gimli::Format::Dwarf32,
            version,
            address_size: 8,
        };
        let mut program = LineProgram::new(
            encoding,
            gimli::LineEncoding::default(),
            LineString::String(b"C:/project".to_vec()),
            None,
            LineString::String(b"app.c".to_vec()),
            None,
        );
        let directory = program.add_directory(LineString::String(b"src".to_vec()));
        let source = program.add_file(LineString::String(b"app.c".to_vec()), directory, None);
        program.begin_sequence(Some(Address::Constant(0x1_0000_0100)));
        program.row().file = source;
        program.row().line = 36;
        program.generate_row();
        program.end_sequence(8);
        let mut unit = Unit::new(encoding, program);
        let root = unit.root();
        unit.get_mut(root).set(
            gimli::DW_AT_comp_dir,
            AttributeValue::String(b"C:/project".to_vec()),
        );
        let mut dwarf = Dwarf::default();
        dwarf.units.add(unit);
        let mut sections = Sections::new(EndianVec::new(endian));
        dwarf.write(&mut sections).unwrap();
        let mut file = object::write::Object::new(
            object::BinaryFormat::Elf,
            object::Architecture::PowerPc64,
            if endian == RunTimeEndian::Little {
                object::Endianness::Little
            } else {
                object::Endianness::Big
            },
        );
        sections
            .for_each(|id, data| -> Result<(), gimli::write::Error> {
                let section = file.add_section(
                    Vec::new(),
                    id.name().as_bytes().to_vec(),
                    object::SectionKind::Debug,
                );
                file.set_section_data(section, data.slice().to_vec(), 1);
                Ok(())
            })
            .unwrap();
        file.write().unwrap()
    }
    #[test]
    fn compiled_paths_support_dwarf_versions_endianness_and_wide_addresses() {
        for version in [4, 5] {
            for endian in [RunTimeEndian::Little, RunTimeEndian::Big] {
                let bytes = fixture(version, endian);
                let parsed =
                    ImageSources::parse(&bytes, Instant::now() + Duration::from_secs(2)).unwrap();
                assert_eq!(
                    parsed.files,
                    BTreeSet::from(["c:/project/src/app.c".into()])
                );
                let mut index = SourceIndex::default();
                index
                    .images
                    .insert(("main".into(), "app".into()), Ok(parsed));
                assert_eq!(
                    index.owners(&"main".into(), Path::new("C:\\project\\src\\app.c")),
                    vec!["app"]
                );
                assert!(index
                    .owners(&"main".into(), Path::new("C:/other/app.c"))
                    .is_empty());
                assert!(index
                    .owners(&"other".into(), Path::new("C:/project/src/app.c"))
                    .is_empty());
                assert!(ImageSources::parse(&bytes, Instant::now()).is_err());
            }
        }
        assert!(
            ImageSources::parse(b"not an image", Instant::now() + Duration::from_secs(2)).is_err()
        );
    }
    #[test]
    fn competing_zero_sequences_do_not_claim_each_others_instructions() {
        let mut code = BTreeMap::from([("other.c".to_owned(),vec![(16,30)])]);
        let zero = ZeroSequences { count:2, ranges:[("boot.c".to_owned(),vec![(0,16)]), ("other.c".to_owned(),vec![(0,26)])].into() };
        assert_eq!(zero.finish(&mut code), BTreeSet::from(["boot.c".to_owned(),"other.c".to_owned()]));
        assert_eq!(code["other.c"], [(16,30)]);
        assert!(!code.contains_key("boot.c"));
        let unique = ZeroSequences { count:1, ranges:[("boot.c".to_owned(),vec![(0,16)])].into() };
        assert!(unique.finish(&mut code).is_empty());
        assert_eq!(code["boot.c"], [(0,16)]);
    }
    #[test]
    fn code_ranges_keep_inline_gaps_and_addresses_above_four_gib() {
        let base = 0x1_0000_0000;
        let code = merged_code([("one".into(), vec![(base+8,base+10),(base,base+4),(base+4,base+6)]),
                               ("two".into(), vec![(base+6,base+8)])].into());
        assert_eq!(&*code["one"], &[(base,base+6),(base+8,base+10)]);
        assert_eq!(&*code["two"], &[(base+6,base+8)]);
    }
    #[test]
    fn shared_source_needs_a_matching_hint_and_never_uses_basename() {
        let owners = vec!["boot".into(), "app".into()];
        assert_eq!(choose_image(&owners, None), None);
        assert_eq!(choose_image(&owners, Some("other")), None);
        assert_eq!(choose_image(&owners, Some("app")), Some("app".into()));
        assert_eq!(
            choose_image(&["boot".into()], Some("app")),
            Some("boot".into())
        );
        assert_eq!(source_path("C:\\Work\\src\\..\\main.c"), "c:/work/main.c");
        assert_ne!(source_path("/one/main.c"), source_path("/two/main.c"));
        assert_ne!(source_path("/work/Main.c"), source_path("/work/main.c"));
    }
}
