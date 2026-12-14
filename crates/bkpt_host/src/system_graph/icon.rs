// SPDX-License-Identifier: GPL-3.0-or-later
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fmt,
    sync::{Arc, OnceLock},
};

pub(super) const SCHEMA: &str = "bkpt.system-icon.v1";
pub(super) const MAX_BYTES: usize = 8 * 1024;
const MAX_SHAPES: usize = 24;
const MAX_POINTS: usize = 48;
const GRID: f32 = 24.;
/// The most icon files read from a graph's icons folder.
pub(super) const MAX_FILES: usize = 64;
/// Where the drawing sits on the unit square of the plane, like the
/// default squares and dots.
const INSET: (f32, f32) = (0.09, 0.82);
/// Segments that stand in for a ring.
const RING_SEGMENTS: usize = 24;

/// A layer icon: a flat line drawing on a 24 by 24 grid. Studio lays it on
/// the slanted plane, so every icon gets the same slant, weight and ink.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Icon {
    pub(super) name: String,
    strokes: Vec<Vec<[f32; 2]>>,
    loops: Vec<Vec<[f32; 2]>>,
    rings: Vec<[f32; 3]>,
    dots: Vec<[f32; 2]>,
    /// Every line to draw, worked out once when the icon is read.
    drawn: Vec<Vec<[f32; 2]>>,
}

#[derive(Deserialize)]
struct File {
    schema: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    strokes: Vec<Vec<[f32; 2]>>,
    #[serde(default)]
    loops: Vec<Vec<[f32; 2]>>,
    #[serde(default)]
    rings: Vec<[f32; 3]>,
    #[serde(default)]
    dots: Vec<[f32; 2]>,
}

#[derive(Debug, PartialEq)]
pub(super) enum IconError {
    TooLarge,
    NotJson(String),
    Schema(String),
    NoShapes,
    TooManyShapes(usize),
    ShortLine,
    TooManyPoints(usize),
    OffGrid,
    BadRadius,
}

impl fmt::Display for IconError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => write!(formatter, "An icon file is at most {MAX_BYTES} bytes."),
            Self::NotJson(error) => write!(formatter, "The icon is not valid JSON: {error}"),
            Self::Schema(schema) => {
                write!(formatter, "The icon schema is \"{schema}\"; it must be {SCHEMA}.")
            }
            Self::NoShapes => formatter.write_str("The icon draws nothing."),
            Self::TooManyShapes(count) => write!(
                formatter,
                "The icon has {count} shapes; at most {MAX_SHAPES} are allowed."
            ),
            Self::ShortLine => {
                formatter.write_str("Every stroke needs two points and every loop three.")
            }
            Self::TooManyPoints(count) => write!(
                formatter,
                "A line of the icon has {count} points; at most {MAX_POINTS} are allowed."
            ),
            Self::OffGrid => {
                formatter.write_str("Every coordinate must be a number from 0 to 24.")
            }
            Self::BadRadius => formatter.write_str(
                "A ring needs a radius above 0 and must stay inside the 24 by 24 grid.",
            ),
        }
    }
}

fn on_grid(value: f32) -> bool {
    value.is_finite() && (0. ..=GRID).contains(&value)
}

/// Parses and checks an icon file. Unknown fields are ignored.
pub(super) fn parse(bytes: &[u8]) -> Result<Icon, IconError> {
    if bytes.len() > MAX_BYTES {
        return Err(IconError::TooLarge);
    }
    let file: File =
        serde_json::from_slice(bytes).map_err(|error| IconError::NotJson(error.to_string()))?;
    if file.schema != SCHEMA {
        return Err(IconError::Schema(file.schema));
    }
    let shapes = file.strokes.len() + file.loops.len() + file.rings.len() + file.dots.len();
    if shapes == 0 {
        return Err(IconError::NoShapes);
    }
    if shapes > MAX_SHAPES {
        return Err(IconError::TooManyShapes(shapes));
    }
    for (lines, least) in [(&file.strokes, 2), (&file.loops, 3)] {
        for line in lines {
            if line.len() < least {
                return Err(IconError::ShortLine);
            }
            if line.len() > MAX_POINTS {
                return Err(IconError::TooManyPoints(line.len()));
            }
        }
    }
    let points = file
        .strokes
        .iter()
        .chain(&file.loops)
        .flatten()
        .chain(&file.dots);
    if !points.flatten().all(|value| on_grid(*value)) {
        return Err(IconError::OffGrid);
    }
    for [x, y, radius] in &file.rings {
        if !(on_grid(*x) && on_grid(*y) && radius.is_finite() && *radius > 0.)
            || x - radius < 0.
            || y - radius < 0.
            || x + radius > GRID
            || y + radius > GRID
        {
            return Err(IconError::BadRadius);
        }
    }
    let mut icon = Icon {
        name: file.name,
        strokes: file.strokes,
        loops: file.loops,
        rings: file.rings,
        dots: file.dots,
        drawn: Vec::new(),
    };
    icon.drawn = icon.outline();
    Ok(icon)
}

impl Icon {
    /// Every line to draw, in grid units: strokes as they are, loops and
    /// rings closed.
    pub(super) fn lines(&self) -> &[Vec<[f32; 2]>] {
        &self.drawn
    }

    fn outline(&self) -> Vec<Vec<[f32; 2]>> {
        let mut lines = self.strokes.clone();
        for outline in &self.loops {
            let mut closed = outline.clone();
            if let Some(first) = outline.first() {
                closed.push(*first);
            }
            lines.push(closed);
        }
        for [x, y, radius] in &self.rings {
            lines.push(
                (0..=RING_SEGMENTS)
                    .map(|step| {
                        let angle = step as f32 / RING_SEGMENTS as f32 * std::f32::consts::TAU;
                        [x + radius * angle.cos(), y + radius * angle.sin()]
                    })
                    .collect(),
            );
        }
        lines
    }

    pub(super) fn dots(&self) -> &[[f32; 2]] {
        &self.dots
    }

    /// The smallest and largest coordinate any shape reaches.
    #[cfg(test)]
    fn extent(&self) -> (f32, f32) {
        let mut low = f32::MAX;
        let mut high = f32::MIN;
        for point in self.lines().iter().flatten().chain(&self.dots) {
            for value in point {
                low = low.min(*value);
                high = high.max(*value);
            }
        }
        (low, high)
    }
}

/// Where a grid point lands on the unit square of the plane, inset like the
/// default picture.
pub(super) fn on_plane(point: [f32; 2]) -> (f32, f32) {
    (
        INSET.0 + point[0] / GRID * INSET.1,
        INSET.0 + point[1] / GRID * INSET.1,
    )
}

/// The slant every layer picture uses: a point of the unit square (top
/// corner (0, 0), right (1, 0), bottom (1, 1), left (0, 1)) as multiples of
/// the half width and half height from the picture's centre.
pub(super) fn slant(x: f32, y: f32) -> (f32, f32) {
    (x - y, x + y - 1.)
}

macro_rules! premade {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("icons/", $name, ".icon.json")))),*]
    };
}

/// The icons built into Studio, by name.
pub(super) const PREMADE: &[(&str, &str)] = premade!(
    "power", "battery", "clock", "processor", "memory", "storage", "fpga", "sensor", "radio",
    "motor", "connector", "usb", "network", "display", "controls", "led", "debug", "drone",
    "camera",
);

/// A built-in icon, parsed the first time any is asked for.
pub(super) fn premade(name: &str) -> Option<Arc<Icon>> {
    static PARSED: OnceLock<BTreeMap<&'static str, Arc<Icon>>> = OnceLock::new();
    PARSED
        .get_or_init(|| {
            PREMADE
                .iter()
                .filter_map(|(name, text)| Some((*name, Arc::new(parse(text.as_bytes()).ok()?))))
                .collect()
        })
        .get(name)
        .cloned()
}

pub(super) fn is_premade(name: &str) -> bool {
    PREMADE.iter().any(|(premade, _)| *premade == name)
}

/// A chosen icon: a premade name, or `icons/<file>.icon.json` beside the
/// view file. Anything else is not an icon reference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum IconRef {
    Premade(String),
    File(String),
}

pub(super) fn reference(icon: &str) -> Option<IconRef> {
    if is_premade(icon) {
        return Some(IconRef::Premade(icon.to_owned()));
    }
    let file = icon.strip_prefix("icons/")?;
    let plain = !file.is_empty()
        && file.ends_with(".icon.json")
        && file.len() > ".icon.json".len()
        && !file.contains(['/', '\\', ':'])
        && file != "."
        && !file.starts_with("..");
    plain.then(|| IconRef::File(file.to_owned()))
}

/// The icons found in a graph's icons folder, by file name. Files that do
/// not parse are kept with the reason, for the report.
#[derive(Debug, Default)]
pub(super) struct IconSet {
    pub(super) icons: BTreeMap<String, Arc<Icon>>,
    pub(super) refused: BTreeMap<String, String>,
}

/// Reads `<folder>/icons/*.icon.json`, at most 64 files of at most 8 KiB.
pub(super) fn load_folder(folder: &std::path::Path) -> IconSet {
    let mut set = IconSet::default();
    let Ok(entries) = std::fs::read_dir(folder.join("icons")) else {
        return set;
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| reference(&format!("icons/{name}")).is_some())
        })
        .collect();
    files.sort();
    for path in files.into_iter().take(MAX_FILES) {
        let Some(name) = path.file_name().and_then(|name| name.to_str()).map(str::to_owned) else {
            continue;
        };
        let parsed = std::fs::metadata(&path)
            .map_err(|error| error.to_string())
            .and_then(|metadata| {
                if metadata.len() > MAX_BYTES as u64 {
                    Err(IconError::TooLarge.to_string())
                } else {
                    std::fs::read(&path).map_err(|error| error.to_string())
                }
            })
            .and_then(|bytes| parse(&bytes).map_err(|error| error.to_string()));
        match parsed {
            Ok(icon) => {
                set.icons.insert(name, Arc::new(icon));
            }
            Err(reason) => {
                set.refused.insert(name, reason);
            }
        }
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bytes(value: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&value).unwrap_or_default()
    }

    #[test]
    fn the_template_parses_and_unknown_fields_are_ignored() {
        let template = json!({
            "schema": SCHEMA, "name": "Power",
            "strokes": [[[13, 4], [8, 13], [12, 13], [11, 20], [16, 11], [12, 11], [13, 4]]],
            "loops": [], "rings": [], "dots": [], "author": "someone"
        });
        let icon = parse(&bytes(template));
        assert_eq!(icon.as_ref().map(|icon| icon.name.as_str()), Ok("Power"));
        assert_eq!(icon.map(|icon| icon.lines().len()), Ok(1));
    }

    #[test]
    fn each_rule_is_refused_with_its_own_reason() {
        let line = |points: Vec<[f32; 2]>| json!({"schema": SCHEMA, "strokes": [points]});
        let cases = vec![
            (vec![b' '; MAX_BYTES + 1], IconError::TooLarge),
            (b"{oops".to_vec(), IconError::NotJson(String::new())),
            (bytes(json!({"schema": "bkpt.system-icon.v2", "dots": [[4, 4]]})), IconError::Schema("bkpt.system-icon.v2".into())),
            (bytes(json!({"schema": SCHEMA})), IconError::NoShapes),
            (bytes(json!({"schema": SCHEMA, "dots": vec![[12, 12]; 25]})), IconError::TooManyShapes(25)),
            (bytes(line(vec![[3., 3.]])), IconError::ShortLine),
            (bytes(json!({"schema": SCHEMA, "loops": [[[3, 3], [9, 9]]]})), IconError::ShortLine),
            (bytes(line(vec![[4., 4.]; 49])), IconError::TooManyPoints(49)),
            (bytes(line(vec![[4., 4.], [25., 4.]])), IconError::OffGrid),
            (bytes(json!({"schema": SCHEMA, "dots": [[-1, 4]]})), IconError::OffGrid),
            (bytes(json!({"schema": SCHEMA, "rings": [[12, 12, 0]]})), IconError::BadRadius),
            (bytes(json!({"schema": SCHEMA, "rings": [[20, 12, 6]]})), IconError::BadRadius),
        ];
        for (input, expected) in cases {
            let refused = parse(&input).err();
            match (&refused, &expected) {
                (Some(IconError::NotJson(_)), IconError::NotJson(_)) => {}
                _ => assert_eq!(refused.as_ref(), Some(&expected)),
            }
            assert!(!expected.to_string().is_empty());
        }
        let messages: std::collections::HashSet<String> = [
            IconError::TooLarge,
            IconError::NoShapes,
            IconError::TooManyShapes(25),
            IconError::ShortLine,
            IconError::TooManyPoints(49),
            IconError::OffGrid,
            IconError::BadRadius,
        ]
        .iter()
        .map(ToString::to_string)
        .collect();
        assert_eq!(messages.len(), 7, "every rule says which rule failed");
    }

    #[test]
    fn every_premade_icon_parses_within_the_limits_and_the_margin() {
        assert_eq!(PREMADE.len(), 19);
        for (name, text) in PREMADE {
            let icon = parse(text.as_bytes()).unwrap_or_else(|error| panic!("{name}: {error}"));
            let (low, high) = icon.extent();
            assert!(low >= 3. && high <= 21., "{name} leaves the 3 to 21 margin: {low} to {high}");
            let shapes = icon.strokes.len() + icon.loops.len() + icon.rings.len() + icon.dots.len();
            assert!((3..=8).contains(&shapes), "{name} has {shapes} shapes");
            assert!(!icon.name.is_empty(), "{name} has no display name");
            assert!(premade(name).is_some());
        }
    }

    #[test]
    fn the_slant_places_the_corners_and_the_centre() {
        assert_eq!(slant(0., 0.), (0., -1.), "top corner");
        assert_eq!(slant(1., 0.), (1., 0.), "right corner");
        assert_eq!(slant(1., 1.), (0., 1.), "bottom corner");
        assert_eq!(slant(0., 1.), (-1., 0.), "left corner");
        assert_eq!(slant(0.5, 0.5), (0., 0.), "centre");
        assert_eq!(on_plane([0., 0.]), (0.09, 0.09));
        assert_eq!(on_plane([12., 12.]), (0.5, 0.5));
        let (x, y) = on_plane([24., 24.]);
        assert!((x - 0.91).abs() < 1e-6 && (y - 0.91).abs() < 1e-6);
    }

    #[test]
    fn icon_references_are_premade_names_or_files_in_the_icons_folder() {
        assert_eq!(reference("power"), Some(IconRef::Premade("power".into())));
        assert_eq!(reference("icons/pump.icon.json"), Some(IconRef::File("pump.icon.json".into())));
        for refused in ["icons/../x.icon.json", "icons/sub/x.icon.json", "x.icon.json", "icons/x.json", "icons/.icon.json", "nonsense"] {
            assert_eq!(reference(refused), None, "{refused}");
        }
    }

    #[test]
    fn the_icons_folder_is_read_with_bad_files_set_aside() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let icons = directory.path().join("icons");
        std::fs::create_dir_all(&icons)?;
        std::fs::write(icons.join("pump.icon.json"), bytes(json!({"schema": SCHEMA, "name": "Pump", "rings": [[12, 12, 6]]})))?;
        std::fs::write(icons.join("broken.icon.json"), b"{")?;
        std::fs::write(icons.join("notes.txt"), b"ignored")?;
        let set = load_folder(directory.path());
        assert_eq!(set.icons.keys().collect::<Vec<_>>(), ["pump.icon.json"]);
        assert_eq!(set.refused.keys().collect::<Vec<_>>(), ["broken.icon.json"]);
        assert!(load_folder(&directory.path().join("missing")).icons.is_empty());
        Ok(())
    }
}
