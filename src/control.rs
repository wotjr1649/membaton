//! First-line task controls (0017 task-continuity section 2, U122 P8d2). The hook CLI recognizes a typed action locally from the first
//! physical line of a main-thread prompt; the daemon receives only the typed fields, never prompt text. The vocabulary is exact (Korean and
//! English), so a sentence, a quotation, a negation or a mere word prefix is never a control; the one general form is a clear
//! "previous session" request, which may carry trailing work and only ever asks to continue (never a mutation).
//!
//! Accepted forms (an operand `T3` is a task number, `"name"` an exact literal name between straight or curly double quotes):
//! `새 작업` | `new task`; `이어서 [T3|"name"]` | `continue [task] [T3|"name"]` | `resume [task] [T3|"name"]`;
//! `작업 목록 [T3 이후]` | `list tasks [after T3]`; `작업 이름 T3 "new name"` | `rename task T3 "new name"`; `작업 닫기 T3` | `close task T3`;
//! `작업 분리 T3` | `split task T3`; `작업 묶기 T3 T5` | `group tasks T3 T5`; `작업 묶기 해제 T3` | `ungroup task T3`;
//! `이전 세션을 분석해 [T3]` | `analyze previous session [T3]`; `작업 이력 T3 [57 이후]` | `task timeline T3 [after 57]` (an entry id continues it); `작업 이력 T3 #57` | `task timeline T3 #57` (one checkpoint entry in detail); and a previous-session request such as `이전 기억을 읽고 진행` (or its plural
//! `이전 기억들을 읽고 진행`, `read previous memories and continue`) or `Continue the work from the previous session and finish it.` A polite
//! analysis may also name its one target after exactly one comma or colon (`이전 세션을 분석해줘, T4`, `analyze the previous session: "build"`); no
//! other mark, connector or malformed or doubled operand is accepted there, and a resume names no target that way.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    New,
    Resume,
    List,
    Rename,
    Close,
    Split,
    Group,
    Ungroup,
    Analyze,
    Timeline,
    /// `task timeline T3 #57`: the recorded attempts and results of one checkpoint entry of that task.
    Detail,
}

impl Action {
    /// Whether the action changes which task a session works on (a summary that spans one is not attributed to either side).
    pub fn switches(self) -> bool {
        matches!(self, Action::New | Action::Resume | Action::Split)
    }

    /// Whether the action is administration or analysis: nothing a model answers to it is work to remember.
    pub fn administrative(self) -> bool {
        !matches!(self, Action::New | Action::Resume)
    }

}

/// An explicit task: its number, or its exact literal name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Task(i64),
    Name(String),
}

/// A typed control: the action and its bounded explicit operands. `text` is the new name of a rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    pub action: Action,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second: Option<Target>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The prompt carries actual work besides the control: trailing text on its line, or any later non-blank line.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub work: bool,
}

/// What a summary input needs of a control: its action and whether the prompt carries work, never an operand or a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Kind {
    pub action: Action,
    pub work: bool,
}

impl Control {
    pub fn kind(&self) -> Kind {
        Kind { action: self.action, work: self.work }
    }
}

/// The longest name, in characters (the title limit of a checkpoint goal).
pub const NAME_MAX: usize = 120;

impl Control {
    /// Whether the shape is the one the parser gives its action: the daemon revalidates it before it changes anything.
    pub fn valid(&self) -> bool {
        let ok = |t: &Target| match t {
            Target::Task(n) => *n > 0,
            Target::Name(s) => !s.is_empty() && s.chars().count() <= NAME_MAX && !s.chars().any(char::is_control),
        };
        let (t, s, x) = (&self.target, &self.second, &self.text);
        t.as_ref().is_none_or(ok)
            && s.as_ref().is_none_or(ok)
            && match self.action {
                Action::New => t.is_none() && s.is_none() && x.is_none(),
                Action::Resume | Action::Analyze => s.is_none() && x.is_none(),
                Action::Timeline => t.is_some() && s.as_ref().is_none_or(|p| matches!(p, Target::Task(_))) && x.is_none(),
                Action::Detail => t.is_some() && matches!(s, Some(Target::Task(_))) && x.is_none(),
                Action::List => s.is_none() && x.is_none() && t.as_ref().is_none_or(|t| matches!(t, Target::Task(_))),
                Action::Close | Action::Split | Action::Ungroup => t.is_some() && s.is_none() && x.is_none(),
                Action::Group => t.is_some() && s.is_some() && t != s && x.is_none(),
                Action::Rename => t.is_some() && s.is_none() && x.as_ref().is_some_and(|n| !n.is_empty() && n.chars().count() <= NAME_MAX),
            }
    }

}

/// What the summarizer's input takes of a transcript, item by item (0017 P8d2): a prompt that is only a control, and the answer to an
/// administrative or analysis one, are no work to remember. A control that switches the task after real work makes the range mixed.
#[derive(Debug, Default)]
pub struct Flow {
    work: bool,
    quiet: bool,
    /// A task switch came after work in this range: the result belongs to neither side alone.
    pub mixed: bool,
}

impl Flow {
    /// A flow that begins inside a read-only answer (the earlier read consumed its prompt): the answer is dropped up to the next User item.
    pub fn starting(quiet: bool) -> Flow {
        Flow { quiet, ..Flow::default() }
    }

    /// Whether the items from here on are the answer of an administrative or analysis control.
    pub fn is_quiet(&self) -> bool {
        self.quiet
    }

    /// A later text block of the user message the last `keep` judged: the message is one prompt, so no later block starts a control or ends
    /// the quiet of an administrative or analysis one. It follows what its message was.
    pub fn keep_more(&mut self) -> bool {
        if self.quiet {
            return false;
        }
        self.work = true;
        true
    }

    /// Whether the rendered item (`User: …`, `Assistant: …`, `Tool: …`) belongs in the input.
    pub fn keep(&mut self, item: &str) -> bool {
        self.keep_with(item, false)
    }

    /// `keep` for the first text of a user message whose later text blocks carry real text (`later_text`): the control is judged on this
    /// first line alone, but the prompt carries work as it would had those blocks been lines after it.
    pub fn keep_with(&mut self, item: &str, later_text: bool) -> bool {
        self.keep_as(item.strip_prefix("User: ").map(|u| parse(u).map(|c| c.kind())), later_text)
    }

    /// `keep_with` for an item the transcript parser built: a `User:` item is judged by the control recorded from the prompt as typed, not by
    /// its rendered line, which display trimming and cutting may have changed (a leading blank line, a long first line).
    pub fn keep_item(&mut self, it: &crate::summarizer::transcript::Item, later_text: bool) -> bool {
        self.keep_as(it.text.starts_with("User: ").then_some(it.control), later_text)
    }

    /// `user`: for a User item, its control (None: an ordinary prompt).
    fn keep_as(&mut self, user: Option<Option<Kind>>, later_text: bool) -> bool {
        if let Some(c) = user {
            if let Some(c) = &c {
                self.mixed |= self.work && c.action.switches();
                // an analysis is read-only whatever words follow it: its prompt and its answer are about another session's stored state
                if !(c.work || later_text) || c.action == Action::Analyze {
                    self.quiet = c.action.administrative();
                    return false;
                }
            }
            (self.work, self.quiet) = (true, false);
            return true;
        }
        if self.quiet {
            return false;
        }
        self.work = true;
        true
    }
}

/// The control of a prompt's first physical line (trimmed, LF or CRLF), if it is one.
pub fn parse(prompt: &str) -> Option<Control> {
    let mut lines = prompt.splitn(2, '\n');
    let (mut c, whole) = scan(lines.next().unwrap_or("").trim())?;
    c.work = !whole || lines.next().is_some_and(|rest| !rest.trim().is_empty());
    Some(c)
}

/// The prompt without its first line when that line is a control by itself: what follows is the work the control comes with. A control that
/// shares its line with trailing work has no boundary to cut at (the line is both), and a prompt with no control is returned whole.
pub fn without_control(prompt: &str) -> &str {
    let mut lines = prompt.splitn(2, '\n');
    match scan(lines.next().unwrap_or("").trim()) {
        Some((_, true)) => lines.next().unwrap_or(""),
        _ => prompt,
    }
}

/// Whether the whole prompt is nothing but one control line: a control on its first physical line, no trailing work and no later text.
pub fn is_pure(prompt: &str) -> bool {
    parse(prompt).is_some_and(|c| !c.work)
}

/// The control of a trimmed line and whether it is the whole line (nothing but marks follows it).
fn scan(line: &str) -> Option<(Control, bool)> {
    exact(line).map(|c| (c, true)).or_else(|| phrase(line))
}

#[derive(Clone, Copy)]
enum Shape {
    /// No operand.
    Bare,
    /// At most one task or name.
    Opt,
    /// Exactly one task or name.
    One,
    /// Two different tasks or names.
    Two,
    /// A task or name, then the new name.
    Rename,
    /// Nothing, or `after T3` (English) / `T3 이후` (Korean).
    List,
    /// One task or name, then optionally an entry id: `after 57` (English) / `57 이후` (Korean).
    Timeline,
}

/// Longest keyword first within a family, so a longer form is never read as its prefix.
const VERBS: &[(&str, Action, Shape)] = &[
    ("작업 묶기 해제", Action::Ungroup, Shape::One),
    ("ungroup task", Action::Ungroup, Shape::One),
    ("작업 묶기", Action::Group, Shape::Two),
    ("group tasks", Action::Group, Shape::Two),
    ("작업 이름", Action::Rename, Shape::Rename),
    ("rename task", Action::Rename, Shape::Rename),
    ("작업 닫기", Action::Close, Shape::One),
    ("close task", Action::Close, Shape::One),
    ("작업 분리", Action::Split, Shape::One),
    ("split task", Action::Split, Shape::One),
    ("작업 이력", Action::Timeline, Shape::Timeline),
    ("task timeline", Action::Timeline, Shape::Timeline),
    ("작업 목록", Action::List, Shape::List),
    ("list tasks", Action::List, Shape::List),
    ("이전 세션을 분석해", Action::Analyze, Shape::Opt),
    ("analyze previous session", Action::Analyze, Shape::Opt),
    ("새 작업", Action::New, Shape::Bare),
    ("new task", Action::New, Shape::Bare),
    ("이어서", Action::Resume, Shape::Opt),
    ("continue task", Action::Resume, Shape::Opt),
    ("resume task", Action::Resume, Shape::Opt),
    ("continue", Action::Resume, Shape::Opt),
    ("resume", Action::Resume, Shape::Opt),
];

/// What follows the longest operand text: two operands and the longest quoted name stay far below this, so anything longer is no control.
const REST_MAX: usize = 2 * (NAME_MAX * 4 + 2) + 40;

/// `line` starts with the ASCII or Korean keyword `kw` (English case-insensitive); the rest of the line.
fn after<'a>(line: &'a str, kw: &str) -> Option<&'a str> {
    (line.len() >= kw.len() && line.is_char_boundary(kw.len()) && line[..kw.len()].eq_ignore_ascii_case(kw)).then(|| &line[kw.len()..])
}

fn exact(line: &str) -> Option<Control> {
    let (verb, action, shape) = VERBS.iter().find(|(kw, ..)| after(line, kw).is_some_and(|r| r.chars().next().is_none_or(|c| c == ' ')))?;
    let rest = &line[verb.len()..];
    if rest.len() > REST_MAX {
        return None;
    }
    let c = |target, second, text| Some(Control { action: *action, target, second, text, work: false });
    match shape {
        Shape::Bare => rest.is_empty().then_some(Control { action: *action, target: None, second: None, text: None, work: false }),
        Shape::Opt | Shape::One => {
            let ops = operands(rest)?;
            match (shape, ops.as_slice()) {
                (Shape::Opt, []) => c(None, None, None),
                (_, [a]) => c(Some(a.clone()), None, None),
                _ => None,
            }
        }
        Shape::Two => match operands(rest)?.as_slice() {
            [a, b] if a != b => c(Some(a.clone()), Some(b.clone()), None),
            _ => None,
        },
        Shape::Rename => match operands(rest)?.as_slice() {
            [a, Target::Name(n)] => c(Some(a.clone()), None, Some(n.clone())),
            _ => None,
        },
        Shape::Timeline => {
            let (t, tail) = operand(rest.strip_prefix(' ')?)?;
            if tail.is_empty() {
                return c(Some(t), None, None);
            }
            // an entry id: plain digits, no leading zero, nothing after it
            let id = |d: &str| d.parse::<i64>().ok().filter(|n| *n > 0 && d.bytes().all(|b| b.is_ascii_digit()) && !d.starts_with('0'));
            if let Some(n) = tail.strip_prefix(" #").and_then(id) {
                return Some(Control { action: Action::Detail, target: Some(t), second: Some(Target::Task(n)), text: None, work: false });
            }
            let n = id(tail.strip_prefix(" after ").or_else(|| tail.strip_prefix(' ')?.strip_suffix(" 이후"))?)?;
            c(Some(t), Some(Target::Task(n)), None)
        }
        Shape::List => {
            if rest.is_empty() {
                return c(None, None, None);
            }
            let tail = rest.strip_prefix(" after").or_else(|| rest.strip_suffix(" 이후"));
            match operands(tail?)?.as_slice() {
                [t @ Target::Task(_)] => c(Some(t.clone()), None, None),
                _ => None,
            }
        }
    }
}

/// The operands of `rest` (the text after a keyword): each one a single space and then a task number or a quoted name; nothing else,
/// and never more than two (a third is refused at once).
fn operands(mut rest: &str) -> Option<Vec<Target>> {
    let mut out = Vec::with_capacity(2);
    while !rest.is_empty() {
        rest = rest.strip_prefix(' ')?;
        let (t, tail) = operand(rest)?;
        if out.len() == 2 {
            return None;
        }
        out.push(t);
        rest = tail;
    }
    Some(out)
}

fn operand(s: &str) -> Option<(Target, &str)> {
    let first = s.chars().next()?;
    if first == 'T' || first == 't' {
        let digits = s[1..].bytes().take_while(u8::is_ascii_digit).count();
        // any positive identifier a stored task can have (i64): no leading zero, no overflow
        let n = s[1..1 + digits].parse::<i64>().ok().filter(|n| *n > 0 && !s[1..].starts_with('0'))?;
        return Some((Target::Task(n), &s[1 + digits..]));
    }
    let close = match first {
        '"' => '"',
        '“' => '”',
        _ => return None,
    };
    let body = &s[first.len_utf8()..];
    let end = body.find(close)?;
    let name = body[..end].trim();
    let ok = !name.is_empty() && name.chars().count() <= NAME_MAX && !name.chars().any(char::is_control) && !body[..end].contains(['"', '“', '”']);
    ok.then(|| (Target::Name(name.to_string()), &body[end + close.len_utf8()..]))
}

/// English phrases of a clear previous-session request (matched without case, on the line's own bytes).
const EN_PHRASES: &[&str] = &[
    "continue the work from the previous session",
    "continue the work from my previous session",
    "continue the work from the last session",
    "continue from the previous session",
    "continue from the last session",
    "continue the previous session",
    "continue the last session",
    "continue where the previous session left off",
    "continue where the last session left off",
    "continue the previous work",
    "resume the work from the previous session",
    "resume the work from the last session",
    "resume from the previous session",
    "resume the previous session",
    "resume the last session",
    "resume the previous work",
    "pick up the work from the previous session",
    "pick up where the previous session left off",
    "read the previous memory and continue",
    "read previous memory and continue",
    "read previous memories and continue",
];
const EN_ANALYSIS: &[&str] = &["analyze the previous session", "analyse the previous session", "analyze previous session", "analyse previous session", "analyze the last session"];
/// Korean phrases. A phrase whose last word is a bare stem ("…작업", "…분석") is a request only with an ending.
const KO_RESUME: &[&str] = &["이전 기억을 읽고 진행", "이전 기억들을 읽고 진행", "이전 작업을 이어서", "이전 세션의 작업을 이어서", "이전 세션 작업을 이어서", "이전 세션을 이어서", "이어서 작업", "이어서 진행"];
const KO_ANALYSIS: &[&str] = &["이전 세션을 분석만", "이전 세션을 분석"];
/// The bounded endings of a Korean request, longest first, and how each may be followed.
#[derive(Clone, Copy, PartialEq)]
enum End {
    /// Nothing but marks may follow (a bare "해" is also how a sentence about the request ends).
    Whole,
    /// A mark, or a space and then more work.
    Open,
    /// A space and then the work ("…하고 …").
    Connector,
}
const KO_ENDINGS: &[(&str, End)] = &[
    ("해주세요", End::Open),
    ("해 주세요", End::Open),
    ("해줘", End::Open),
    ("해 줘", End::Open),
    ("해라", End::Open),
    ("하라", End::Open),
    ("하세요", End::Open),
    ("하고", End::Connector),
    ("해", End::Whole),
];
const MARKS: [char; 6] = ['.', '!', '?', ',', ';', ':'];

/// What follows a complete request: its end (only marks and spaces left: the whole line) or a mark and then work; None when it goes on
/// in any other way.
fn closing(rest: &str) -> Option<bool> {
    // a target after a mark ("…, T4", "…: \"api\"") is no work: the request names one in a form that is not accepted
    if names_task(rest) {
        return None;
    }
    let bare = rest.trim_matches(|c: char| c == ' ' || MARKS.contains(&c));
    // a polite end ("…, please.") is still no work
    if bare.is_empty() || bare.eq_ignore_ascii_case("please") {
        return Some(true);
    }
    rest.starts_with(MARKS).then_some(false)
}

/// A clear request to continue or to analyze the previous session, with or without trailing work. It never mutates. A polite analysis
/// followed by exactly one task (a number or a quoted name) is that analysis of the task; a polite request followed by anything that has the
/// shape of a task and is not exactly one valid operand is no control, so an explicit target is never dropped for a default. A sentence that
/// goes on any other way (a negation, a quotation, "…달라는 표현", an unfinished operand) is no request.
fn phrase(line: &str) -> Option<(Control, bool)> {
    // what the match found: whether the line is the request alone, and the tail that names a task (a number or a quoted name), if any
    // (a tail is the text after the request; the flag says whether it may name its target after one comma or colon)
    type Found<'a> = (bool, Option<(&'a str, bool)>);
    let en = |list: &[&str]| -> Option<Found> {
        let l = after(line, "please ").unwrap_or(line);
        list.iter().find_map(|p| {
            let r = after(l, p)?;
            marked(r).or_else(|| closing(r).or_else(|| ((r.starts_with(" and ") || r.starts_with(" then ")) && !names_task(r)).then_some(false)).map(|w| (w, None)))
        })
    };
    let ko = |list: &[&str]| -> Option<Found> {
        list.iter().find_map(|p| {
            let r = line.strip_prefix(p)?;
            // a phrase ending in a bare verb stem is a request only with an ending
            let stem = p.ends_with("작업") || p.ends_with("분석") || p.ends_with("분석만") || p == &"이어서 진행";
            if let Some(w) = closing(r).filter(|_| !stem) {
                return Some((w, None));
            }
            let r = r.strip_prefix(' ').unwrap_or(r);
            KO_ENDINGS.iter().find_map(|(e, kind)| {
                let after = r.strip_prefix(e)?;
                // a space and then more: work, unless what follows names a task, which is an operand and never work
                let more = after.starts_with(' ').then(|| (false, names_task(after).then_some((after, false))));
                match kind {
                    End::Whole => marked(after).or_else(|| closing(after).filter(|w| *w).map(|w| (w, None))),
                    End::Open => marked(after).or_else(|| closing(after).map(|w| (w, None)).or(more)),
                    End::Connector => more,
                }
            })
        })
    };
    // a polite request followed by a task: an analysis of exactly that task (a number or a quoted name, nothing else after it); anything
    // else that names one is no control at all, so an explicit target is never dropped for a default
    let made = |action, (whole, tail): Found| match tail {
        None => Some((Control { action, target: None, second: None, text: None, work: false }, whole)),
        Some((tail, by_mark)) => match (action, targets(tail, by_mark)?.as_slice()) {
            (Action::Analyze, [t]) => Some((Control { action, target: Some(t.clone()), second: None, text: None, work: false }, true)),
            _ => None,
        },
    };
    if let Some(f) = ko(KO_RESUME).or_else(|| en(EN_PHRASES)) {
        return made(Action::Resume, f);
    }
    ko(KO_ANALYSIS).or_else(|| en(EN_ANALYSIS)).and_then(|f| made(Action::Analyze, f))
}

/// A request that names its target after exactly one comma or colon (white space around the mark is free): the tail is kept for `targets`.
fn marked(rest: &str) -> Option<(bool, Option<(&str, bool)>)> {
    (rest.trim_start().starts_with([',', ':']) && names_task(rest)).then_some((false, Some((rest, true))))
}

/// The targets a tail names: after a mark (only where one is allowed) exactly one operand and nothing else, otherwise each after one space.
fn targets(tail: &str, by_mark: bool) -> Option<Vec<Target>> {
    match tail.trim_start().strip_prefix([',', ':']).filter(|_| by_mark) {
        Some(r) => match operand(r.trim_start())? {
            (t, "") => Some(vec![t]),
            _ => None,
        },
        None => operands(tail),
    }
}

/// `tail` goes on with a task number or a quoted name: the shape of an operand, valid or not. Any run of white space, marks and one
/// connector ("and", "then", "그리고") before it counts: a malformed or misplaced target is never read as work with a default.
fn names_task(tail: &str) -> bool {
    let mut s = tail.trim_start_matches(|c: char| c.is_whitespace() || MARKS.contains(&c));
    for connector in ["and then ", "and ", "then ", "그리고 "] {
        if let Some(r) = after(s, connector) {
            s = r.trim_start();
            break;
        }
    }
    let mut cs = s.chars();
    match cs.next() {
        // "T" alone, "T-1", "T+4", "T 4" and "T4" all name a task (the last is a valid one, the others are refused as no operand)
        // a number with a sign or spaces around it ("T-1", "T+4", "T 4", "T +4", "T - 4") is a malformed operand, not a word that starts with T
        Some('T' | 't') => {
            let r = cs.as_str();
            r.is_empty() || r.trim_start().trim_start_matches(['+', '-']).trim_start().starts_with(|c: char| c.is_ascii_digit())
        }
        Some('"' | '“') => true,
        _ => false,
    }
}
