// SPDX-License-Identifier: GPL-3.0-or-later
//! The last level below a module: the text of a declaration, or of a file
//! that has none, as the saved file has it. The index only knows at which
//! lines a declaration was, so its text is shown only where those very lines
//! are found again.

use std::{
    borrow::Cow,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
};

/// A file with more bytes than this is not read.
pub const MOST_BYTES: u64 = 2 * 1024 * 1024;
/// How much of a text a layer shows.
const MOST_LINES: usize = 400;
const MOST_COLUMNS: usize = 160;
const TAB: usize = 4;

/// One line as it is drawn.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Row {
    pub text: String,
    /// Its parts from left to right: how many bytes each has, and the number
    /// of its style in the theme's syntax styles.
    pub parts: Vec<(usize, Option<usize>)>,
}

/// A card beside the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Beside {
    /// By position in its sheet.
    pub card: usize,
    pub right: bool,
    /// It leads to the text, and the text leads to it.
    pub inward: bool,
    pub outward: bool,
}

/// Text a layer shows, and the cards beside it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Text {
    /// The number of the first line in its file.
    pub first_line: u32,
    pub rows: Vec<Row>,
    /// Why there are no lines.
    pub instead: String,
    pub beside: Vec<Beside>,
}

impl Text {
    pub(super) fn missing(reason: impl Into<String>) -> Self {
        Self { instead: reason.into(), ..Self::default() }
    }

    /// The number of the last line shown.
    pub fn last_line(&self) -> u32 {
        self.first_line.saturating_add(u32::try_from(self.rows.len()).unwrap_or(u32::MAX)).saturating_sub(1)
    }
}

/// What tells the lines of a declaration from all others.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Block {
    first: u64,
    whole: u64,
}

fn hash(lines: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    lines.hash(&mut hasher);
    hasher.finish()
}

impl Block {
    /// The block of the lines `first` to `last`, counted from one.
    pub fn of(lines: &[&str], (first, last): (u32, u32)) -> Option<Self> {
        let lines = lines.get((first as usize).checked_sub(1)?..last as usize)?;
        Some(Self { first: hash(lines.get(..1)?), whole: hash(lines) })
    }
}

/// Which part of which file a layer shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extract {
    pub path: String,
    /// The lines of a declaration when it was indexed, and their block where
    /// it is known. None for the whole file.
    pub(super) lines: Option<((u32, u32), Option<Block>)>,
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
        let (first, count) = match self.lines {
            None => (0, lines.len()),
            Some(((first, last), block)) => {
                let count = (last as usize + 1).saturating_sub(first as usize);
                let at = block.and_then(|block| place(&lines, first, count, block));
                (at.ok_or_else(|| "It moved or changed since bkpt-code read the file".to_owned())?, count)
            }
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

/// Where the `count` lines of `block` start now, counted from zero: where they
/// were, or else in the one other place that has them.
fn place(lines: &[&str], first: u32, count: usize, block: Block) -> Option<usize> {
    let is = |at: &usize| {
        let starts = lines.get(*at..at + 1).is_some_and(|line| hash(line) == block.first);
        starts && lines.get(*at..at + count).is_some_and(|lines| hash(lines) == block.whole)
    };
    if let Some(at) = (first as usize).checked_sub(1).filter(is) {
        return Some(at);
    }
    let mut places = (0..lines.len()).filter(is);
    places.next().filter(|_| places.next().is_none())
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
    /// The text as it is drawn, and what is left out of it. `styles` are the
    /// parts of `text` that have a style, in order.
    pub fn drawn(&self, styles: &[(Range<usize>, usize)]) -> (Text, Vec<String>) {
        let (mut rows, mut cut) = (Vec::new(), 0usize);
        let (mut start, mut next) = (0usize, 0usize);
        for line in self.text.split('\n') {
            let mut row = Row::default();
            let mut columns = 0;
            for (at, character) in line.char_indices() {
                if columns >= MOST_COLUMNS {
                    row.push("\u{2026}", None);
                    cut += 1;
                    break;
                }
                let at = start + at;
                while styles.get(next).is_some_and(|(range, _)| range.end <= at) {
                    next += 1;
                }
                let style = styles.get(next).filter(|(range, _)| range.contains(&at)).map(|(_, style)| *style);
                match character {
                    '\t' => {
                        let wide = TAB - columns % TAB;
                        row.push("    ".get(..wide).unwrap_or(" "), None);
                        columns += wide;
                    }
                    // Only at the start of a file, and nothing to see.
                    '\u{feff}' => {}
                    _ => {
                        let shown = if character.is_control() { ' ' } else { character };
                        row.push(shown.encode_utf8(&mut [0; 4]), style);
                        columns += 1;
                    }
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
mod tests {
    use super::*;

    const FILE: &str = "one\ntwo {\n\tthree\n}\n\ntwo {\n\tfour\n}\nlast\n";

    fn indexed(file: &str, lines: (u32, u32)) -> Extract {
        let all: Vec<&str> = file.lines().collect();
        Extract { path: "a.rs".to_owned(), lines: Some((lines, Block::of(&all, lines))) }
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
        assert_eq!(Block::of(&["a"], (1, 2)), None);
        assert_eq!(Block::of(&["a"], (0, 1)), None);
    }

    #[test]
    fn a_whole_file_shows_its_first_lines_and_says_how_many_it_has() -> Result<(), String> {
        let whole = Extract { path: "a.md".to_owned(), lines: None };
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
        let whole = Extract { path: "a.c".to_owned(), lines: None };
        let (text, left_out) = whole.find(b"/* gr\xfc\xdfe */\nint a;")?.drawn(&[]);
        assert_eq!(text.rows.first().map(|row| row.text.as_str()), Some("/* gr\u{fffd}\u{fffd}e */"));
        assert_eq!(left_out.len(), 1);
        Ok(())
    }

    #[test]
    fn a_line_is_drawn_with_its_tabs_and_styles_and_no_wider_than_fits() -> Result<(), String> {
        let whole = Extract { path: "a.c".to_owned(), lines: None };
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
}
