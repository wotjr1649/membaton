//! Quote evidence (0017 spec 5.1, plan table A): what the user typed in a bound session, read from that session's own
//! transcript. A strict reader of complete lines that never uses a rendered summary: it returns the typed user input of
//! both hosts as spans in source order with disjoint offsets (one helper for the quote check here and for the summary
//! conflicts of P6), and checks one quote against them. Quote text, transcript fragments and digests never leave this module
//! except as the digest a verified result carries to the transaction that stores it.

use crate::redact::{self, Opts};
use crate::sanitize;
use crate::scope::{Host, sha256_hex};
use crate::search::bigram;
use crate::exclusion::State;
use crate::summarizer::transcript::{Ids, Line, WINDOW, lineage, parse_line, parse_line_within};
use serde_json::Value;
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_TYPE_DISK, GetDriveTypeW,
    GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

/// A quote is 8 to 300 Unicode scalars after normalization.
pub const QUOTE_MIN: usize = 8;
pub const QUOTE_MAX: usize = 300;

/// The fixed failure codes (spec 5.1): nothing else is ever logged or answered about a failed check.
pub const CODES: [&str; 9] = ["unbound", "no_transcript", "unreadable", "format_unknown", "too_short", "too_long", "redacted", "not_found", "weak_source"];

/// The originators of an interactive Codex session; any other (or none) is a weak source.
const CODEX_INTERACTIVE: [&str; 2] = ["codex-tui", "Codex Desktop"];
/// Tags of the host and of MemBaton's own injection: a block that holds one (a closed injected block aside) is no evidence,
/// even when it is incomplete.
const HOST_TAGS: [&str; 13] = [
    "system-reminder", "command-name", "command-message", "command-args", "local-command-stdout", "local-command-stderr", "local-command-caveat",
    "bash-input", "bash-stdout", "bash-stderr", "task-notification", "user-prompt-submit-hook", "membaton-data",
];
const INTERRUPTED: &str = "[Request interrupted by user";
const CLAUDE_TYPES: [&str; 28] = [
    "user", "assistant", "system", "attachment", "progress", "summary", "file-history-snapshot", "queue-operation", "ai-title", "custom-title", "last-prompt",
    "permission-mode", "pr-link", "agent-name", "tag", "mode", "api-request-route", "api-request-shape", "api-request-blob", "api-request", "data-flow-records",
    "atis-latch", "tools-used", "cost-state", "repl-mode", "derived-from", "call-started", "file-history-delta",
];
const CODEX_TYPES: [&str; 7] = ["event_msg", "response_item", "session_meta", "turn_context", "compacted", "world_state", "token_usage_record"];
const TEXT_TYPES: [&str; 4] = ["text", "Text", "input_text", "output_text"];
const NON_TEXT_TYPES: [&str; 7] = ["image", "localImage", "input_image", "output_image", "skill", "mention", "document"];

/// One contiguous piece of typed user text: no injected block, host record or tag inside. `start..end` are byte offsets in
/// the text block `block` of the input whose line begins at file offset `offset`.
#[derive(Clone, PartialEq, Eq)]
pub struct Span {
    pub offset: u64,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Debug output never carries the typed text.
impl std::fmt::Debug for Span {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Span {{ offset: {}, block: {}, bytes: {}..{} }}", self.offset, self.block, self.start, self.end)
    }
}

/// One user input (one complete record): the scalars of all its text blocks before any cleaning, whether its origin is an
/// interactive one, and its typed spans in order. A span never joins text around a removed block, record or line.
#[derive(Clone, PartialEq, Eq)]
pub struct Input {
    pub offset: u64,
    pub len: usize,
    pub interactive: bool,
    /// The raw text of every text block of the record in order, those left out of the spans included (a host record, an interruption
    /// notice): the source the byte offsets of the spans refer to. Never printed.
    pub blocks: Vec<String>,
    pub spans: Vec<Span>,
}

/// Debug output never carries the typed text.
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Input {{ offset: {}, len: {}, interactive: {}, blocks: {}, spans: {:?} }}", self.offset, self.len, self.interactive, self.blocks.len(), self.spans)
    }
}

/// What a window of complete lines holds: the typed inputs in file order, and how many lines were recognized or not.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Typed {
    pub inputs: Vec<Input>,
    pub known: usize,
    pub unknown: usize,
    /// The sessions the window's whole `derived-from` records of this session list (U218), in file order: judged by the caller, never shown.
    pub lineage: Ids,
}

/// What the first line of a Codex rollout says about the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Head {
    /// No complete first line, or it is no `session_meta`: the origin is unknown (weak).
    Missing,
    /// It names another session: this file is not the bound session's.
    Foreign,
    /// The session's own record; `origin` is its originator when that is an interactive one.
    Meta { origin: Option<&'static str> },
}

/// `s` as the check compares it: sanitized, NFC, lowercase, every run of whitespace one space, trimmed.
pub fn normalize(s: &str) -> String {
    bigram::normalize(&sanitize::sanitize(s, true)).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn redacts(s: &str, token: Option<&str>) -> bool {
    redact::redact(s, &Opts { entropy: true, daemon_token: token }) != s
}

fn marked(t: &str) -> bool {
    HOST_TAGS.iter().any(|g| t.contains(&format!("<{g}")) || t.contains(&format!("</{g}")))
}

fn marked_membaton(t: &str) -> bool {
    t.contains("<membaton-data") || t.contains("</membaton-data")
}

/// What one text block is.
enum Block {
    /// Typed text: the ranges between its well-formed injected blocks.
    Typed(Vec<(usize, usize)>),
    /// A whole host record or an interruption notice: no evidence, and no doubt about its siblings.
    Left,
    /// An unclosed, nested, unmatched or malformed tag: nothing of the input can be trusted to be typed, since the wrapper may
    /// run on into its sibling blocks.
    Ambiguous,
}

/// Every host tag is opened at most once and closed as often, open first: a complete, unnested envelope.
fn balanced(t: &str) -> bool {
    HOST_TAGS.iter().all(|g| {
        let (open, close) = (format!("<{g}"), format!("</{g}"));
        let (o, c) = (t.matches(&open).count(), t.matches(&close).count());
        o == c && o <= 1 && (o == 0 || t.find(&open) < t.find(&close))
    })
}

fn block(s: &str) -> Block {
    const OPEN: &str = "<membaton-data nonce=";
    if s.trim_start().starts_with(INTERRUPTED) {
        // a notice is a whole record, but a tag after its prefix may be an unclosed wrapper over the sibling blocks
        return if marked(s) { Block::Ambiguous } else { Block::Left };
    }
    let (mut cut, mut from, mut at) = (Vec::new(), 0, 0);
    while let Some(i) = s[at..].find(OPEN) {
        let i = at + i;
        let after = &s[i + OPEN.len()..];
        let nonce = after.get(..16).filter(|n| n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && after[16..].starts_with('>'));
        let Some(nonce) = nonce else { return Block::Ambiguous };
        let close = format!("</membaton-data nonce={nonce}>");
        let Some(end) = after.find(&close) else { return Block::Ambiguous };
        // the first close ends the block only if nothing was opened or closed inside it: a repeated or nested opening leaves an outer
        // wrapper that is still open after this close, and a stray close inside is no envelope at all
        if marked_membaton(&after[nonce.len() + 1..end]) {
            return Block::Ambiguous;
        }
        cut.push((from, i));
        from = i + OPEN.len() + end + close.len();
        at = from;
    }
    cut.push((from, s.len()));
    let kept: Vec<_> = cut.into_iter().filter(|&(a, b)| a < b && !s[a..b].trim().is_empty()).collect();
    let mut left = false;
    for &(a, b) in &kept {
        let t = s[a..b].trim();
        if marked(t) {
            // a complete envelope is a host record; anything else with a tag is ambiguous
            if !(balanced(t) && t.starts_with('<') && t.ends_with('>')) {
                return Block::Ambiguous;
            }
            left = true;
        }
    }
    if left { Block::Left } else { Block::Typed(kept) }
}

/// Whether a host tag or the interruption notice appears only where blocks meet: the text of all blocks in order holds more of it
/// than the blocks do one by one. A wrapper cut inside its tag names (or its nonce marker) over sibling blocks makes the whole input
/// ambiguous, though no single block holds a whole tag name.
/// U138: with zero or one block there is no boundary, so nothing is counted; a pattern the joined text does not hold even once is not counted
/// in the blocks either. None when `alive` says the time is up (looked at every `POLL` blocks and before each pattern's counts). `bytes` is
/// the size of all blocks.
fn split_across(blocks: &[String], bytes: usize, alive: &dyn Fn() -> bool) -> Option<bool> {
    if blocks.len() <= 1 {
        return Some(false);
    }
    let (mut joined, mut interrupted) = (String::with_capacity(bytes), false);
    for (n, b) in blocks.iter().enumerate() {
        if n % POLL == 0 && !alive() {
            return None;
        }
        interrupted |= b.trim_start().starts_with(INTERRUPTED);
        joined.push_str(b);
    }
    for g in HOST_TAGS {
        for p in ["<", "</"] {
            let pat = format!("{p}{g}");
            if !alive() {
                return None;
            }
            let whole = joined.matches(&pat).count();
            if whole == 0 {
                continue;
            }
            let mut in_blocks = 0;
            for (n, b) in blocks.iter().enumerate() {
                if n % POLL == 0 && !alive() {
                    return None;
                }
                in_blocks += b.matches(&pat).count();
            }
            if whole > in_blocks {
                return Some(true);
            }
        }
    }
    Some(joined.trim_start().starts_with(INTERRUPTED) && !interrupted)
}

/// How many blocks of a record are handled between two looks at the time.
const POLL: usize = 64;

/// The input of a record's text blocks (which it takes over); None when `alive` says the time is up (looked at before each block is read,
/// throughout the cut-tag check and the spans).
fn input(offset: u64, interactive: bool, blocks: Vec<String>, alive: &dyn Fn() -> bool) -> Option<Input> {
    let (mut len, mut bytes, mut ambiguous) = (0, 0, false);
    let mut kinds: Vec<Block> = Vec::with_capacity(blocks.len());
    for b in &blocks {
        if !alive() {
            return None;
        }
        len += b.chars().count();
        bytes += b.len();
        let k = block(b);
        ambiguous |= matches!(k, Block::Ambiguous);
        kinds.push(k);
    }
    let mut spans = Vec::new();
    if !alive() {
        return None;
    }
    if !split_across(&blocks, bytes, alive)? && !ambiguous {
        for (bi, (text, k)) in blocks.iter().zip(&kinds).enumerate() {
            if bi % POLL == 0 && !alive() {
                return None;
            }
            if let Block::Typed(r) = k {
                spans.extend(r.iter().map(|&(start, end)| Span { offset, block: bi, start, end, text: text[start..end].to_string() }));
            }
        }
    }
    Some(Input { offset, len, interactive, blocks, spans })
}

/// The text blocks of a Claude user message: a string, or an array of text blocks beside images and documents. Any other
/// block, or a malformed one, makes the whole record no evidence.
fn claude_blocks(content: &Value, alive: &dyn Fn() -> bool) -> Option<Vec<String>> {
    match content {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => {
            let mut out = Vec::new();
            for b in a {
                if !alive() {
                    return None;
                }
                match b["type"].as_str()? {
                    "text" => out.push(b["text"].as_str()?.to_string()),
                    // a confirmed exclusion holds no text: one that does is a changed shape
                    "image" | "document" if b.get("text").is_none() => {}
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// The text entries of a Codex user message (a string, or elements of a known text or non-text type).
fn codex_blocks(content: &Value, alive: &dyn Fn() -> bool) -> Option<Vec<String>> {
    match content {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => {
            let mut out = Vec::new();
            for e in a {
                if !alive() {
                    return None;
                }
                let o = e.as_object()?;
                let t = o.get("type")?.as_str()?;
                match (o.get("text"), TEXT_TYPES.contains(&t), NON_TEXT_TYPES.contains(&t)) {
                    (Some(Value::String(s)), true, _) => out.push(s.clone()),
                    (None, _, true) => {}
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

fn flag(r: &Value, k: &str) -> Option<bool> {
    match r.get(k) {
        None | Some(Value::Null) => Some(false),
        Some(Value::Bool(b)) => Some(*b),
        _ => None,
    }
}

/// A Claude user record that is typed input of `session`; None for anything else (metadata, compact summaries, side chains,
/// tool results, another session's copied history, a malformed record).
fn claude_input(r: &Value, session: &str, offset: u64, alive: &dyn Fn() -> bool) -> Option<Input> {
    let flags = ["isSidechain", "isMeta", "isCompactSummary", "isApiErrorMessage"].map(|k| flag(r, k));
    if flags.iter().any(|f| *f != Some(false)) || r["sessionId"].as_str() != Some(session) {
        return None;
    }
    if r.get("toolUseResult").is_some_and(|t| !t.is_null()) || r["message"]["role"].as_str() != Some("user") {
        return None;
    }
    let blocks = claude_blocks(&r["message"]["content"], alive)?;
    input(offset, r["entrypoint"].as_str() == Some("cli"), blocks, alive)
}

fn origin(p: &Value) -> Option<&'static str> {
    p["originator"].as_str().and_then(|o| CODEX_INTERACTIVE.iter().find(|i| **i == o).copied())
}

/// The head of a Codex rollout from its first complete line.
pub fn codex_head(first: Option<&[u8]>, session: &str) -> Head {
    let Some(Line { value: r, ambiguous, boundary, .. }) = first.and_then(|l| std::str::from_utf8(l).ok()).and_then(|l| parse_line(l).ok()) else { return Head::Missing };
    if ambiguous {
        // an unreadable line gives no own head, and one that may be a session_meta must not turn a foreign file into a verifiable one
        return if boundary { Head::Foreign } else { Head::Missing };
    }
    if r["type"] != "session_meta" || !r["payload"].is_object() {
        return Head::Missing;
    }
    match r["payload"]["id"].as_str() {
        Some(id) if id == session => Head::Meta { origin: origin(&r["payload"]) },
        _ => Head::Foreign,
    }
}

/// The typed inputs of the complete lines in `text` (which ends just after an LF; `base` is the file offset of its first
/// byte) for the bound `session` (its conversation id: `payload.id` of `session_meta`, never the root's `session_id`). A line that is no JSON object, or a type the host does not write, counts as unknown;
/// a record that is malformed or ambiguous provides no evidence but never hides its neighbors.
pub fn scan(host: Host, session: &str, head: Head, text: &[u8], base: u64) -> Typed {
    scan_within(host, session, head, text, base, &|| true).unwrap_or_default()
}

/// `scan` that stops, with None, as soon as `alive` says the time is up (looked at every few records).
pub fn scan_within(host: Host, session: &str, head: Head, text: &[u8], base: u64, alive: &dyn Fn() -> bool) -> Option<Typed> {
    let mut out = Typed::default();
    // a window that starts inside the file cannot tell whose history it begins in: no Codex input counts until the session's own
    // record shows in the window (never copied history of another session across the window's edge)
    let (mut at, mut current, mut conflict) = (base, host == Host::Claude || base == 0, false);
    for (n, line) in text.split_inclusive(|&b| b == b'\n').enumerate() {
        if n % 32 == 0 && !alive() {
            return None;
        }
        let offset = at;
        at += line.len() as u64;
        let parsed = std::str::from_utf8(line).ok().and_then(|s| parse_line_within(s, alive).ok()).filter(|l| l.value.is_object());
        let Some(Line { value: r, ambiguous, boundary, .. }) = parsed else {
            out.unknown += 1;
            // a record cut off by the time limit is no malformed one: the work ends here
            if !alive() {
                return None;
            }
            continue;
        };
        // a line with a repeated key beside a new record's discriminator is ambiguous: no evidence, as a malformed one, and no neighbor
        // hidden. Codex only: one that may be a session_meta is still a possible boundary of unknown owner and origin, so what follows is
        // no longer attributed (until the session's own clean record) and the origin is in doubt; nothing it says is read
        if ambiguous {
            out.unknown += 1;
            if host == Host::Codex && boundary {
                (current, conflict) = (false, true);
            }
            continue;
        }
        let Some(t) = r["type"].as_str() else {
            out.unknown += 1;
            continue;
        };
        match host {
            Host::Claude => {
                if CLAUDE_TYPES.contains(&t) {
                    out.known += 1;
                } else {
                    out.unknown += 1;
                }
                if t == "user" {
                    out.inputs.extend(claude_input(&r, session, offset, alive));
                }
                if let Some(ids) = lineage(&r, session) {
                    out.lineage.0.extend(ids.0);
                }
            }
            Host::Codex => {
                if CODEX_TYPES.contains(&t) {
                    out.known += 1;
                } else {
                    out.unknown += 1;
                }
                let p = &r["payload"];
                if t == "session_meta" {
                    // a record of another session starts copied history, until the session itself speaks again
                    current = p["id"].as_str() == Some(session);
                    // two different originators, even two interactive ones, leave the origin in doubt
                    if current && let Head::Meta { origin: first } = head {
                        conflict |= origin(p) != first;
                    }
                } else if t == "event_msg" && p["type"] == "item_completed" && p["item"]["type"] == "UserMessage" {
                    // an explicit `thread_id` of the event decides alone: the bound conversation's own item counts wherever the window
                    // starts, any other or malformed value (null and non-strings too) never does; without one the item is the session's
                    // only while the attribution is unambiguous (the legacy shape; never in a copied section)
                    let mine = match p.get("thread_id") {
                        None => current,
                        Some(Value::String(id)) => id == session,
                        Some(_) => false,
                    };
                    if mine && let Some(blocks) = codex_blocks(&p["item"]["content"], alive) {
                        out.inputs.extend(input(offset, matches!(head, Head::Meta { origin: Some(_) }), blocks, alive));
                    }
                }
            }
        }
    }
    if conflict {
        out.inputs.iter_mut().for_each(|i| i.interactive = false);
    }
    // the last record may have been cut off by the time limit inside one of its blocks
    alive().then_some(out)
}

/// The complete lines of the last `WINDOW` bytes of the file: the file offset of the first and the bytes, ending just after
/// the last LF. A first line that began before the window is discarded.
fn tail(f: &mut std::fs::File) -> io::Result<(u64, Vec<u8>)> {
    let len = f.metadata()?.len();
    let start = len.saturating_sub(WINDOW);
    let from = start.saturating_sub(1);
    let mut buf = vec![0u8; (len - from) as usize];
    f.seek(SeekFrom::Start(from))?;
    f.read_exact(&mut buf)?;
    let skip = if start == 0 || buf[0] == b'\n' { usize::from(start != 0) } else { buf.iter().position(|&b| b == b'\n').map_or(buf.len(), |i| i + 1) };
    let end = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    Ok((from + skip as u64, if end > skip { buf[skip..end].to_vec() } else { Vec::new() }))
}

/// The first complete line, when it ends within the read window.
fn first_line(f: &mut std::fs::File) -> io::Result<Option<Vec<u8>>> {
    f.seek(SeekFrom::Start(0))?;
    let mut buf = Vec::new();
    f.take(WINDOW).read_to_end(&mut buf)?;
    Ok(buf.iter().position(|&b| b == b'\n').map(|i| buf[..i].to_vec()))
}

/// The head of the transcript at `path` for `host`: Claude has none; a Codex rollout's first complete line says whose it is. None when the
/// file cannot be read (no evidence). The summarizer's conflict evidence (0017 P6) uses it with `scan`, as the quote check does.
pub fn head_of(host: Host, path: &Path, session: &str) -> Option<Head> {
    match host {
        Host::Claude => Some(Head::Missing),
        Host::Codex => {
            let mut f = std::fs::File::open(path).ok()?;
            first_line(&mut f).ok().map(|l| codex_head(l.as_deref(), session))
        }
    }
}

/// What the first record of a Codex rollout proves about where its session came from (U120).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// No complete, unambiguous first `session_meta` of this very session (absent, partial, oversized, another session's, duplicated keys,
    /// an unreadable or not plain file): nothing is proven, and nothing is assumed.
    Unproven,
    /// The session's own header names no other session.
    Own,
    /// The session's own header says it was copied: the original's id when it is a distinct, valid one (never kept by the caller).
    Copy(Option<String>),
}

/// The longest first record read for attribution (bytes).
const HEADER_MAX: u64 = 1 << 20;

fn valid_parent(p: &str, session: &str) -> bool {
    crate::scope::valid_session_id(p) && p != session
}

/// The origin a first line states for `session`.
pub fn codex_origin_of(first: &[u8], session: &str) -> Origin {
    let Some(Line { value: r, ambiguous: false, .. }) = std::str::from_utf8(first).ok().and_then(|l| parse_line(l).ok()) else { return Origin::Unproven };
    if r["type"] != "session_meta" || !r["payload"].is_object() || r["payload"]["id"].as_str() != Some(session) {
        return Origin::Unproven;
    }
    match &r["payload"]["forked_from_id"] {
        Value::Null => Origin::Own,
        Value::String(p) if valid_parent(p, session) => Origin::Copy(Some(p.clone())),
        _ => Origin::Copy(None),
    }
}

/// The identity (volume, file index) and length of the file at `path`, from a handle opened without following a link; nothing is read.
pub fn file_state(path: &Path) -> Option<((u32, u64), u64)> {
    let f = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    Some((identity(&f)?, f.metadata().ok()?.len()))
}

/// The origin the first record of the rollout at `path` states for `session`, with the identity of the file it was read from. One bounded
/// read of the first line only, from a plain local file opened without following a link and judged by its handle, and still the file at
/// that path afterwards (the guards of a candidate path); the database is not held. Nothing else of the file is read.
pub fn codex_origin(path: &Path, session: &str) -> (Origin, Option<(u32, u64)>) {
    let none = (Origin::Unproven, None);
    let Some(spelled) = path.to_str() else { return none };
    if !local_drive(spelled) || plain_ancestors(path).is_err() {
        return none;
    }
    let Ok(mut f) = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) else { return none };
    if plain_handle(&f, path).is_err() {
        return none;
    }
    let before = f.metadata().map_or(0, |m| m.len());
    let mut line = Vec::new();
    if io::BufReader::new((&mut f).take(HEADER_MAX)).read_until(b'\n', &mut line).is_err() || line.pop() != Some(b'\n') {
        return none;
    }
    if f.metadata().map_or(0, |m| m.len()) < before || !(plain_ancestors(path).is_ok() && plain_handle(&f, path).is_ok() && same_file(&f, path)) {
        return none;
    }
    (codex_origin_of(&line, session), identity(&f))
}

/// The bound session a quote is checked against: the session row as the MCP call bound it (host, session, project, worktree and, for
/// Claude, the host process) and the transcript path stored for it. The transaction that stores the result checks all of them again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bound {
    pub host: Host,
    pub session: String,
    pub project: String,
    pub worktree: String,
    pub pid: Option<i64>,
    pub ctime: Option<i64>,
    pub path: String,
    /// `Some`: `path` is no stored binding but the one a hook named before its file existed (U116), valid only while that registration
    /// (`seq`) is the session's latest and the registry still offers exactly this path; `None`: the stored path.
    pub cand: Option<Cand>,
}

/// A quote found as typed text of the bound session (`strong`: an identified interactive source and a whole input within the
/// configured limit, so it may promote or count as a repeat) and the digest of that input.
#[derive(Clone, PartialEq, Eq)]
pub struct Verified {
    pub strong: bool,
    pub attest: String,
    pub bound: Bound,
}

/// Debug output never carries the digest.
impl std::fmt::Debug for Verified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Verified {{ strong: {} }}", self.strong)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    Verified(Verified),
    /// One of `CODES`.
    Failed(&'static str),
}

/// The quote as compared, or the code that stops it before any transcript is read.
pub fn quote(q: &str, token: Option<&str>) -> Result<String, &'static str> {
    let s = sanitize::sanitize(q, true);
    let n = normalize(q);
    match n.chars().count() {
        c if c < QUOTE_MIN => Err("too_short"),
        c if c > QUOTE_MAX => Err("too_long"),
        _ if redacts(&s, token) || redacts(&n, token) => Err("redacted"),
        _ => Ok(n),
    }
}

fn opts(token: Option<&str>) -> Opts<'_> {
    Opts { entropy: true, daemon_token: token }
}

/// The typed text of a span that redaction leaves as it is, as the check compares it: the span is sanitized and cut at every
/// secret the redactor finds in that original text, so no piece joins text around a removed area, and a piece that redaction
/// would still change, as written or case-folded, is dropped. Pieces are normalized and never blank.
pub fn pieces(text: &str, token: Option<&str>) -> Vec<String> {
    let (s, ranges) = piece_ranges(text, token);
    ranges.into_iter().map(|(a, b)| normalize(&s[a..b])).collect()
}

/// The sanitized text of a span and the byte ranges of it that are its pieces (see `pieces`, which normalizes them).
pub fn piece_ranges(text: &str, token: Option<&str>) -> (String, Vec<(usize, usize)>) {
    let s = sanitize::sanitize(text, true);
    let mut found = redact::find(&s, &opts(token));
    found.sort_by_key(|m| (m.start, std::cmp::Reverse(m.end)));
    let (mut out, mut at) = (Vec::new(), 0);
    for m in found.iter().map(|m| (m.start, m.end)).chain([(s.len(), s.len())]) {
        if m.0 > at {
            let piece = &s[at..m.0];
            let n = normalize(piece);
            if !n.is_empty() && !redacts(piece, token) && !redacts(&n, token) {
                out.push((at, m.0));
            }
        }
        at = at.max(m.1);
    }
    (s, out)
}

/// The digest of one input: its host and session and every typed span, redacted as written and then normalized, each with its length.
fn attest(b: &Bound, i: &Input, token: Option<&str>) -> String {
    let mut buf = b"membaton-attest-1".to_vec();
    let spans = i.spans.iter().map(|s| {
        let r = redact::redact(&sanitize::sanitize(&s.text, true), &opts(token));
        redact::redact(&normalize(&r), &opts(token))
    });
    for s in [b.host.as_str(), b.session.as_str()].into_iter().map(String::from).chain(spans) {
        buf.extend((s.len() as u64).to_le_bytes());
        buf.extend(s.as_bytes());
    }
    sha256_hex(&buf)
}

/// One key for the spellings of a Windows path that name the same file: the verbatim prefix and doubled or trailing separators dropped, `/` read as
/// `\\`, and every character folded to upper case by its simple mapping (so `É` and `é` agree, as on NTFS), never only ASCII.
pub fn path_key(p: &str) -> String {
    let p = p.strip_prefix(r"\\?\").unwrap_or(p);
    let mut out = String::with_capacity(p.len());
    let mut sep = false;
    for c in p.chars() {
        let c = if c == '/' { '\\' } else { c };
        if c == '\\' && std::mem::replace(&mut sep, true) {
            continue;
        }
        sep = c == '\\';
        let mut up = c.to_uppercase();
        out.push(match (up.next(), up.next()) {
            (Some(u), None) => u,
            _ => c,
        });
    }
    while out.len() > 3 && out.ends_with('\\') {
        out.pop();
    }
    out
}

/// Whether a session other than (`host`, `session`) stores `path` (by `path_key`) as its transcript. A database error is an error.
pub fn path_taken(conn: &rusqlite::Connection, host: &str, session: &str, path: &str) -> rusqlite::Result<bool> {
    let key = path_key(path);
    let mut st = conn.prepare_cached("SELECT transcript_path FROM session WHERE transcript_path IS NOT NULL AND NOT (host=?1 AND session_id=?2)")?;
    let mut rows = st.query(rusqlite::params![host, session])?;
    while let Some(r) = rows.next()? {
        if path_key(&r.get::<_, String>(0)?) == key {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The ephemeral candidate paths (U116): per session, the hook sequence of its latest registration and the one path that hook named while
/// its file did not exist (none when it named none, which supersedes the former). Memory only; one entry per session row.
#[derive(Default)]
pub struct Candidates(Mutex<Offers>);

type Offers = HashMap<(&'static str, String), (i64, Option<String>)>;

impl Candidates {
    fn map(&self) -> std::sync::MutexGuard<'_, Offers> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Records registration `seq`'s offer; a completion older than the one recorded is dropped.
    pub fn set(&self, host: &'static str, session: &str, seq: i64, path: Option<String>) {
        let mut m = self.map();
        if m.get(&(host, session.to_string())).is_none_or(|(s, _)| *s <= seq) {
            m.insert((host, session.to_string()), (seq, path));
        }
    }

    /// Drops a session's offer (U120: a session switched off offers no path to any quote check).
    pub fn forget(&self, host: &'static str, session: &str) {
        self.map().remove(&(host, session.to_string()));
    }

    /// The path registration `seq` offered, if it is still the latest recorded.
    pub fn get(&self, host: &'static str, session: &str, seq: i64) -> Option<String> {
        self.map().get(&(host, session.to_string())).filter(|(s, _)| *s == seq).and_then(|(_, p)| p.clone())
    }

    /// Whether registration `seq` is still the latest recorded and offered exactly `path`, and no other session offers it too.
    pub fn holds(&self, host: &'static str, session: &str, seq: i64, path: &str) -> bool {
        let m = self.map();
        let key = path_key(path);
        m.get(&(host, session.to_string())).is_some_and(|(s, p)| *s == seq && p.as_deref() == Some(path))
            && !m.iter().any(|((h, s), (_, p))| (*h != host || s != session) && p.as_deref().is_some_and(|p| path_key(p) == key))
    }

    /// Drops the entries of sessions `keep(host, session)` does not name, except any whose registration is newer than `cutoff`: a
    /// registration made after the live snapshot was taken (its `hook_seq` is above the counter read before the snapshot) keeps its offer.
    pub fn keep_upto(&self, cutoff: i64, keep: impl Fn(&str, &str) -> bool) {
        self.map().retain(|(h, s), (seq, _)| *seq > cutoff || keep(h, s));
    }

    pub fn len(&self) -> usize {
        self.map().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// The generation a candidate proof was read under, with the registry that can still confirm it.
#[derive(Clone)]
pub struct Cand {
    pub seq: i64,
    pub reg: Arc<Candidates>,
}

impl PartialEq for Cand {
    fn eq(&self, o: &Cand) -> bool {
        self.seq == o.seq && Arc::ptr_eq(&self.reg, &o.reg)
    }
}

impl Eq for Cand {}

impl std::fmt::Debug for Cand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Cand({})", self.seq)
    }
}

/// GetDriveTypeW's values of a local disk a transcript can be written to: removable (2), fixed (3) and RAM disk (6). Never unknown (0),
/// no root (1), remote (4) or optical (5, read-only media).
fn local_disk(t: u32) -> bool {
    matches!(t, 2 | 3 | 6)
}

/// A drive path (`X:\\…`) on a local disk: not a UNC name and not a network, optical, unknown or invalid drive.
fn local_drive(p: &str) -> bool {
    let b = p.as_bytes();
    if !(b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')) {
        return false;
    }
    let root: Vec<u16> = p[..3].encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated buffer
    local_disk(unsafe { GetDriveTypeW(root.as_ptr()) })
}

fn handle_info(f: &std::fs::File) -> Option<BY_HANDLE_FILE_INFORMATION> {
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid handle and a writable structure
    (unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } != 0).then_some(i)
}

fn identity(f: &std::fs::File) -> Option<(u32, u64)> {
    handle_info(f).map(|i| (i.dwVolumeSerialNumber, u64::from(i.nFileIndexHigh) << 32 | u64::from(i.nFileIndexLow)))
}

/// Every folder above a candidate file is a plain folder: no symbolic link, junction or other reparse point (the final path of the handle
/// is compared too, but each ancestor is looked at itself). `no_transcript`: a folder is not there; `unbound`: one is not plain.
fn plain_ancestors(p: &Path) -> Result<(), &'static str> {
    let mut chain: Vec<&Path> = p.ancestors().skip(1).filter(|a| !a.as_os_str().is_empty()).collect();
    chain.reverse();
    for a in chain {
        match std::fs::symlink_metadata(a) {
            Ok(m) if m.file_type().is_symlink() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !m.is_dir() => return Err("unbound"),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("no_transcript"),
            Err(_) => return Err("unreadable"),
        }
    }
    Ok(())
}

/// What the open handle of a candidate file is (U116), not what its name looked like: a disk file with no directory or reparse attribute and
/// one name only (no hard link), on a fixed drive, at exactly the path it was named by (no link, junction, short name or substituted drive
/// anywhere on the way).
fn plain_handle(f: &std::fs::File, spelled: &Path) -> Result<(), &'static str> {
    let info = handle_info(f).ok_or("unreadable")?;
    // SAFETY: a valid handle
    if unsafe { GetFileType(f.as_raw_handle()) } != FILE_TYPE_DISK || info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 || info.nNumberOfLinks != 1 {
        return Err("unbound");
    }
    let mut buf = vec![0u16; 32_768];
    // SAFETY: the buffer is as long as the length passed
    let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle(), buf.as_mut_ptr(), buf.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS) } as usize;
    if n == 0 || n >= buf.len() {
        return Err("unreadable");
    }
    let real = String::from_utf16(&buf[..n]).map_err(|_| "unbound")?;
    let real = real.strip_prefix(r"\\?\").unwrap_or(&real);
    let spelled = spelled.to_string_lossy().replace('/', "\\");
    if !local_drive(real) || path_key(real) != path_key(&spelled) {
        return Err("unbound");
    }
    Ok(())
}

/// Whether `path`, opened again without following a link, is the very file `f` holds (the volume and file index agree).
#[doc(hidden)]
pub fn same_file(f: &std::fs::File, path: &Path) -> bool {
    let Ok(g) = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path) else { return false };
    matches!((identity(f), identity(&g)), (Some(a), Some(b)) if a == b)
}

/// The range `from..to` of a session's transcript read for an excerpt of an earlier conversation (0017 P8d3), with its head.
pub struct Ranged {
    pub body: Vec<u8>,
    pub head: Head,
}

/// A plain local file with plain folders above it, opened without following a link and judged by its handle.
fn open_plain(path: &Path) -> Option<std::fs::File> {
    if !local_drive(path.to_str()?) || plain_ancestors(path).is_err() {
        return None;
    }
    let f = OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    plain_handle(&f, path).is_ok().then_some(f)
}

/// The head that proves the file is the session's own: Claude has none; a Codex rollout's first record, read within `HEADER_MAX` (never more of
/// the file), must be the session's own interactive `session_meta` that names no other session.
fn own_head(host: Host, f: &mut std::fs::File, session: &str) -> Option<Head> {
    if host == Host::Claude {
        return Some(Head::Missing);
    }
    f.seek(SeekFrom::Start(0)).ok()?;
    let mut line = Vec::new();
    io::BufReader::new((&mut *f).take(HEADER_MAX)).read_until(b'\n', &mut line).ok()?;
    if line.pop() != Some(b'\n') {
        return None;
    }
    match (codex_origin_of(&line, session), codex_head(Some(&line), session)) {
        (Origin::Own, h @ Head::Meta { origin: Some(_) }) => Some(h),
        _ => None,
    }
}

/// The head of the transcript at `path` as `own_head` proves it, for a write that wants to know the session's own file is there.
pub fn head_at(host: Host, path: &Path, session: &str) -> Option<Head> {
    own_head(host, &mut open_plain(path)?, session)
}

/// The bytes of `from..to` of `f`, which must start on a record boundary, end on one and match `sha`.
fn range_bytes(f: &mut std::fs::File, (from, to): (u64, u64), sha: &[u8; 32]) -> Option<Vec<u8>> {
    // one byte before the range proves it starts on a record boundary
    let lead = u64::from(from > 0);
    f.seek(SeekFrom::Start(from - lead)).ok()?;
    let mut buf = vec![0u8; (to - from + lead) as usize];
    f.read_exact(&mut buf).ok()?;
    let body = buf.split_off(lead as usize);
    ((lead == 0 || buf[0] == b'\n') && body.last() == Some(&b'\n') && crate::scope::sha256(&body) == *sha).then_some(body)
}

/// Reads the whole-record range `from..to` (at most one window) of the transcript at `path` for the bound `session`, with no database held.
/// The file is a plain local one; a Codex rollout must open with its own, interactive, uncopied `session_meta`. `between` runs after the read
/// and before the last look, which reads the head and the range once more on the same handle and wants the same bytes and the same head:
/// a file rewritten in place under the same name, size and identity is caught there, and a plain append is not a change.
pub fn read_range(host: Host, session: &str, path: &Path, (from, to): (u64, u64), sha: &[u8; 32], between: &dyn Fn(), alive: &dyn Fn() -> bool) -> Option<Ranged> {
    if to <= from || to - from > WINDOW || !alive() {
        return None;
    }
    let mut f = open_plain(path)?;
    if f.metadata().ok()?.len() < to || !alive() {
        return None;
    }
    let head = own_head(host, &mut f, session)?;
    if !alive() {
        return None;
    }
    let body = range_bytes(&mut f, (from, to), sha)?;
    between();
    // the time is looked at before each step that costs, and again before the result is used
    if !(alive() && plain_ancestors(path).is_ok() && plain_handle(&f, path).is_ok() && same_file(&f, path) && f.metadata().ok()?.len() >= to) {
        return None;
    }
    if own_head(host, &mut f, session)? != head || !alive() || range_bytes(&mut f, (from, to), sha)? != body {
        return None;
    }
    alive().then_some(Ranged { body, head })
}

/// Whether a record that is no typed input (an assistant's) is the bound session's own, by the bindings a typed input stands on (P8d3):
/// Claude's `sessionId` and no side chain or meta record; Codex's explicit `thread_id`, else `current` (the position is in the session's
/// own section of the file).
pub fn owns(host: Host, session: &str, r: &Value, current: bool) -> bool {
    match host {
        Host::Claude => ["isSidechain", "isMeta", "isCompactSummary", "isApiErrorMessage"].iter().all(|k| flag(r, k) == Some(false)) && r["sessionId"].as_str() == Some(session),
        Host::Codex => match r["payload"].get("thread_id") {
            None => current,
            Some(Value::String(id)) => id == session,
            Some(_) => false,
        },
    }
}

/// Checks `q` against the typed text of the transcript at `b.path`, with no database held. `max_input` is
/// `limits.standing_quote_text_max`. The newest strong match is preferred, else the newest match. A candidate path
/// (`b.cand`, U116) must also be a plain local file with only plain folders above it, a Codex one must open with its own session's
/// metadata record, and the file read must still be the one at the path afterwards.
pub fn verify(b: Bound, q: &str, max_input: usize, token: Option<&str>) -> Proof {
    // no database here to judge a lineage record with: a window that holds one gives no evidence
    verify_judged(b, q, max_input, token, &|_| State::Unsure)
}

/// `verify` where `judge` judges the sessions that the window's `derived-from` records of this session list (U218), called once with all of
/// them, with no database held by this reader: an excluded one gives no evidence (`unbound`; the caller's judgment also switches the session
/// off) and an unreadable marker gives none either (`unreadable`). A window without such a record never asks.
pub fn verify_judged(b: Bound, q: &str, max_input: usize, token: Option<&str>, judge: &dyn Fn(&[String]) -> State) -> Proof {
    let nq = match quote(q, token) {
        Ok(n) => n,
        Err(c) => return Proof::Failed(c),
    };
    let cand = b.cand.is_some();
    if cand && !local_drive(&b.path) {
        return Proof::Failed("unbound");
    }
    if cand && let Err(c) = plain_ancestors(Path::new(&b.path)) {
        return Proof::Failed(c);
    }
    // one handle for the first line and the tail, and a file that got shorter meanwhile is not the file the first line came from; a
    // candidate's is opened without following a final link and judged by what the handle is
    let opened = if cand { OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&b.path) } else { std::fs::File::open(Path::new(&b.path)) };
    let mut f = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Proof::Failed("no_transcript"),
        Err(_) => return Proof::Failed("unreadable"),
    };
    if cand && let Err(c) = plain_handle(&f, Path::new(&b.path)) {
        return Proof::Failed(c);
    }
    let before = f.metadata().map_or(0, |m| m.len());
    let head = match b.host {
        Host::Claude => Ok(Head::Missing),
        Host::Codex => first_line(&mut f).map(|l| codex_head(l.as_deref(), &b.session)),
    };
    let (Ok(head), Ok((base, text))) = (head, tail(&mut f)) else { return Proof::Failed("unreadable") };
    if f.metadata().map_or(0, |m| m.len()) < before || (cand && !(plain_ancestors(Path::new(&b.path)).is_ok() && plain_handle(&f, Path::new(&b.path)).is_ok() && same_file(&f, Path::new(&b.path)))) {
        return Proof::Failed("unreadable");
    }
    if head == Head::Foreign || (cand && b.host == Host::Codex && !matches!(head, Head::Meta { .. })) {
        return Proof::Failed("unbound");
    }
    let typed = scan(b.host, &b.session, head, &text, base);
    if !typed.lineage.0.is_empty() {
        match judge(&typed.lineage.0) {
            State::Normal => {}
            State::Off => return Proof::Failed("unbound"),
            State::Unsure => return Proof::Failed("unreadable"),
        }
    }
    if typed.known == 0 && typed.unknown > 0 {
        return Proof::Failed("format_unknown");
    }
    let (mut found, mut redacted): (Option<(bool, &Input)>, bool) = (None, false);
    for i in &typed.inputs {
        let mut hit = false;
        for s in &i.spans {
            if pieces(&s.text, token).iter().any(|p| p.contains(&nq)) {
                hit = true;
            } else if normalize(&s.text).contains(&nq) {
                // it reads there only through a secret or text redaction would change
                redacted = true;
            }
        }
        let strong = i.interactive && i.len <= max_input;
        if hit && (strong || found.is_none_or(|(s, _)| !s)) {
            found = Some((strong, i));
        }
    }
    match found {
        Some((strong, i)) => Proof::Verified(Verified { strong, attest: attest(&b, i, token), bound: b }),
        None if redacted => Proof::Failed("redacted"),
        None => Proof::Failed("not_found"),
    }
}
