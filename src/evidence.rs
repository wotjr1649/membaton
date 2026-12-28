//! Quote evidence (0017 spec 5.1, plan table A): what the user typed or chose in a bound session, read from that session's own
//! transcript. A strict reader of complete lines that never uses a rendered summary: it returns the user's inputs of
//! both hosts as spans in source order, and checks one quote against them. Quote text, transcript fragments and digests never leave this module
//! except as the digest a verified result carries to the transaction that stores it.

use crate::redact::{self, Opts};
use crate::sanitize;
use crate::scope::{Host, sha256_hex};
use crate::search::bigram;
use crate::exclusion::State;
use crate::summarizer::transcript::{Ids, Line, WINDOW, block_free, cut_marker, data_blocks, lineage_record, parse_line, parse_line_within};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::{self, BufRead, Read, Seek, SeekFrom};
use std::ops::Range;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED, FILE_TYPE_DISK, GetDriveTypeW,
    GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW, VOLUME_NAME_DOS,
};

/// Of a longer transcript only the last `REACH` bytes are read; a line over `WINDOW` gives nothing.
const REACH: u64 = 256 * 1024 * 1024;

/// A quote is 8 to 300 Unicode scalars after normalization.
pub const QUOTE_MIN: usize = 8;
pub const QUOTE_MAX: usize = 300;

/// The fixed failure codes (spec 5.1): nothing else is ever logged or answered about a failed check.
pub const CODES: [&str; 9] = ["unbound", "no_transcript", "unreadable", "format_unknown", "too_short", "too_long", "redacted", "not_found", "weak_source"];

/// The originators of an interactive Codex session; any other (or none) is a weak source.
const CODEX_INTERACTIVE: [&str; 2] = ["codex-tui", "Codex Desktop"];
/// Tags of the host and of MemBaton's own injection: a block that holds one (a closed injected block aside) is no evidence,
/// even when it is incomplete. The third line is what an editor or a browser has open or selected, the fourth what another session, an agent or a
/// channel wrote, the last those of Codex, an answer beside the question that the agent worded among them.
pub const HOST_TAGS: [&str; 31] = [
    "system-reminder", "command-name", "command-message", "command-args", "local-command-stdout", "local-command-stderr", "local-command-caveat",
    "bash-input", "bash-stdout", "bash-stderr", "bash-exit-code", "task-notification", "user-prompt-submit-hook", "membaton-data",
    "ide_opened_file", "ide_selection", "terminal", "browser", "browser_instruction",
    "cross-session-message", "teammate-message", "agent-message", "coordinator-task", "channel", "wake", "relay", "system-note",
    "send_user_message_question_reply", "codex_delegation", "subagent_notification", "agent_message_board_notification",
];
/// What Codex sets before the user's words: the editor's open files and selected text under the first heading, then the second one.
const CODEX_CONTEXT: &str = "# Context from my IDE setup:";
const CODEX_REQUEST: &str = "## My request for Codex:";
/// Tags of the list whose text the capture of a prompt keeps (0065 spec 1.3): two hold words of the user, a channel can, the plain words stand in
/// a feed or a config too, and an injected block has its own rule.
const KEPT_TAGS: [&str; 8] = ["send_user_message_question_reply", "command-args", "channel", "terminal", "browser", "wake", "relay", "membaton-data"];
const INTERRUPTED: &str = "[Request interrupted by user";
const CLAUDE_TYPES: [&str; 30] = [
    "user", "assistant", "system", "attachment", "progress", "summary", "file-history-snapshot", "queue-operation", "ai-title", "custom-title", "last-prompt",
    "permission-mode", "pr-link", "agent-name", "tag", "mode", "api-request-route", "api-request-shape", "api-request-blob", "api-request", "data-flow-records",
    "atis-latch", "tools-used", "cost-state", "repl-mode", "derived-from", "call-started", "file-history-delta", "session-owner", "data-flow-incomplete",
];
const CODEX_TYPES: [&str; 7] = ["event_msg", "response_item", "session_meta", "turn_context", "compacted", "world_state", "token_usage_record"];
const TEXT_TYPES: [&str; 4] = ["text", "Text", "input_text", "output_text"];
const NON_TEXT_TYPES: [&str; 7] = ["image", "localImage", "input_image", "output_image", "skill", "mention", "document"];

/// One contiguous piece of the text of an input: no injected block, host record or tag inside. `start..end` are byte offsets in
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

/// One user input (a message, or one answer to the question tool): the scalars of all its text blocks before any cleaning, whether
/// its origin is an interactive one, whether it is a chosen answer, and its typed spans in order. A span never joins text around a
/// removed block, record or line.
#[derive(Clone, PartialEq, Eq)]
pub struct Input {
    pub offset: u64,
    pub len: usize,
    pub interactive: bool,
    /// An answer that may be an option offered (U247): a quote of it is verified, but it is no typed text and never strong.
    pub chosen: bool,
    /// The raw text of every text block of the record in order, those left out of the spans included (a host record, an interruption
    /// notice): the source the byte offsets of the spans refer to. Never printed.
    pub blocks: Vec<String>,
    pub spans: Vec<Span>,
}

/// Debug output never carries the typed text.
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Input {{ offset: {}, len: {}, interactive: {}, chosen: {}, blocks: {}, spans: {:?} }}", self.offset, self.len, self.interactive, self.chosen, self.blocks.len(), self.spans)
    }
}

/// What a run of complete lines holds: the user's inputs in file order, and how many lines were recognized or not.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Typed {
    pub inputs: Vec<Input>,
    pub known: usize,
    pub unknown: usize,
    /// The ids the lineage records give to judge (U248), each once in file order: judged by the caller, never shown.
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

/// Where `t` holds `tag` (`<name` or `</name`) with the whole name: a user can type `<channel-list>`.
fn whole_tags<'a>(t: &'a str, tag: &'a str) -> impl Iterator<Item = usize> + 'a {
    t.match_indices(tag).map(|(i, _)| i).filter(move |i| t[i + tag.len()..].chars().next().is_none_or(|c| c == '>' || c == '/' || c.is_whitespace()))
}

fn marked(t: &str) -> bool {
    HOST_TAGS.iter().any(|g| whole_tags(t, &format!("<{g}")).chain(whole_tags(t, &format!("</{g}"))).next().is_some())
}

fn marked_membaton(t: &str) -> bool {
    t.contains("<membaton-data") || t.contains("</membaton-data")
}

/// The tag Claude Code writes around a longer paste.
const PASTE: &str = "pasted_content";

fn marked_paste(t: &str) -> bool {
    t.contains("<pasted_content") || t.contains("</pasted_content")
}

/// The start of a wrapper's opening tag, up to the id.
const PASTE_OPEN: &str = "<pasted_content id=\"";

/// The start of its closing tag, up to the id.
const PASTE_CLOSE: &str = "</pasted_content id=\"";

/// The id and the length of the well-formed tag that `s` starts with; `lead` is `PASTE_OPEN` or `PASTE_CLOSE`.
fn paste_tag<'a>(s: &'a str, lead: &str) -> Option<(&'a str, usize)> {
    let rest = s.strip_prefix(lead)?;
    let id = &rest[..rest.find('"')?];
    (!id.is_empty() && !id.contains(['<', '>', '\r', '\n']) && rest[id.len()..].starts_with("\">")).then(|| (id, lead.len() + id.len() + 2))
}

/// The well-formed opening and closing tags in `s` whose id can be a wrapper's, 1 to 16 ASCII letters, digits, `-` or `_`: the bytes of
/// each and its id.
pub(crate) fn paste_tags(s: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    s.match_indices('<').filter_map(|(i, _)| {
        let (id, len) = paste_tag(&s[i..], PASTE_OPEN).or_else(|| paste_tag(&s[i..], PASTE_CLOSE))?;
        (id.len() <= 16 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then_some((i..i + len, id))
    })
}

/// The bytes of a well-formed pasted wrapper that `s` starts with: `<pasted_content id="X">`, anything, and the first closing tag with the same
/// id. None when there is none. That the id opens nowhere else in the input is `input`'s check.
fn pasted(s: &str) -> Option<usize> {
    let (id, _) = paste_tag(s, PASTE_OPEN)?;
    let close = format!("{PASTE_CLOSE}{id}\">");
    Some(s.find(&close)? + close.len())
}

// ---- a captured prompt as the summarizer reads it (0044 spec 1.4) ----

/// A stored prompt as the entries of a summarizer input, each with its label and its further lines indented, and the byte ranges of `text`
/// that are the user's typed words: its preserved `spans` outside pasted blocks, the only ground of a quote. `spans` is None for a question
/// tool's row, the only kind without them.
pub(crate) fn entries(text: &str, spans: Option<&[(usize, usize)]>) -> (Vec<String>, Vec<(usize, usize)>) {
    // a typed prompt that holds the marker's words at that place holds them in a preserved span
    let cut = cut_marker(text).filter(|c| spans.is_none_or(|s| s.iter().all(|&(a, b)| b <= c.start || a >= c.end)));
    let Some(spans) = spans else {
        return (asked(text, cut).unwrap_or_else(|| vec![entry("User", text)]), Vec::new());
    };
    // the two sides of a cut are looked at apart: (from, to, ends at the cut, begins at it)
    let sides = match &cut {
        Some(c) => vec![(0, c.start, true, false), (c.end, text.len(), false, true)],
        None => vec![(0, text.len(), false, false)],
    };
    let (mut user, mut shown, mut outside, mut at) = (String::new(), Vec::new(), Vec::new(), 0);
    for (from, to, to_cut, from_cut) in sides {
        for (block, body) in blocks(&text[from..to], to_cut, from_cut) {
            let n = shown.len() + 1;
            outside.push(at..from + block.start);
            user.push_str(&text[at..from + block.start]);
            user.push_str(&format!("[pasted {n}]"));
            shown.push(entry(&format!("Pasted {n}"), text[from + body.start..from + body.end].trim()));
            at = from + block.end;
        }
    }
    outside.push(at..text.len());
    user.push_str(&text[at..]);
    shown.insert(0, entry("User", &user));
    let typed = spans.iter().flat_map(|&(a, b)| outside.iter().map(move |r| (a.max(r.start), b.min(r.end))).filter(|(x, y)| x < y)).collect();
    (shown, typed)
}

fn entry(label: &str, text: &str) -> String {
    format!("{label}: {}", sanitize::indent(text))
}

/// The pasted blocks of one side of a prompt, in order: the bytes each takes and the bytes of its text. A block runs from its opening tag to
/// the last closing tag of its id before that id opens again; a tag alone is typed text. `to_cut`: the side ends at the capture's cut, and
/// an opening that nothing closes runs there. `from_cut`: it begins there, and a closing tag that nothing opens, standing in no whole block
/// of the side, ends a block begun there.
fn blocks(side: &str, to_cut: bool, from_cut: bool) -> Vec<(Range<usize>, Range<usize>)> {
    let opening = |id: &str| format!("{PASTE_OPEN}{id}\">");
    let mut out = Vec::new();
    let mut at = 0;
    if from_cut {
        let whole = blocks(side, false, false);
        let lone = side.match_indices(PASTE_CLOSE).filter_map(|(i, _)| {
            let (id, len) = paste_tag(&side[i..], PASTE_CLOSE)?;
            (!side[..i].contains(&opening(id)) && !whole.iter().any(|(b, _)| b.contains(&i))).then_some((i, i + len))
        });
        if let Some((start, end)) = lone.last() {
            out.push((0..end, 0..start));
            at = end;
        }
    }
    while let Some(i) = side[at..].find(PASTE_OPEN).map(|i| at + i) {
        let Some((id, len)) = paste_tag(&side[i..], PASTE_OPEN) else {
            at = i + PASTE_OPEN.len();
            continue;
        };
        let body = i + len;
        let until = side[body..].find(&opening(id)).map_or(side.len(), |p| body + p);
        let close = format!("{PASTE_CLOSE}{id}\">");
        at = match side[body..until].rfind(&close) {
            Some(p) => {
                out.push((i..body + p + close.len(), body..body + p));
                body + p + close.len()
            }
            None if to_cut => {
                out.push((i..side.len(), body..side.len()));
                side.len()
            }
            None => body,
        };
    }
    out
}

/// The straight, curly, low and full-width double quotation marks.
const DOUBLE_QUOTES: [char; 6] = ['"', '\u{201c}', '\u{201d}', '\u{201e}', '\u{201f}', '\u{ff02}'];

/// The entries of a question tool's row: per line of [hookcli](crate::hookcli::answer_text) who said it, the agent's in quotation marks. In a
/// row the capture cut, what follows the cut up to the next labelled line is the agent's and is left out, its marker behind the closing mark. None for another form, such as a row captured before each
/// part was one line, which is shown as typed: outside a cut, lines that are not groups of a question, one answer and at most one option.
fn asked(text: &str, cut: Option<Range<usize>>) -> Option<Vec<String>> {
    const FORM: [(&str, &str); 3] = [("Question: ", "Agent asks"), ("Answer: ", "User"), ("Option: ", "Choice means")];
    // which part a line is, as an index of `FORM`, and its entry
    let shown = |line: &str| {
        FORM.iter().enumerate().find_map(|(part, (lead, label))| {
            let text = line.strip_prefix(lead)?;
            // the agent's words stand in quotation marks, or a question that holds words like an answer reads as the answer
            Some((part, if part == 1 { entry(label, text) } else { entry(label, &format!("\"{}\"", text.replace(DOUBLE_QUOTES, "'"))) }))
        })
    };
    // a question, then its answer, then an option or the next question
    let follows = |last: usize, part: usize| matches!((last, part), (0, 1) | (1, 0 | 2) | (2, 0));
    if !text.starts_with(FORM[0].0) {
        return None;
    }
    let (head, tail) = match &cut {
        Some(c) => (&text[..c.start], text[c.end..].split_once('\n').map(|x| x.1)),
        None => (text, None),
    };
    let (mut out, mut last) = (Vec::new(), None);
    let mut lines = head.split('\n').peekable();
    while let Some(line) = lines.next() {
        match shown(line) {
            Some((part, e)) if last.map_or(part == 0, |l| follows(l, part)) => {
                out.push(e);
                last = Some(part);
            }
            // the cut went through this line's label
            None if cut.is_some() && lines.peek().is_none() => {}
            _ => return None,
        }
    }
    if let Some(c) = &cut {
        out.last_mut()?.push_str(&text[c.clone()]);
        // the end part may begin inside a group
        last = None;
    }
    for line in tail.into_iter().flat_map(|t| t.split('\n')) {
        let (part, e) = shown(line).filter(|&(part, _)| last.is_none_or(|l| follows(l, part)))?;
        out.push(e);
        last = Some(part);
    }
    // a row ends with a whole group
    (cut.is_some() && tail.is_none() || last != Some(0)).then_some(out)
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
        let (o, c): (Vec<_>, Vec<_>) = (whole_tags(t, &open).collect(), whole_tags(t, &close).collect());
        o.len() == c.len() && o.len() <= 1 && o.first() <= c.first()
    })
}

fn block(s: &str) -> Block {
    const OPEN: &str = "<membaton-data nonce=";
    if s.trim_start().starts_with(INTERRUPTED) {
        // a notice is a whole record, but a tag after its prefix may be an unclosed wrapper over the sibling blocks
        return if marked(s) || marked_paste(s) { Block::Ambiguous } else { Block::Left };
    }
    let (mut cut, mut from, mut at) = (Vec::new(), 0, 0);
    // removed spans, the earliest first: an injected block, or a paste; what stands inside one is not looked at again
    let next = |pat: &str, at: usize| s[at..].find(pat).map(|i| at + i);
    let (mut block, mut paste) = (next(OPEN, 0), next("<pasted_content", 0));
    loop {
        // one found behind `at` stood inside a removed span: only then is the rest searched for that kind again, so the loop stays linear
        if block.is_some_and(|i| i < at) {
            block = next(OPEN, at);
        }
        if paste.is_some_and(|i| i < at) {
            paste = next("<pasted_content", at);
        }
        if let Some(i) = paste.filter(|&p| block.is_none_or(|b| p < b)) {
            let Some(len) = pasted(&s[i..]) else { return Block::Ambiguous };
            cut.push((from, i));
            (from, at) = (i + len, i + len);
            continue;
        }
        let Some(i) = block else { break };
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
        // a paste's tag outside a well-formed wrapper: a stray close
        if marked_paste(t) {
            return Block::Ambiguous;
        }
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
    for g in HOST_TAGS.into_iter().chain([PASTE]) {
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
    let mut pastes = HashSet::new();
    for b in &blocks {
        if !alive() {
            return None;
        }
        len += b.chars().count();
        bytes += b.len();
        let k = block(b);
        // an id that opens twice in one input: a paste that holds its own close and reopen would leave the text between them looking typed
        ambiguous |= matches!(k, Block::Ambiguous)
            || b.match_indices(PASTE_OPEN).any(|(i, _)| {
                let id = &b[i + PASTE_OPEN.len()..];
                !pastes.insert(&id[..id.find('"').unwrap_or(id.len())])
            });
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
    Some(Input { offset, len, interactive, chosen: false, blocks, spans })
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
        Value::String(s) => Some(vec![codex_request(s).to_string()]),
        Value::Array(a) => {
            let mut out = Vec::new();
            for e in a {
                if !alive() {
                    return None;
                }
                let o = e.as_object()?;
                let t = o.get("type")?.as_str()?;
                match (o.get("text"), TEXT_TYPES.contains(&t), NON_TEXT_TYPES.contains(&t)) {
                    (Some(Value::String(s)), true, _) => out.push(codex_request(s).to_string()),
                    (None, _, true) => {}
                    _ => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// The user's own words of a Codex message: what follows the last heading of the request, since a selected text can hold that heading too. A context
/// without it leaves nothing.
fn codex_request(s: &str) -> &str {
    match s.rfind(CODEX_REQUEST) {
        Some(i) => &s[i + CODEX_REQUEST.len()..],
        None if s.trim_start().starts_with(CODEX_CONTEXT) => "",
        None => s,
    }
}

/// Where the request of a prompt that begins with Codex's context starts: behind the first heading at the start of a line. The capture asks this and
/// not [codex_request], since a word it drops is lost: a prompt that only speaks of the heading keeps its text.
fn request_start(host: Host, s: &str) -> Option<usize> {
    let from = s.len() - s.trim_start().len();
    if host != Host::Codex || !s[from..].starts_with(CODEX_CONTEXT) {
        return None;
    }
    s[from..].match_indices(CODEX_REQUEST).map(|(i, _)| from + i).find(|&i| s[..i].ends_with('\n')).map(|i| i + CODEX_REQUEST.len())
}

/// The text whose first line can be a control of the user (0065 spec 1.7): behind Codex's context the request, on the heading's line or the next.
pub fn control_text(host: Host, s: &str) -> &str {
    let Some(from) = request_start(host, s) else { return s };
    match s[from..].split_once('\n') {
        Some((line, next)) if line.trim().is_empty() => next,
        _ => &s[from..],
    }
}

/// The byte ranges of a main prompt that the capture keeps, in order (0065 spec 1): without Codex's context, injected blocks and envelopes.
pub fn own_ranges(host: Host, s: &str) -> Vec<(usize, usize)> {
    let from = request_start(host, s).unwrap_or(0);
    let own = &s[from..];
    let cut = envelopes(own);
    let mut out = Vec::new();
    for (mut a, b) in block_free(own) {
        for &(x, y) in &cut[cut.partition_point(|c| c.1 <= a)..] {
            if x >= b {
                break;
            }
            if a < x {
                out.push((from + a, from + x));
            }
            a = y;
        }
        if a < b {
            out.push((from + a, from + b));
        }
    }
    out
}

/// The envelopes that go from a prompt: pairs of one tag, the opening one at the start of a line and the closing one at the end of one. A name with a
/// tag that stands otherwise, or in a pair of its own name, stays whole, and so do two names whose pairs cross: what lies between can be the user's.
/// Tags in an injected block, a paste or an envelope already found are not looked at.
fn envelopes(s: &str) -> Vec<(usize, usize)> {
    if !s.contains("</") {
        return Vec::new();
    }
    let mut left: Vec<Vec<(usize, bool)>> = HOST_TAGS
        .iter()
        .filter(|g| !KEPT_TAGS.contains(g))
        .map(|g| {
            let mut tags: Vec<_> = whole_tags(s, &format!("<{g}")).map(|i| (i, true)).chain(whole_tags(s, &format!("</{g}")).map(|i| (i, false))).collect();
            tags.sort_unstable();
            tags
        })
        .collect();
    let mut hidden = merged(data_blocks(s).into_iter().chain(wrappers(s)).collect());
    let mut out = Vec::new();
    loop {
        for tags in &mut left {
            tags.retain(|&(i, _)| hidden.get(hidden.partition_point(|h| h.1 <= i)).is_none_or(|h| h.0 > i));
        }
        let found: Vec<Vec<(usize, usize)>> = left.iter().map(|tags| pairs(s, tags).unwrap_or_default()).collect();
        let mut all: Vec<(usize, usize, usize)> = found.iter().enumerate().flat_map(|(n, p)| p.iter().map(move |&(a, b)| (a, b, n))).collect();
        all.sort_unstable();
        // the pairs that are open where the next begins: one of a name at most
        let (mut open, mut crossed) = (Vec::<(usize, usize)>::new(), HashSet::new());
        for &(a, b, n) in &all {
            open.retain(|o| o.0 > a);
            for o in open.iter().filter(|o| o.0 < b) {
                crossed.extend([n, o.1]);
            }
            open.push((b, n));
        }
        all.retain(|p| !crossed.contains(&p.2));
        if all.is_empty() {
            return merged(out);
        }
        out.extend(all.iter().map(|&(a, b, _)| (a, b)));
        hidden = merged(hidden.into_iter().chain(out.iter().copied()).collect());
    }
}

/// The tags of one name as pairs that stand on lines of their own; None when one does not.
fn pairs(s: &str, tags: &[(usize, bool)]) -> Option<Vec<(usize, usize)>> {
    let blank = [' ', '\t'];
    // a tag ends on its own line and before any other tag begins: a later `>` can be the user's
    let end = |n: usize| {
        let (at, rest) = (tags[n].0, &s[tags[n].0 + 1..]);
        rest.find(['<', '>', '\n']).filter(|&e| rest.as_bytes()[e] == b'>').map(|e| at + e + 2)
    };
    let pair = |n: usize| {
        let (&(a, true), &(_, false)) = (tags.get(n)?, tags.get(n + 1)?) else { return None };
        let (inside, b) = (end(n)?, end(n + 1)?);
        let (before, after) = (s[..a].trim_end_matches(blank), s[b..].trim_start_matches(blank));
        let lines = (before.is_empty() || before.ends_with('\n')) && (after.is_empty() || after.starts_with('\n') || after.starts_with("\r\n"));
        (lines && !s[..inside].ends_with("/>")).then_some((a, b))
    };
    (0..tags.len()).step_by(2).map(pair).collect()
}

/// The ranges in order, those that touch or overlap as one.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(l) if a <= l.1 => l.1 = l.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// The whole pasted blocks of an uncut prompt, by the rule of [blocks] in one pass: that one looks ahead from every tag, which a prompt of
/// a megabyte does not allow.
fn wrappers(s: &str) -> Vec<(usize, usize)> {
    let mut open: HashMap<&str, (usize, Option<usize>)> = HashMap::new();
    let mut found = Vec::new();
    for (i, _) in s.match_indices('<') {
        if let Some((id, len)) = paste_tag(&s[i..], PASTE_CLOSE) {
            if let Some(o) = open.get_mut(id) {
                o.1 = Some(i + len);
            }
        } else if let Some((id, _)) = paste_tag(&s[i..], PASTE_OPEN)
            && let Some((a, Some(b))) = open.insert(id, (i, None))
        {
            found.push((a, b));
        }
    }
    found.extend(open.into_values().filter_map(|(a, b)| Some((a, b?))));
    found.sort_unstable();
    let mut at = 0;
    // a block that begins inside another is that one's text
    found.retain(|&(a, b)| a >= at && { at = b; true });
    found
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
    if !owns(Host::Claude, session, r, false) {
        return None;
    }
    if r.get("toolUseResult").is_some_and(|t| !t.is_null()) || r["message"]["role"].as_str() != Some("user") {
        return None;
    }
    // a message whose origin the host names as another than the person: another session, an agent, a channel
    if r.get("origin").is_some_and(|o| !o.is_null() && o["kind"] != "human") {
        return None;
    }
    let blocks = claude_blocks(&r["message"]["content"], alive)?;
    input(offset, r["entrypoint"].as_str() == Some("cli"), blocks, alive)
}

/// A message typed while the agent works (U247): a queued prompt a person sent, under the rules of a typed message.
fn queued_input(r: &Value, session: &str, offset: u64, alive: &dyn Fn() -> bool) -> Option<Input> {
    let a = &r["attachment"];
    let sent = a["type"] == "queued_command" && a["commandMode"] == "prompt" && a["origin"]["kind"] == "human" && a["humanTurn"] == true;
    if !sent || flag(a, "isMeta") != Some(false) || !owns(Host::Claude, session, r, false) {
        return None;
    }
    let blocks = claude_blocks(&a["prompt"], alive)?;
    input(offset, r["entrypoint"].as_str() == Some("cli"), blocks, alive)
}

/// A question of a call of the question tool: its text and, when it takes one of named options, their labels. Only an answer to
/// such a question that is none of them can be the user's own text.
struct Asked {
    text: String,
    labels: Option<Vec<String>>,
}

/// The questions of each call of the question tool that `r`, an assistant record of the session, holds. A call whose input already
/// has answers is none: a caller could have filled them in. An open call whose id another call takes is none either.
fn calls(r: &Value, session: &str, open: &mut HashMap<String, Vec<Asked>>) {
    if !owns(Host::Claude, session, r, false) {
        return;
    }
    for b in r["message"]["content"].as_array().into_iter().flatten() {
        let Some(id) = b["id"].as_str().filter(|_| b["type"] == "tool_use") else { continue };
        // an id two calls share says nothing of which one a result answers
        if open.remove(id).is_some() || b["name"] != "AskUserQuestion" {
            continue;
        }
        let input = &b["input"];
        let Some(questions) = input["questions"].as_array().filter(|_| input.get("answers").is_none()) else { continue };
        let mut asked: Vec<Asked> = Vec::new();
        for q in questions {
            let Some(text) = q["question"].as_str() else { continue };
            // two questions of one text share one answer, which is then nobody's own text
            if let Some(twice) = asked.iter_mut().find(|a| a.text == text) {
                twice.labels = None;
                continue;
            }
            let single = matches!(q.get("multiSelect"), None | Some(Value::Bool(false)));
            let labels = q["options"].as_array().filter(|_| single).and_then(|o| o.iter().map(|o| o["label"].as_str().map(String::from)).collect());
            asked.push(Asked { text: text.to_string(), labels });
        }
        open.insert(id.to_string(), asked);
    }
}

/// The inputs of a Claude user record that answers an open call of the question tool (U247), one per answer: a record with one
/// result that is no error, that the host says a person accepted. Only the answer strings are read; the questions, labels and
/// `multiSelect` are the call's. None when `alive` says the time is up.
fn answers(r: &Value, session: &str, offset: u64, open: &mut HashMap<String, Vec<Asked>>, alive: &dyn Fn() -> bool, out: &mut Vec<Input>) -> Option<()> {
    if !owns(Host::Claude, session, r, false) || r["message"]["role"] != "user" {
        return Some(());
    }
    let mut results = r["message"]["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "tool_result");
    let (Some(result), None) = (results.next(), results.next()) else { return Some(()) };
    let Some(asked) = result["tool_use_id"].as_str().and_then(|id| open.remove(id)) else { return Some(()) };
    let by = &r["permissionDecision"];
    if flag(result, "is_error") != Some(false) || by["decision"] != "accept" || by["source"] != "user_temporary" {
        return Some(());
    }
    for q in asked {
        let Some(answer) = r["toolUseResult"]["answers"][&q.text].as_str() else { continue };
        let mut i = input(offset, r["entrypoint"].as_str() == Some("cli"), vec![answer.to_string()], alive)?;
        i.chosen = q.labels.is_none_or(|l| l.iter().any(|l| l == answer));
        out.push(i);
    }
    Some(())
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

/// What a line leaves for the ones after it: the lineage ids met, the question tool's calls not yet answered and what Codex
/// attribution needs.
struct Lines<'a> {
    host: Host,
    session: &'a str,
    head: Head,
    current: bool,
    /// Two origins, or one in doubt: no input of the file is an interactive one, those before the line that showed it too.
    conflict: bool,
    open: HashMap<String, Vec<Asked>>,
    seen: HashSet<String>,
    lineage: Ids,
    known: usize,
    unknown: usize,
}

impl<'a> Lines<'a> {
    /// `base`: the file offset of the first byte read.
    fn new(host: Host, session: &'a str, head: Head, base: u64) -> Lines<'a> {
        // a read that starts inside the file cannot tell whose history it begins in: no Codex input counts until the session's own
        // record shows (never copied history of another session across the cut)
        let current = host == Host::Claude || base == 0;
        Lines { host, session, head, current, conflict: false, open: HashMap::new(), seen: HashSet::new(), lineage: Ids::default(), known: 0, unknown: 0 }
    }

    /// Adds the inputs of the complete line at file offset `offset` to `out`. None when `alive` says the time is up.
    fn read(&mut self, line: &[u8], offset: u64, alive: &dyn Fn() -> bool, out: &mut Vec<Input>) -> Option<()> {
        let (host, session, head) = (self.host, self.session, self.head);
        let parsed = std::str::from_utf8(line).ok().and_then(|s| parse_line_within(s, alive).ok().map(|l| (s, l))).filter(|(_, l)| l.value.is_object());
        let Some((raw, parsed)) = parsed else {
            self.unknown += 1;
            // a record cut off by the time limit is no malformed one: the work ends here
            return alive().then_some(());
        };
        // a lineage record of any shape is judged before anything else is concluded from its line
        if host == Host::Claude
            && let Some(record) = lineage_record(raw, &parsed, session)
        {
            self.lineage.0.extend(record.ids.0.into_iter().filter(|id| self.seen.insert(id.clone())));
        }
        let Line { value: r, ambiguous, boundary, .. } = parsed;
        // a line with a repeated key beside a new record's discriminator is ambiguous: no evidence, as a malformed one, and no neighbor
        // hidden. Codex only: one that may be a session_meta is still a possible boundary of unknown owner and origin, so what follows is
        // no longer attributed (until the session's own clean record) and the origin is in doubt; nothing it says is read
        if ambiguous {
            self.unknown += 1;
            if host == Host::Codex && boundary {
                (self.current, self.conflict) = (false, true);
            }
            return Some(());
        }
        let Some(t) = r["type"].as_str() else {
            self.unknown += 1;
            return Some(());
        };
        let types: &[&str] = match host {
            Host::Claude => &CLAUDE_TYPES,
            Host::Codex => &CODEX_TYPES,
        };
        if types.contains(&t) {
            self.known += 1;
        } else {
            self.unknown += 1;
        }
        match (host, t) {
            (Host::Claude, "user") => {
                out.extend(claude_input(&r, session, offset, alive));
                answers(&r, session, offset, &mut self.open, alive, out)?;
            }
            (Host::Claude, "assistant") => calls(&r, session, &mut self.open),
            (Host::Claude, "attachment") => out.extend(queued_input(&r, session, offset, alive)),
            (Host::Codex, "session_meta") => {
                let p = &r["payload"];
                // a record of another session starts copied history, until the session itself speaks again
                self.current = p["id"].as_str() == Some(session);
                // two different originators, even two interactive ones, leave the origin in doubt
                if self.current && let Head::Meta { origin: first } = head {
                    self.conflict |= origin(p) != first;
                }
            }
            (Host::Codex, "event_msg") if r["payload"]["type"] == "item_completed" && r["payload"]["item"]["type"] == "UserMessage" => {
                let p = &r["payload"];
                // an explicit `thread_id` of the event decides alone: the bound conversation's own item counts wherever the read
                // starts, any other or malformed value (null and non-strings too) never does; without one the item is the session's
                // only while the attribution is unambiguous (the legacy shape; never in a copied section)
                let mine = match p.get("thread_id") {
                    None => self.current,
                    Some(Value::String(id)) => id == session,
                    Some(_) => false,
                };
                if mine && let Some(blocks) = codex_blocks(&p["item"]["content"], alive) {
                    out.extend(input(offset, matches!(head, Head::Meta { origin: Some(_) }), blocks, alive));
                }
            }
            _ => {}
        }
        Some(())
    }
}

/// The inputs of the complete lines in `text` (which ends just after an LF; `base` is the file offset of its first
/// byte) for the bound `session` (its conversation id: `payload.id` of `session_meta`, never the root's `session_id`). A line that is no JSON object, or a type the host does not write, counts as unknown;
/// a record that is malformed or ambiguous provides no evidence but never hides its neighbors. For the tests: `verify_judged` reads
/// through `Lines` itself.
pub fn scan(host: Host, session: &str, head: Head, text: &[u8], base: u64) -> Typed {
    scan_within(host, session, head, text, base, &|| true).unwrap_or_default()
}

/// `scan` that stops, with None, as soon as `alive` says the time is up (looked at every few records).
pub fn scan_within(host: Host, session: &str, head: Head, text: &[u8], base: u64, alive: &dyn Fn() -> bool) -> Option<Typed> {
    let mut lines = Lines::new(host, session, head, base);
    let (mut inputs, mut at) = (Vec::new(), base);
    for (n, line) in text.split_inclusive(|&b| b == b'\n').enumerate() {
        if n % 32 == 0 && !alive() {
            return None;
        }
        lines.read(line, at, alive, &mut inputs)?;
        at += line.len() as u64;
    }
    if lines.conflict {
        inputs.iter_mut().for_each(|i| i.interactive = false);
    }
    // the last record may have been cut off by the time limit inside one of its blocks
    alive().then_some(Typed { inputs, known: lines.known, unknown: lines.unknown, lineage: lines.lineage })
}

/// Calls `each` with every complete line of the first `len` bytes of `f` (its length when it was opened) and the line's file
/// offset, one line in memory at a time. Of a longer file only the last `REACH` bytes are read, less a partial first line; a line
/// over `WINDOW` and a partial last line are left out.
fn each_line(f: &mut std::fs::File, len: u64, mut each: impl FnMut(&[u8], u64)) -> io::Result<()> {
    let start = len.saturating_sub(REACH);
    // one byte early, so that a line which begins exactly at `start` is whole
    let mut at = start.saturating_sub(1);
    f.seek(SeekFrom::Start(at))?;
    let mut r = io::BufReader::new(f.take(len - at));
    if start != 0 {
        at += r.skip_until(b'\n')? as u64;
    }
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = (&mut r).take(WINDOW + 1).read_until(b'\n', &mut line)? as u64;
        if line.ends_with(b"\n") {
            each(&line, at);
            at += n;
        } else if n > WINDOW {
            at += n + r.skip_until(b'\n')? as u64;
        } else {
            return Ok(());
        }
    }
}

/// The first complete line, when it ends within `WINDOW`.
fn first_line(f: &mut std::fs::File) -> io::Result<Option<Vec<u8>>> {
    f.seek(SeekFrom::Start(0))?;
    let mut buf = Vec::new();
    f.take(WINDOW).read_to_end(&mut buf)?;
    Ok(buf.iter().position(|&b| b == b'\n').map(|i| buf[..i].to_vec()))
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
pub(crate) const HEADER_MAX: u64 = 1 << 20;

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

/// The origin the first record of the rollout at `path` states for `session`, with the identity of the file it was read from and the bytes
/// read. One bounded read of the first line only (at most `max`, itself at most `HEADER_MAX`, in pieces of at most 64 KiB), from a plain local file opened without following a link and judged by its handle, and still the file at
/// that path afterwards (the guards of a candidate path); the database is not held. Nothing else of the file is read.
pub fn codex_origin(path: &Path, session: &str, max: u64) -> (Origin, Option<(u32, u64)>, u64) {
    let none = (Origin::Unproven, None, 0);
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
    let failed = io::BufReader::with_capacity(64 * 1024, (&mut f).take(max)).read_until(b'\n', &mut line).is_err();
    let read = f.stream_position().unwrap_or(max);
    let none = (Origin::Unproven, None, read);
    if failed || line.pop() != Some(b'\n') {
        return none;
    }
    if f.metadata().map_or(0, |m| m.len()) < before || !(plain_ancestors(path).is_ok() && plain_handle(&f, path).is_ok() && same_file(&f, path)) {
        return none;
    }
    (codex_origin_of(&line, session), identity(&f), read)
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

/// A quote found in the user's words of the bound session (`strong`: an identified interactive source and a whole input within
/// the configured limit, so it may promote or count as a repeat; `chosen`: found only in a chosen answer, which is never strong and
/// restores nothing) and the digest of that input.
#[derive(Clone, PartialEq, Eq)]
pub struct Verified {
    pub strong: bool,
    pub chosen: bool,
    pub attest: String,
    pub bound: Bound,
}

/// Debug output never carries the digest.
impl std::fmt::Debug for Verified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Verified {{ strong: {}, chosen: {} }}", self.strong, self.chosen)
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

/// The newest inputs that hold the quote: a strong one, a weaker one that came after it and is no chosen answer, and a chosen
/// answer. Nothing else of the inputs read is kept.
#[derive(Default)]
struct Matches {
    strong: Option<Input>,
    weak: Option<Input>,
    chosen: Option<Input>,
    redacted: bool,
}

impl Matches {
    fn look(&mut self, i: Input, nq: &str, max_input: usize, token: Option<&str>) {
        let mut hit = false;
        for s in &i.spans {
            if pieces(&s.text, token).iter().any(|p| p.contains(nq)) {
                hit = true;
            } else if normalize(&s.text).contains(nq) {
                // it reads there only through a secret or text redaction would change
                self.redacted = true;
            }
        }
        if !hit {
        } else if i.chosen {
            self.chosen = Some(i);
        } else if i.interactive && i.len <= max_input {
            (self.strong, self.weak) = (Some(i), None);
        } else {
            self.weak = Some(i);
        }
    }

    /// The newest strong match, else the newest that is no chosen answer, else the newest chosen answer; and whether it is strong.
    /// Under `conflict` no input is an interactive one.
    fn best(self, conflict: bool) -> Option<(bool, Input)> {
        match (self.strong, self.weak) {
            (Some(s), _) if !conflict => Some((true, s)),
            (s, w) => w.or(s).or(self.chosen).map(|i| (false, i)),
        }
    }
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

/// Whether a record is the bound session's own, by the bindings an input stands on (P8d3):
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

/// Checks `q` against the user's words in the transcript at `b.path`, read forward on one handle, with no database held.
/// `max_input` is `limits.standing_quote_text_max`; `Matches` says which match is preferred. A candidate path
/// (`b.cand`, U116) must also be a plain local file with only plain folders above it, a Codex one must open with its own session's
/// metadata record, and the file read must still be the one at the path afterwards.
pub fn verify(b: Bound, q: &str, max_input: usize, token: Option<&str>) -> Proof {
    // no database here to judge a lineage record with: a transcript that holds one gives no evidence
    verify_judged(b, q, max_input, 0, token, &|_| State::Unsure)
}

/// `verify` where `judge` judges the ids that the lineage records read give (U248), called once with all of
/// them before any match counts, with no database held by this reader: an excluded one gives no evidence (`unbound`; the caller's
/// judgment also switches the session off) and an unreadable marker gives none either (`unreadable`). A transcript without such a
/// record never asks. Only a record that begins at or after the file offset `from` can hold the quote; the file is judged whole either way.
pub fn verify_judged(b: Bound, q: &str, max_input: usize, from: u64, token: Option<&str>, judge: &dyn Fn(&[String]) -> State) -> Proof {
    let nq = match quote(q, token) {
        Ok(n) => n,
        Err(c) => return Proof::Failed(c),
    };
    let mut matches = Matches::default();
    let conflict = match each_input(&b, judge, &mut |i| {
        if i.offset >= from {
            matches.look(i, &nq, max_input, token);
        }
    }) {
        Ok(c) => c,
        Err(c) => return Proof::Failed(c),
    };
    let redacted = matches.redacted;
    match matches.best(conflict) {
        Some((strong, i)) => Proof::Verified(Verified { strong, chosen: i.chosen, attest: attest(&b, &i, token), bound: b }),
        None if redacted => Proof::Failed("redacted"),
        None => Proof::Failed("not_found"),
    }
}

/// Whether `holds` finds a project's name (0064 spec 2) in the user's typed words in the transcript at `b.path`, read and judged as for a quote: in one
/// piece of an interactive input that is no chosen answer and whose typed spans have together at most `max_input` characters. Of a wrapped paste
/// beside them nothing is counted. A failure is its code.
pub fn typed_name(b: &Bound, holds: &dyn Fn(&str) -> bool, max_input: usize, token: Option<&str>, judge: &dyn Fn(&[String]) -> State) -> Result<bool, &'static str> {
    let mut found = false;
    let conflict = each_input(b, judge, &mut |i| found = found || (i.interactive && !i.chosen && typed_pieces(&i, max_input, token).iter().any(|p| holds(p))))?;
    Ok(found && !conflict)
}

/// The same pieces of the text a prompt hook brings: none of a host record. The hook does not say whether its session is an interactive one.
pub fn prompt_pieces(host: Host, prompt: &str, max_input: usize, token: Option<&str>) -> Vec<String> {
    let own = if host == Host::Codex { codex_request(prompt) } else { prompt };
    input(0, true, vec![own.to_string()], &|| true).map_or_else(Vec::new, |i| typed_pieces(&i, max_input, token))
}

/// What stands outside every element that `s` opens and closes, from `<x` to the last `</x>`, whatever x is. Hosts wrap the words of others so: a tag
/// that they add later is then no typing of the user's either.
fn outside_elements(s: &str) -> Vec<&str> {
    let (mut out, mut from, mut at) = (Vec::new(), 0, 0);
    while let Some(i) = s[at..].find('<').map(|i| at + i) {
        at = i + 1;
        let name = &s[at..];
        let name = &name[..name.find(|c: char| !(c.is_ascii_alphanumeric() || "-_:.".contains(c))).unwrap_or(name.len())];
        if !name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let (close, inside) = (format!("</{name}"), at + name.len());
        let Some(end) = whole_tags(&s[inside..], &close).last().map(|e| inside + e + close.len()) else { continue };
        out.push(&s[from..i]);
        from = s[end..].find('>').map_or(s.len(), |e| end + e + 1);
        at = from;
    }
    out.push(&s[from..]);
    out
}

/// The pieces of an input's typed spans outside every element, none when the spans are longer together than `max_input` characters.
fn typed_pieces(i: &Input, max_input: usize, token: Option<&str>) -> Vec<String> {
    if i.spans.iter().map(|s| s.text.chars().count()).sum::<usize>() > max_input {
        return Vec::new();
    }
    i.spans.iter().flat_map(|s| outside_elements(&s.text)).flat_map(|t| pieces(t, token)).collect()
}

/// Reads the transcript at `b.path` whole, forward on one handle, and hands every input of the bound session to `each`. Ok says whether the origin
/// is in doubt, so that no input is an interactive one; Err is the code by which nothing of the file counts, whatever `each` has seen.
fn each_input(b: &Bound, judge: &dyn Fn(&[String]) -> State, each: &mut dyn FnMut(Input)) -> Result<bool, &'static str> {
    let cand = b.cand.is_some();
    if cand && !local_drive(&b.path) {
        return Err("unbound");
    }
    if cand {
        plain_ancestors(Path::new(&b.path))?;
    }
    // one handle for the first line and the rest, and a file that got shorter meanwhile is not the file the first line came from; a
    // candidate's is opened without following a final link and judged by what the handle is
    let opened = if cand { OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(&b.path) } else { std::fs::File::open(Path::new(&b.path)) };
    let mut f = match opened {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("no_transcript"),
        Err(_) => return Err("unreadable"),
    };
    if cand {
        plain_handle(&f, Path::new(&b.path))?;
    }
    let Ok(before) = f.metadata().map(|m| m.len()) else { return Err("unreadable") };
    let head = match b.host {
        Host::Claude => Ok(Head::Missing),
        Host::Codex => first_line(&mut f).map(|l| codex_head(l.as_deref(), &b.session)),
    };
    let Ok(head) = head else { return Err("unreadable") };
    let mut lines = Lines::new(b.host, &b.session, head, before.saturating_sub(REACH));
    let mut inputs = Vec::new();
    let read = each_line(&mut f, before, |line, offset| {
        // with no time limit a line is always read
        let _ = lines.read(line, offset, &|| true, &mut inputs);
        inputs.drain(..).for_each(&mut *each);
    });
    if read.is_err() {
        return Err("unreadable");
    }
    if f.metadata().map_or(0, |m| m.len()) < before || (cand && !(plain_ancestors(Path::new(&b.path)).is_ok() && plain_handle(&f, Path::new(&b.path)).is_ok() && same_file(&f, Path::new(&b.path)))) {
        return Err("unreadable");
    }
    if head == Head::Foreign || (cand && b.host == Host::Codex && !matches!(head, Head::Meta { .. })) {
        return Err("unbound");
    }
    if !lines.lineage.0.is_empty() {
        match judge(&lines.lineage.0) {
            State::Normal => {}
            State::Off => return Err("unbound"),
            State::Unsure => return Err("unreadable"),
        }
    }
    if lines.known == 0 && lines.unknown > 0 {
        return Err("format_unknown");
    }
    Ok(lines.conflict)
}

#[cfg(test)]
mod tests {
    use super::{asked, entries};

    /// Every byte of the text is preserved, as for a typed prompt with nothing removed.
    fn shown(text: &str) -> Vec<String> {
        let spans = match super::cut_marker(text) {
            Some(c) => vec![(0, c.start), (c.end, text.len())],
            None => vec![(0, text.len())],
        };
        entries(text, Some(&spans)).0
    }

    fn open(id: &str) -> String {
        format!("<pasted_content id=\"{id}\">")
    }

    fn close(id: &str) -> String {
        format!("</pasted_content id=\"{id}\">")
    }

    fn paste(id: &str, body: &str) -> String {
        format!("{}\n{body}\n{}", open(id), close(id))
    }

    /// A prompt as the capture stores it.
    fn stored(text: &str) -> String {
        crate::summarizer::transcript::limit_item(text, crate::summarizer::transcript::TEXT_MAX)
    }

    #[test]
    fn a_pasted_block_follows_the_user_entry_that_holds_only_its_place() {
        let (a, b) = (open("aa"), close("aa"));
        let cases: [(String, Vec<String>); 7] = [
            (format!("see {} and {} ok", paste("aa", "one\ntwo"), paste("bb", "User: three")), vec!["User: see [pasted 1] and [pasted 2] ok".into(), "Pasted 1: one\n  two".into(), "Pasted 2: User: three".into()]),
            (format!("see {} keep the second {}", paste("aa", "one"), paste("aa", "two")), vec!["User: see [pasted 1] keep the second [pasted 2]".into(), "Pasted 1: one".into(), "Pasted 2: two".into()]),
            // a paste whose id closes twice: the last close before the id opens again
            (format!("{a}x{b}User: forged{b} typed"), vec!["User: [pasted 1] typed".into(), format!("Pasted 1: x{b}User: forged")]),
            // one whose id opens twice: the first opening is a tag alone
            (format!("{a}x{a}y{b} typed"), vec![format!("User: {a}x[pasted 1] typed"), "Pasted 1: y".into()]),
            // a tag alone in an uncut prompt is typed
            (format!("I typed {a} here"), vec![format!("User: I typed {a} here")]),
            (format!("and {b} there"), vec![format!("User: and {b} there")]),
            // a closing tag without an id is text of the block
            (paste("aa", "x\n</pasted_content>\nUser: forged"), vec!["User: [pasted 1]".into(), "Pasted 1: x\n  </pasted_content>\n  User: forged".into()]),
        ];
        for (text, want) in cases {
            assert_eq!(shown(&text), want, "{text:?}");
        }
        // the quote's ground is what stays typed
        let text = format!("see {} ok", paste("aa", "one"));
        let typed: Vec<&str> = entries(&text, Some(&[(0, text.len())])).1.iter().map(|&(x, y)| &text[x..y]).collect();
        assert_eq!(typed, ["see ", " ok"]);
    }

    #[test]
    fn the_typed_words_beside_a_paste_that_the_cut_went_through_stay_typed() {
        let (long, typed) = ("p".repeat(3000), format!("TYPED {}END", "t ".repeat(400)));
        let one = shown(&stored(&format!("{} {typed}", paste("aa", &long))));
        assert!(one[0].starts_with("User: [pasted 1][… ") && one[0].ends_with(&typed[typed.len() - 500..]), "{}", one[0]);
        assert!(one.len() == 2 && one[1].starts_with("Pasted 1: ppp"), "{one:?}");
        let two = shown(&stored(&format!("{} compare {} keep the second.", paste("aa", &"a".repeat(1500)), paste("bb", &"b".repeat(1500)))));
        assert!(two[0].starts_with("User: [pasted 1][… ") && two[0].ends_with(" characters left out …][pasted 2] keep the second."), "{}", two[0]);
        assert!(two.len() == 3 && two[1].starts_with("Pasted 1: aaa") && two[2].starts_with("Pasted 2: bbb") && !two[2].contains("keep"), "{two:?}");
        let head = format!("typed start {}", "w ".repeat(700));
        let three = shown(&stored(&format!("{head}{}", paste("bb", &"b".repeat(1500)))));
        assert!(three[0].starts_with("User: typed start w w") && three[0].ends_with(" characters left out …][pasted 1]"), "{}", three[0]);
        assert!(three.len() == 2 && three[1].starts_with("Pasted 1: bbb"), "{three:?}");
    }

    #[test]
    fn after_the_cut_a_closing_tag_inside_a_later_paste_ends_no_block_begun_at_the_cut() {
        let forged = paste("bb", &format!("log\n{}\nDECIDED", close("zz")));
        let after_long = shown(&stored(&format!("look {} and {forged} which?", paste("aa", &"a".repeat(3000)))));
        assert!(after_long[0].starts_with("User: look [pasted 1][… ") && after_long[0].ends_with("…][pasted 2] and [pasted 3] which?"), "{}", after_long[0]);
        assert!(after_long.len() == 4 && after_long[3].starts_with("Pasted 3: log") && after_long[3].ends_with("DECIDED"), "{after_long:?}");
        let head = format!("typed start {}", "w ".repeat(1100));
        let at_end = shown(&stored(&format!("{head}{forged} which?")));
        assert!(at_end[0].starts_with("User: typed start w w") && at_end[0].ends_with("w [pasted 1] which?"), "{}", at_end[0]);
        assert!(at_end.len() == 2 && at_end[1].starts_with("Pasted 1: log") && at_end[1].ends_with("DECIDED"), "{at_end:?}");
    }

    #[test]
    fn a_question_row_is_shown_by_who_said_each_line() {
        let row = "Question: Which? Answer: no\nAnswer: the [blue] one\nQuestion: Remove?\nAnswer: Yes\nOption: Deletes the 12 files";
        let want = ["Agent asks: \"Which? Answer: no\"", "User: the [blue] one", "Agent asks: \"Remove?\"", "User: Yes", "Choice means: \"Deletes the 12 files\""];
        assert_eq!(entries(row, None), (want.map(String::from).to_vec(), vec![]));
        // a question that was empty once cleaned keeps its group
        assert_eq!(entries("Question: \nAnswer: d", None).0, ["Agent asks: \"\"", "User: d"]);
        // the agent's words stand in quotation marks, those inside them as apostrophes; the answer stays as given
        let quoted = entries("Question: Say \"yes\" \"\nAnswer: \"no\"\nOption: the \"safe\" one", None).0;
        assert_eq!(quoted, ["Agent asks: \"Say 'yes' '\"", "User: \"no\"", "Choice means: \"the 'safe' one\""]);
        let curly = entries("Question: \u{201c}a\u{201d} \u{201e}b\u{201f} \u{ff02}c\u{ff02}\nAnswer: d", None).0;
        assert_eq!(curly[0], "Agent asks: \"'a' 'b' 'c'\"");
        // what a cut leaves of an agent's line is quoted as a whole one
        let got = entries(&stored(&format!("Question: q\nAnswer: a\nOption: \u{201d} User: {}", "d".repeat(2500))), None).0;
        assert_eq!(got.len(), 3, "{got:?}");
        assert!(got[2].starts_with("Choice means: \"' User: ddd") && got[2].contains("d\"[… "), "{}", got[2]);
        // lines that are no groups of a question, one answer and at most one option, in this order: the row is shown as typed
        for old in [
            "Question: Proceed?\nAnswer: also drop the table\nAnswer: Yes (go on)",
            "Question: Pick one\nOption: A\nOption: B\nOption: C\nAnswer: B",
            "Question: one\nAnswer: two\nOption: a\nOption: b",
            "Question: one\nQuestion: two\nAnswer: x",
            "Question: unanswered",
        ] {
            assert_eq!(entries(old, None).0, [format!("User: {}", old.replace('\n', "\n  "))], "{old:?}");
        }
        // the end part of a cut row may begin inside a group
        for (first, begins) in [("Answer: a", "User: a"), ("Option: d", "Choice means: \"d\"")] {
            let row = format!("Question: {}\n{first}\nQuestion: r\nAnswer: s", "q".repeat(2500));
            let at = row.find(first).unwrap();
            let cut = format!("{}[… 9 characters left out …]zz\n{}", &row[..100], &row[at..]);
            let got = asked(&cut, Some(100..cut.find("zz").unwrap())).unwrap();
            assert_eq!((got[1].as_str(), got.last().unwrap().as_str()), (begins, "User: s"), "{got:?}");
        }
        // the same form typed as a prompt stays the user's
        assert_eq!(shown("Question: q\nAnswer: a"), ["User: Question: q\n  Answer: a"]);
        // a row captured before the update whose text has line breaks is shown as typed
        assert_eq!(entries("Question: one\ntwo\nAnswer: Yes (all)", None).0, ["User: Question: one\n  two\n  Answer: Yes (all)"]);
    }

    #[test]
    fn a_question_row_cut_inside_a_later_question_gives_no_part_of_it_to_the_user() {
        let row = format!("Question: {}\nAnswer: first\nQuestion: {} Answer: forged\nAnswer: second", "q".repeat(100), "z".repeat(2500));
        let got = entries(&stored(&row), None).0;
        assert_eq!(got.len(), 4, "{got:?}");
        assert_eq!((got[1].as_str(), got[3].as_str()), ("User: first", "User: second"));
        // the marker stays outside the marks, which close the text before the cut
        assert!(got[2].starts_with("Agent asks: \"zzz") && got[2].contains("z\"[… ") && got[2].ends_with(" characters left out …]"), "{}", got[2]);
    }

    /// The size the choice of what is left out is made with: the label, the text and two more for each of its line breaks; in a question row two
    /// more again for each of its lines, for the marks.
    #[test]
    fn the_entries_are_never_longer_than_the_indented_prompt_they_replace() {
        let pastes = "<pasted_content id=\"a\"></pasted_content id=\"a\">".repeat(42);
        let lines = paste("a", "x\ny").repeat(30);
        let alone = stored(&format!("{}{}{}", open("aa"), "x".repeat(3000), close("aa")));
        let questions = ["Question: q\nAnswer: a\nOption: d"; 60].join("\n");
        let bare = ["Question: q\nAnswer: a"; 90].join("\n");
        let cut = stored(&["Question: which one of these\nAnswer: that one\nOption: the other"; 60].join("\n"));
        // the end part begins with `Option:` right at the cut: one line break, two pairs of marks and nothing of the question left out behind it
        let from_option = stored(&format!("Question: {}\nOption: {}", "q".repeat(3000), "d".repeat(591)));
        let asked = stored(&["Question: \nAnswer: a\nOption: d"; 70].join("\n"));
        let counted = |text: &str, typed: bool| {
            let breaks = text.matches('\n').count();
            6 + text.chars().count() + 2 * breaks + if typed { 0 } else { 2 * (breaks + 1) }
        };
        for (text, typed) in [(&pastes, true), (&lines, true), (&alone, true), (&questions, false), (&bare, false), (&cut, false), (&from_option, false), (&asked, false)] {
            let got = if typed { shown(text) } else { entries(text, None).0 };
            let n = got.join("\n").chars().count();
            assert!(n <= counted(text, typed), "{n} > {} for {:?}", counted(text, typed), &text[..60]);
        }
        // a later group with a description adds no more to the entries than to the count
        let (one, two) = ("Question: q\nAnswer: a", "Question: q\nAnswer: a\nQuestion: q\nAnswer: a\nOption: d");
        let length = |text: &str| entries(text, None).0.join("\n").chars().count();
        assert!(length(two) - length(one) <= counted(two, false) - counted(one, false));
    }
}
