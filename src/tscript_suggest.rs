//! Macro-based completion for tscript, the language the Astra test suites are
//! written in: every `$(defmacro ...)` the buffer declares, offered as the
//! call it stands for.
//!
//! tscript declares its own vocabulary a screen above the caret and no
//! language server reports it, so Ctrl+Space in a `.ts` test file otherwise
//! offers only the buffer's words. A macro's parameters belong to its header,
//! which the real lexer reads as one unit and which the file may carry over
//! several lines, one parameter per line, with a `#` note after any of them
//! (`src/ts/typeb_scd/common.ts`), so both the declaration and its defaults go
//! into the item: the accepted call is a template with one tab stop per
//! parameter, the parameter's own default pre-selected where it has one.
//!
//! The declarations come from the grammar the colours use, which is what tells
//! a declaration from the same words inside a `>>` expectation: a block body
//! parses to its own nodes and never shows a top-level `defmacro_open`. What
//! the grammar leaves out is read as text — the parameters are plain `text` /
//! `named_arg` tokens, and the header they sit on ends at the `{` that opens
//! the body.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tree_sitter::{Parser, Tree};

/// `Editor::scope_id()` of a buffer lang-tscript has claimed: what gates this
/// source, so a `.ts` the extension does not own (TypeScript, or one a
/// `files_associations` glob has taken) is left to its own provider.
pub const SCOPE_ID: &str = "tscript";

/// The most macros one popup carries. Measured on Astra's test code: a
/// `$(defmacro` of its own is worth thirty per file, but a suite calls what
/// its `include`s bring in too, and the widest closure there reads as 569
/// macros over 19 files — so the limit is a runaway guard, not a filter, and
/// the popup shows ten rows and filters as the prefix grows.
pub const MAX_MACROS: usize = 2000;

/// The most files one suite's `include`s are walked to. Nineteen is the
/// deepest closure in Astra's test code; past this the list stops growing
/// anyway, and an include graph that grows without bound is a bug somewhere.
const MAX_INCLUDE_FILES: usize = 32;

/// How deep a chain of `include`s is followed. The real chain is three files
/// deep, and m4 itself sets no limit (`--nesting-limit` defaults to 0, i.e.
/// unlimited) and keeps no visited set, so a self-including file would splice
/// forever: here the visited set is what stops a cycle and this only bounds
/// the walk.
const MAX_INCLUDE_DEPTH: usize = 8;

/// How many included files one session's cache holds before it starts over.
/// A few hundred test files is the whole of Astra's `src/ts`; the cache keeps
/// their parsed declarations, not their text.
const LIBRARY_FILES: usize = 512;

/// The most parameters one header is read to carry. A sanity cap, not a
/// language rule, and not what keeps a lost `{` from reading the file as its
/// parameter list (the `{`, the `)`, the blank line and the shape of a word do
/// that): the widest macro in Astra's test code takes forty-six, so a
/// header read past this is a header that stopped being a header.
const MAX_PARAMS: usize = 64;

/// One parameter of a macro: `airline`, or `mode=regex` with the value the
/// macro substitutes when the caller leaves it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Param {
    pub name: String,
    pub default: Option<String>,
}

/// A `$(defmacro ...)` the buffer declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Macro {
    pub name: String,
    pub params: Vec<Param>,
}

/// What the accepted call has to supply around itself, from the text at the
/// caret: a macro called inside `$(...)` must not open a second call, and one
/// whose `)` is still to come must close the parenthesis the user opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    /// The word being typed follows a `$(`.
    InCall {
        /// No `)` follows on this line, so the item writes one.
        needs_close: bool,
    },
    /// Nothing to call from: the item brings its own `$(...)`.
    Plain,
}

/// A header being read: what `$(defmacro` named, what has followed it, and how
/// far down the file it has reached.
struct Header {
    name: String,
    params: Vec<Param>,
    row: usize,
    /// Where `$(defmacro` sits in the file: what keeps a file's own
    /// declarations in place when an `include(...)` splices others between
    /// them.
    at: usize,
}

/// The macros `lines` alone declares — the file's own view, and what
/// [`library`] answers for a buffer with no path to include from. A buffer on
/// disk reads through `library`, which adds what its `include(...)` lines name.
#[cfg(test)]
fn declarations(lines: &[String]) -> Vec<Macro> {
    let source = lines.join("\n");
    let Some(tree) = parse(&source) else {
        return Vec::new();
    };
    declared(&tree, source.as_bytes())
        .into_iter()
        .map(|(_, macro_)| macro_)
        .collect()
}

/// The `$(defmacro ...)` of an already parsed file, each with the byte its
/// `$(defmacro` sits at — the position an `include(...)` splices against.
fn declared(tree: &tree_sitter::Tree, bytes: &[u8]) -> Vec<(usize, Macro)> {
    let mut out: Vec<(usize, Macro)> = Vec::new();
    let mut header: Option<Header> = None;
    let mut cursor = tree.walk();
    for node in tree.root_node().named_children(&mut cursor) {
        if node.kind() == "defmacro_open" {
            if let Some(done) = header.take() {
                emit(&mut out, done);
            }
            let name = node
                .named_child(0)
                .filter(|n| n.kind() == "name")
                .and_then(|n| n.utf8_text(bytes).ok())
                .unwrap_or_default()
                .to_string();
            header = Some(Header {
                name,
                params: Vec::new(),
                row: node.end_position().row,
                at: node.start_byte(),
            });
            continue;
        }
        let Some(h) = header.as_mut() else { continue };
        // Only a token a header is made of continues it, and only on the line
        // this header has already reached or the one below it: `{`, `)`, a
        // quote or a nested call end it, and so does a blank line, which no
        // real header carries and which is what a `$(defmacro` missing its `{`
        // would otherwise read past. A word that could name no parameter ends
        // it too: the prose that follows a lost `{` is not a parameter list.
        let next = match node.kind() {
            "comment_line" => Some(None),
            "text" | "named_arg"
                if node.start_position().row <= h.row + 1 && h.params.len() < MAX_PARAMS =>
            {
                param(node.utf8_text(bytes).unwrap_or_default()).map(Some)
            }
            _ => None,
        };
        let Some(param) = next else {
            emit(&mut out, header.take().expect("the header matched above"));
            continue;
        };
        h.row = node.end_position().row;
        let Some(param) = param else { continue }; // the `#` note between them
        // `$(defmacro` and its name may sit on separate lines, which the real
        // lexer ignores and the grammar's `optional(name)` cannot cross, so
        // the name arrives as the first token after the open.
        if h.name.is_empty() {
            h.name = param.name;
        } else {
            h.params.push(param);
        }
    }
    if let Some(done) = header.take() {
        emit(&mut out, done);
    }
    out
}

/// Every `include(...)` a file carries at line level, each with the byte it
/// starts at, in the order written — the positions m4 splices at.
///
/// A statement's `include(` only, which the grammar settles on its own: the
/// word inside a `#` note is part of the comment token, and an `include(` that
/// starts a line below a `>>` directive stays a top-level line, because
/// `m4_open` is not one of the tokens a block body is made of. m4, being
/// textual, would splice the call wherever it appears, mid-line or inside
/// expectation text; we follow it where it reads the same and stop short of
/// pulling files in over a body that merely contains the words.
fn include_paths(tree: &tree_sitter::Tree, bytes: &[u8]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    for node in tree.root_node().named_children(&mut cursor) {
        // `include(` is one token of the grammar's m4 rule; the path is the
        // text up to the `)` that closes the call.
        if node.kind() != "m4_open" || node.utf8_text(bytes).ok() != Some("include(") {
            continue;
        }
        let rest = &bytes[node.end_byte()..];
        let Some(end) = rest.iter().position(|&b| b == b')' || b == b'\n') else {
            continue;
        };
        if rest.get(end) != Some(&b')') {
            continue; // m4 would keep looking on the next line; we do not
        }
        // The argument is a path or nothing: m4 reads a `#` as a comment that
        // eats the call and quotes as ordinary characters, and a name with a
        // space in it is a line that stopped being an include.
        let Ok(path) = std::str::from_utf8(&rest[..end]) else {
            continue;
        };
        let path = path.trim();
        if path.is_empty()
            || path
                .chars()
                .any(|c| c.is_whitespace() || matches!(c, '#' | '"' | '\''))
        {
            continue;
        }
        out.push((node.start_byte(), path.to_string()));
    }
    out
}

/// Every macro the suite this buffer belongs to can call: its own
/// `$(defmacro ...)` and every included file's, the first definition of a
/// name winning.
///
/// The order is m4's, not the include order: m4 replaces each `include(...)`
/// with the file's text, so a declaration that sits above the include in the
/// including file is defined before anything the include brings in, and one
/// below it is not — which decides which of two same-named macros wins. That
/// is worth getting right: Astra's `src/ts` reuses 44 macro names across
/// files, and `tscriptc` keeps whichever the flat text defines first
/// (`macroMap.insert`, `tsc_macro_expand.cc:327`). What the order does *not*
/// decide is visibility: `MacroProcessor` makes a whole-`define` pass before
/// it expands anything, so a call may stand above the `include` that brings
/// the macro in.
///
/// The buffer itself is never re-read — it is the `lines` in hand, unsaved
/// edits and all. Only the included files come off disk, and only when their
/// stamp has moved (§ The cache of included files).
pub fn library(path: Option<&Path>, lines: &[String]) -> Vec<Macro> {
    let source = lines.join("\n");
    let Some(tree) = parse(&source) else {
        return Vec::new();
    };
    let bytes = source.as_bytes();
    let mut out: Vec<(Vec<u32>, Macro)> = declared(&tree, bytes)
        .into_iter()
        .map(|(at, macro_)| (vec![at as u32], macro_))
        .collect();
    if let Some(path) = path {
        let from = path.parent().unwrap_or(Path::new("."));
        let mut seen: HashSet<PathBuf> = HashSet::new();
        seen.insert(canonical(path));
        let mut budget = MAX_INCLUDE_FILES;
        for (at, rel) in include_paths(&tree, bytes) {
            let Some(file) = resolve(&rel, from) else {
                continue; // the compiler would stop here; an editor should not
            };
            splice(&file, &[at as u32], 1, &mut seen, &mut budget, &mut out);
        }
    }
    // A position path sorts in exactly the order the spliced text reads: the
    // byte the include stood at, then the byte within the file it brought in.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    let mut names: HashSet<String> = HashSet::new();
    out.into_iter()
        .filter(|(_, m)| names.insert(m.name.clone()))
        .take(MAX_MACROS)
        .map(|(_, macro_)| macro_)
        .collect()
}

/// One included file's declarations, appended to `out` keyed by `prefix` (the
/// position path of the `include(...)` that brought it) followed by the byte
/// each `$(defmacro` sits at. Its own includes are walked the same way.
fn splice(
    file: &Path,
    prefix: &[u32],
    depth: usize,
    seen: &mut HashSet<PathBuf>,
    budget: &mut usize,
    out: &mut Vec<(Vec<u32>, Macro)>,
) {
    if depth > MAX_INCLUDE_DEPTH || *budget == 0 || !seen.insert(canonical(file)) {
        return;
    }
    *budget -= 1;
    let Some(entry) = file_entry(file) else {
        return;
    };
    let dir = file.parent().unwrap_or(Path::new("."));
    for (at, rel) in &entry.includes {
        let Some(nested) = resolve(rel, dir) else {
            continue;
        };
        let mut key = prefix.to_vec();
        key.push(*at);
        splice(&nested, &key, depth + 1, seen, budget, out);
    }
    for (at, macro_) in entry.decls {
        let mut key = prefix.to_vec();
        key.push(at);
        out.push((key, macro_));
    }
}

/// The file an `include(path)` names, found by walking up from the including
/// file's directory until the written path exists under one of them.
///
/// The path is never relative to the including file: every one of Astra's 847
/// include lines writes `ts/macro.ts`-style paths, whether the file sits in
/// `src/ts` or three directories below it, because the compiler inherits m4's
/// search and the tests are always run with `src/` as the working directory
/// (`locallibs/serverlib/src/tscript.cc:44` calls `tscriptc` with no
/// `--include`). Walking up finds that directory without being told it is the
/// root: for `src/ts/pssweb/save_paxes.ts` the written path exists under
/// `src/`, which is the third ancestor — and all 847 lines resolve this way.
fn resolve(rel: &str, from: &Path) -> Option<PathBuf> {
    let mut dir = Some(from);
    while let Some(d) = dir {
        let candidate = d.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = d.parent();
    }
    None
}

/// What one included file contributes, and when it was read.
#[derive(Clone)]
struct Entry {
    stamp: (SystemTime, u64),
    decls: Vec<(u32, Macro)>,
    includes: Vec<(u32, String)>,
}

thread_local! {
    /// One pass per completion ask, so the ten-odd files a suite includes are
    /// read once and then only stat'd: a keystroke costs a stat per included
    /// file and a re-read only of the one whose mtime and length moved. The
    /// same trade `Editor::disk_changed_externally` makes about reloading.
    static LIBRARY: RefCell<HashMap<PathBuf, Entry>> = RefCell::new(HashMap::new());
}

/// An included file's declarations and includes, read from disk (decoded the
/// way the editor decodes the file, so a CP866 test library reads as its own
/// text) and kept until its stamp moves. `None` for what the editor would not
/// open as text either.
fn file_entry(file: &Path) -> Option<Entry> {
    let key = canonical(file);
    let stamp = stamp(file)?;
    if let Some(hit) = LIBRARY.with(|cache| {
        cache
            .borrow()
            .get(&key)
            .filter(|entry| entry.stamp == stamp)
            .cloned()
    }) {
        return Some(hit);
    }
    let text = crate::widgets::editor::read_text_for_listing(file)?;
    let entry = match parse(&text) {
        Some(tree) => {
            let bytes = text.as_bytes();
            Entry {
                stamp,
                decls: declared(&tree, bytes)
                    .into_iter()
                    .map(|(at, macro_)| (at as u32, macro_))
                    .collect(),
                includes: include_paths(&tree, bytes)
                    .into_iter()
                    .map(|(at, rel)| (at as u32, rel))
                    .collect(),
            }
        }
        None => Entry {
            stamp,
            decls: Vec::new(),
            includes: Vec::new(),
        },
    };
    LIBRARY.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() >= LIBRARY_FILES {
            cache.clear();
        }
        cache.insert(key, entry.clone());
    });
    Some(entry)
}

/// A file's identity, as `Editor::disk_stamp_of` reads it: mtime and length.
fn stamp(file: &Path) -> Option<(SystemTime, u64)> {
    let meta = std::fs::metadata(file).ok()?;
    if !meta.is_file() {
        return None;
    }
    Some((meta.modified().ok()?, meta.len()))
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Where the caret stands for a call: `caret` is a char column in `line`, and
/// the word before it is the prefix the popup will replace.
pub fn context_at(line: &str, caret: usize) -> Context {
    let before: Vec<char> = line.chars().take(caret).collect();
    let mut upto = before.len();
    while upto > 0 && is_word_char(before[upto - 1]) {
        upto -= 1;
    }
    if !before[..upto].ends_with(&['$', '(']) {
        return Context::Plain;
    }
    let closed = line
        .chars()
        .skip(caret)
        .find(|c| !c.is_whitespace())
        .is_some_and(|c| c == ')');
    Context::InCall {
        needs_close: !closed,
    }
}

/// The items for `macros` at a caret in `ctx`: each a call, one tab stop per
/// parameter, the macro's own default pre-selected where it has one. Left out
/// are the macros the typed `prefix` is not the beginning of — the popup's own
/// filter is a prefix match too, but cutting here is what keeps the list
/// inside [`MAX_MACROS`] for a file declaring more.
pub fn items(macros: &[Macro], prefix: &str, ctx: Context) -> Vec<crate::lsp::CompletionItem> {
    let needle = prefix.to_lowercase();
    macros
        .iter()
        .filter(|m| needle.is_empty() || m.name.to_lowercase().starts_with(&needle))
        .take(MAX_MACROS)
        .map(|m| item(m, ctx))
        .collect()
}

fn item(m: &Macro, ctx: Context) -> crate::lsp::CompletionItem {
    // A snippet item is what makes the accept path take the popup's prefix off
    // the line and drive the tab stops through the editor's snippet engine.
    let mut body = String::new();
    let close = match ctx {
        Context::Plain => {
            body.push_str("$(");
            true
        }
        Context::InCall { needs_close } => needs_close,
    };
    body.push_str(&m.name);
    for (i, p) in m.params.iter().enumerate() {
        let stop = i + 1;
        match &p.default {
            Some(value) => body.push_str(&format!(" {}=${{{stop}:{}}}", p.name, escape(value))),
            None => body.push_str(&format!(" {}=${stop}", p.name)),
        }
    }
    if close {
        body.push(')');
    }
    let detail = if m.params.is_empty() {
        None
    } else {
        Some(
            m.params
                .iter()
                .map(|p| match &p.default {
                    Some(value) => format!("{}={value}", p.name),
                    None => p.name.clone(),
                })
                .collect::<Vec<_>>()
                .join(" "),
        )
    };
    crate::lsp::CompletionItem {
        label: m.name.clone(),
        detail,
        insert_text: Some(body),
        // The popup filters on the word typed, which here is the macro's name
        // alone: the call's `$(` and its arguments are the item's doing, not
        // something the user is typing toward.
        filter_text: Some(m.name.clone()),
        kind: Some(lsp_types::CompletionItemKind::FUNCTION),
        is_snippet: true,
        ..Default::default()
    }
}

/// Whether a call is open on the line up to `caret`: a `$(`, `(` or `{` whose
/// closer has not come yet. The cheap question that decides whether a typed
/// space is worth reading the buffer for parameter hints.
pub fn call_open_ahead(line: &str, caret: usize) -> bool {
    let chars: Vec<char> = line.chars().take(caret).collect();
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '$' if chars.get(i + 1) == Some(&'(') => {
                depth += 1;
                i += 1;
            }
            '(' | '{' => depth += 1,
            ')' | '}' if depth > 0 => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    depth > 0
}

/// The call the caret stands in, for parameter hints: the popup's label and
/// the parameter the caret is typing into. `macros` is what the suite can
/// call, [`library`] or [`declarations`] of the buffer alone; `None` is the
/// answer that closes the popup — outside a call, while its name is still
/// being typed, or for a built-in's call, whose parameters no file holds.
pub fn signature(
    lines: &[String],
    caret: (usize, usize),
    macros: &[Macro],
) -> Option<crate::lsp::manager::SignatureInfo> {
    let (_, frames) = open_frames(lines, caret)?;
    // The innermost named construct is the call being typed; a `{...}` group
    // inside it carries no name and is passed over. A name with no declaration
    // is a built-in or a half-typed name, and neither has parameters here.
    let frame = frames.iter().rev().find(|f| f.name.is_some())?;
    let name = frame.name.as_deref()?;
    let macro_ = macros.iter().find(|m| m.name == name)?;
    let (label, params) = label(name, &macro_.params);
    // A `mode=regex` under the caret names its own parameter; otherwise the
    // count of closed arguments is the position the caret is typing into.
    let active = frame
        .named
        .as_deref()
        .and_then(|want| macro_.params.iter().position(|p| p.name == want))
        .or_else(|| (frame.arguments < macro_.params.len()).then_some(frame.arguments))
        .and_then(|i| params.get(i).copied());
    Some(crate::lsp::manager::SignatureInfo {
        label,
        active_param: active,
    })
}

/// The arguments the call the caret stands in still expects, as completion
/// items: the macro's own parameters in the order it declares them, minus the
/// ones this call has supplied — by name, or positionally by a bare word,
/// which is how the compiler fills them (`GetMacroParams` gives a positional
/// argument to the first parameter still free). The arguments are the list
/// then, rather than the file's vocabulary.
///
/// Empty where that would only be noise: outside a call, in a call of a name
/// the suite does not declare (a built-in, whose arguments no file here
/// describes), while a nested call is still being named, inside a `{...}`
/// group, inside the value of a `name=` already chosen, and once every
/// parameter has been given.
pub fn parameters(
    lines: &[String],
    caret: (usize, usize),
    macros: &[Macro],
) -> Vec<crate::lsp::CompletionItem> {
    missing_arguments(lines, caret, macros).unwrap_or_default()
}

fn missing_arguments(
    lines: &[String],
    caret: (usize, usize),
    macros: &[Macro],
) -> Option<Vec<crate::lsp::CompletionItem>> {
    let (_, frames) = open_frames(lines, caret)?;
    // Only the construct the caret actually stands in. In `$(flt_task_log $(ge|`
    // that is the nested call being named, whose arguments are not what the
    // user is choosing.
    let frame = frames.last()?;
    if frame.named.is_some() {
        return None;
    }
    let name = frame.name.as_deref()?;
    let macro_ = macros.iter().find(|m| m.name == name)?;
    let mut left: Vec<&Param> = macro_
        .params
        .iter()
        .filter(|p| !frame.named_all.iter().any(|n| n == &p.name))
        .collect();
    for _ in 0..frame.bare.min(left.len()) {
        left.remove(0);
    }
    Some(left.iter().map(|p| param_item(p)).collect())
}

/// The open constructs around the caret, innermost last, each knowing the
/// arguments it has taken before the caret.
///
/// The grammar has no node holding a call's arguments — `$(` is one token and
/// every argument sits beside it — so the call the caret stands in is rebuilt
/// from the balance of `$(`, `(` and `{` against `)` and `}`, one frame per
/// open construct. A nested call or a `{...}` group counts as the one argument
/// it is, and `mode=$(xml_encode x)` stays one argument too: the call there is
/// the value of the name in front of it, not a second argument.
fn open_frames(lines: &[String], caret: (usize, usize)) -> Option<(String, Vec<Frame>)> {
    let source = lines.join("\n");
    let tree = parse(&source)?;
    let bytes = source.as_bytes();
    let at = byte_of(&source, caret);
    let mut frames: Vec<Frame> = Vec::new();
    let mut cursor = tree.walk();
    for node in tree.root_node().named_children(&mut cursor) {
        if node.start_byte() >= at {
            break;
        }
        let text = node.utf8_text(bytes).unwrap_or_default();
        let opens = matches!(node.kind(), "call_open" | "paren_open")
            || (node.kind() == "brace" && text == "{");
        let closes = node.kind() == "paren_close" || (node.kind() == "brace" && text == "}");
        if closes {
            // The construct that closed was one argument of the one around it —
            // unless the argument right before it stopped at an `=`.
            frames.pop();
            if let Some(outer) = frames.last_mut() {
                if !outer.value_follows {
                    outer.arguments += 1;
                    outer.bare += 1;
                }
                outer.value_follows = false;
            }
            continue;
        }
        if opens {
            let name = node
                .named_child(0)
                .filter(|n| n.kind() == "name")
                .and_then(|n| n.utf8_text(bytes).ok())
                .map(|name| name.to_string());
            // The group opening is not yet an argument of the frame around it:
            // it becomes one when it closes, which it does not do before the
            // caret if the caret is already inside it.
            frames.push(Frame {
                name,
                args_from: node.end_byte(),
                ..Default::default()
            });
            continue;
        }
        let Some(frame) = frames.last_mut() else {
            continue;
        };
        if node.start_byte() < frame.args_from {
            continue; // the header of a `$(defmacro ...)` is not arguments
        }
        if node.kind() == "named_arg" {
            let assigned = text.split('=').next().unwrap_or_default().to_string();
            if !assigned.is_empty() && !frame.named_all.contains(&assigned) {
                frame.named_all.push(assigned);
            }
            frame.value_follows = bytes.get(node.end_byte()) == Some(&b'(');
            if node.start_byte() < at && node.end_byte() >= at {
                frame.named = Some(text.split('=').next().unwrap_or_default().to_string());
            }
        } else {
            frame.value_follows = false;
        }
        // An argument counts as supplied once it has closed. The node that
        // ends at the caret is the one under it, still being written — `t` in
        // `$(flt_task_log t` is a parameter's name being typed, not the first
        // argument already given away.
        if node.end_byte() < at {
            frame.arguments += 1;
            if !text.contains('=') {
                frame.bare += 1;
            }
        }
    }
    Some((source, frames))
}

/// One open construct around the caret, and what it has taken so far.
#[derive(Default)]
struct Frame {
    /// The name of a `$(name ...`; `None` for a `(` or a `{` group.
    name: Option<String>,
    /// Where its arguments begin, past a `$(defmacro ...)` header.
    args_from: usize,
    arguments: usize,
    /// Of those, the ones written without a name, which the compiler hands to
    /// the first parameter still free.
    bare: usize,
    /// Every parameter this call has named, before the caret or under it.
    named_all: Vec<String>,
    /// The parameter a `name=value` argument under the caret names.
    named: Option<String>,
    /// The last argument ended at an `=`, so what follows is its value.
    value_follows: bool,
}

/// One parameter as the argument it stands for: `mode=regex`, the default a
/// snippet stop of its own, so accepting writes the argument and the caret is
/// already on the value to change. The default goes in rather than being left
/// out: to the compiler `mode=` assigns the empty string, and only an absent
/// `mode` lets the default stand.
fn param_item(p: &Param) -> crate::lsp::CompletionItem {
    let body = match &p.default {
        Some(value) => format!("{}=${{1:{}}}", p.name, escape(value)),
        None => format!("{}=$1", p.name),
    };
    crate::lsp::CompletionItem {
        label: p.name.clone(),
        detail: p.default.as_ref().map(|value| format!("={value}")),
        insert_text: Some(body),
        // Filtered on the parameter's name, which is the word being typed;
        // the `=` and the value are this item's doing.
        filter_text: Some(p.name.clone()),
        kind: Some(lsp_types::CompletionItemKind::FIELD),
        is_snippet: true,
        ..Default::default()
    }
}

/// The popup's label, `flt_task_log(tlg_type, mode=regex)`, with the char
/// range of each parameter in it, which is what the widget bolds.
fn label(name: &str, params: &[Param]) -> (String, Vec<(usize, usize)>) {
    let mut label = format!("{name}(");
    let mut ranges = Vec::with_capacity(params.len());
    for (i, p) in params.iter().enumerate() {
        if i > 0 {
            label.push_str(", ");
        }
        let start = label.chars().count();
        label.push_str(&p.name);
        if let Some(value) = &p.default {
            label.push('=');
            label.push_str(value);
        }
        ranges.push((start, label.chars().count()));
    }
    label.push(')');
    (label, ranges)
}

/// The byte offset of a `(row, char column)` caret in `source`.
fn byte_of(source: &str, caret: (usize, usize)) -> usize {
    let before = source.split('\n').take(caret.0).map(|line| line.len() + 1);
    let within = source
        .split('\n')
        .nth(caret.0)
        .map_or_else(String::new, |line| {
            line.chars().take(caret.1).collect::<String>()
        });
    before.sum::<usize>() + within.len()
}

/// `text` as a snippet placeholder, whose grammar reads `$`, `}` and `\` as
/// syntax: a tscript default is full of them (`mode=$(cache MODE)`).
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '$' | '}' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The editor's own word: what the popup's prefix, and so the text this
/// module replaces on accept, covers.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The grammar's own shape for a name (`[A-Za-z_0-9][A-Za-z0-9_]*`), which is
/// also what tells a parameter from the prose a header gone wrong would read.
fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn param(token: &str) -> Option<Param> {
    let (name, default) = match token.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (token, None),
    };
    is_name(name).then(|| Param {
        name: name.to_string(),
        default: default.filter(|value| !value.is_empty()).map(String::from),
    })
}

fn emit(out: &mut Vec<(usize, Macro)>, header: Header) {
    if !is_name(&header.name)
        || out.len() >= MAX_MACROS
        || out.iter().any(|(_, m)| m.name == header.name)
    {
        return;
    }
    out.push((
        header.at,
        Macro {
            name: header.name,
            params: header.params,
        },
    ));
}

fn parse(source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    // The handle the colours and grow-selection walk: reading declarations out
    // of the same tree means a comment or a block body is the grammar's
    // problem once, not every consumer's.
    parser
        .set_language(&crate::highlight::language_for(
            crate::highlight::LangKind::Tscript,
        ))
        .ok()?;
    parser.parse(source, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    fn declared(name: &str, params: &[&str]) -> Macro {
        Macro {
            name: name.into(),
            params: params
                .iter()
                .map(|p| param(p).expect("a test parameter is shaped like one"))
                .collect(),
        }
    }

    #[test]
    fn reads_a_declaration_and_every_parameter_on_its_header() {
        let found = declarations(&lines(
            "$(defmacro flt_task_log tlg_type mode=regex {\n$(set enc 1)\n})",
        ));
        assert_eq!(
            found,
            vec![declared("flt_task_log", &["tlg_type", "mode=regex"])]
        );
    }

    /// The header form `src/ts/typeb_scd/common.ts` is written in: one
    /// parameter per line, a `#` note after one of them, the `{` below.
    #[test]
    fn reads_a_header_written_one_parameter_per_line() {
        let src = "$(defmacro PREPARE_SPP_FLIGHT_AFTER_PNL\n  airline\n  flt_no\n  time_dep  #формат даты\n  time_arr=now\n{\n})\n";
        let found = declarations(&lines(src));
        assert_eq!(
            found,
            vec![declared(
                "PREPARE_SPP_FLIGHT_AFTER_PNL",
                &["airline", "flt_no", "time_dep", "time_arr=now"]
            )]
        );
    }

    /// `$(defmacro` and its name may sit on separate lines; the real lexer does
    /// not care, the grammar's `optional(name)` cannot cross the break, so the
    /// name is what the line below starts with.
    #[test]
    fn takes_the_name_from_the_line_below_when_the_open_leaves_it_off() {
        let found = declarations(&lines("$(defmacro\n  TWO\n  c\n{\n})"));
        assert_eq!(found, vec![declared("TWO", &["c"])]);
    }

    /// The `)` of a declaration written without braces ends the header: no
    /// parameter list runs on into the lines below it.
    #[test]
    fn a_header_ends_at_the_paren_of_a_declaration_written_without_braces() {
        let found = declarations(&lines("$(defmacro FOUR deep=1)\nsome_text\nmore_text"));
        assert_eq!(found, vec![declared("FOUR", &["deep=1"])]);
    }

    /// The same words inside a `>>` expectation are the output the run is
    /// compared against, not a declaration.
    #[test]
    fn leaves_alone_what_a_block_body_carries() {
        let found = declarations(&lines(
            ">>  some output\n$(defmacro INSIDE_BLOCK x)\n\n$(defmacro REAL a)",
        ));
        assert_eq!(found, vec![declared("REAL", &["a"])]);
    }

    /// A second `$(defmacro X` that only changes a request's body is not a
    /// second vocabulary word, and a declaration whose `{` never came cannot
    /// make parameters of the prose below it.
    #[test]
    fn keeps_the_first_definition_and_does_not_run_away_without_a_brace() {
        let found = declarations(&lines(
            "$(defmacro X a)\n!! one\n$(defmacro X b)\nplain words here\nmore words",
        ));
        assert_eq!(found, vec![declared("X", &["a"])]);
    }

    #[test]
    fn offers_the_call_the_caret_is_already_inside() {
        let found = declarations(&lines("$(defmacro flt_task_log tlg_type mode=regex {\n})"));
        let items = items(&found, "flt", context_at("$(flt", 5));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].label, "flt_task_log");
        assert_eq!(
            items[0].detail.as_deref(),
            Some("tlg_type mode=regex"),
            "the row shows what the macro takes"
        );
        assert_eq!(
            items[0].insert_text.as_deref(),
            Some("flt_task_log tlg_type=$1 mode=${2:regex})"),
            "the `$(` the user typed opens it, so the item only closes it"
        );
        assert_eq!(items[0].filter_text.as_deref(), Some("flt_task_log"));
        assert!(items[0].is_snippet, "the parameters are tab stops");
    }

    /// Nothing opened a call, so the item brings both parentheses.
    #[test]
    fn a_macro_offered_where_no_call_is_open_comes_with_its_own() {
        let found = declarations(&lines("$(defmacro USER_STATUS\n)"));
        let items = items(&found, "", context_at("$(set x ", 8));
        assert_eq!(items[0].insert_text.as_deref(), Some("$(USER_STATUS)"));
    }

    /// `$(flt)` already has its `)`, where a second one would match nothing;
    /// a nested call, and a caret off the `$(`, are the other two readings.
    #[test]
    fn closes_a_call_only_when_the_paren_is_still_missing() {
        assert_eq!(
            context_at("$(flt)", 5),
            Context::InCall { needs_close: false }
        );
        assert_eq!(
            context_at("$(set x $(flt", 12),
            Context::InCall { needs_close: true }
        );
        assert_eq!(context_at("$(flt ", 6), Context::Plain);
    }

    /// A tscript default is often another call's text, and the snippet engine
    /// reads `$` and `\` as syntax: the value the user meant to keep has to
    /// survive as text.
    #[test]
    fn a_default_the_snippet_engine_would_read_as_syntax_is_kept_as_text() {
        let found = declarations(&lines("$(defmacro M day=$today path=a\\b)"));
        let items = items(&found, "", Context::Plain);
        assert_eq!(
            items[0].insert_text.as_deref(),
            Some("$(M day=${1:\\$today} path=${2:a\\\\b})")
        );
        assert_eq!(
            items[0].detail.as_deref(),
            Some("day=$today path=a\\b"),
            "the row shows the default as the file writes it"
        );
    }

    /// `text` with the caret marked by `|`, as the buffer and the `(row,
    /// column)` the marker stands for.
    fn at_caret(text: &str) -> (Vec<String>, (usize, usize)) {
        let mut lines = Vec::new();
        let mut caret = (0, 0);
        for (row, line) in text.lines().enumerate() {
            let chars: Vec<char> = line.chars().collect();
            match chars.iter().position(|&c| c == '|') {
                Some(col) => {
                    caret = (row, col);
                    lines.push(chars.iter().filter(|&&c| c != '|').collect());
                }
                None => lines.push(line.to_string()),
            }
        }
        (lines, caret)
    }

    fn hinted(src: &str) -> crate::lsp::manager::SignatureInfo {
        let (buf, caret) = at_caret(src);
        signature(&buf, caret, &declarations(&buf))
            .expect("the caret stands in a call the buffer declares")
    }

    fn bolded(sig: &crate::lsp::manager::SignatureInfo) -> String {
        let (start, end) = sig.active_param.expect("a parameter is highlighted");
        sig.label.chars().skip(start).take(end - start).collect()
    }

    #[test]
    fn the_hint_lists_the_parameters_and_bolds_the_one_being_typed() {
        let sig = hinted(
            "$(defmacro flt_task_log tlg_type mode=regex\n{\n})\n$(flt_task_log |pax mode=regex)",
        );
        assert_eq!(sig.label, "flt_task_log(tlg_type, mode=regex)");
        assert_eq!(bolded(&sig), "tlg_type");

        let sig = hinted(
            "$(defmacro flt_task_log tlg_type mode=regex\n{\n})\n$(flt_task_log pax mode=|regex)",
        );
        assert_eq!(bolded(&sig), "mode=regex", "the default shows in the row");
    }

    /// Arguments are separated by whitespace in this language, so an argument
    /// closed is what moves the hint along — and a nested call or a `{...}`
    /// group is one argument, not as many tokens as it holds.
    #[test]
    fn a_closed_argument_moves_the_hint_and_a_nested_call_counts_once() {
        let declared = "$(defmacro flt_task_log tlg_type mode=regex\n{\n})\n";
        assert_eq!(
            bolded(&hinted(&format!("{declared}$(flt_task_log pax |"))),
            "mode=regex"
        );
        assert_eq!(
            bolded(&hinted(&format!(
                "{declared}$(flt_task_log $(get point_dep) |"
            ))),
            "mode=regex",
            "the nested call is the first argument"
        );
        assert_eq!(
            bolded(&hinted(&format!(
                "{declared}$(flt_task_log pax {{ raw | text"
            ))),
            "mode=regex",
            "a group being written is the second argument"
        );
    }

    /// A `name=value` argument names the parameter it fills, wherever it sits.
    #[test]
    fn a_named_argument_names_its_own_parameter() {
        let sig = hinted(
            "$(defmacro flt_task_log tlg_type mode=regex\n{\n})\n$(flt_task_log mode=|regex)",
        );
        assert_eq!(bolded(&sig), "mode=regex");
    }

    /// Nothing is hinted outside a call, in a built-in's call (its parameters
    /// are not in the file to read), or while the name is still being typed.
    #[test]
    fn hints_are_silent_where_they_have_nothing_to_say() {
        let declared = "$(defmacro flt_task_log tlg_type\n)\n$(USER_ROLE)\n";
        for src in [
            format!("{declared}$(flt_task_log pax)|  more"),
            format!("{declared}$(set |x 1)"),
            format!("{declared}$(flt_ta|"),
        ] {
            let (buf, caret) = at_caret(&src);
            assert!(
                signature(&buf, caret, &declarations(&buf)).is_none(),
                "{src:?}"
            );
        }
    }

    /// Past the last parameter the macro takes, the row still says what the
    /// call is, with nothing bolded: too many positional arguments is what the
    /// compiler will object to, and the row is where the user sees why.
    #[test]
    fn past_the_last_parameter_the_row_stays_without_a_highlight() {
        let sig = hinted("$(defmacro flt_task_log tlg_type\n)\n$(flt_task_log a b |");
        assert_eq!(sig.label, "flt_task_log(tlg_type)");
        assert_eq!(sig.active_param, None);
    }

    #[test]
    fn a_macro_taking_nothing_shows_its_empty_parameter_list() {
        let sig = hinted("$(defmacro USER_ROLE\n)\n$(USER_ROLE |");
        assert_eq!(sig.label, "USER_ROLE()");
        assert_eq!(sig.active_param, None);
    }

    #[test]
    fn an_open_call_on_the_line_is_the_cheap_question_a_space_asks() {
        assert!(call_open_ahead("$(flt_task_log pax", 17));
        assert!(call_open_ahead("$(M { a", 7));
        assert!(!call_open_ahead("$(flt_task_log pax)", 19), "closed");
        assert!(!call_open_ahead("$(a) + $(b", 6), "the second one is open");
        assert!(call_open_ahead("$(a) + $(b", 10));
    }

    /// A suite as it lives on disk: `files` written under a temp root, in the
    /// layout Astra's tests use — the suite in `src/ts/...`, the `include`
    /// paths written from `src/` — and the macros its buffer can call.
    fn suite_names(open: &str, files: &[(&str, &str)]) -> Vec<String> {
        let tmp = tempfile::tempdir().expect("a temp suite");
        for (rel, text) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("a parent")).expect("mkdir");
            std::fs::write(&path, text).expect("write");
        }
        let buffer = tmp.path().join(open);
        let lines = std::fs::read_to_string(&buffer)
            .expect("the suite")
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>();
        crate::tscript_suggest::library(Some(&buffer), &lines)
            .into_iter()
            .map(|m| m.name)
            .collect()
    }

    /// One `include(ts/lib.ts)` and the macro it names: m4 splices the file's
    /// text at the include, so what the library declares is part of the suite.
    #[test]
    fn macros_from_an_included_file_answer_with_the_rest() {
        let names = suite_names(
            "src/ts/checkin.ts",
            &[
                ("src/ts/lib.ts", "$(defmacro FROM_LIB a b\n{\n})\n"),
                (
                    "src/ts/checkin.ts",
                    "include(ts/lib.ts)\n$(defmacro LOCAL x\n{\n})\n$(FROM_LIB 1 2)\n",
                ),
            ],
        );
        assert_eq!(names, ["FROM_LIB", "LOCAL"], "the include comes first");
    }

    /// Which copy of a reused name survives is decided by the spliced text, not
    /// by the file it sits in: `tscriptc` keeps the first definition
    /// (`macroMap.insert` never overwrites), so a declaration above the
    /// `include` wins over the library's and one below it loses. Astra's
    /// `src/ts` reuses 44 names this way. The two copies are told apart by
    /// their parameters.
    #[test]
    fn the_first_definition_of_a_reused_name_wins_where_it_stands() {
        let shared = |buffer: &str| {
            let tmp = tempfile::tempdir().expect("a temp suite");
            std::fs::create_dir_all(tmp.path().join("src/ts")).expect("mkdir");
            std::fs::write(
                tmp.path().join("src/ts/lib.ts"),
                "$(defmacro SHARED from_lib\n{\n})\n",
            )
            .expect("write");
            std::fs::write(tmp.path().join("src/ts/checkin.ts"), buffer).expect("write");
            let path = tmp.path().join("src/ts/checkin.ts");
            let lines: Vec<String> = std::fs::read_to_string(&path)
                .expect("the suite")
                .lines()
                .map(str::to_string)
                .collect();
            crate::tscript_suggest::library(Some(&path), &lines)
                .into_iter()
                .find(|m| m.name == "SHARED")
                .map(|m| m.params[0].name.clone())
                .expect("SHARED is offered")
        };
        assert_eq!(
            shared("$(defmacro SHARED from_buffer\n{\n})\ninclude(ts/lib.ts)\n"),
            "from_buffer",
            "declared above the include, so it is the first definition"
        );
        assert_eq!(
            shared("include(ts/lib.ts)\n$(defmacro SHARED from_buffer\n{\n})\n"),
            "from_lib",
            "the library's copy is spliced in above it"
        );
    }

    /// The written path is never relative to the including file: every include
    /// line in Astra's test code writes `ts/...` even from three directories
    /// down, so the path is looked for in each ancestor directory in turn.
    #[test]
    fn an_include_path_is_found_from_the_ancestor_that_has_it() {
        let names = suite_names(
            "src/ts/pssweb/save_paxes.ts",
            &[
                ("src/ts/lib.ts", "$(defmacro FROM_LIB a\n{\n})\n"),
                (
                    "src/ts/pssweb/save_paxes.ts",
                    "include(ts/lib.ts)\n$(defmacro LOCAL x\n{\n})\n",
                ),
            ],
        );
        assert!(names.contains(&"FROM_LIB".to_string()));
    }

    /// A chain three files deep, which is the deepest real one.
    #[test]
    fn a_chain_of_includes_is_walked_to_its_end() {
        let names = suite_names(
            "src/ts/a.ts",
            &[
                ("src/ts/a.ts", "include(ts/b.ts)\n"),
                ("src/ts/b.ts", "include(ts/c.ts)\n$(defmacro HOP_B\n{\n})\n"),
                ("src/ts/c.ts", "$(defmacro HOP_C\n{\n})\n"),
            ],
        );
        assert_eq!(names, ["HOP_C", "HOP_B"]);
    }

    /// Two things stop the walk that m4 leaves running: a cycle (m4 keeps no
    /// visited set and defaults to unlimited nesting) and a chain of unusual
    /// depth. Either way the list has to come back.
    #[test]
    fn a_cycle_or_a_deep_chain_stops_at_the_limit() {
        let cyclic = suite_names(
            "src/ts/a.ts",
            &[
                ("src/ts/a.ts", "include(ts/b.ts)\n$(defmacro A\n{\n})\n"),
                (
                    "src/ts/b.ts",
                    "include(ts/a.ts)\ninclude(ts/b.ts)\n$(defmacro B\n{\n})\n",
                ),
            ],
        );
        assert_eq!(
            cyclic,
            ["B", "A"],
            "b.ts is spliced where the include stands"
        );

        let mut files = Vec::new();
        for i in 0..12 {
            files.push(format!("src/ts/hop{i}.ts"));
        }
        let texts: Vec<String> = (0..12)
            .map(|i| {
                if i == 11 {
                    "$(defmacro HOP_11\n{\n})\n".to_string()
                } else {
                    format!(
                        "include(ts/hop{}.ts)\n$(defmacro HOP_{1}\n{{\n}}\n)\n",
                        i + 1,
                        i
                    )
                }
            })
            .collect();
        let pairs: Vec<(&str, &str)> = files
            .iter()
            .zip(texts.iter())
            .map(|(f, t)| (f.as_str(), t.as_str()))
            .collect();
        let deep = suite_names("src/ts/hop0.ts", &pairs);
        assert!(deep.contains(&"HOP_1".to_string()));
        assert_eq!(
            deep.len(),
            crate::tscript_suggest::MAX_INCLUDE_DEPTH + 1,
            "the buffer's own plus one file per depth"
        );
        assert!(!deep.contains(&"HOP_11".to_string()));
    }

    /// What the grammar decides on its own, rather than by a rule here: the
    /// `include` inside a `#` note is part of the comment token, and the line
    /// below a `>>` directive is still a line of its own, because `include(`
    /// is not one of the tokens a block body is made of. An argument that is
    /// not a path is an argument m4 could not open either.
    #[test]
    fn a_note_carries_no_include_and_a_block_line_still_does() {
        let names = suite_names(
            "src/ts/checkin.ts",
            &[
                ("src/ts/lib.ts", "$(defmacro FROM_LIB a\n{\n})\n"),
                ("src/ts/note.ts", "$(defmacro FROM_NOTE a\n{\n})\n"),
                ("src/ts/not a path.ts", "$(defmacro FROM_SPACES a\n{\n})\n"),
                (
                    "src/ts/checkin.ts",
                    "# include(ts/note.ts)\n$(send_msg)\n>>  mode=regex\ninclude(ts/lib.ts)\n\ninclude(ts/not a path.ts)\n$(defmacro LOCAL x\n{\n})\n",
                ),
            ],
        );
        assert!(
            names.contains(&"FROM_LIB".to_string()),
            "the line under a `>>` block is a line: {names:?}"
        );
        assert!(
            !names.contains(&"FROM_NOTE".to_string()),
            "a note is a note: {names:?}"
        );
        assert!(
            !names.contains(&"FROM_SPACES".to_string()),
            "a path with a space in it is no include: {names:?}"
        );
    }

    /// The compiler aborts the whole run on an include it cannot open; an
    /// editor keeps completing from what it can read.
    #[test]
    fn an_include_that_is_not_there_costs_nothing() {
        let names = suite_names(
            "src/ts/checkin.ts",
            &[(
                "src/ts/checkin.ts",
                "include(ts/no_such_library.ts)\n$(defmacro LOCAL x\n{\n})\n",
            )],
        );
        assert_eq!(names, ["LOCAL"]);
    }

    /// The cache of included files is keyed by mtime and length, so saving a
    /// library changes what the suite offers without a relaunch.
    #[test]
    fn a_library_saved_afterwards_is_read_again() {
        let tmp = tempfile::tempdir().expect("a temp suite");
        std::fs::create_dir_all(tmp.path().join("src/ts")).expect("mkdir");
        std::fs::write(
            tmp.path().join("src/ts/lib.ts"),
            "$(defmacro FIRST\n{\n})\n",
        )
        .expect("write");
        std::fs::write(tmp.path().join("src/ts/checkin.ts"), "include(ts/lib.ts)\n")
            .expect("write");
        let buffer = tmp.path().join("src/ts/checkin.ts");
        let lines: Vec<String> = std::fs::read_to_string(&buffer)
            .expect("the suite")
            .lines()
            .map(str::to_string)
            .collect();
        let names = || {
            crate::tscript_suggest::library(Some(&buffer), &lines)
                .into_iter()
                .map(|m| m.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(), ["FIRST"]);
        std::fs::write(
            tmp.path().join("src/ts/lib.ts"),
            "$(defmacro SECOND_LONGER\n{\n})\n",
        )
        .expect("rewrite");
        assert_eq!(names(), ["SECOND_LONGER"]);
    }

    /// A call of a macro that only the library declares gets its parameter
    /// hints from it — the same set completion offers.
    #[test]
    fn a_library_macro_call_hints_the_librarys_parameters() {
        let tmp = tempfile::tempdir().expect("a temp suite");
        std::fs::create_dir_all(tmp.path().join("src/ts")).expect("mkdir");
        std::fs::write(
            tmp.path().join("src/ts/lib.ts"),
            "$(defmacro flt_task_log tlg_type mode=regex\n{\n})\n",
        )
        .expect("write");
        std::fs::write(
            tmp.path().join("src/ts/checkin.ts"),
            "include(ts/lib.ts)\n$(flt_task_log pax |",
        )
        .expect("write");
        let buffer = tmp.path().join("src/ts/checkin.ts");
        let lines: Vec<String> = std::fs::read_to_string(&buffer)
            .expect("the suite")
            .lines()
            .map(str::to_string)
            .collect();
        let caret = (1, lines[1].chars().count() - 1);
        let macros = crate::tscript_suggest::library(Some(&buffer), &lines);
        let sig = signature(&lines, caret, &macros).expect("the library declares it");
        assert_eq!(sig.label, "flt_task_log(tlg_type, mode=regex)");
    }

    /// The arguments a call still needs, as the list it types toward: the
    /// macro's own parameters, in its order, each writing `name=` and, where
    /// the macro has one, its default as a stop to type over.
    #[test]
    fn a_call_offers_the_arguments_it_still_needs() {
        let declared = "$(defmacro flt_task_log tlg_type mode=regex\n)\n";
        let items = |src: &str| {
            let (buf, caret) = at_caret(&format!("{declared}{src}"));
            parameters(&buf, caret, &declarations(&buf))
        };
        let labels =
            |src: &str| -> Vec<String> { items(src).into_iter().map(|i| i.label).collect() };
        assert_eq!(labels("$(flt_task_log |"), ["tlg_type", "mode"]);
        assert_eq!(
            labels("$(flt_task_log t|"),
            ["tlg_type", "mode"],
            "the letters typed are the popup's prefix, not this list's filter: `t` \
             names an argument being written, it has not been given yet"
        );

        let mode = items("$(flt_task_log |").into_iter().nth(1).expect("mode");
        assert_eq!(mode.label, "mode");
        assert_eq!(mode.detail.as_deref(), Some("=regex"));
        assert_eq!(
            mode.insert_text.as_deref(),
            Some("mode=${1:regex}"),
            "the default goes in as a stop: an empty `mode=` would assign the empty string"
        );
        assert!(mode.is_snippet);
        assert_eq!(mode.filter_text.as_deref(), Some("mode"));
        assert_eq!(mode.text_edit, None, "the popup's own prefix comes off");
    }

    /// A parameter is supplied either by name or positionally, and the
    /// compiler hands a positional argument to the first parameter still free
    /// (`GetMacroParams`) — so an argument written without a name uses one up
    /// and the arguments after it are the ones left.
    #[test]
    fn an_argument_already_written_is_not_offered_again() {
        let declared = "$(defmacro flt_task_log tlg_type mode=regex extra=1\n)\n";
        let labels = |src: &str| -> Vec<String> {
            let (buf, caret) = at_caret(&format!("{declared}{src}"));
            parameters(&buf, caret, &declarations(&buf))
                .into_iter()
                .map(|i| i.label)
                .collect()
        };
        assert_eq!(labels("$(flt_task_log pax |"), ["mode", "extra"]);
        assert_eq!(
            labels("$(flt_task_log mode=regex |"),
            ["tlg_type", "extra"],
            "a named argument takes that parameter out of the positional run"
        );
        assert_eq!(labels("$(flt_task_log a b |"), ["extra"]);
        assert_eq!(labels("$(flt_task_log a b c |"), Vec::<String>::new());
    }

    /// Where choosing an argument makes no sense, so the list stays the
    /// suite's vocabulary instead: writing a value, a `{...}` group, a nested
    /// call being named, a built-in, no call at all.
    #[test]
    fn no_arguments_are_offered_where_none_is_being_chosen() {
        let declared = "$(defmacro flt_task_log tlg_type mode=regex\n)\n";
        for src in [
            format!("{declared}$(flt_task_log mode=|regex)"),
            format!("{declared}$(flt_task_log pax {{ raw | text"),
            format!("{declared}$(flt_task_log $(ge|"),
            format!("{declared}$(set |x 1)"),
            format!("{declared}$(flt_task_log )|"),
        ] {
            let (buf, caret) = at_caret(&src);
            assert!(
                parameters(&buf, caret, &declarations(&buf)).is_empty(),
                "{src:?}"
            );
        }
    }

    /// `mode=$(xml_encode x)` is one argument — the value of the name before
    /// it — so the positional count does not run past it.
    #[test]
    fn the_value_of_a_named_argument_does_not_count_twice() {
        let src = "$(defmacro flt_task_log tlg_type mode=regex\n)\n$(flt_task_log mode=$(xml_encode $(pax)) |";
        let (buf, caret) = at_caret(src);
        let labels: Vec<String> = parameters(&buf, caret, &declarations(&buf))
            .into_iter()
            .map(|i| i.label)
            .collect();
        assert_eq!(labels, ["tlg_type"]);
    }

    /// And the same from a library the suite only includes: the arguments come
    /// from wherever the macro's declaration does.
    #[test]
    fn a_library_macro_call_offers_the_librarys_arguments() {
        let tmp = tempfile::tempdir().expect("a temp suite");
        std::fs::create_dir_all(tmp.path().join("src/ts")).expect("mkdir");
        std::fs::write(
            tmp.path().join("src/ts/lib.ts"),
            "$(defmacro flt_task_log tlg_type mode=regex\n)\n",
        )
        .expect("write");
        std::fs::write(
            tmp.path().join("src/ts/checkin.ts"),
            "include(ts/lib.ts)\n$(flt_task_log |",
        )
        .expect("write");
        let buffer = tmp.path().join("src/ts/checkin.ts");
        let lines: Vec<String> = std::fs::read_to_string(&buffer)
            .expect("the suite")
            .lines()
            .map(str::to_string)
            .collect();
        let caret = (1, lines[1].chars().count() - 1);
        let macros = crate::tscript_suggest::library(Some(&buffer), &lines);
        let labels: Vec<String> = parameters(&lines, caret, &macros)
            .into_iter()
            .map(|i| i.label)
            .collect();
        assert_eq!(labels, ["tlg_type", "mode"]);
    }
    #[test]
    fn offers_only_the_macros_the_prefix_begins() {
        let found = declarations(&lines("$(defmacro USER_STATUS)\n$(defmacro USER_ROLE)"));
        let names = |prefix: &str| {
            items(&found, prefix, Context::Plain)
                .iter()
                .map(|i| i.label.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names("user_"), ["USER_STATUS", "USER_ROLE"]);
        assert_eq!(names("user_r"), ["USER_ROLE"]);
        assert!(names("role").is_empty());
    }
}
