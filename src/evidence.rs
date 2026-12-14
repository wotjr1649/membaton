//! Quote evidence (0017 spec 5.1, plan table A): what the user typed in a bound session, read from that session's own
//! transcript. A strict reader of complete lines that never uses a rendered summary: it returns the typed user input of
//! both hosts as spans in source order with disjoint offsets (one helper for the quote check here and for the summary
//! conflicts of P6), and checks one quote against them. Quote text, transcript fragments and digests never leave this module
//! except as the digest a verified result carries to the transaction that stores it.

use crate::redact::{self, Opts};
use crate::sanitize;
use crate::scope::{Host, sha256_hex};
use crate::search::bigram;
use crate::summarizer::transcript::{Line, WINDOW, parse_line};
use serde_json::Value;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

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
const CLAUDE_TYPES: [&str; 25] = [
    "user", "assistant", "system", "attachment", "progress", "summary", "file-history-snapshot", "queue-operation", "ai-title", "custom-title", "last-prompt",
    "permission-mode", "pr-link", "agent-name", "tag", "mode", "api-request-route", "api-request-shape", "api-request-blob", "api-request", "data-flow-records",
    "atis-latch", "tools-used", "cost-state", "repl-mode",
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
fn split_across(blocks: &[String]) -> bool {
    let joined = blocks.concat();
    let in_blocks = |pat: &str| blocks.iter().map(|b| b.matches(pat).count()).sum::<usize>();
    let cut_tag = HOST_TAGS.iter().any(|g| ["<", "</"].iter().any(|p| joined.matches(&format!("{p}{g}")).count() > in_blocks(&format!("{p}{g}"))));
    cut_tag || (joined.trim_start().starts_with(INTERRUPTED) && !blocks.iter().any(|b| b.trim_start().starts_with(INTERRUPTED)))
}

fn input(offset: u64, interactive: bool, blocks: &[String]) -> Input {
    let len = blocks.iter().map(|b| b.chars().count()).sum();
    let kinds: Vec<Block> = blocks.iter().map(|b| block(b)).collect();
    let mut spans = Vec::new();
    if !split_across(blocks) && !kinds.iter().any(|k| matches!(k, Block::Ambiguous)) {
        for (bi, (text, k)) in blocks.iter().zip(&kinds).enumerate() {
            if let Block::Typed(r) = k {
                spans.extend(r.iter().map(|&(start, end)| Span { offset, block: bi, start, end, text: text[start..end].to_string() }));
            }
        }
    }
    Input { offset, len, interactive, blocks: blocks.to_vec(), spans }
}

/// The text blocks of a Claude user message: a string, or an array of text blocks beside images and documents. Any other
/// block, or a malformed one, makes the whole record no evidence.
fn claude_blocks(content: &Value) -> Option<Vec<String>> {
    match content {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => {
            let mut out = Vec::new();
            for b in a {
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
fn codex_blocks(content: &Value) -> Option<Vec<String>> {
    match content {
        Value::String(s) => Some(vec![s.clone()]),
        Value::Array(a) => {
            let mut out = Vec::new();
            for e in a {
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
fn claude_input(r: &Value, session: &str, offset: u64) -> Option<Input> {
    let flags = ["isSidechain", "isMeta", "isCompactSummary", "isApiErrorMessage"].map(|k| flag(r, k));
    if flags.iter().any(|f| *f != Some(false)) || r["sessionId"].as_str() != Some(session) {
        return None;
    }
    if r.get("toolUseResult").is_some_and(|t| !t.is_null()) || r["message"]["role"].as_str() != Some("user") {
        return None;
    }
    let blocks = claude_blocks(&r["message"]["content"])?;
    Some(input(offset, r["entrypoint"].as_str() == Some("cli"), &blocks))
}

fn origin(p: &Value) -> Option<&'static str> {
    p["originator"].as_str().and_then(|o| CODEX_INTERACTIVE.iter().find(|i| **i == o).copied())
}

/// The head of a Codex rollout from its first complete line.
pub fn codex_head(first: Option<&[u8]>, session: &str) -> Head {
    let Some(Line { value: r, ambiguous, boundary }) = first.and_then(|l| std::str::from_utf8(l).ok()).and_then(|l| parse_line(l).ok()) else { return Head::Missing };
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
    let mut out = Typed::default();
    // a window that starts inside the file cannot tell whose history it begins in: no Codex input counts until the session's own
    // record shows in the window (never copied history of another session across the window's edge)
    let (mut at, mut current, mut conflict) = (base, host == Host::Claude || base == 0, false);
    for line in text.split_inclusive(|&b| b == b'\n') {
        let offset = at;
        at += line.len() as u64;
        let parsed = std::str::from_utf8(line).ok().and_then(|s| parse_line(s).ok()).filter(|l| l.value.is_object());
        let Some(Line { value: r, ambiguous, boundary }) = parsed else {
            out.unknown += 1;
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
                    out.inputs.extend(claude_input(&r, session, offset));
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
                    if mine && let Some(blocks) = codex_blocks(&p["item"]["content"]) {
                        out.inputs.push(input(offset, matches!(head, Head::Meta { origin: Some(_) }), &blocks));
                    }
                }
            }
        }
    }
    if conflict {
        out.inputs.iter_mut().for_each(|i| i.interactive = false);
    }
    out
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

/// Checks `q` against the typed text of the transcript at `b.path`, with no database held. `max_input` is
/// `limits.standing_quote_text_max`. The newest strong match is preferred, else the newest match.
pub fn verify(b: Bound, q: &str, max_input: usize, token: Option<&str>) -> Proof {
    let nq = match quote(q, token) {
        Ok(n) => n,
        Err(c) => return Proof::Failed(c),
    };
    // one handle for the first line and the tail, and a file that got shorter meanwhile is not the file the first line came from
    let mut f = match std::fs::File::open(Path::new(&b.path)) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Proof::Failed("no_transcript"),
        Err(_) => return Proof::Failed("unreadable"),
    };
    let before = f.metadata().map_or(0, |m| m.len());
    let head = match b.host {
        Host::Claude => Ok(Head::Missing),
        Host::Codex => first_line(&mut f).map(|l| codex_head(l.as_deref(), &b.session)),
    };
    let (Ok(head), Ok((base, text))) = (head, tail(&mut f)) else { return Proof::Failed("unreadable") };
    if f.metadata().map_or(0, |m| m.len()) < before {
        return Proof::Failed("unreadable");
    }
    if head == Head::Foreign {
        return Proof::Failed("unbound");
    }
    let typed = scan(b.host, &b.session, head, &text, base);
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
