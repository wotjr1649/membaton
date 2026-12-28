//! Transcript input (spec section 16 "Input"): the window a run reads, the record parsers of both hosts
//! (0001 evidence, S1c), the last turn record, and the item and total limits.

use crate::scope::{Host, valid_session_id};
use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// A run reads at most this much from `summary_offset`.
pub const WINDOW: u64 = 8 * 1024 * 1024;
/// The session part's limit.
pub const SESSION_PART_MAX: usize = 24_000;
/// The parser's version, raised with each change listed here. Since schema 13 nothing stored depends on it.
/// 2: Claude request and state records, and tool references in Claude tool results.
/// 3: mixed assistant request copies (tool uses beside text and reasoning).
/// 4: Codex world state, token usage and thread settings records.
/// 5: Claude `repl-mode` and Codex web search extension records (U115).
/// 6: Codex sleep completions and inter-agent communication metadata (U213).
/// 7: Claude `derived-from`, `call-started` and `file-history-delta` records (U217, U218).
/// 8: Claude `api-request-blob` of any message shape, left out whole by its top-level shape (U223, U224).
/// 9: Claude `session-owner` and `data-flow-incomplete` records, `data-flow-records` with `delta`, and `derived-from` elements with
///    `started` and any nonblank `via` (U248).
pub const PARSER: i64 = 9;
/// A modified path longer than this keeps its first 60% and last 30%, so one item with its files always fits a piece.
const PATH_MAX: usize = 200;
pub const TEXT_MAX: usize = 2000;
const TOOL_MAX: usize = 200;
const FAILED_MAX: usize = 300;
pub const FILES_MAX: usize = 50;
const INTERRUPTED: &str = "[Request interrupted by user";

/// End of the file's last complete line (just after its last LF); 0 when it has none.
pub fn last_lf_end(path: &Path) -> io::Result<u64> {
    let mut f = File::open(path)?;
    let mut end = f.metadata()?.len();
    let mut buf = vec![0u8; 64 * 1024];
    while end > 0 {
        let n = end.min(buf.len() as u64);
        f.seek(SeekFrom::Start(end - n))?;
        f.read_exact(&mut buf[..n as usize])?;
        if let Some(i) = buf[..n as usize].iter().rposition(|&b| b == b'\n') {
            return Ok(end - n + i as u64 + 1);
        }
        end -= n;
    }
    Ok(0)
}

/// The form a host's transcript path is compared and stored in (0014 spec 4): `\\?\` is removed only before a drive
/// letter (Codex names a rollout `\\?\C:\...` on resume and `C:\...` at startup); `\\?\UNC\`, other namespaces and plain
/// paths stay as given. None for a relative path.
pub fn path_form(p: &str) -> Option<&str> {
    let p = match p.strip_prefix(r"\\?\") {
        Some(q) if matches!(q.as_bytes(), [d, b':', b'\\', ..] if d.is_ascii_alphabetic()) => q,
        _ => p,
    };
    Path::new(p).is_absolute().then_some(p)
}

/// What a run reads from `offset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Window {
    /// Complete lines from `start` (0 when the file got shorter than the offset) to `end`, just after
    /// the last LF; `cut` when the 8 MB limit left content after the window; `tail` when, without a cut,
    /// an unfinished line (bytes without an LF) follows `end`.
    Lines { start: u64, end: u64, text: Vec<u8>, cut: bool, tail: bool, len: u64 },
    /// 8 MB without an LF: the line up to the next LF, ending at `end`, is left out.
    Skip { end: u64, cut: bool, rebased: bool, len: u64 },
    /// No complete line after the offset (and no later LF): nothing moves. `tail` when bytes without an LF,
    /// within 8 MB, follow the offset.
    /// `rebased` (also of `Lines`'s `start`): the file is shorter than the offset.
    Nothing { tail: bool, rebased: bool, len: u64 },
}

/// Reads the window of a run. `NotFound` is a missing transcript; any other error (a file the host holds
/// locked) is a transient failure.
pub fn read_window(path: &Path, offset: u64) -> io::Result<Window> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let start = if len < offset { 0 } else { offset };
    let n = (len - start).min(WINDOW);
    let mut text = vec![0u8; n as usize];
    f.seek(SeekFrom::Start(start))?;
    f.read_exact(&mut text)?;
    let more = start + n < len;
    if let Some(i) = text.iter().rposition(|&b| b == b'\n') {
        text.truncate(i + 1);
        let end = start + i as u64 + 1;
        return Ok(Window::Lines { start, end, text, cut: more, tail: !more && end < len, len });
    }
    if !more {
        return Ok(Window::Nothing { tail: n > 0, rebased: start != offset, len });
    }
    // the over-long line: skip to the next LF, if the file has one yet
    let mut pos = start + n;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let got = f.read(&mut buf)?;
        if got == 0 {
            return Ok(Window::Nothing { tail: false, rebased: start != offset, len });
        }
        if let Some(i) = buf[..got].iter().position(|&b| b == b'\n') {
            let end = pos + i as u64 + 1;
            return Ok(Window::Skip { end, cut: end < len, rebased: start != offset, len });
        }
        pos += got as u64;
    }
}

/// The session part of one piece, each string already cleaned (sanitized, redacted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Part {
    /// `User: …`, `Assistant: …`, `Tool: …` and `Tool failed: …` lines in transcript order, each within its limit.
    pub items: Vec<String>,
    /// Modified files, without duplicates, at most 50.
    pub files: Vec<String>,
    /// At least one record the parser classified (eligible or confirmed left out).
    pub known: bool,
}

/// One eligible item of a record: its rendered line (empty when the record contributes only files) and the modified
/// files of its record. It is the smallest unit a piece can hold (0018 spec 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub text: String,
    pub files: Vec<String>,
    /// For a `User:` item: the text blocks of its original input record that the line was built from (a Claude text block, or every
    /// text entry of a Codex message, which one line joins). Provenance for the conflict evidence of 0017 P6 and nothing else: empty for
    /// every other item, never rendered, never part of a digest.
    pub typed: Vec<usize>,
}

/// The ids a lineage record gives to judge (U218, U248): compared with exclusion markers only, never stored, logged or shown; a debug print holds
/// their number alone.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Ids(pub Vec<String>);

impl std::fmt::Debug for Ids {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Ids({})", self.0.len())
    }
}

/// What one complete transcript line is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Class {
    /// Eligible content, in order (possibly none: the record is valid but holds nothing to send).
    Items(Vec<Item>),
    /// A confirmed exclusion: bookkeeping, hook payloads, attachments, reasoning, side chains, duplicate representations.
    Left,
    /// A whole Claude `derived-from` record of this session (U218): it holds no content, but the sessions it lists decide whether this one is
    /// excluded, so a reader judges it (`lineage_record`) before it passes the record.
    Derived(Ids),
    /// Malformed JSON or UTF-8, an unknown record or content variant, or a missing or changed required field.
    Unknown(&'static str),
}

/// An item over its limit keeps its first 60% and last 30% around the marker.
pub fn limit_item(s: &str, max: usize) -> String {
    keep(s, max, max * 6 / 10, max * 3 / 10)
}

/// The character ranges of an `n`-character text that `limit_item` keeps: all of it, or its head and its tail.
pub fn limit_parts(n: usize, max: usize) -> Vec<std::ops::Range<usize>> {
    let mut parts = Vec::with_capacity(2);
    parts.push(0..if n <= max { n } else { max * 6 / 10 });
    if n > max {
        parts.push(n - max * 3 / 10..n);
    }
    parts
}

/// The words of the cut's marker around its count.
const LEFT_OUT: (&str, &str) = ("[… ", " characters left out …]");

/// The byte range of the marker in a stored prompt or answer that `limit_item` cut at `TEXT_MAX`: the marker's words where that cut puts them.
pub fn cut_marker(s: &str) -> Option<std::ops::Range<usize>> {
    let at = s.char_indices().nth(TEXT_MAX * 6 / 10)?.0;
    let count = s[at..].strip_prefix(LEFT_OUT.0)?;
    let tail = count.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix(LEFT_OUT.1)?;
    (tail.chars().count() == TEXT_MAX * 3 / 10).then(|| at..s.len() - tail.len())
}

fn keep(s: &str, max: usize, head: usize, tail: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let first: String = s.chars().take(head).collect();
    let last: String = s.chars().skip(n - tail).collect();
    format!("{first}{}{}{}{last}", LEFT_OUT.0, n - head - tail, LEFT_OUT.1)
}

/// The session part before the total limit: the items, then the modified files.
pub fn joined(p: &Part) -> String {
    let mut lines = p.items.clone();
    if !p.files.is_empty() {
        lines.push("Modified files:".into());
        lines.extend(p.files.iter().map(|f| format!("- {f}")));
    }
    lines.join("\n")
}

/// The text of audited content (see `element_ok`): only elements of a known text type are read; and the number of elements of a text type
/// (1 for a string). Err when `alive` says the time is up (looked at every `POLL` elements).
fn text_of(v: &Value, alive: &dyn Fn() -> bool) -> Result<(String, usize), &'static str> {
    match v {
        Value::String(s) => Ok((s.clone(), 1)),
        Value::Array(a) => {
            let (mut out, mut entries, mut pieces) = (String::new(), 0, 0);
            for (n, b) in a.iter().enumerate() {
                if n % POLL as usize == 0 && !alive() {
                    return Err("time");
                }
                if b["type"].as_str().is_some_and(|t| TEXT_TYPES.contains(&t)) {
                    entries += 1;
                    if let Some(t) = b["text"].as_str() {
                        if pieces > 0 {
                            out.push('\n');
                        }
                        pieces += 1;
                        out.push_str(t);
                    }
                }
            }
            Ok((out, entries))
        }
        _ => Ok((String::new(), 1)),
    }
}

/// Content element types that carry text, and those that are confirmed exclusions (images, skills, mentions, documents,
/// reasoning). Any other type, a text type without a string `text` and a non-text type with one are changed shapes.
const TEXT_TYPES: &[&str] = &["text", "Text", "input_text", "output_text"];
const NON_TEXT_TYPES: &[&str] = &["image", "localImage", "input_image", "output_image", "skill", "mention", "document", "thinking", "redacted_thinking"];

fn element_ok(e: &Value) -> bool {
    match (e.as_object().map(|o| o.get("text")), e["type"].as_str()) {
        (Some(Some(Value::String(_))), Some(t)) => TEXT_TYPES.contains(&t),
        (Some(None), Some(t)) => NON_TEXT_TYPES.contains(&t),
        _ => false,
    }
}

/// The tool name and its main argument: the command, else the path, else the compact JSON input.
fn tool_line(name: &str, input: &Value) -> String {
    let arg = ["command", "cmd", "file_path", "notebook_path", "path"]
        .iter()
        .find_map(|k| match input.get(k) {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Array(a)) if *k != "path" => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")),
            _ => None,
        })
        .unwrap_or_else(|| input.to_string());
    format!("{name}: {arg}")
}

struct Builder<'a> {
    items: Vec<Item>,
    files: Vec<String>,
    clean: &'a dyn Fn(&str) -> String,
    /// The time limit of a bounded read (always true for a summary input): looked at before each text is cleaned.
    alive: &'a dyn Fn() -> bool,
    /// The ids of a whole `derived-from` record of the session being read.
    derived: Option<Vec<String>>,
}

impl Builder<'_> {
    /// A User or Assistant text: well-formed embedded data blocks are removed first. `typed`: the input blocks of a User line.
    fn text(&mut self, label: &str, s: &str, typed: Vec<usize>) {
        if !(self.alive)() {
            return;
        }
        self.push(label, &without_blocks(s), TEXT_MAX, typed);
    }
    fn item(&mut self, label: &str, s: &str, max: usize) {
        self.push(label, s, max, vec![]);
    }
    fn push(&mut self, label: &str, s: &str, max: usize, typed: Vec<usize>) {
        if !(self.alive)() {
            return;
        }
        let c = (self.clean)(s);
        if !c.trim().is_empty() {
            self.items.push(Item { text: format!("{label}: {}", limit_item(c.trim(), max)), files: vec![], typed });
        }
    }
    /// Failed results keep their first 300 characters.
    fn failed(&mut self, s: &str) {
        if !(self.alive)() {
            return;
        }
        let c = (self.clean)(s);
        let n = c.chars().count();
        let first: String = c.chars().take(FAILED_MAX).collect();
        let tail = if n > FAILED_MAX { format!("[… {} characters left out …]", n - FAILED_MAX) } else { String::new() };
        self.items.push(Item { text: format!("Tool failed: {}{tail}", first.trim_end()), files: vec![], typed: vec![] });
    }
    fn file(&mut self, p: &str) {
        if !(self.alive)() {
            return;
        }
        let c = limit_item(&(self.clean)(p), PATH_MAX);
        if !c.is_empty() && self.files.len() < FILES_MAX && !self.files.contains(&c) {
            self.files.push(c);
        }
    }
    /// The record's items; its modified files belong to its last item, or stand alone when it has no text.
    fn done(mut self) -> Vec<Item> {
        if !self.files.is_empty() {
            match self.items.last_mut() {
                Some(i) => i.files = self.files,
                None => self.items.push(Item { text: String::new(), files: self.files, typed: vec![] }),
            }
        }
        self.items
    }
}

fn flag(r: &Value, k: &str) -> bool {
    r.get(k).and_then(Value::as_bool).unwrap_or(false)
}

/// What a Claude user text is (0011 spec section 5).
enum Rec {
    Typed,
    Left,
    Tool(String),
}

/// `t` is exactly one `<tag>…</tag>` element; its inner text.
fn elem<'a>(t: &'a str, tag: &str) -> Option<&'a str> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let inner = t.strip_prefix(open.as_str())?.strip_suffix(close.as_str())?;
    (!inner.contains(&open) && !inner.contains(&close)).then_some(inner)
}

/// `s` begins with `<tag>`: the end of that element past its matching close, so a nested element of the same name
/// cannot end it early; None when it is not closed.
fn matching_end(s: &str, tag: &str) -> Option<usize> {
    let (open, close, mut depth, mut j) = (format!("<{tag}>"), format!("</{tag}>"), 0usize, 0);
    loop {
        match (s[j..].find(&open), s[j..].find(&close)) {
            (Some(o), Some(c)) if o < c => (depth, j) = (depth + 1, j + o + open.len()),
            (Some(o), None) => (depth, j) = (depth + 1, j + o + open.len()),
            (_, Some(c)) => {
                (depth, j) = (depth - 1, j + c + close.len());
                if depth == 0 {
                    return Some(j);
                }
            }
            (None, None) => return None,
        }
    }
}

/// `s` without its `<result>`, `<note>` and `<usage>` spans; None when one is not closed (an incomplete record).
fn without_payload(s: &str) -> Option<String> {
    let (mut out, mut rest) = (String::new(), s);
    while let Some((i, tag)) = ["result", "note", "usage"].iter().filter_map(|t| rest.find(&format!("<{t}>")).map(|i| (i, *t))).min() {
        out.push_str(&rest[..i]);
        rest = &rest[i + matching_end(&rest[i..], tag)?..];
    }
    out.push_str(rest);
    Some(out)
}

/// The first `<tag>…</tag>` in `s`.
fn field(s: &str, tag: &str) -> Option<String> {
    let rest = &s[s.find(&format!("<{tag}>"))? + tag.len() + 2..];
    Some(rest[..rest.find(&format!("</{tag}>"))?].to_string())
}

/// Whether a user text is one of the host's own records (or a tool line built from one), not a prompt the user typed (0022).
pub fn is_host_record(s: &str) -> bool {
    !matches!(host_record(s), Rec::Typed)
}

/// A host record only when it is a complete envelope; a bare or truncated tag is typed text.
fn host_record(s: &str) -> Rec {
    let t = s.trim();
    if ["<command-name>", "<local-command-stdout>", "<system-reminder>", INTERRUPTED].iter().any(|p| t.starts_with(p)) {
        return Rec::Left;
    }
    if ["local-command-stderr", "local-command-caveat"].iter().any(|g| elem(t, g).is_some()) {
        return Rec::Left;
    }
    // the text's own first and last tags bound it; then only closed payload spans inside it go, so a notification
    // quoted in a result neither hides nor fakes the outer close
    if let Some(i) = t.strip_prefix("<task-notification>").and_then(|r| r.strip_suffix("</task-notification>")).and_then(without_payload)
        && !i.contains("<task-notification>")
        && !i.contains("</task-notification>")
        && let (Some(st), Some(su)) = (field(&i, "status"), field(&i, "summary"))
    {
        return Rec::Tool(format!("task {}: {}", st.trim(), su.trim()));
    }
    if let Some(c) = elem(t, "bash-input") {
        return Rec::Tool(format!("shell: {}", c.trim()));
    }
    // successful output alone, or with its stderr element, is not input
    if t.starts_with("<bash-stdout>")
        && let Some(e) = matching_end(t, "bash-stdout")
        && (t[e..].trim().is_empty() || elem(t[e..].trim(), "bash-stderr").is_some())
    {
        return Rec::Left;
    }
    Rec::Typed
}

/// `s` without its well-formed `<membaton-data nonce=N>…</membaton-data nonce=N>` spans (N: 16 lowercase hex
/// digits); anything else, a literal tag, another nonce shape, a missing or mismatched close, stays.
pub fn without_blocks(s: &str) -> String {
    block_free(s).into_iter().map(|(a, b)| &s[a..b]).collect()
}

/// The well-formed injected blocks of `s`, in order.
pub fn data_blocks(s: &str) -> Vec<(usize, usize)> {
    const OPEN: &str = "<membaton-data nonce=";
    let (mut out, mut rest) = (Vec::new(), s);
    while let Some(i) = rest.find(OPEN) {
        let after = &rest[i + OPEN.len()..];
        let span = after
            .get(..16)
            .filter(|n| n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && after[16..].starts_with('>'))
            .and_then(|n| {
                let close = format!("</membaton-data nonce={n}>");
                after.find(&close).map(|j| j + close.len())
            });
        let from = s.len() - rest.len() + i;
        rest = &after[span.unwrap_or(0)..];
        if span.is_some() {
            out.push((from, s.len() - rest.len()));
        }
    }
    out
}

/// The byte ranges of `s` that `without_blocks` keeps, in order.
pub fn block_free(s: &str) -> Vec<(usize, usize)> {
    let (mut out, mut at) = (Vec::new(), 0);
    for (a, b) in data_blocks(s) {
        out.push((at, a));
        at = b;
    }
    out.push((at, s.len()));
    // what is removed leaves the tags of pasted blocks (0044 spec 1.4)
    let removed: Vec<_> = crate::redact::kept_tags(s, &crate::redact::Opts::TEXT)
        .into_iter()
        .filter(|t| out.get(out.partition_point(|r| r.1 < t.end)).is_none_or(|r| r.0 > t.start))
        .collect();
    out.extend(removed.into_iter().map(|t| (t.start, t.end)));
    out.sort_unstable();
    out.retain(|r| r.0 < r.1);
    out
}

/// `v` is an object member that is a string, or absent.
fn str_or_absent(v: &Value) -> bool {
    v.is_null() || v.is_string()
}

/// Claude record types that carry no eligible content: the host's own bookkeeping.
const CLAUDE_LEFT: &[&str] = &[
    "system", "attachment", "progress", "summary", "file-history-snapshot", "queue-operation", "ai-title", "custom-title", "last-prompt", "permission-mode",
    "pr-link", "agent-name", "tag", "mode",
];
/// Content blocks that are confirmed exclusions (reasoning, images, documents).
const CLAUDE_BLOCK_LEFT: &[&str] = &["thinking", "redacted_thinking", "image", "document"];

/// A host flag that is absent or a boolean; anything else is a changed shape.
fn flag_ok(r: &Value, k: &str) -> Result<bool, &'static str> {
    match r.get(k) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        _ => Err("flag"),
    }
}

/// Field kinds of a Claude or Codex bookkeeping record. Opaque data is checked by shape only and never read.
#[derive(Clone, Copy)]
enum FieldKind {
    Str,
    Bool,
    Obj,
    Int,
    Uint,
    Num,
    Strs,
    Objs,
    /// `system` and `tools` arrays.
    Shape,
    /// A string that is not blank.
    Name,
    /// A string equal to the literal.
    Lit(&'static str),
    /// A string or null.
    StrOrNull,
    /// An array of strings, or null.
    StrsOrNull,
    /// An array of any values (opaque: never read).
    Arr,
    /// A recognized completed Codex extension.
    Extension,
    /// A nonnegative signed 64-bit integer.
    Count,
    /// An array of nonblank strings.
    Names,
    /// The counters of a Codex token usage record.
    Counts,
    /// A Codex thread settings snapshot.
    Settings,
    /// A Codex approval policy: a nonblank string, or an object with only the opaque object `granular`.
    Policy,
    /// An object with only the optional nonblank string `inherited_service_tier`.
    Tier,
    /// An object with only the optional unsigned counts `assistant_record_bytes` and `user_record_bytes`.
    Retention,
    /// The integer 1.
    One,
    /// A nonempty array of `CLAUDE_SESSION` objects.
    Lineage,
    /// The object of a file history delta (`CLAUDE_BACKUP`).
    Backup,
    /// A nonblank string, or null.
    NameOrNull,
}

/// Claude request and state records (0018 spec 3, Claude bookkeeping records): every field besides `type` and a nonempty
/// string `sessionId`; a `?` marks an optional field. A missing, extra or ill-typed field makes the record unknown.
const CLAUDE_META: &[(&str, &[(&str, FieldKind)])] = &[
    ("api-request-route", &[("provider", FieldKind::Str), ("credential", FieldKind::Str)]),
    ("api-request-shape", &[("shapeHash", FieldKind::Str), ("timestamp", FieldKind::Str), ("version", FieldKind::Str), ("shape", FieldKind::Shape)]),
    ("api-request-blob", &[("hash", FieldKind::Str), ("message", FieldKind::Obj)]),
    (
        "api-request",
        &[
            ("id", FieldKind::Str),
            ("timestamp", FieldKind::Str),
            ("version", FieldKind::Str),
            ("querySource", FieldKind::Str),
            ("shapeHash", FieldKind::Str),
            ("requestDigest", FieldKind::Str),
            ("base?", FieldKind::Str),
            ("params", FieldKind::Obj),
            ("thread", FieldKind::Obj),
            ("echoWireToolInputs", FieldKind::Bool),
            ("keep", FieldKind::Uint),
            ("tail", FieldKind::Strs),
            ("cacheControl", FieldKind::Objs),
        ],
    ),
    ("data-flow-records", &[("v", FieldKind::Int), ("records", FieldKind::Objs), ("snapshot?", FieldKind::Bool), ("delta?", FieldKind::Obj)]),
    ("data-flow-incomplete", &[("v", FieldKind::Int), ("codes", FieldKind::Arr)]),
    ("session-owner", &[("accountUuid", FieldKind::Str), ("organizationUuid", FieldKind::Str)]),
    ("atis-latch", &[("atis", FieldKind::Str)]),
    ("tools-used", &[("tools", FieldKind::Strs)]),
    ("repl-mode", &[("replMode", FieldKind::Bool)]),
    (
        "cost-state",
        &[
            ("modelUsage", FieldKind::Obj),
            ("hasUnknownModelCost", FieldKind::Bool),
            ("startTime", FieldKind::Num),
            ("totalCostUSD", FieldKind::Num),
            ("totalAPIDuration", FieldKind::Num),
            ("totalAPIDurationWithoutRetries", FieldKind::Num),
            ("totalDuration", FieldKind::Num),
            ("totalLinesAdded", FieldKind::Num),
            ("totalLinesRemoved", FieldKind::Num),
            ("totalToolDuration", FieldKind::Num),
        ],
    ),
];

/// Claude records of the session being read (U217): the exact fields besides `type` and a `sessionId` equal to that session. The ids of a
/// `derived-from` record only decide exclusion (U218); `input` is checked as an object and never read.
const CLAUDE_BOUND: &[(&str, Fields)] = &[
    ("derived-from", &[("v", FieldKind::One), ("sessions", FieldKind::Lineage)]),
    (
        "call-started",
        &[
            ("timestamp", FieldKind::Str),
            ("toolUseId", FieldKind::Str),
            ("name", FieldKind::Str),
            ("promptUuid", FieldKind::Str),
            ("lastRowUuid", FieldKind::Str),
            ("input", FieldKind::Obj),
        ],
    ),
];
/// An element of `sessions`.
const CLAUDE_SESSION: Fields = &[("type", FieldKind::Lit("claude_code_session")), ("id", FieldKind::Name), ("via", FieldKind::Name), ("started?", FieldKind::Str)];
/// The file backup bookkeeping of the host: no session id, so it is accepted by shape alone and consumed without output.
const CLAUDE_DELTA: Fields = &[
    ("messageId", FieldKind::Str),
    ("snapshotMessageId", FieldKind::Str),
    ("trackingPath", FieldKind::Str),
    ("timestamp", FieldKind::Str),
    ("backup", FieldKind::Backup),
];
const CLAUDE_BACKUP: Fields = &[("backupFileName", FieldKind::StrOrNull), ("version", FieldKind::Uint), ("backupTime", FieldKind::Str), ("realParentDir", FieldKind::Str)];

fn kind_ok(k: FieldKind, v: &Value) -> bool {
    let all = |f: fn(&Value) -> bool| v.as_array().is_some_and(|a| a.iter().all(f));
    match k {
        FieldKind::Str => v.is_string(),
        FieldKind::Bool => v.is_boolean(),
        FieldKind::Obj => v.is_object(),
        FieldKind::Int => v.is_i64() || v.is_u64(),
        FieldKind::Uint => v.is_u64(),
        FieldKind::Num => v.is_number(),
        FieldKind::Strs => all(Value::is_string),
        FieldKind::Objs => all(Value::is_object),
        FieldKind::Shape => ["system", "tools"].iter().all(|k| v[k].is_array()),
        FieldKind::Name => nonblank(v),
        FieldKind::Lit(s) => v.as_str() == Some(s),
        FieldKind::StrOrNull => v.is_null() || v.is_string(),
        FieldKind::StrsOrNull => v.is_null() || all(Value::is_string),
        FieldKind::Arr => v.is_array(),
        FieldKind::Extension => match v["kind"].as_str() {
            Some("web.search") => object_ok(v, CODEX_WEB_ITEM) && web_action_ok(&v["action"]),
            Some("clock.sleep") => object_ok(v, CODEX_SLEEP_ITEM),
            _ => false,
        },
        FieldKind::Count => v.as_i64().is_some_and(|n| n >= 0),
        FieldKind::Names => all(nonblank),
        FieldKind::Counts => object_ok(v, CODEX_COUNTS),
        FieldKind::Settings => object_ok(v, CODEX_SETTINGS),
        FieldKind::Policy => nonblank(v) || object_ok(v, CODEX_POLICY),
        FieldKind::Tier => object_ok(v, CODEX_TIER),
        FieldKind::Retention => object_ok(v, CODEX_RETENTION),
        FieldKind::One => v.as_i64() == Some(1),
        FieldKind::Lineage => v.as_array().is_some_and(|a| !a.is_empty() && a.iter().all(|e| object_ok(e, CLAUDE_SESSION))),
        FieldKind::Backup => object_ok(v, CLAUDE_BACKUP),
        FieldKind::NameOrNull => v.is_null() || nonblank(v),
    }
}

/// The one parse of a line (U115, U217). Besides the value it learns, at the structural levels only (the line, its `payload`, the payload's
/// `item` and the item's `action`, and on the line the elements of `sessions` and the object `backup`), whether a key repeats and whether a
/// `type` of any occurrence names a new record (`repl-mode`, `derived-from`, `call-started`, `file-history-delta` and `api-request-blob` on the line, `Extension`
/// on the item). The parsed map keeps only the last of a repeated key and cannot show either, and a repeat
/// next to a new discriminator is ambiguous: the line is unknown, whichever spelling (an escape and its character are one key or
/// value) or order the pair has. It also notes whether any `type` of the line itself says `derived-from`
/// (the line is then a lineage record) or `session_meta`: an ambiguous line that may be
/// a Codex session boundary still has a say about ownership, copied history and origin (the evidence reader), though never about text.
/// Everything else is read as before, opaque data included.
///
/// `alive` is the time limit of a bounded read (always true elsewhere): looked at every `POLL` array elements and
/// object members, so a record of very many of them stops with an error, as any malformed line does, when the time is up.
struct Scan<'a> {
    level: Option<u8>,
    seen: &'a std::cell::Cell<Seen>,
    alive: &'a dyn Fn() -> bool,
    steps: &'a std::cell::Cell<u32>,
}

/// What the parse learns of a line besides its value (see `Scan`).
#[derive(Clone, Copy, Default)]
struct Seen {
    repeated: bool,
    new: bool,
    boundary: bool,
    type_twice: bool,
    derived: bool,
}

/// How many elements of one record the parse reads between two looks at the time.
const POLL: u32 = 64;

impl Scan<'_> {
    fn on_time<E: serde::de::Error>(&self) -> Result<(), E> {
        let n = self.steps.get();
        self.steps.set(n.wrapping_add(1));
        if n.is_multiple_of(POLL) && !(self.alive)() { Err(E::custom("time limit")) } else { Ok(()) }
    }
}

impl<'de> DeserializeSeed<'de> for Scan<'_> {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<Value, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Scan<'_> {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(serde_json::Number::from_f64(v).map_or(Value::Null, Value::Number))
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut v = Vec::new();
        self.on_time::<A::Error>()?;
        // an element is read by this same visitor, one level (None) that learns nothing: as `Value` reads it, with a look at the time
        // every `POLL` elements and members of any depth (a large sub-document is no exception)
        // the elements of `sessions` (level 4) are structural objects of their own (level 6)
        let element = if self.level == Some(4) { Some(6) } else { None };
        while let Some(x) = a.next_element_seed(Scan { level: element, seen: self.seen, alive: self.alive, steps: self.steps })? {
            self.on_time::<A::Error>()?;
            v.push(x);
        }
        Ok(Value::Array(v))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
        let mut map = serde_json::Map::new();
        // below the structural levels: the members of `Value`'s own reading (a repeated key keeps the last), nothing learnt, the time looked at
        let Some(level) = self.level else {
            self.on_time::<A::Error>()?;
            while let Some(k) = a.next_key::<String>()? {
                self.on_time::<A::Error>()?;
                let v = a.next_value_seed(Scan { level: None, seen: self.seen, alive: self.alive, steps: self.steps })?;
                map.insert(k, v);
            }
            return Ok(Value::Object(map));
        };
        self.on_time::<A::Error>()?;
        while let Some(k) = a.next_key::<String>()? {
            self.on_time::<A::Error>()?;
            let below = match (level, k.as_str()) {
                (0, "payload") => Some(1),
                (0, "sessions") => Some(4),
                (0, "backup") => Some(5),
                (1, "item") => Some(2),
                (2, "action") => Some(3),
                _ => None,
            };
            let v = a.next_value_seed(Scan { level: below, seen: self.seen, alive: self.alive, steps: self.steps })?;
            let Seen { mut repeated, mut new, mut boundary, mut type_twice, mut derived } = self.seen.get();
            derived |= level == 0 && k == "type" && v.as_str() == Some("derived-from");
            new |= k == "type" && matches!((level, v.as_str()), (0, Some("repl-mode" | "inter_agent_communication_metadata" | "derived-from" | "call-started" | "file-history-delta" | "api-request-blob")) | (2, Some("Extension")));
            boundary |= level == 0 && k == "type" && v.as_str() == Some("session_meta");
            // a discriminator given twice (the line's own, or its payload's)
            let discriminator = k == "type" && level <= 1;
            let again = map.insert(k, v).is_some();
            repeated |= again;
            type_twice |= again && discriminator;
            self.seen.set(Seen { repeated, new, boundary, type_twice, derived });
        }
        Ok(Value::Object(map))
    }
}

/// A parsed line: its value, whether it is ambiguous (see `Scan`) and whether any `type` of it says `session_meta`. The summarizer's
/// classification and the quote evidence reader both treat an ambiguous line as unknown.
pub struct Line {
    pub value: Value,
    pub ambiguous: bool,
    pub boundary: bool,
    /// A `type` of the line or of its payload that is given twice (the label of an unknown record is then `ambiguous`).
    pub type_twice: bool,
    /// A `type` of the line itself says `derived-from`, any one of a repeated key: the line is a lineage record (`lineage_record`).
    pub derived: bool,
}

pub fn parse_line(text: &str) -> serde_json::Result<Line> {
    parse_line_within(text, &|| true)
}

/// `parse_line` that fails, as for a malformed line, when `alive` says the time is up (looked at while the record is read).
pub fn parse_line_within(text: &str, alive: &dyn Fn() -> bool) -> serde_json::Result<Line> {
    let seen = std::cell::Cell::new(Seen::default());
    let steps = std::cell::Cell::new(0);
    let mut d = serde_json::Deserializer::from_str(text);
    let v = Scan { level: Some(0), seen: &seen, alive, steps: &steps }.deserialize(&mut d)?;
    d.end()?;
    let Seen { repeated, new, boundary, type_twice, derived } = seen.get();
    Ok(Line { value: v, ambiguous: repeated && new, boundary, type_twice, derived })
}

fn nonblank(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

fn object_ok(v: &Value, fields: &[(&str, FieldKind)]) -> bool {
    v.as_object().is_some_and(|o| exact(o, fields, 0))
}

/// `o` has exactly the fields named (`?` marks an optional one) and `seen` members already counted.
fn exact(o: &serde_json::Map<String, Value>, fields: &[(&str, FieldKind)], mut seen: usize) -> bool {
    for (name, k) in fields {
        let (key, optional) = name.strip_suffix('?').map_or((*name, false), |n| (n, true));
        match o.get(key) {
            None if optional => {}
            Some(v) if kind_ok(*k, v) => seen += 1,
            _ => return false,
        }
    }
    o.len() == seen
}

/// `r` has exactly the fields of one `CLAUDE_META` record.
fn meta_ok(r: &Value, fields: &[(&str, FieldKind)]) -> Result<(), &'static str> {
    let o = r.as_object().ok_or("record")?;
    if !o.get("sessionId").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
        return Err("sessionId");
    }
    // `type` and `sessionId` are counted; anything else must be named
    exact(o, fields, 2).then_some(()).ok_or("record")
}

/// `r` is a record of `session` with exactly `type`, `sessionId` and the fields.
fn bound_ok(r: &Value, session: &str, fields: &[(&str, FieldKind)]) -> Result<(), &'static str> {
    let o = r.as_object().ok_or("record")?;
    if session.is_empty() || o.get("sessionId").and_then(Value::as_str) != Some(session) {
        return Err("sessionId");
    }
    exact(o, fields, 2).then_some(()).ok_or("record")
}

/// A line as its text holds it: the members in their order, repeated ones included, which the parsed map cannot show. Read again only for a
/// lineage record and for the reason of an unknown one.
enum Raw {
    Str(String),
    Arr(Vec<Raw>),
    Obj(Vec<(String, Raw)>),
    Other,
}

impl<'de> serde::Deserialize<'de> for Raw {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Raw, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Raw;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Raw, E> {
                Ok(Raw::Other)
            }
            fn visit_bool<E>(self, _: bool) -> Result<Raw, E> {
                Ok(Raw::Other)
            }
            fn visit_i64<E>(self, _: i64) -> Result<Raw, E> {
                Ok(Raw::Other)
            }
            fn visit_u64<E>(self, _: u64) -> Result<Raw, E> {
                Ok(Raw::Other)
            }
            fn visit_f64<E>(self, _: f64) -> Result<Raw, E> {
                Ok(Raw::Other)
            }
            fn visit_str<E>(self, v: &str) -> Result<Raw, E> {
                Ok(Raw::Str(v.into()))
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Raw, A::Error> {
                let mut v = Vec::new();
                while let Some(x) = a.next_element()? {
                    v.push(x);
                }
                Ok(Raw::Arr(v))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Raw, A::Error> {
                let mut m = Vec::new();
                while let Some(x) = a.next_entry()? {
                    m.push(x);
                }
                Ok(Raw::Obj(m))
            }
        }
        d.deserialize_any(V)
    }
}

impl Raw {
    fn members(&self) -> &[(String, Raw)] {
        match self {
            Raw::Obj(m) => m,
            _ => &[],
        }
    }

    fn elements(&self) -> &[Raw] {
        match self {
            Raw::Arr(a) => a,
            _ => &[],
        }
    }

    /// The member the parsed map keeps: the last of a repeated key.
    fn get(&self, key: &str) -> Option<&Raw> {
        self.members().iter().rev().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// An object at any depth gives a key twice.
    fn repeated(&self) -> bool {
        let mut keys = HashSet::new();
        self.members().iter().any(|(k, v)| !keys.insert(k) || v.repeated()) || self.elements().iter().any(Raw::repeated)
    }

    /// Every string value at any depth, those under every occurrence of a repeated key included.
    fn strings<'a>(&'a self, out: &mut impl FnMut(&'a str)) {
        if let Raw::Str(s) = self {
            out(s);
        }
        self.members().iter().for_each(|(_, v)| v.strings(out));
        self.elements().iter().for_each(|v| v.strings(out));
    }
}

/// What a lineage record says (U248): the ids to judge, each once, and whether it is a whole record of the session being read. A whole one
/// lists them in `sessions`; any other may keep them anywhere, so every string of the line that can be another session's id is one.
pub struct LineageRecord {
    pub ids: Ids,
    pub whole: bool,
}

/// The lineage record of a parsed line, None for any other line. `text` is what `line` was parsed from.
pub fn lineage_record(text: &str, line: &Line, session: &str) -> Option<LineageRecord> {
    if !line.derived {
        return None;
    }
    // parsed once already, so it parses again
    let raw: Raw = serde_json::from_str(text).ok()?;
    let mut seen = HashSet::new();
    if !raw.repeated()
        && let Some(mut ids) = lineage(&line.value, session)
    {
        ids.0.retain(|i| seen.insert(i.clone()));
        return Some(LineageRecord { ids, whole: true });
    }
    let mut ids = Vec::new();
    raw.strings(&mut |s| {
        if s != session && valid_session_id(s) && seen.insert(s.to_string()) {
            ids.push(s.to_string());
        }
    });
    Some(LineageRecord { ids: Ids(ids), whole: false })
}

/// The ids of a whole `derived-from` record of `session`, else None.
fn lineage(r: &Value, session: &str) -> Option<Ids> {
    let fields = CLAUDE_BOUND.iter().find(|(n, _)| *n == "derived-from")?.1;
    (r["type"] == "derived-from" && bound_ok(r, session, fields).is_ok()).then(|| Ids(r["sessions"].as_array().into_iter().flatten().filter_map(|e| e["id"].as_str().map(String::from)).collect()))
}

/// Content that `text_of` reads: a string, or an array of objects; absent or null is empty.
fn text_content(c: &Value) -> bool {
    match c {
        Value::Null | Value::String(_) => true,
        Value::Array(a) => a.iter().all(element_ok),
        _ => false,
    }
}

/// A Claude tool_result's content: as `text_content`, and in an array also a tool reference, which carries no text.
fn claude_result_content(c: &Value) -> bool {
    match c {
        Value::Array(a) => a.iter().all(|e| element_ok(e) || tool_reference(e)),
        _ => text_content(c),
    }
}

/// Exactly `{type: "tool_reference", tool_name}` with a nonblank name.
fn tool_reference(e: &Value) -> bool {
    e.as_object().is_some_and(|o| {
        o.len() == 2 && o.get("type").is_some_and(|t| t == "tool_reference") && o.get("tool_name").and_then(Value::as_str).is_some_and(|n| !n.trim().is_empty())
    })
}

/// The ordinary guards of one Claude content block; nothing is read out of it.
fn block_ok(blk: &Value, user: bool) -> Result<(), &'static str> {
    match (blk["type"].as_str().ok_or("block")?, user) {
        ("text", _) => blk["text"].is_string().then_some(()).ok_or("text"),
        ("tool_result", true) => {
            (blk.get("is_error").is_none_or(|e| e.is_null() || e.is_boolean()) && blk.get("content").is_none_or(claude_result_content)).then_some(()).ok_or("tool_result")
        }
        ("tool_use", false) => (blk.get("input").is_none_or(|i| i.is_null() || i.is_object()) && blk["name"].is_string()).then_some(()).ok_or("tool_use"),
        (k, _) if CLAUDE_BLOCK_LEFT.contains(&k) => Ok(()),
        _ => Err("block"),
    }
}

fn claude_class(b: &mut Builder, r: &Value, session: &str) -> Result<bool, &'static str> {
    let t = r["type"].as_str().ok_or("type")?;
    if let Some((_, fields)) = CLAUDE_META.iter().find(|(n, _)| *n == t) {
        return meta_ok(r, fields).map(|()| false);
    }
    // U217: consumed whole, without output; a whole lineage record is `Derived`, and both readers judge its ids through `lineage_record` (U248)
    if let Some((_, fields)) = CLAUDE_BOUND.iter().find(|(n, _)| *n == t) {
        bound_ok(r, session, fields)?;
        b.derived = lineage(r, session).map(|i| i.0);
        return Ok(false);
    }
    if t == "file-history-delta" {
        // no session id of its own: a `sessionId` is an extra field
        return r.as_object().is_some_and(|o| exact(o, CLAUDE_DELTA, 1)).then_some(false).ok_or("record");
    }
    if !matches!(t, "user" | "assistant") {
        return CLAUDE_LEFT.contains(&t).then_some(false).ok_or("type");
    }
    let (side, meta, compact, api_err) = (flag_ok(r, "isSidechain")?, flag_ok(r, "isMeta")?, flag_ok(r, "isCompactSummary")?, flag_ok(r, "isApiErrorMessage")?);
    if side || (t == "user" && (meta || compact)) || (t == "assistant" && api_err) {
        return Ok(false);
    }
    if !r["message"].is_object() {
        return Err("message");
    }
    let content = &r["message"]["content"];
    if !(content.is_string() || content.is_array()) {
        return Err("content");
    }
    let user = t == "user";
    // the index of a text block among the record's text blocks: the block number the quote verifier's spans carry
    let text = |b: &mut Builder, s: &str, block: usize| {
        if !user {
            return b.text("Assistant", s, vec![]);
        }
        if !(b.alive)() {
            return;
        }
        match host_record(s) {
            Rec::Typed => b.text("User", s, vec![block]),
            Rec::Left => {}
            Rec::Tool(l) if (b.alive)() => b.item("Tool", &without_blocks(&l), TOOL_MAX),
            Rec::Tool(_) => {}
        }
    };
    if let Some(s) = content.as_str() {
        text(b, s, 0);
    }
    let mut texts = 0;
    for blk in content.as_array().into_iter().flatten() {
        if !(b.alive)() {
            return Err("time");
        }
        block_ok(blk, user)?;
        match blk["type"].as_str() {
            Some("text") => {
                text(b, blk["text"].as_str().ok_or("text")?, texts);
                texts += 1;
            }
            Some("tool_result") if flag(blk, "is_error") => b.failed(&text_of(&blk["content"], b.alive)?.0),
            Some("tool_use") => b.item("Tool", &tool_line(blk["name"].as_str().ok_or("tool_use")?, &blk["input"]), TOOL_MAX),
            _ => {}
        }
    }
    let tur = &r["toolUseResult"];
    if user && tur.is_object() && tur.get("structuredPatch").is_some() {
        b.file(tur["filePath"].as_str().ok_or("toolUseResult")?);
    }
    Ok(true)
}

/// Codex `event_msg` payload types that carry no eligible content (`item_completed` is the one that does).
const CODEX_EVENTS: &[&str] = &[
    "error", "warning", "task_started", "task_complete", "token_count", "agent_message", "user_message", "agent_message_delta", "agent_reasoning",
    "agent_reasoning_delta", "agent_reasoning_raw_content", "agent_reasoning_raw_content_delta", "agent_reasoning_section_break", "session_configured",
    "thread_name_updated", "mcp_startup_update", "mcp_startup_complete", "mcp_tool_call_begin", "mcp_tool_call_end", "web_search_begin", "web_search_end",
    "exec_command_begin", "exec_command_output_delta", "exec_command_end", "view_image_tool_call", "exec_approval_request", "apply_patch_approval_request",
    "deprecation_notice", "background_event", "undo_started", "undo_completed", "stream_error", "patch_apply_begin", "patch_apply_end", "turn_diff",
    "get_history_entry_response", "mcp_list_tools_response", "list_custom_prompts_response", "plan_update", "turn_aborted", "shutdown_complete",
    "entered_review_mode", "exited_review_mode", "raw_response_item", "item_started", "agent_message_content_delta", "context_compacted", "thread_rolled_back",
    "plan_delta", "reasoning_content_delta", "reasoning_raw_content_delta",
];
/// Completed item types that carry no eligible content.
const CODEX_ITEMS_LEFT: &[&str] = &[
    "Reasoning", "HookPrompt", "SubAgentActivity", "ImageView", "ImageGeneration", "WebSearch", "DynamicToolCall", "CollabAgentToolCall", "ContextCompaction",
    "Plan", "EnteredReviewMode", "ExitedReviewMode",
];

const CODEX_COUNTS: &[(&str, FieldKind)] = &[
    ("input_tokens", FieldKind::Count),
    ("cached_input_tokens", FieldKind::Count),
    ("cache_write_input_tokens?", FieldKind::Count),
    ("output_tokens", FieldKind::Count),
    ("reasoning_output_tokens", FieldKind::Count),
    ("total_tokens", FieldKind::Count),
];
/// A `thread_settings` snapshot (0018 plan, P7 Codex records): exactly these fields, `?` marks an optional one.
const CODEX_SETTINGS: &[(&str, FieldKind)] = &[
    ("model", FieldKind::Name),
    ("model_provider_id", FieldKind::Name),
    ("approval_policy", FieldKind::Policy),
    ("approvals_reviewer", FieldKind::Name),
    ("requested_approvals_reviewer?", FieldKind::Name),
    ("permission_profile", FieldKind::Obj),
    ("active_permission_profile?", FieldKind::Obj),
    ("cwd", FieldKind::Name),
    ("runtime_workspace_roots?", FieldKind::Names),
    ("service_tier?", FieldKind::Name),
    ("reasoning_effort?", FieldKind::Name),
    ("reasoning_summary?", FieldKind::Name),
    ("personality?", FieldKind::Name),
    ("collaboration_mode", FieldKind::Obj),
    ("disabled_plugin_ids?", FieldKind::Names),
    ("spawn_environment_ids?", FieldKind::Names),
    ("spawn_service_tier_override?", FieldKind::Tier),
    ("guardian_retention?", FieldKind::Retention),
];
const CODEX_POLICY: Fields = &[("granular", FieldKind::Obj)];
const CODEX_TIER: Fields = &[("inherited_service_tier?", FieldKind::Name)];
const CODEX_RETENTION: Fields = &[("assistant_record_bytes?", FieldKind::Uint), ("user_record_bytes?", FieldKind::Uint)];
/// The fields of a record: each name (`?` marks an optional one) and its kind.
type Fields = &'static [(&'static str, FieldKind)];
/// The outer line of the Codex records below.
const CODEX_OUTER: &[(&str, FieldKind)] = &[("timestamp", FieldKind::Name), ("ordinal?", FieldKind::Uint), ("type", FieldKind::Str), ("payload", FieldKind::Obj)];
/// Codex bookkeeping records (0018 spec 3, Codex bookkeeping records): the outer `type`, the payload `type` where the record
/// is an `event_msg`, and the exact payload fields. Nothing is read out of them.
const CODEX_META: &[(&str, Option<&str>, Fields)] = &[
    ("inter_agent_communication_metadata", None, &[("trigger_turn", FieldKind::Bool)]),
    ("world_state", None, &[("full", FieldKind::Bool), ("state", FieldKind::Obj)]),
    (
        "token_usage_record",
        None,
        &[
            ("thread_id", FieldKind::Name),
            ("turn_id", FieldKind::Name),
            ("session_id", FieldKind::Name),
            ("root_turn_id", FieldKind::Name),
            ("response_id", FieldKind::Name),
            ("model?", FieldKind::Name),
            ("usage", FieldKind::Counts),
            ("turn_token_usage", FieldKind::Counts),
            ("thread_token_usage", FieldKind::Counts),
        ],
    ),
    ("event_msg", Some("thread_settings_applied"), &[("type", FieldKind::Str), ("thread_id?", FieldKind::Name), ("thread_settings", FieldKind::Settings)]),
];

/// Message `content`: a string, or elements that are objects of a known type: a text type with a string `text`, or a
/// non-text type (images, skills, mentions). A text under an unknown type is a changed shape.
fn codex_message(c: &Value, alive: &dyn Fn() -> bool) -> Result<(), &'static str> {
    match c {
        Value::String(_) => Ok(()),
        Value::Array(a) => {
            for (n, e) in a.iter().enumerate() {
                if n % POLL as usize == 0 && !alive() {
                    return Err("time");
                }
                if !element_ok(e) {
                    return Err("content");
                }
            }
            Ok(())
        }
        _ => Err("content"),
    }
}

/// The payload of a completed web search extension (U115, transcript.md): the item's own fields are `CODEX_WEB_ITEM`.
const CODEX_EXTENSION_PAYLOAD: &[(&str, FieldKind)] = &[
    ("type", FieldKind::Lit("item_completed")),
    ("thread_id", FieldKind::Name),
    ("turn_id", FieldKind::Name),
    ("started_at_ms", FieldKind::Uint),
    ("completed_at_ms", FieldKind::Uint),
    ("item", FieldKind::Extension),
];
const CODEX_SLEEP_ITEM: Fields = &[
    ("type", FieldKind::Lit("Extension")),
    ("kind", FieldKind::Lit("clock.sleep")),
    ("id", FieldKind::Name),
    ("durationMs", FieldKind::Uint),
];
const CODEX_WEB_ITEM: &[(&str, FieldKind)] = &[
    ("type", FieldKind::Lit("Extension")),
    ("kind", FieldKind::Lit("web.search")),
    ("id", FieldKind::Name),
    ("query", FieldKind::Str),
    ("action", FieldKind::Obj),
    ("results", FieldKind::Arr),
];

/// The four actions of a web search (0019 spec 6), each with exactly its fields; any other action is unknown.
fn web_action_fields(a: &Value) -> Option<Fields> {
    Some(match a["type"].as_str()? {
        "openPage" => &[("type", FieldKind::Lit("openPage")), ("url", FieldKind::Name)],
        "findInPage" => &[("type", FieldKind::Lit("findInPage")), ("url", FieldKind::NameOrNull), ("pattern", FieldKind::Name)],
        "other" => &[("type", FieldKind::Lit("other"))],
        "search" => &[("type", FieldKind::Lit("search")), ("query", FieldKind::StrOrNull), ("queries", FieldKind::StrsOrNull)],
        _ => return None,
    })
}

/// A search also names at least one nonblank query.
fn web_action_ok(a: &Value) -> bool {
    web_action_fields(a).is_some_and(|f| object_ok(a, f)) && (a["type"] != "search" || nonblank(&a["query"]) || a["queries"].as_array().is_some_and(|q| q.iter().any(nonblank)))
}

/// Omit only a whole recognized completion. The parser rejects ambiguous keys first.
fn extension_ok(r: &Value) -> bool {
    object_ok(r, CODEX_OUTER) && object_ok(&r["payload"], CODEX_EXTENSION_PAYLOAD)
}

fn codex_class(b: &mut Builder, r: &Value) -> Result<bool, &'static str> {
    let t = r["type"].as_str().ok_or("type")?;
    if t == "event_msg" && r["payload"]["type"] == "item_completed" && r["payload"]["item"]["type"] == "Extension" {
        return extension_ok(r).then_some(false).ok_or("record");
    }
    // a bookkeeping record is left out only whole: the exact outer line and payload under its own discriminators
    if let Some((_, _, fields)) = CODEX_META.iter().find(|(top, inner, _)| *top == t && inner.is_none_or(|i| r["payload"]["type"] == i)) {
        let ok = r.as_object().is_some_and(|o| exact(o, CODEX_OUTER, 0)) && r["payload"].as_object().is_some_and(|p| exact(p, fields, 0));
        return ok.then_some(false).ok_or("record");
    }
    if matches!(t, "event_msg" | "response_item" | "session_meta" | "turn_context" | "compacted") && !r["payload"].is_object() {
        return Err("payload");
    }
    if t != "event_msg" {
        return ["response_item", "session_meta", "turn_context", "compacted"].contains(&t).then_some(false).ok_or("type");
    }
    let pt = r["payload"]["type"].as_str().ok_or("payload")?;
    if pt != "item_completed" {
        return CODEX_EVENTS.contains(&pt).then_some(false).ok_or("event");
    }
    let it = &r["payload"]["item"];
    match it["type"].as_str().ok_or("item")? {
        "UserMessage" | "AgentMessage" => {
            codex_message(&it["content"], b.alive)?;
            // one line joins every text entry of a message, so its provenance is all of them
            let user = it["type"] == "UserMessage";
            let (joined, entries) = text_of(&it["content"], b.alive)?;
            b.text(if user { "User" } else { "Assistant" }, &joined, if user { (0..entries).collect() } else { vec![] });
        }
        "CommandExecution" => {
            let has = |k: &str| it[k].is_string() || it[k].as_array().is_some_and(|a| a.iter().all(Value::is_string));
            let ok = (has("command") || has("cmd"))
                && it.get("exit_code").is_none_or(|c| c.is_null() || c.is_i64())
                && it.get("status").is_none_or(str_or_absent)
                && it.get("aggregated_output").is_none_or(str_or_absent);
            if !ok {
                return Err("command");
            }
            b.item("Tool", &tool_line("shell", it), TOOL_MAX);
            let code = it["exit_code"].as_i64();
            if code.is_some_and(|c| c != 0) || (code.is_none() && it["status"] == "failed") {
                b.failed(it["aggregated_output"].as_str().unwrap_or(""));
            }
        }
        "FileChange" => {
            let paths: Vec<String> = match &it["changes"] {
                Value::Object(m) => m.keys().cloned().collect(),
                Value::Array(a) => a.iter().map(|c| c["path"].as_str().map(String::from)).collect::<Option<Vec<String>>>().ok_or("changes")?,
                _ => return Err("changes"),
            };
            b.item("Tool", &format!("patch: {}", paths.join(", ")), TOOL_MAX);
            paths.iter().for_each(|p| b.file(p));
        }
        "McpToolCall" => {
            let (res, err) = (&it["result"], &it["result"]["isError"]);
            if !(it.get("arguments").is_none_or(|a| a.is_null() || a.is_object()) && (res.is_null() || res.is_object()) && (err.is_null() || err.is_boolean()) && text_content(&res["content"])) {
                return Err("mcp");
            }
            let name = format!("{}.{}", it["server"].as_str().ok_or("mcp")?, it["tool"].as_str().ok_or("mcp")?);
            b.item("Tool", &tool_line(&name, &it["arguments"]), TOOL_MAX);
            if it["result"]["isError"].as_bool() == Some(true) {
                let failed = text_of(&it["result"]["content"], b.alive)?.0;
                b.failed(&failed);
            }
        }
        k if CODEX_ITEMS_LEFT.contains(&k) => return Ok(false),
        _ => return Err("item"),
    }
    Ok(true)
}

/// Classifies one complete transcript line (without its LF). Eligible content comes out in order; a confirmed
/// exclusion advances without a call; anything not understood, whatever its wrapper says, is `Unknown`.
///
/// `session` is the session being read: its Claude records that name a session (U217) must name it.
pub fn classify(host: Host, session: &str, line: &[u8], clean: &dyn Fn(&str) -> String) -> Class {
    let Ok(text) = std::str::from_utf8(line) else { return Class::Unknown("utf8") };
    let Ok(parsed) = parse_line(text) else { return Class::Unknown("json") };
    classify_parsed(host, session, &parsed, clean, &|| true)
}

/// `classify` of a line that is parsed already, with the same reading: a caller that needs the parsed record too interprets it once.
/// `alive` is the time limit of a bounded read: a record being read when it passes is unknown (the caller looks at the time again).
pub fn classify_parsed(host: Host, session: &str, parsed: &Line, clean: &dyn Fn(&str) -> String, alive: &dyn Fn() -> bool) -> Class {
    let (r, ambiguous) = (&parsed.value, parsed.ambiguous);
    if !r.is_object() || ambiguous {
        return Class::Unknown("record");
    }
    let mut b = Builder { items: vec![], files: vec![], clean, alive, derived: None };
    let eligible = match host {
        Host::Claude => claude_class(&mut b, r, session),
        Host::Codex => codex_class(&mut b, r),
    };
    match eligible {
        _ if !alive() => Class::Unknown("time"),
        Err(why) => Class::Unknown(why),
        Ok(false) => b.derived.take().map_or(Class::Left, |ids| Class::Derived(Ids(ids))),
        Ok(true) => Class::Items(b.done()),
    }
}

/// What the lineage-only scan finds on a line.
pub enum Scanned {
    /// A Claude lineage record of any shape (U248): the scan judges its ids before it passes it.
    Lineage(LineageRecord),
    Other(Class),
}

/// `classify` for the lineage-only scan, which honors the discriminators: a line that gives its `type` (or its payload's) twice is unknown
/// whatever else it says, and a Codex `event_msg` or `response_item` whose payload names no `type` or a non-string one is unknown. Forms
/// that carry no payload discriminator (a header, a context record) stay known. The strict readers of an MCP read
/// are the ones above and are not changed.
pub fn scan_class(host: Host, session: &str, line: &[u8], clean: &dyn Fn(&str) -> String) -> Scanned {
    let Ok(text) = std::str::from_utf8(line) else { return Scanned::Other(Class::Unknown("utf8")) };
    let Ok(parsed) = parse_line(text) else { return Scanned::Other(Class::Unknown("json")) };
    if host == Host::Claude
        && let Some(record) = lineage_record(text, &parsed, session)
    {
        return Scanned::Lineage(record);
    }
    if parsed.type_twice {
        return Scanned::Other(Class::Unknown("record"));
    }
    if host == Host::Codex
        && let Some(payload) = parsed.value.get("payload").and_then(Value::as_object)
        && !payload.get("type").map_or(!matches!(parsed.value.get("type").and_then(Value::as_str), Some("event_msg" | "response_item")), Value::is_string)
    {
        return Scanned::Other(Class::Unknown("payload"));
    }
    Scanned::Other(classify_parsed(host, session, &parsed, clean, &|| true))
}

/// What an unknown record of the scan is logged as (0036 spec 3): its `label`, and why it was unknown: `label (reason)`, the label alone
/// for `malformed`, `ambiguous` and `unnamed`. A Claude lineage record is always `derived-from`. No value of the record is in either.
pub fn unknown_label(host: Host, session: &str, line: &[u8], unchanged: &dyn Fn(&str) -> bool) -> String {
    let text = std::str::from_utf8(line).unwrap_or_default();
    let parsed = parse_line(text).ok();
    let derived = host == Host::Claude && parsed.as_ref().is_some_and(|p| p.derived);
    let name = if derived { "derived-from".to_string() } else { label(host, line, unchanged) };
    if !derived && matches!(name.as_str(), "malformed" | "ambiguous" | "unnamed") {
        return name;
    }
    let (Some(parsed), Ok(raw)) = (parsed, serde_json::from_str::<Raw>(text)) else { return name };
    let why = if derived && raw.repeated() {
        "repeated key".to_string()
    } else {
        match classify_parsed(host, session, &parsed, &|t: &str| t.to_string(), &|| true) {
            // `record`: a kind whose exact fields are listed here, so the first misfit says more
            Class::Unknown("record") => misfit_of(host, &parsed.value, &raw, unchanged).unwrap_or_else(|| "record".to_string()),
            Class::Unknown(code) => code.to_string(),
            _ => return name,
        }
    };
    format!("{name} ({why})")
}

/// The first misfit of a record against the exact fields listed for its kind, None when the kind has none.
fn misfit_of(host: Host, r: &Value, raw: &Raw, unchanged: &dyn Fn(&str) -> bool) -> Option<String> {
    let t = r["type"].as_str()?;
    let outer_then_payload = |fields: Fields| {
        misfit(r, raw, &[], CODEX_OUTER, "", unchanged).or_else(|| misfit(&r["payload"], raw.get("payload")?, &[], fields, "payload.", unchanged))
    };
    match host {
        Host::Claude => match CLAUDE_META.iter().chain(CLAUDE_BOUND).find(|(n, _)| *n == t) {
            Some((_, fields)) => misfit(r, raw, &["type", "sessionId"], fields, "", unchanged),
            None => (t == "file-history-delta").then(|| misfit(r, raw, &["type"], CLAUDE_DELTA, "", unchanged)).flatten(),
        },
        Host::Codex if t == "event_msg" && r["payload"]["type"] == "item_completed" && r["payload"]["item"]["type"] == "Extension" => outer_then_payload(CODEX_EXTENSION_PAYLOAD),
        Host::Codex => {
            let (_, _, fields) = CODEX_META.iter().find(|(top, inner, _)| *top == t && inner.is_none_or(|i| r["payload"]["type"] == i))?;
            outer_then_payload(fields)
        }
    }
}

/// The first listed field of `v` that is missing or of another kind, in the order of the list, else the first further member in the record's
/// own order (beside the members `counted`), else None. `at` is the path of a nested object. A further member's name is shown only as a plain
/// name of the host's format: 1 to 32 ASCII letters or underscores that redaction leaves as it is.
fn misfit(v: &Value, raw: &Raw, counted: &[&str], fields: &[(&str, FieldKind)], at: &str, unchanged: &dyn Fn(&str) -> bool) -> Option<String> {
    let o = v.as_object()?;
    for (name, kind) in fields {
        let (key, optional) = name.strip_suffix('?').map_or((*name, false), |n| (n, true));
        match o.get(key) {
            None if optional => {}
            None => return Some(format!("missing {at}{key}")),
            Some(x) if kind_ok(*kind, x) => {}
            Some(x) => {
                let path = format!("{at}{key}");
                let inside = raw.get(key).and_then(|r| nested(*kind, x, r, &path, unchanged));
                return Some(inside.unwrap_or_else(|| format!("field {path}")));
            }
        }
    }
    let known = |k: &str| counted.contains(&k) || fields.iter().any(|(f, _)| f.strip_suffix('?').unwrap_or(f) == k);
    let (extra, _) = raw.members().iter().find(|(k, _)| !known(k))?;
    let plain = (1..=32).contains(&extra.len()) && extra.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_') && unchanged(extra);
    Some(if plain { format!("extra {extra}") } else { "extra".to_string() })
}

/// The misfit inside a nested object of a listed kind; None when the value itself is of another kind.
fn nested(kind: FieldKind, v: &Value, raw: &Raw, path: &str, unchanged: &dyn Fn(&str) -> bool) -> Option<String> {
    let at = format!("{path}.");
    let fields = match kind {
        FieldKind::Lineage => {
            let (e, r) = v.as_array()?.iter().zip(raw.elements()).find(|(e, _)| !object_ok(e, CLAUDE_SESSION))?;
            return misfit(e, r, &[], CLAUDE_SESSION, &at, unchanged);
        }
        FieldKind::Backup => CLAUDE_BACKUP,
        FieldKind::Counts => CODEX_COUNTS,
        FieldKind::Settings => CODEX_SETTINGS,
        FieldKind::Policy => CODEX_POLICY,
        FieldKind::Tier => CODEX_TIER,
        FieldKind::Retention => CODEX_RETENTION,
        FieldKind::Extension => match v.as_object()?.get("kind").map(Value::as_str) {
            Some(Some("clock.sleep")) => CODEX_SLEEP_ITEM,
            Some(Some("web.search")) => {
                return misfit(v, raw, &[], CODEX_WEB_ITEM, &at, unchanged).or_else(|| {
                    let action = &v["action"];
                    let Some(fields) = web_action_fields(action) else { return Some(format!("field {at}action.type")) };
                    // every field fits: a search without a nonblank query
                    misfit(action, raw.get("action")?, &[], fields, &format!("{at}action."), unchanged).or_else(|| Some(format!("field {at}action.query")))
                });
            }
            Some(_) => return Some(format!("field {at}kind")),
            None => return Some(format!("missing {at}kind")),
        },
        _ => return None,
    };
    misfit(v, raw, &[], fields, &at, unchanged)
}

/// The label an unknown record is reported by (0022 spec section 4), in this order: a line that is not one complete JSON object, or whose
/// discriminator (`type`, and for Codex also its payload's `type`) is missing or not a string, is `malformed`; one that gives a discriminator
/// twice, or is ambiguous, is `ambiguous`; else the discriminator (Codex: `type:payload type`) when it is 1 to 64 characters of
/// `[A-Za-z0-9_.:-]` that `unchanged` (the redaction, daemon token included) leaves as it is; else `unnamed`. Never a payload, a path or an id.
pub fn label(host: Host, line: &[u8], unchanged: &dyn Fn(&str) -> bool) -> String {
    let Some(p) = std::str::from_utf8(line).ok().and_then(|t| parse_line(t).ok()).filter(|p| p.value.is_object()) else { return "malformed".into() };
    if p.ambiguous || p.type_twice {
        return "ambiguous".into();
    }
    let Some(kind) = p.value.get("type").and_then(Value::as_str) else { return "malformed".into() };
    let name = match (host, p.value.get("payload").and_then(Value::as_object).and_then(|o| o.get("type"))) {
        (Host::Codex, Some(Value::String(inner))) => format!("{kind}:{inner}"),
        // a Codex record names its payload's type too: without a string one, or without a payload, it is malformed
        (Host::Codex, _) => return "malformed".into(),
        _ => kind.to_string(),
    };
    let plain = (1..=64).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b));
    if plain && unchanged(&name) { name } else { "unnamed".into() }
}

/// The session part of complete transcript lines in one piece; unknown records are skipped (`known` tells whether
/// any record was understood). Tests and measurements; a run packs with `Packer` and stops at an unknown record.
pub fn parse(host: Host, session: &str, text: &str, clean: &dyn Fn(&str) -> String) -> Part {
    let mut p = Packer::default();
    for line in text.lines() {
        match classify(host, session, line.as_bytes(), clean) {
            Class::Items(v) => {
                p.part.known = true;
                for i in &v {
                    p.force(i);
                }
            }
            Class::Left | Class::Derived(_) => p.part.known = true,
            Class::Unknown(_) => {}
        }
    }
    p.part
}

/// Packs eligible items, in order, into a piece within `SESSION_PART_MAX` characters of the joined session part (items,
/// then the modified-file lines, with their separators).
#[derive(Default)]
pub struct Packer {
    pub part: Part,
    /// Eligible items in the piece (a file-only item counts).
    pub n: usize,
    text_chars: usize,
    /// Lines of text (not of files), and the characters of the file lines: `- ` and the path.
    lines: usize,
    file_chars: usize,
}

impl Packer {
    /// The joined length of the piece so far.
    pub fn chars(&self) -> usize {
        self.len_with(&Item { text: String::new(), files: vec![], typed: vec![] })
    }

    /// The joined length after adding `it`'s lines and the files it brings.
    fn len_with(&self, it: &Item) -> usize {
        let (text, lines) = (self.text_chars + it.text.chars().count(), self.lines + usize::from(!it.text.is_empty()));
        let new: Vec<&String> = it.files.iter().filter(|f| !self.part.files.contains(f)).take(FILES_MAX - self.part.files.len()).collect();
        let files = self.file_chars + new.iter().map(|f| 2 + f.chars().count()).sum::<usize>();
        let nfiles = self.part.files.len() + new.len();
        let (header, flines) = if nfiles > 0 { (files + "Modified files:".len(), 1 + nfiles) } else { (0, 0) };
        text + header + (lines + flines).saturating_sub(1)
    }

    fn force(&mut self, it: &Item) {
        self.text_chars += it.text.chars().count();
        self.lines += usize::from(!it.text.is_empty());
        if !it.text.is_empty() {
            self.part.items.push(it.text.clone());
        }
        for f in &it.files {
            if self.part.files.len() < FILES_MAX && !self.part.files.contains(f) {
                self.file_chars += 2 + f.chars().count();
                self.part.files.push(f.clone());
            }
        }
        self.n += 1;
    }

    /// Adds `it` unless the piece would pass the budget; the first item always goes in (an item and its files are bounded
    /// well below it).
    pub fn add(&mut self, it: &Item) -> bool {
        if self.n > 0 && self.len_with(it) > SESSION_PART_MAX {
            return false;
        }
        self.force(it);
        true
    }
}

/// The record (complete line, without its LF) starting at `offset`, at most `WINDOW` bytes; None when it is not there yet.
pub fn record_at(path: &Path, offset: u64) -> io::Result<Option<Vec<u8>>> {
    let mut f = File::open(path)?;
    f.seek(SeekFrom::Start(offset))?;
    let (mut out, mut buf) = (Vec::new(), vec![0u8; 64 * 1024]);
    while (out.len() as u64) < WINDOW {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&buf[..i]);
            return Ok(Some(out));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(None)
}

/// Whether a record is a turn record (section 16), and if so whether it marks a turn end.
pub fn turn_record(host: Host, r: &Value) -> Option<bool> {
    match host {
        Host::Claude => {
            if flag(r, "isSidechain") {
                return None;
            }
            match r["type"].as_str()? {
                "assistant" => Some(flag(r, "isApiErrorMessage")),
                "user" if !flag(r, "isMeta") => {
                    let c = &r["message"]["content"];
                    let starts = |s: &str| s.starts_with(INTERRUPTED);
                    Some(c.as_str().is_some_and(starts) || c.as_array().into_iter().flatten().any(|b| b["type"] == "text" && b["text"].as_str().is_some_and(starts)))
                }
                "system" if r["subtype"] == "turn_duration" => Some(true),
                _ => None,
            }
        }
        Host::Codex => match (r["type"].as_str()?, r["payload"]["type"].as_str()?) {
            ("event_msg", "task_started" | "item_completed") => Some(false),
            ("event_msg", "task_complete" | "turn_aborted") => Some(true),
            _ => None,
        },
    }
}

/// The last complete turn record after `from` marks a turn end. Scans back from the end in 64 KB chunks and
/// stops at the first turn record found; reads at most the last 8 MB.
// shortcut: a last turn record more than 8 MB before the end is not found (no turn end); widen if that occurs.
pub fn ends_turn(path: &Path, host: Host, from: u64) -> io::Result<bool> {
    let end = last_lf_end(path)?;
    let start = from.min(end).max(end.saturating_sub(WINDOW));
    let mut f = File::open(path)?;
    let mut buf = vec![0u8; 64 * 1024];
    // the bytes from `pos` to the first line start not yet examined (the end of a line begun before `pos`)
    let mut rest = Vec::new();
    let mut pos = end;
    while pos > start {
        let n = (pos - start).min(buf.len() as u64);
        pos -= n;
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut buf[..n as usize])?;
        let mut chunk = Vec::with_capacity(n as usize + rest.len());
        chunk.extend_from_slice(&buf[..n as usize]);
        chunk.extend_from_slice(&rest);
        // the first line of a chunk is complete only at `start`
        let first = if pos == start { 0 } else { chunk.iter().position(|&b| b == b'\n').map_or(chunk.len(), |i| i + 1) };
        for line in chunk[first..].split(|&b| b == b'\n').rev() {
            if let Some(t) = serde_json::from_slice::<Value>(line).ok().and_then(|r| turn_record(host, &r)) {
                return Ok(t);
            }
        }
        chunk.truncate(first);
        rest = chunk;
    }
    Ok(false)
}
