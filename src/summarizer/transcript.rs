//! Transcript input (spec section 16 "Input"): the window a run reads, the record parsers of both hosts
//! (0001 evidence, S1c), the last turn record, and the item and total limits.

use crate::scope::Host;
use serde_json::Value;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// A run reads at most this much from `summary_offset`.
pub const WINDOW: u64 = 8 * 1024 * 1024;
/// The session part's limit, and the size trigger.
pub const SESSION_PART_MAX: usize = 24_000;
/// No known record in more new content than this logs `format_unknown`.
pub const UNKNOWN_FORMAT_BYTES: usize = 64 * 1024;
const TEXT_MAX: usize = 2000;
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
    Lines { start: u64, end: u64, text: Vec<u8>, cut: bool, tail: bool },
    /// 8 MB without an LF: the line up to the next LF, ending at `end`, is left out.
    Skip { end: u64, cut: bool },
    /// No complete line after the offset (and no later LF): nothing moves. `tail` when bytes without an LF,
    /// within 8 MB, follow the offset.
    Nothing { tail: bool },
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
        return Ok(Window::Lines { start, end, text, cut: more, tail: !more && end < len });
    }
    if !more {
        return Ok(Window::Nothing { tail: n > 0 });
    }
    // the over-long line: skip to the next LF, if the file has one yet
    let mut pos = start + n;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let got = f.read(&mut buf)?;
        if got == 0 {
            return Ok(Window::Nothing { tail: false });
        }
        if let Some(i) = buf[..got].iter().position(|&b| b == b'\n') {
            let end = pos + i as u64 + 1;
            return Ok(Window::Skip { end, cut: end < len });
        }
        pos += got as u64;
    }
}

/// The session part found in some transcript lines, each string already cleaned (sanitized, redacted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Part {
    /// `User: …`, `Assistant: …`, `Tool: …` and `Tool failed: …` lines in transcript order, each within its limit.
    pub items: Vec<String>,
    /// Modified files, without duplicates, at most 50.
    pub files: Vec<String>,
    /// At least one record of a type this host is known to write.
    pub known: bool,
}

/// An item over its limit keeps its first 60% and last 30% around the marker.
pub fn limit_item(s: &str, max: usize) -> String {
    keep(s, max, max * 6 / 10, max * 3 / 10)
}

/// A session part over 24,000 characters keeps its first 30% and last 60%.
pub fn limit_total(s: &str) -> String {
    keep(s, SESSION_PART_MAX, SESSION_PART_MAX * 3 / 10, SESSION_PART_MAX * 6 / 10)
}

fn keep(s: &str, max: usize, head: usize, tail: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let first: String = s.chars().take(head).collect();
    let last: String = s.chars().skip(n - tail).collect();
    format!("{first}[… {} characters left out …]{last}", n - head - tail)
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

/// The session part as sent: over 24,000 characters it keeps its first 30% and last 60%.
pub fn render(p: &Part) -> String {
    limit_total(&joined(p))
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|b| b.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"),
        _ => String::new(),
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
    part: Part,
    clean: &'a dyn Fn(&str) -> String,
}

impl Builder<'_> {
    /// A User or Assistant text: well-formed embedded data blocks are removed first.
    fn text(&mut self, label: &str, s: &str) {
        self.item(label, &without_blocks(s), TEXT_MAX);
    }
    fn item(&mut self, label: &str, s: &str, max: usize) {
        let c = (self.clean)(s);
        if !c.trim().is_empty() {
            self.part.items.push(format!("{label}: {}", limit_item(c.trim(), max)));
        }
    }
    /// Failed results keep their first 300 characters.
    fn failed(&mut self, s: &str) {
        let c = (self.clean)(s);
        let n = c.chars().count();
        let first: String = c.chars().take(FAILED_MAX).collect();
        let tail = if n > FAILED_MAX { format!("[… {} characters left out …]", n - FAILED_MAX) } else { String::new() };
        self.part.items.push(format!("Tool failed: {}{tail}", first.trim_end()));
    }
    fn file(&mut self, p: &str) {
        let c = (self.clean)(p);
        if !c.is_empty() && self.part.files.len() < FILES_MAX && !self.part.files.contains(&c) {
            self.part.files.push(c);
        }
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
fn without_blocks(s: &str) -> String {
    const OPEN: &str = "<membaton-data nonce=";
    let (mut out, mut rest) = (String::new(), s);
    while let Some(i) = rest.find(OPEN) {
        let after = &rest[i + OPEN.len()..];
        let span = after
            .get(..16)
            .filter(|n| n.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && after[16..].starts_with('>'))
            .and_then(|n| {
                let close = format!("</membaton-data nonce={n}>");
                after.find(&close).map(|j| j + close.len())
            });
        match span {
            Some(len) => {
                out.push_str(&rest[..i]);
                rest = &after[len..];
            }
            None => {
                out.push_str(&rest[..i + OPEN.len()]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn claude_record(b: &mut Builder, r: &Value) {
    let t = r["type"].as_str().unwrap_or("");
    if matches!(t, "user" | "assistant" | "system" | "attachment") {
        b.part.known = true;
    }
    if flag(r, "isSidechain") {
        return;
    }
    let content = &r["message"]["content"];
    match t {
        "user" if !flag(r, "isMeta") && !flag(r, "isCompactSummary") => {
            let user = |b: &mut Builder, s: &str| match host_record(s) {
                Rec::Typed => b.text("User", s),
                Rec::Left => {}
                Rec::Tool(l) => b.item("Tool", &without_blocks(&l), TOOL_MAX),
            };
            if let Some(s) = content.as_str() {
                user(b, s);
            }
            for blk in content.as_array().into_iter().flatten() {
                match blk["type"].as_str() {
                    Some("text") => user(b, blk["text"].as_str().unwrap_or("")),
                    Some("tool_result") if flag(blk, "is_error") => b.failed(&text_of(&blk["content"])),
                    _ => {}
                }
            }
            let tur = &r["toolUseResult"];
            if tur.get("structuredPatch").is_some()
                && let Some(p) = tur["filePath"].as_str()
            {
                b.file(p);
            }
        }
        "assistant" if !flag(r, "isApiErrorMessage") => {
            if let Some(s) = content.as_str() {
                b.text("Assistant", s);
            }
            for blk in content.as_array().into_iter().flatten() {
                match blk["type"].as_str() {
                    Some("text") => b.text("Assistant", blk["text"].as_str().unwrap_or("")),
                    Some("tool_use") => b.item("Tool", &tool_line(blk["name"].as_str().unwrap_or("?"), &blk["input"]), TOOL_MAX),
                    _ => {} // thinking, images
                }
            }
        }
        _ => {} // system, attachments (hook output, MemBaton's injection), bookkeeping
    }
}

fn codex_record(b: &mut Builder, r: &Value) {
    let t = r["type"].as_str().unwrap_or("");
    if matches!(t, "event_msg" | "response_item" | "session_meta" | "turn_context" | "compacted") {
        b.part.known = true;
    }
    // response_item records (the environment and AGENTS.md preambles among them) are left out
    if t != "event_msg" || r["payload"]["type"] != "item_completed" {
        return;
    }
    let it = &r["payload"]["item"];
    match it["type"].as_str().unwrap_or("") {
        "UserMessage" => b.text("User", &text_of(&it["content"])),
        "AgentMessage" => b.text("Assistant", &text_of(&it["content"])),
        "CommandExecution" => {
            b.item("Tool", &tool_line("shell", it), TOOL_MAX);
            let code = it["exit_code"].as_i64();
            if code.is_some_and(|c| c != 0) || (code.is_none() && it["status"] == "failed") {
                b.failed(it["aggregated_output"].as_str().unwrap_or(""));
            }
        }
        "FileChange" => {
            let paths: Vec<String> = match &it["changes"] {
                Value::Object(m) => m.keys().cloned().collect(),
                Value::Array(a) => a.iter().filter_map(|c| c["path"].as_str().map(String::from)).collect(),
                _ => vec![],
            };
            b.item("Tool", &format!("patch: {}", paths.join(", ")), TOOL_MAX);
            paths.iter().for_each(|p| b.file(p));
        }
        "McpToolCall" => {
            let name = format!("{}.{}", it["server"].as_str().unwrap_or("?"), it["tool"].as_str().unwrap_or("?"));
            b.item("Tool", &tool_line(&name, &it["arguments"]), TOOL_MAX);
            if it["result"]["isError"].as_bool() == Some(true) {
                b.failed(&text_of(&it["result"]["content"]));
            }
        }
        _ => {} // Reasoning, HookPrompt, SubAgentActivity, ImageView and the rest
    }
}

/// The session part of complete transcript lines; unknown records and unparsable lines are skipped.
pub fn parse(host: Host, text: &str, clean: &dyn Fn(&str) -> String) -> Part {
    let mut b = Builder { part: Part::default(), clean };
    for line in text.lines() {
        let Ok(r) = serde_json::from_str::<Value>(line) else { continue };
        match host {
            Host::Claude => claude_record(&mut b, &r),
            Host::Codex => codex_record(&mut b, &r),
        }
    }
    b.part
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
