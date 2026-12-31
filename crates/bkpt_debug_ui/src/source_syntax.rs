// SPDX-License-Identifier: GPL-3.0-or-later
//! Which variable a place in the code names, and where a file uses one.
//!
//! Only the syntax tree is asked. The debugger resolves a name again, in the scope of the frame
//! that it is read from, so a caller has to choose a frame where the name means the same.
use language::{BufferSnapshot, TextObject, TreeSitterOptions};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
    path::Path,
};
use text::{Point, ToOffset as _, ToPoint as _};

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Expression {
    pub text: String,
    /// The variable that the expression starts from, with its path (`app::state`, `::state`).
    pub root: String,
    pub range: Range<usize>,
    /// A pointer or an index leads to the value, so it can be anywhere in memory.
    pub through_pointer: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Declared {
    Local,
    Static,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Declaration {
    pub declared: Declared,
    /// Where the name means this variable, except where an inner scope declares it again.
    pub scope: Range<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct WatchedWord {
    pub word: String,
    /// A `static` of one function: the same word elsewhere is another variable.
    pub function_static: bool,
}

fn word_character(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

pub(crate) fn is_rust(snapshot: &BufferSnapshot) -> bool {
    snapshot.language().is_some_and(|language| language.name().as_ref() == "Rust")
}

pub(crate) fn is_c(snapshot: &BufferSnapshot) -> bool {
    snapshot.language().is_some_and(|language| language.name().as_ref() == "C")
}

/// The variable, member or element at `offset`: the word there and everything to its left
/// that it is reached through.
pub(crate) fn expression_at(snapshot: &BufferSnapshot, offset: usize) -> Option<Expression> {
    let row = offset.to_point(snapshot).row;
    let start = Point::new(row, 0).to_offset(snapshot);
    let end = Point::new(row, snapshot.line_len(row)).to_offset(snapshot);
    let line: String = snapshot.text_for_range(start..end).collect();
    let chain = chain_in_line(&line, offset.checked_sub(start)?, is_rust(snapshot))?;
    let word = start + chain.word.start..start + chain.word.end;
    let root_word = start + chain.root_word.start..start + chain.root_word.end;
    if node_kind(snapshot, &word).is_some_and(|kind| {
        !matches!(kind, "identifier" | "field_identifier" | "shorthand_field_identifier" | "self" | "this")
    }) || node_kind(snapshot, &root_word).is_some_and(|kind| !matches!(kind, "identifier" | "self" | "this"))
    {
        return None;
    }
    Some(Expression {
        text: line.get(chain.root.start..chain.word.end)?.to_owned(),
        root: line.get(chain.root)?.to_owned(),
        range: word,
        through_pointer: chain.through_pointer,
    })
}

struct Chain {
    word: Range<usize>,
    /// Where the chain starts, up to the end of its first path.
    root: Range<usize>,
    root_word: Range<usize>,
    through_pointer: bool,
}

fn chain_in_line(line: &str, column: usize, rust: bool) -> Option<Chain> {
    let (before, after) = (line.get(..column)?, line.get(column..)?);
    let word_start = word_before(before);
    let word_end = column + after.find(|c| !word_character(c)).unwrap_or(after.len());
    if !is_name(line.get(word_start..word_end)?) {
        return None;
    }
    let rest = line.get(word_end..)?;
    let next = rest.trim_start();
    if next.starts_with('(') || next.starts_with("::") || (rust && rest.starts_with('!')) {
        return None;
    }
    let mut through_pointer = false;
    let mut start = word_start;
    let mut root_word = word_start..word_end;
    let mut root_end = word_end;
    // Leaves `start` at the left end of the chain.
    loop {
        let left = line[..start].trim_end();
        let (left, member) = if let Some(left) = left.strip_suffix("->") {
            through_pointer = true;
            (left, true)
        } else if let Some(left) = left.strip_suffix("::") {
            (left, false)
        } else if let Some(left) = left.strip_suffix('.').filter(|left| !left.ends_with('.')) {
            // Rust follows a reference with the same dot.
            through_pointer |= rust;
            (left, true)
        } else {
            break;
        };
        // `return ::state` has no scope in front of the path.
        let mut left = if member { left.trim_end() } else { left };
        while let Some(inner) = left.strip_suffix(']') {
            let open = opening_bracket(inner)?;
            through_pointer = true;
            left = left[..open].trim_end();
        }
        let part = word_before(left);
        if !is_name(&left[part..]) {
            // A call or a cast in front has a value of its own.
            if member {
                return None;
            }
            // `::state` is the global one, also where a local has the same name.
            start = left.len();
            break;
        }
        if member {
            root_word = part..left.len();
            root_end = left.len();
        }
        start = part;
    }
    Some(Chain { word: word_start..word_end, root: start..root_end, root_word, through_pointer })
}

fn word_before(text: &str) -> usize {
    text.char_indices().rev().take_while(|(_, c)| word_character(*c)).last().map_or(text.len(), |(at, _)| at)
}

fn is_name(word: &str) -> bool {
    word.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_')
}

/// Where the bracket opens whose closing one was cut off the end of `text`. None if a read of
/// the index could do more than read.
fn opening_bracket(text: &str) -> Option<usize> {
    let mut depth = 0;
    let open = text.char_indices().rev().find_map(|(at, c)| {
        match c {
            ']' => depth += 1,
            '[' if depth == 0 => return Some(at),
            '[' => depth -= 1,
            _ => {}
        }
        None
    })?;
    let index = &text[open + 1..];
    (!index.contains(['(', '=', '"', '\'', '{', ';']) && !index.contains("++") && !index.contains("--"))
        .then_some(open)
}

/// None without a grammar for the file.
fn node_kind<'a>(snapshot: &'a BufferSnapshot, word: &Range<usize>) -> Option<&'a str> {
    // A place inside the word belongs to its node alone.
    let inside = if word.len() > 1 { word.start + 1 } else { word.start };
    let inside = snapshot.clip_offset(inside, text::Bias::Right);
    snapshot.syntax_ancestor(inside..inside).map(|node| node.kind())
}

/// The innermost function around `offset`.
pub(crate) fn function_at(snapshot: &BufferSnapshot, offset: usize) -> Option<Range<usize>> {
    functions(snapshot, offset..offset).filter(|function| function.contains(&offset)).min_by_key(|function| function.len())
}

fn functions(snapshot: &BufferSnapshot, range: Range<usize>) -> impl Iterator<Item = Range<usize>> + '_ {
    snapshot
        .text_object_ranges(range, TreeSitterOptions::default())
        .filter(|(_, object)| *object == TextObject::AroundFunction)
        .map(|(range, _)| range)
        // A prototype or a function pointer has no variables of its own.
        .filter(|range| snapshot.text_for_range(range.clone()).any(|text| text.contains('{')))
}

/// The variable or the parameter that `word` means at `offset`, if its function declares it.
pub(crate) fn declared_at(snapshot: &BufferSnapshot, offset: usize, word: &str) -> Option<Declaration> {
    innermost(&declarations(snapshot, &function_at(snapshot, offset)?, word), offset).cloned()
}

fn innermost(declarations: &[Declaration], offset: usize) -> Option<&Declaration> {
    declarations.iter().filter(|declaration| declaration.scope.contains(&offset)).min_by_key(|declaration| declaration.scope.len())
}

/// Every variable and parameter of this name in the function.
fn declarations(snapshot: &BufferSnapshot, function: &Range<usize>, word: &str) -> Vec<Declaration> {
    let text = |range: Range<usize>| snapshot.text_for_range(range).collect::<String>();
    let rust = is_rust(snapshot);
    let mut found = Vec::new();
    let mut open = Vec::from_iter(snapshot.syntax_ancestor(function.clone()).map(|node| (node, None, function.clone())));
    while let Some((node, declares, scope)) = open.pop() {
        if node.end_byte() <= function.start || node.start_byte() >= function.end {
            continue;
        }
        let kind = node.kind();
        if node.child_count() == 0 {
            let named = matches!(kind, "identifier" | "shorthand_field_identifier");
            if let Some(declared) = declares.filter(|_| named && text(node.byte_range()) == word) {
                // A name of C is known to the debugger in its whole block, one of Rust behind its `let`.
                let start = if rust { node.end_byte() } else { scope.start };
                found.push(Declaration { declared, scope: start..scope.end });
            }
            continue;
        }
        let body = node.parent().is_some_and(|parent| parent.byte_range() == *function);
        let opens_scope = !body && matches!(
            kind,
            "compound_statement" | "block" | "for_statement" | "for_range_loop" | "for_expression" | "while_statement"
                | "while_expression" | "if_statement" | "if_expression" | "switch_statement" | "match_arm" | "catch_clause"
                | "lambda_expression" | "closure_expression"
        );
        let scope = if opens_scope { node.byte_range() } else { scope };
        let mut cursor = node.walk();
        // `extern` in a function names a variable that is declared outside of it.
        let storage = node
            .children(&mut cursor)
            .filter(|child| child.kind() == "storage_class_specifier")
            .map(|child| text(child.byte_range()))
            .fold(Some(Declared::Local), |storage, word| match word.as_str() {
                "static" => Some(Declared::Static),
                "extern" => None,
                _ => storage,
            });
        cursor.reset(node);
        let mut more = cursor.goto_first_child();
        while more {
            let child = cursor.node();
            let named = matches!(child.kind(), "identifier" | "field_identifier" | "qualified_identifier");
            let child_declares = match cursor.field_name() {
                Some("declarator") if kind == "function_declarator" && named => None,
                Some("declarator" | "pattern") => declares.or(storage),
                Some("name") if kind == "field_pattern" => declares,
                None if kind == "closure_parameters" => Some(Declared::Local),
                None if kind.ends_with("pattern") || kind.ends_with("declarator") => declares,
                _ => None,
            };
            open.push((child, child_declares, scope.clone()));
            more = cursor.goto_next_sibling();
        }
    }
    found
}

/// Every place where the code uses one of these variables, in the order of the file.
pub(crate) fn uses(snapshot: &BufferSnapshot, words: &BTreeSet<WatchedWord>) -> Vec<(text::Anchor, String)> {
    const LIMIT: usize = 4096;
    let text = snapshot.text();
    let functions: Vec<_> = functions(snapshot, 0..text.len()).collect();
    let mut found = Vec::new();
    for watched in words {
        let mut declared_by = BTreeMap::new();
        found.extend(
            text.match_indices(watched.word.as_str())
                .filter(|(start, word)| {
                    let (before, after) = (&text[..*start], &text[start + word.len()..]);
                    if before.ends_with(word_character) || after.starts_with(word_character) {
                        return false;
                    }
                    let before = before.trim_end_matches([' ', '\t']);
                    let member = before.ends_with("->") || (before.ends_with('.') && !before.ends_with(".."));
                    if member || node_kind(snapshot, &(*start..start + word.len())).is_some_and(|kind| kind != "identifier") {
                        return false;
                    }
                    let function = functions.iter().filter(|function| function.contains(start)).min_by_key(|function| function.len());
                    let declared = function.and_then(|function| {
                        let declarations = declared_by
                            .entry((function.start, function.end))
                            .or_insert_with(|| declarations(snapshot, function, word));
                        innermost(declarations, *start).map(|declaration| declaration.declared)
                    });
                    match declared {
                        None => !watched.function_static,
                        Some(Declared::Static) => watched.function_static,
                        Some(Declared::Local) => false,
                    }
                })
                .take(LIMIT)
                .map(|(start, word)| (start, word.to_owned())),
        );
    }
    found.sort();
    found.into_iter().map(|(start, word)| (snapshot.anchor_after(start), word)).collect()
}

/// The name that the code uses for a symbol of an ELF, and whether it is a `static` of a function.
pub(crate) fn source_name(symbol: &str) -> (String, bool) {
    if let Some(encoded) = symbol.strip_prefix("_ZZ") {
        // The function, `E`, then the variable (Itanium C++ ABI 5.1.6, <local-name>).
        let name = encoded.match_indices('E').find_map(|(at, _)| {
            let (name, rest) = counted_name(&encoded[at + 1..])?;
            (rest.is_empty() || rest.starts_with(['_', '.'])).then(|| name.to_owned())
        });
        if let Some(name) = name {
            return (name, true);
        }
    }
    if let Some((name, _)) = symbol.strip_prefix("_ZL").and_then(counted_name) {
        return (name.to_owned(), false);
    }
    if let Ok(path) = rustc_demangle::try_demangle(symbol) {
        let path = format!("{path:#}");
        return (path.rsplit("::").next().unwrap_or(&path).to_owned(), false);
    }
    // GCC numbers a static of a C function (`count.0`), Clang puts the function first (`work.count`).
    match symbol.split_once('.') {
        Some((name, number)) if number.bytes().all(|b| b.is_ascii_digit()) => (name.to_owned(), true),
        Some((name, suffix)) if suffix.starts_with("lto_priv") => (name.to_owned(), false),
        Some((_, name)) => (name.split('.').next().unwrap_or(name).to_owned(), true),
        None => (symbol.to_owned(), false),
    }
}

fn counted_name(text: &str) -> Option<(&str, &str)> {
    let digits = text.find(|c: char| !c.is_ascii_digit())?;
    let length = text[..digits].parse::<usize>().ok()?;
    let name = text[digits..].get(..length)?;
    Some((name, &text[digits + length..]))
}

/// The shortest tail of `path` that names one file of the build. GDB compares the ends of names.
pub(crate) fn compiled_name(files: &BTreeSet<String>, path: &Path) -> Option<String> {
    let path = bkpt_debug_runtime::source_index::source_path(&path.to_string_lossy());
    let mut starts: Vec<_> = path.match_indices('/').map(|(at, _)| at + 1).collect();
    starts.insert(0, 0);
    starts.into_iter().rev().map(|start| &path[start..]).filter(|name| !name.is_empty()).find(|name| {
        let named = |file: &&String| file.strip_suffix(name).is_some_and(|rest| rest.is_empty() || rest.ends_with('/'));
        files.iter().filter(named).take(2).count() == 1
    }).filter(|name| !name.contains(['\'', '\\'])).map(str::to_owned)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Declared, WatchedWord, compiled_name, declared_at, expression_at, function_at, source_name, uses};
    use gpui::AppContext as _;
    use language::{Buffer, BufferSnapshot, Language, LanguageConfig, LanguageMatcher};
    use std::sync::Arc;
    use text::ToPoint as _;

    pub(crate) const CODE: &str = "\
static int shared = 1;
volatile int counter; /* counter */
int work(Handle *handle, int speed) {
    static int calls;
    extern int limit;
    int first = counter, *second = &first;
    void (*callback)(int inner) = 0;
    handle->state += shared + calls + limit;
    LOG(\"counter\");
    return handle->list[speed].items[2].count + work(handle, counter);
}
int other(int shared) {
    struct { int counter; } box = { .counter = 3 };
    return shared + box.counter + counter;
}
";

    /// C, also under the name of a language that it is a part of.
    pub(crate) fn c_named(name: &'static str) -> Arc<Language> {
        let config = LanguageConfig {
            name: name.into(),
            matcher: LanguageMatcher { path_suffixes: vec!["c".into()], ..Default::default() }.into(),
            ..Default::default()
        };
        let language = Language::new(config, Some(tree_sitter_c::LANGUAGE.into()))
            .with_text_object_query(include_str!("../../grammars/src/c/textobjects.scm"))
            .unwrap();
        Arc::new(language)
    }

    pub(crate) fn c_buffer(text: &str, cx: &mut gpui::TestAppContext) -> gpui::Entity<Buffer> {
        let buffer = cx.new(|cx| Buffer::local(text, cx).with_language(c_named("C"), cx));
        cx.run_until_parked();
        buffer
    }

    fn c_code(text: &str, cx: &mut gpui::TestAppContext) -> BufferSnapshot {
        c_buffer(text, cx).read_with(cx, |buffer, _| buffer.snapshot())
    }

    #[gpui::test]
    fn an_expression_is_the_word_and_what_leads_to_it(cx: &mut gpui::TestAppContext) {
        let code = c_code(CODE, cx);
        let at = |place: &str, word: &str| {
            let start = CODE.find(place).unwrap() + place.find(word).unwrap();
            expression_at(&code, start).map(|found| (found.text, found.root, found.through_pointer))
        };
        let found = |text: &str, root: &str, pointer| Some((text.to_owned(), root.to_owned(), pointer));
        assert_eq!(at("= counter,", "counter"), found("counter", "counter", false));
        assert_eq!(at("handle->state", "state"), found("handle->state", "handle", true));
        assert_eq!(at("handle->state", "handle"), found("handle", "handle", false));
        assert_eq!(at("handle->list[speed].items[2].count", "count"), found("handle->list[speed].items[2].count", "handle", true));
        assert_eq!(at("list[speed]", "speed"), found("speed", "speed", false));
        assert_eq!(at("box.counter", "counter"), found("box.counter", "box", false));
        // Not a variable: a call, a comment, a string, a type, a member that only its struct declares.
        assert_eq!(at("work(handle, counter)", "work"), None);
        assert_eq!(at("/* counter */", "counter"), None);
        assert_eq!(at("\"counter\"", "counter"), None);
        assert_eq!(at("Handle *handle", "Handle"), None);
        assert_eq!(at("struct { int counter; }", "counter"), None);
        assert_eq!(at("static int shared", "static"), None);
    }

    #[test]
    fn a_chain_stops_at_what_a_debugger_should_not_run() {
        let chain = |line: &str, word: &str, rust| super::chain_in_line(line, line.rfind(word).unwrap(), rust)
            .map(|chain| (line[chain.root.start..chain.word.end].to_owned(), chain.through_pointer));
        assert_eq!(chain("next().state", "state", false), None);
        assert_eq!(chain("list[i++].state", "state", false), None);
        assert_eq!(chain("list[next()].state", "state", false), None);
        assert_eq!(chain("a = ::state", "state", false), Some(("::state".into(), false)));
        assert_eq!(chain("return ::state.count", "count", false), Some(("::state.count".into(), false)));
        assert_eq!(chain("app::state.count", "count", false), Some(("app::state.count".into(), false)));
        assert_eq!(chain("self.motor.speed", "speed", true), Some(("self.motor.speed".into(), true)));
        assert_eq!(chain("println!(1)", "println", true), None);
        assert_eq!(chain("0..limit", "limit", true), Some(("limit".into(), false)));
        assert_eq!(chain("x = 12", "12", false), None);
    }

    #[gpui::test]
    fn a_function_knows_its_own_variables(cx: &mut gpui::TestAppContext) {
        let code = c_code(CODE, cx);
        let work = function_at(&code, CODE.find("first").unwrap()).unwrap();
        assert_eq!(function_at(&code, CODE.find("callback").unwrap()), Some(work.clone()), "a function pointer is no function");
        let declared = |function: &std::ops::Range<usize>, word: &str| {
            let found = declared_at(&code, function.start, word)?;
            assert_eq!(&found.scope, function, "{word}");
            Some(found.declared)
        };
        for local in ["handle", "speed", "first", "second", "callback"] {
            assert_eq!(declared(&work, local), Some(Declared::Local), "{local}");
        }
        assert_eq!(declared(&work, "calls"), Some(Declared::Static));
        for outside in ["counter", "shared", "limit", "work", "LOG"] {
            assert_eq!(declared(&work, outside), None, "{outside}");
        }
        let other = function_at(&code, CODE.find("box").unwrap()).unwrap();
        assert_eq!(declared(&other, "shared"), Some(Declared::Local));
        assert_eq!(declared(&other, "counter"), None);
        assert!(function_at(&code, 0).is_none());
    }

    #[gpui::test]
    fn a_name_means_the_variable_of_the_innermost_block(cx: &mut gpui::TestAppContext) {
        let text = "int count;\nvoid work(int limit) {\n    count = 1;\n    for (int i = 0; i < limit; i++) {\n        int count = i;\n        use(count);\n    }\n    count = 2;\n}\n";
        let code = c_code(text, cx);
        let at = |place: &str, word: &str| declared_at(&code, text.find(place).unwrap(), word).map(|found| &text[found.scope]);
        assert_eq!(at("count = 1", "count"), None);
        assert_eq!(at("count = 2", "count"), None);
        assert!(at("use(", "count").unwrap().starts_with("{\n        int count"));
        assert!(at("use(", "i").unwrap().starts_with("for (int i"));
        assert_eq!(at("count = 2", "i"), None);
        let words = [WatchedWord { word: "count".into(), function_static: false }].into();
        let rows: Vec<_> = uses(&code, &words).into_iter().map(|(at, _)| at.to_point(&code).row).collect();
        assert_eq!(rows, [0, 2, 7], "the block with a variable of its own is left out");
    }

    #[gpui::test]
    fn uses_are_the_places_that_mean_this_variable(cx: &mut gpui::TestAppContext) {
        let code = c_code(CODE, cx);
        let rows = |word: &str, function_static| {
            let words = [WatchedWord { word: word.into(), function_static }].into();
            uses(&code, &words).into_iter().map(|(at, _)| at.to_point(&code).row).collect::<Vec<_>>()
        };
        assert_eq!(rows("counter", false), [1, 5, 9, 13], "no comment, string or member of that name");
        assert_eq!(rows("shared", false), [0, 7], "the parameter of the other function hides it there");
        assert_eq!(rows("calls", true), [3, 7]);
        assert_eq!(rows("calls", false), [0u32; 0]);
    }

    #[test]
    fn symbols_carry_the_name_of_the_code() {
        for (symbol, name, function_static) in [
            ("counter", "counter", false),
            ("count.0", "count", true),
            ("work.count", "count", true),
            ("count.lto_priv.3", "count", false),
            ("_ZL7counter", "counter", false),
            ("_ZN3app5countE", "count", false),
            ("_ZN12_GLOBAL__N_15countE", "count", false),
            ("_ZZ4workvE5count", "count", true),
            ("_ZZN3app4workEvE9STATE3abc_0", "STATE3abc", true),
            ("_ZN4demo7COUNTER17h0123456789abcdefE", "COUNTER", false),
        ] {
            assert_eq!(source_name(symbol), (name.to_owned(), function_static), "{symbol}");
        }
    }

    #[test]
    fn a_file_is_named_as_briefly_as_the_build_allows() {
        let files = ["/work/left/main.c", "/work/right/main.c", "/work/left/motor.c"].map(String::from).into();
        assert_eq!(compiled_name(&files, "/work/left/motor.c".as_ref()).as_deref(), Some("motor.c"));
        assert_eq!(compiled_name(&files, "/work/right/main.c".as_ref()).as_deref(), Some("right/main.c"));
        assert_eq!(compiled_name(&files, "/work/other.c".as_ref()), None);
    }
}
