// SPDX-License-Identifier: GPL-3.0-or-later
//! The last level below a module: the text of a declaration, or of a file
//! that has none, as the saved file has it. The index only knows at which
//! lines a declaration was, so its text is shown only where those very lines
//! are found again.

use std::{
    borrow::Cow,
    collections::{BTreeSet, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::Arc,
};

/// A file with more bytes than this is not read.
pub const MOST_BYTES: u64 = 2 * 1024 * 1024;
/// How much of a text a layer shows.
const MOST_LINES: usize = 400;
const MOST_COLUMNS: usize = 160;
const TAB: usize = 4;
/// How many lines before and after a state of a diagram its text has.
const AROUND: usize = 20;
/// The name of a declaration stands in one of its first lines, after what a
/// template or an attribute says.
const MOST_HEADER: usize = 6;

/// How many letters wide `character` is drawn: two for the scripts and the
/// pictures that fill a square, none for a mark on the letter before it.
fn width(character: char) -> usize {
    match character as u32 {
        ..0x300 => 1,
        0x300..=0x36F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFEFF => 0,
        0x1100..=0x115F
        | 0x2600..=0x27BF
        | 0x2E80..=0x303E
        | 0x3041..=0xA4CF
        | 0xA960..=0xA97F
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF01..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F680..=0x1F6FF
        | 0x1F900..=0x1F9FF
        | 0x1FA70..=0x1FAFF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// The width of `text` in letters.
pub fn columns(text: &str) -> usize {
    text.chars().map(width).sum()
}

/// One line as it is drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Row {
    pub text: String,
    /// Its parts from left to right: how many bytes each has, and the number
    /// of its style in the theme's syntax styles.
    pub parts: Vec<(usize, Option<usize>)>,
}

/// A card beside the text.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Beside {
    /// By position in its sheet.
    pub card: usize,
    pub right: bool,
    /// It leads to the text, and the text leads to it.
    pub inward: bool,
    pub outward: bool,
    pub dashed: bool,
}

/// Text a layer shows, and the cards beside it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Text {
    /// The number of the first line in its file. 0 for text of no file.
    pub first_line: u32,
    pub rows: Vec<Row>,
    /// Why there are no lines.
    pub instead: String,
    pub beside: Vec<Beside>,
    /// The line it is about, by its number in the file.
    pub marked: Option<u32>,
}

impl Text {
    pub(super) fn missing(reason: impl Into<String>) -> Self {
        Self { instead: reason.into(), ..Self::default() }
    }

    /// Text that is in no file, and what is left out of it.
    pub(super) fn of_lines(mut lines: Vec<String>) -> (Self, Vec<String>) {
        let more = lines.len().saturating_sub(MOST_LINES);
        lines.truncate(MOST_LINES);
        let row = |line: String| {
            let mut row = Row::default();
            let line: String = line.trim_end().chars().map(|character| if character.is_control() { ' ' } else { character }).collect();
            if !line.is_empty() {
                row.push(&line, None);
            }
            row
        };
        let left_out = (more > 0).then(|| format!("{} more", self::lines(more)));
        (Self { rows: lines.into_iter().map(row).collect(), ..Self::default() }, left_out.into_iter().collect())
    }

    /// The number of the last line shown.
    pub fn last_line(&self) -> u32 {
        self.first_line.saturating_add(u32::try_from(self.rows.len()).unwrap_or(u32::MAX)).saturating_sub(1)
    }
}

/// What tells the lines of a declaration from all others: how they read, and
/// what they lie in. Two classes can have the same method.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    first: u64,
    whole: u64,
    scope: Scope,
    /// Those of its file.
    headers: Arc<[Header]>,
}

/// The first lines of a declaration that others can lie in, down to the one
/// with its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Header {
    lines: usize,
    hash: u64,
}

impl Header {
    /// That of the declaration `name` at the lines `first` to `last`, counted
    /// from one.
    pub fn of(lines: &[&str], (first, last): (u32, u32), name: &str) -> Option<Self> {
        let name = name.rsplit("::").next().unwrap_or(name);
        let first = (first as usize).checked_sub(1)?;
        let own = lines.get(first..(last as usize).min(first + MOST_HEADER))?;
        let count = own.iter().position(|line| line.contains(name))? + 1;
        Some(Self { lines: count, hash: hash(own.get(..count)?) })
    }
}

/// What the lines above a line say it lies in. An index knows classes and
/// namespaces, and not every block that holds methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    /// The last header above it.
    header: Option<u64>,
    /// The last line above it that is indented less.
    around: Option<u64>,
}

/// The lines of a file, with what is known of what they lie in.
pub struct Lines<'a> {
    lines: Vec<&'a str>,
    headers: Arc<[Header]>,
    /// The last header above each line.
    under: Vec<Option<u64>>,
}

fn hash(lines: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    lines.hash(&mut hasher);
    hasher.finish()
}

impl<'a> Lines<'a> {
    pub fn new(lines: Vec<&'a str>, headers: Arc<[Header]>) -> Self {
        let known: HashSet<Header> = headers.iter().copied().collect();
        let lengths: BTreeSet<usize> = headers.iter().map(|header| header.lines).collect();
        let mut last = None;
        let under = (0..lines.len()).map(|at| {
            let above = last;
            let starting = lengths.iter().filter_map(|count| Some(Header { lines: *count, hash: hash(lines.get(at..at + count)?) }));
            last = starting.filter(|header| known.contains(header)).last().map(|header| header.hash).or(last);
            above
        });
        Self { under: under.collect(), lines, headers }
    }

    fn scope(&self, at: usize) -> Scope {
        let indent = |line: &str| line.len() - line.trim_start().len();
        let own = self.lines.get(at).map_or(0, |line| indent(line));
        let mut above = self.lines.get(..at).unwrap_or_default().iter().rev();
        let around = above.find(|line| own > 0 && !line.trim().is_empty() && indent(line) < own);
        Scope { header: self.under.get(at).copied().flatten(), around: around.map(|line| hash(&[line])) }
    }

    /// The block of the lines `first` to `last`, counted from one.
    pub fn block(&self, (first, last): (u32, u32)) -> Option<Block> {
        let first = (first as usize).checked_sub(1)?;
        let own = self.lines.get(first..last as usize)?;
        Some(Block { first: hash(own.get(..1)?), whole: hash(own), scope: self.scope(first), headers: self.headers.clone() })
    }

    /// Where the `count` lines of `block` start now, counted from zero: where
    /// they were, or else in the one other place that has them. They must
    /// still lie in what they lay in.
    fn place(&self, first: u32, count: usize, block: &Block) -> Option<usize> {
        let is = |at: &usize| {
            let starts = self.lines.get(*at..at + 1).is_some_and(|line| hash(line) == block.first);
            starts && self.lines.get(*at..at + count).is_some_and(|lines| hash(lines) == block.whole) && self.scope(*at) == block.scope
        };
        if let Some(at) = (first as usize).checked_sub(1).filter(is) {
            return Some(at);
        }
        let mut places = (0..self.lines.len()).filter(is);
        places.next().filter(|_| places.next().is_none())
    }
}

/// Which part of which file a layer shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extract {
    pub path: String,
    /// The lines of a declaration when it was indexed, and their block where
    /// it is known. None for the whole file.
    pub(super) lines: Option<((u32, u32), Option<Block>)>,
    /// Only what is near this line. `lines` are then of the declaration that
    /// has it, and nothing outside of that one is shown.
    pub(super) around: Option<u32>,
}

/// The lines found for an extract.
#[derive(Debug, PartialEq)]
pub struct Excerpt {
    /// The lines that are shown, as the file has them.
    pub text: String,
    pub(super) first_line: u32,
    /// How many there are, also where that is more than are shown.
    pub(super) count: usize,
    lossy: bool,
}

impl Extract {
    /// Finds its lines in the `bytes` of the saved file, or says why they
    /// cannot be shown.
    pub fn find(&self, bytes: &[u8]) -> Result<Excerpt, String> {
        if bytes.contains(&0) {
            return Err("This is not a text file, or its characters are not UTF-8".to_owned());
        }
        let text = String::from_utf8_lossy(bytes);
        let lines: Vec<&str> = text.lines().collect();
        let declared = self.lines.as_ref().map(|((first, last), block)| {
            let count = (*last as usize + 1).saturating_sub(*first as usize);
            let at = block.as_ref().and_then(|block| Lines::new(lines.clone(), block.headers.clone()).place(*first, count, block));
            (at, count)
        });
        let (first, count) = match (self.around, declared) {
            (Some(line), declared) => {
                let line = line as usize;
                if line == 0 || line > lines.len() {
                    return Err(format!("This was line {line}, and the file has {} now", self::lines(lines.len())));
                }
                let near = (line.saturating_sub(AROUND + 1), (line + AROUND).min(lines.len()));
                let declared = declared.and_then(|(at, count)| at.map(|at| (at, at + count)));
                let (first, end) = match declared.filter(|(first, end)| (first + 1..=*end).contains(&line)) {
                    Some((first, end)) => (near.0.max(first), near.1.min(end)),
                    None => near,
                };
                (first, end - first)
            }
            (None, None) => (0, lines.len()),
            (None, Some((at, count))) => (at.ok_or_else(|| "It moved or changed since bkpt-code read the file".to_owned())?, count),
        };
        let shown: Vec<&str> = lines.into_iter().skip(first).take(count.min(MOST_LINES)).collect();
        if shown.is_empty() {
            return Err("The file is empty".to_owned());
        }
        Ok(Excerpt {
            text: shown.join("\n"),
            first_line: u32::try_from(first + 1).unwrap_or(u32::MAX),
            count,
            lossy: matches!(text, Cow::Owned(_)),
        })
    }
}

/// Where `word` is broken to fit in `room`, if it does not. It looks no
/// further than the first line, however long the word is.
fn cut(word: &str, room: usize) -> Option<usize> {
    let (mut wide, mut end) = (0, None);
    for (at, character) in word.char_indices() {
        if end.is_none() && at > 0 && wide >= room {
            end = Some(at);
        }
        wide += width(character);
        if wide > room && end.is_some() {
            return end;
        }
    }
    None
}

/// `text` in lines of up to `room` letters, broken between its words where
/// that can be.
pub(super) fn wrapped(text: &str, room: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.trim().lines() {
        let mut line = String::new();
        for mut word in paragraph.split_whitespace() {
            if !line.is_empty() && columns(&line) + 1 + columns(word) > room {
                lines.push(std::mem::take(&mut line));
            }
            while let Some((first, rest)) = cut(word, room).and_then(|at| word.split_at_checked(at)) {
                lines.push(first.to_owned());
                word = rest;
            }
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    lines
}

/// 1280 as "1,280".
fn grouped(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

pub(super) fn lines(count: usize) -> String {
    if count == 1 { "1 line".to_owned() } else { format!("{} lines", grouped(count)) }
}

impl Excerpt {
    /// The number of its first line in the file.
    pub fn first_line(&self) -> u32 {
        self.first_line
    }

    /// The text as it is drawn, and what is left out of it. `styles` are the
    /// parts of `text` that have a style, in order.
    pub fn drawn(&self, styles: &[(Range<usize>, usize)]) -> (Text, Vec<String>) {
        let (mut rows, mut cut) = (Vec::new(), 0usize);
        let (mut start, mut next) = (0usize, 0usize);
        for line in self.text.split('\n') {
            let mut row = Row::default();
            let mut columns = 0;
            for (at, character) in line.char_indices() {
                let shown = if character.is_control() && character != '\t' { ' ' } else { character };
                let wide = if shown == '\t' { TAB - columns % TAB } else { width(shown) };
                if columns + wide > MOST_COLUMNS {
                    row.push("\u{2026}", None);
                    cut += 1;
                    break;
                }
                let at = start + at;
                while styles.get(next).is_some_and(|(range, _)| range.end <= at) {
                    next += 1;
                }
                let style = styles.get(next).filter(|(range, _)| range.contains(&at)).map(|(_, style)| *style);
                columns += wide;
                match shown {
                    '\t' => row.push("    ".get(..wide).unwrap_or(" "), None),
                    // Only at the start of a file, and nothing to see.
                    '\u{feff}' => {}
                    _ => row.push(shown.encode_utf8(&mut [0; 4]), style),
                }
            }
            start += line.len() + 1;
            rows.push(row);
        }
        let mut left_out = Vec::new();
        if self.count > rows.len() {
            left_out.push(format!("First {} of {}", rows.len(), lines(self.count)));
        }
        if cut > 0 {
            left_out.push(format!("{} cut at {MOST_COLUMNS} columns", lines(cut)));
        }
        if self.lossy {
            left_out.push(format!("Characters that are not UTF-8 are drawn as {}", char::REPLACEMENT_CHARACTER));
        }
        (Text { first_line: self.first_line, rows, ..Text::default() }, left_out)
    }
}

impl Row {
    fn push(&mut self, text: &str, style: Option<usize>) {
        self.text.push_str(text);
        match self.parts.last_mut() {
            Some((length, last)) if *last == style => *length += text.len(),
            _ => self.parts.push((text.len(), style)),
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// The block of these lines of `file`, in which nothing holds others.
    pub fn block_of(file: &str, lines: (u32, u32)) -> Option<Block> {
        indexed(file, lines).lines?.1
    }

    const FILE: &str = "one\ntwo {\n\tthree\n}\n\ntwo {\n\tfour\n}\nlast\n";

    fn indexed(file: &str, lines: (u32, u32)) -> Extract {
        within(file, lines, &[])
    }

    /// The same in a file that also has these declarations others can lie in.
    fn within(file: &str, lines: (u32, u32), around: &[(&str, (u32, u32))]) -> Extract {
        let all: Vec<&str> = file.lines().collect();
        let headers = around.iter().filter_map(|(name, lines)| Header::of(&all, *lines, name)).collect();
        Extract { path: "a.rs".to_owned(), lines: Some((lines, Lines::new(all, headers).block(lines))), around: None }
    }

    fn found(extract: &Extract, file: &str) -> Option<(u32, String)> {
        extract.find(file.as_bytes()).ok().map(|excerpt| (excerpt.first_line, excerpt.text))
    }

    #[test]
    fn a_declaration_is_shown_only_where_its_own_lines_are() {
        let second = indexed(FILE, (6, 8));
        assert_eq!(found(&second, FILE), Some((6, "two {\n\tfour\n}".to_owned())));
        assert_eq!(found(&second, &FILE.replace('\n', "\r\n")).map(|(line, _)| line), Some(6), "line ends say nothing");
        let moved = format!("new\nnew\n{FILE}");
        assert_eq!(found(&second, &moved), Some((8, "two {\n\tfour\n}".to_owned())), "with its lines of now");
        assert_eq!(found(&second, &FILE.replace("four", "five")), None, "never other lines in its place");
        assert_eq!(found(&second, &FILE.replace("three", "four").replacen("one", "", 1)).map(|(line, _)| line), Some(6));
        let twice = format!("new\n{}", FILE.replace("three", "four"));
        assert_eq!(found(&second, &twice), None, "two places have it and none is the one it was");
        assert_eq!(found(&second, "one\n"), None);
        assert_eq!(found(&Extract { lines: Some(((6, 8), None)), ..second }, FILE), None, "nothing says what it was");
    }

    #[test]
    fn the_first_and_the_last_line_of_a_file_are_lines_of_it_too() {
        assert_eq!(found(&indexed(FILE, (1, 1)), FILE), Some((1, "one".to_owned())));
        assert_eq!(found(&indexed(FILE, (9, 9)), FILE), Some((9, "last".to_owned())));
        assert_eq!(found(&indexed(FILE, (8, 9)), FILE), Some((8, "}\nlast".to_owned())));
        let one = Lines::new(vec!["a"], Arc::default());
        assert_eq!((one.block((1, 2)), one.block((0, 1))), (None, None));
    }

    #[test]
    fn the_same_method_of_another_class_is_never_shown_in_its_place() {
        let blocks = "impl A {\n    fn new() {\n        one();\n    }\n}\n\nimpl B {\n    fn new() {\n        one();\n    }\n}\n";
        let (first, second) = (within(blocks, (2, 4), &[]), within(blocks, (8, 10), &[]));
        let line = |extract: &Extract, file: &str| found(extract, file).map(|(line, _)| line);
        let gone = blocks.get(blocks.find("impl B").unwrap_or_default()..).unwrap_or_default();
        assert_eq!(line(&first, gone), None, "the other one stands at its very lines now");
        assert_eq!(line(&second, gone), Some(2));
        let further = format!("use a;\nuse b;\n{blocks}");
        assert_eq!((line(&first, &further), line(&second, &further)), (Some(4), Some(10)));
        let taken_over = blocks.replacen("    fn new() {\n        one();\n    }\n", "", 1);
        assert_eq!(line(&first, &taken_over), None, "only the other one is left");

        // Here the line above that is indented less says nothing.
        let class = |name: &str| format!("template <typename T>\nclass {name} {{\npublic:\n  int get() {{ return 1; }}\n}};\n");
        let file = class("A") + &class("B");
        let around = [("A", (1, 5)), ("space::B", (6, 10))];
        let (first, second) = (within(&file, (4, 4), &around), within(&file, (9, 9), &around));
        assert_eq!((line(&first, &file), line(&second, &file)), (Some(4), Some(9)));
        assert_eq!((line(&first, &class("B")), line(&second, &class("B"))), (None, Some(4)));
        let emptied = file.replacen("  int get() { return 1; }\n", "", 1);
        assert_eq!((line(&first, &emptied), line(&second, &emptied)), (None, Some(8)));
    }

    #[test]
    fn a_declaration_out_of_every_other_is_not_taken_for_one_in_a_namespace() {
        let file = "int f() { return 1; }\nnamespace a {\nint g() { return 1; }\n}\n";
        let own = within(file, (1, 1), &[("a", (2, 4))]);
        assert_eq!(found(&own, &format!("\n{file}")).map(|(line, _)| line), Some(2));
        assert_eq!(found(&own, "namespace a {\nint f() { return 1; }\n}\n"), None);
    }

    #[test]
    fn a_whole_file_shows_its_first_lines_and_says_how_many_it_has() -> Result<(), String> {
        let whole = Extract { path: "a.md".to_owned(), lines: None, around: None };
        let long: String = (1..=1280).map(|line| format!("{line}\n")).collect();
        let (text, left_out) = whole.find(long.as_bytes())?.drawn(&[]);
        assert_eq!((text.first_line, text.rows.len(), text.last_line()), (1, 400, 400));
        assert_eq!(left_out, ["First 400 of 1,280 lines"]);
        let (text, left_out) = whole.find(b"a\n\nb")?.drawn(&[]);
        assert_eq!((text.rows.len(), left_out.len()), (3, 0));
        assert!(whole.find(b"").is_err());
        assert!(whole.find(b"\x7fELF\0\0").is_err());
        Ok(())
    }

    #[test]
    fn a_file_in_another_encoding_is_shown_and_says_so() -> Result<(), String> {
        let whole = Extract { path: "a.c".to_owned(), lines: None, around: None };
        let (text, left_out) = whole.find(b"/* gr\xfc\xdfe */\nint a;")?.drawn(&[]);
        assert_eq!(text.rows.first().map(|row| row.text.as_str()), Some("/* gr\u{fffd}\u{fffd}e */"));
        assert_eq!(left_out.len(), 1);
        Ok(())
    }

    #[test]
    fn a_line_is_drawn_with_its_tabs_and_styles_and_no_wider_than_fits() -> Result<(), String> {
        let whole = Extract { path: "a.c".to_owned(), lines: None, around: None };
        let text = format!("a\tint \u{e9}x;\n{}", "y".repeat(200));
        let (drawn, left_out) = whole.find(text.as_bytes())?.drawn(&[(2..5, 7), (6..8, 9), (10..12, 7)]);
        let [first, second] = drawn.rows.as_slice() else { return Err("two lines".to_owned()) };
        assert_eq!(first.text, "a   int \u{e9}x;");
        assert_eq!(first.parts, [(4, None), (3, Some(7)), (1, None), (2, Some(9)), (2, None)]);
        assert_eq!(second.text.chars().count(), 161);
        assert_eq!(second.parts.iter().map(|(length, _)| length).sum::<usize>(), second.text.len());
        assert_eq!(left_out, ["1 line cut at 160 columns"]);
        Ok(())
    }

    #[test]
    fn a_wide_character_takes_the_room_of_two_letters() -> Result<(), String> {
        let whole = Extract { path: "a.c".to_owned(), lines: None, around: None };
        assert_eq!((columns("a\u{4e2d}\u{6587}b"), columns("e\u{301}"), columns("\u{1f600}")), (6, 1, 2));
        let text = format!("// {}\n\u{4e2d}\tint a;", "\u{4e2d}".repeat(100));
        let (drawn, left_out) = whole.find(text.as_bytes())?.drawn(&[]);
        let [first, second] = drawn.rows.as_slice() else { return Err("two lines".to_owned()) };
        assert_eq!((first.text.chars().count(), columns(first.text.trim_end_matches('\u{2026}'))), (3 + 78 + 1, 159));
        assert_eq!(left_out, ["1 line cut at 160 columns"]);
        assert_eq!(second.text, "\u{4e2d}  int a;", "a tab goes on to the next of its stops");
        Ok(())
    }
}
