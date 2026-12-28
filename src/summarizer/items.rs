//! The knowledge items of a summary (0041 spec 3 to 7): the known items of the input, and the answer's proposals as they are applied, each
//! through the write path of items inside the outcome transaction.
// reading: no item's text and no quote reaches a log, an error or a Debug output here.

use super::*;
use crate::policy::{ItemInput, Origin, Outcome, Summary, Trust};
use crate::search;

/// The known items of an input: at most these many, of which the session's own (given to it or stored by its summaries), and characters.
const KNOWN_MAX: usize = 20;
const OWN_MAX: usize = 10;
const PART_CHARS: usize = 6_000;
/// The proposals of one answer that are judged; a later one is refused.
const PROPOSALS: usize = 3;
pub(super) const KINDS: [&str; 4] = ["decision", "fact", "lesson", "reference"];
/// The statements of a check call, those of them searched for, and its candidates, at most (0041 spec 4.4).
const STATEMENTS: usize = 12;
const SEARCHED: usize = 6;
const CANDIDATES: usize = 8;

/// Live, ordinary, not in conflict: ?1 the project, ?2 now, ?3 and ?4 the session.
const LISTABLE: &str = "SELECT m.id, m.kind, m.title, m.body, m.verification = 'confirmed',
    EXISTS(SELECT 1 FROM item_shown s WHERE s.host = ?3 AND s.session_id = ?4 AND s.memory_id = m.id AND s.title_only = 0), m.by_summary, m.host, m.session_id,
    coalesce(m.words, '')
  FROM memory m WHERE m.project_id = ?1 AND m.state = 'active' AND m.expires_ms > ?2 AND m.standing = 0
    AND m.kind IN ('decision', 'fact', 'lesson', 'reference')
    AND NOT EXISTS(SELECT 1 FROM memory o WHERE o.id = m.conflict_id AND o.state = 'active' AND o.expires_ms > ?2)
    AND NOT EXISTS(SELECT 1 FROM memory b WHERE b.thread = m.thread AND b.state = 'active' AND b.conflict_id = m.id AND b.expires_ms > ?2)";

/// A known item as the input showed it.
#[derive(Clone)]
pub(super) struct Listed {
    id: i64,
    kind: String,
    title: String,
    body: String,
    confirmed: bool,
    words: String,
    /// Its line of the input.
    pub(super) line: String,
    /// Whether the input shows it. One that was read and is not shown counts only where a new item is compared with what is there.
    pub(super) shown: bool,
}

/// The item under this id that the input showed.
fn shown(listed: &[Listed], id: i64) -> Option<&Listed> {
    listed.iter().find(|o| o.shown && o.id == id)
}

/// A candidate of the listing: the item, whether the session was given it, and its writer (host, session) where a summary stored it.
type Found = (Listed, bool, Option<(String, String)>);

fn listed(r: &rusqlite::Row) -> rusqlite::Result<Found> {
    let writer = if r.get(6)? { Some((r.get(7)?, r.get(8)?)) } else { None };
    Ok((Listed { id: r.get(0)?, kind: r.get(1)?, title: r.get(2)?, body: r.get(3)?, confirmed: r.get(4)?, words: r.get(9)?, line: String::new(), shown: false }, r.get(5)?, writer))
}

/// The known items for an input, with their lines: those the session was given or its summaries stored, newest first, then what search finds for
/// the group's newest prompts (`prompts`, newest first). One that does not fit whole is not shown.
pub(super) fn known(core: &Core, p: &Pending, prompts: &[String], w: i64) -> rusqlite::Result<Vec<Listed>> {
    let conn = core.conn();
    let now = policy::clock(&conn, w)?.now;
    let host = p.host.as_str();
    let mut found: Vec<Found> = conn
        .prepare(&format!(
            "{LISTABLE} AND m.id IN (SELECT memory_id FROM item_shown WHERE host = ?3 AND session_id = ?4 AND title_only = 0
               UNION SELECT id FROM memory INDEXED BY memory_summary WHERE host = ?3 AND session_id = ?4 AND by_summary = 1)
             ORDER BY m.seq DESC LIMIT {OWN_MAX}"
        ))?
        .query_map(params![p.project_id, now, host, p.session_id], listed)?
        .collect::<rusqlite::Result<_>>()?;
    if let Some((newest, also)) = prompts.split_first() {
        let at = search::Params { project_id: &p.project_id, now_ms: now, limit: KNOWN_MAX + OWN_MAX };
        let (hits, _) = search::recall(&conn, newest, also, &at, &search::Filter { kinds: &KINDS, ..Default::default() })?;
        let mut one = conn.prepare(&format!("{LISTABLE} AND m.id = ?5"))?;
        for h in hits {
            if found.iter().all(|(x, ..)| x.id != h.id) {
                found.extend(one.query_row(params![p.project_id, now, host, p.session_id, h.id], listed).optional()?);
            }
        }
    }
    let (mut chars, mut count) = (0, 0);
    let mut items = Vec::new();
    for (mut x, given, writer) in found {
        if count == KNOWN_MAX {
            break;
        }
        // an item that a summary stored is listed only while its writer is known to be normal (0041 spec 3); asking adopts a marker the
        // daemon had not seen, which deletes the item
        if let Some((host, session)) = writer
            && exclusion::state(&conn, &core.summarizer.home, &host, &session)? != exclusion::State::Normal
        {
            continue;
        }
        let marks = format!("{}{}", if x.confirmed { ", confirmed" } else { "" }, if given { ", given" } else { "" });
        x.line = sanitize::one_line(&clean(core, &format!("- [{}] {}{marks}: {}: {}", x.id, x.kind, x.title, x.body)));
        let more = x.line.chars().count() + 1;
        x.shown = chars + more <= PART_CHARS;
        if x.shown {
            (chars, count) = (chars + more, count + 1);
        }
        items.push(x);
    }
    Ok(items)
}

/// A proposal in its stored form, with what had to be read outside the outcome transaction.
struct Prepared {
    kind: String,
    title: String,
    body: String,
    words: String,
    replaces: i64,
    /// A path-like token that the document's path check would remove.
    made_up_path: bool,
    /// The quote is the user's, typed in a turn of this group, and holds a word or a number of the new value that the old item lacks, and
    /// every such number.
    user_value: bool,
}

/// One entry of a check call's answer (0041 spec 4.4).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    id: i64,
    part: String,
    quote: String,
    value: String,
}

/// The changes of a check call's answer; None: unusable.
pub(super) fn parse_changes(text: &str) -> Option<Vec<Change>> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Changes {
        changes: Vec<Value>,
    }
    if !text.trim_start().starts_with('{') {
        return None;
    }
    let all = serde_json::from_str::<Changes>(text).ok()?.changes;
    all.into_iter().map(|v| v.is_object().then(|| serde_json::from_value(v).ok()).flatten()).collect()
}

/// A text of a proposal in its stored form: one line, or a body with its lines.
fn stored(core: &Core, s: &str, lines: bool) -> String {
    policy::red(&sanitize::sanitize(s, lines), Some(&core.token))
}

/// What a check call is asked (0041 spec 4.4).
pub(super) struct Check {
    candidates: Vec<Listed>,
    pub(super) input: String,
    /// The statements, without their numbers, and the `User:` entries: where a new value must come from.
    said: String,
}

/// The check call's candidates and input (0041 spec 4.4): what the answer that is to be applied states, the listed items that a proposal names
/// and those that search finds for it, and the group's `User:` entries. None without a statement or a candidate.
pub(super) fn check_input(core: &Core, p: &Pending, a: &Answer, listed: &[Listed], users: &[String], w: i64) -> rusqlite::Result<Option<Check>> {
    let items = a.items.iter().map(|x| (stored(core, &x.title, false), stored(core, &x.body, true)));
    let items = items.filter(|(t, b)| !(t.trim().is_empty() && b.trim().is_empty())).map(|(t, b)| sanitize::one_line(&format!("{t}: {b}")));
    let entries = a.add.agreed.iter().chain(&a.add.tried).map(|t| crate::handoff::stored(t, Some(&core.token))).filter(|t| !t.trim().is_empty());
    let statements: Vec<String> = items.chain(entries).take(STATEMENTS).collect();
    let mut candidates: Vec<Listed> = Vec::new();
    let mut add = |id: i64| {
        if candidates.len() < CANDIDATES && candidates.iter().all(|c| c.id != id) {
            candidates.extend(shown(listed, id).cloned());
        }
    };
    if !statements.is_empty() {
        a.items.iter().for_each(|x| add(x.replaces));
    }
    let wordings: Vec<String> = statements.iter().take(SEARCHED).map(|s| s.chars().take(digest::WORDING_CHARS).collect()).collect();
    if !listed.is_empty()
        && let Some((first, rest)) = wordings.split_first()
    {
        let conn = core.conn();
        // every hit of every wording: only the listed ones are taken
        let at = search::Params { project_id: &p.project_id, now_ms: policy::clock(&conn, w)?.now, limit: usize::MAX };
        let (hits, _) = search::recall(&conn, first, rest, &at, &search::Filter { kinds: &KINDS, ..Default::default() })?;
        hits.iter().for_each(|h| add(h.id));
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    let known: Vec<&str> = candidates.iter().map(|c| c.line.as_str()).collect();
    let numbered: Vec<String> = statements.iter().enumerate().map(|(i, s)| format!("{}. {s}", i + 1)).collect();
    let input = input::whole(&[("known_items", &known.join("\n")), ("statements", &numbered.join("\n")), ("user_entries", &users.join("\n"))]);
    // a value is given by a statement or by the user's own words, never by what a question or a choice says (0044 spec 1.4)
    let said = statements.iter().chain(users.iter().filter(|u| u.starts_with("User: "))).map(String::as_str).collect::<Vec<_>>().join("\n");
    Ok(Some(Check { candidates, input, said }))
}

/// The script most letters of a text are written in.
fn script(text: &str) -> Option<&'static str> {
    let mut n = std::collections::BTreeMap::new();
    text.chars().filter_map(language::script_of).for_each(|s| *n.entry(s).or_insert(0) += 1);
    n.into_iter().max_by_key(|x| x.1).map(|x| x.0)
}

/// Whether two words are one up to its ending: equal, or from four bytes on one the beginning of the other.
fn alike(a: &str, b: &str) -> bool {
    a == b || (a.len().min(b.len()) >= 4 && (a.starts_with(b) || b.starts_with(a)))
}

/// Whether somebody gave the value of a change, whose `new` words its `part` lacks (0041 spec 4.4): each new number stands whole in `said`;
/// without one, a new word does, up to its ending, unless the item (`text`) is written in the script of the new words and `said` in another.
fn given(c: &Change, new: &[String], text: &str, said: &str) -> bool {
    let had: Vec<&str> = numbers(&c.part).collect();
    let added: Vec<&str> = numbers(&c.value).filter(|n| !had.contains(n)).collect();
    if !added.is_empty() {
        let there: HashSet<&str> = numbers(said).collect();
        return added.iter().all(|n| there.contains(n));
    }
    let words = search::bigram::words(said);
    let own = script(&new.concat());
    new.is_empty() || (own == script(text) && own != script(said)) || new.iter().any(|n| words.iter().any(|w| alike(n, w)))
}

/// Where `part` stands whole in `text` (0041 spec 4.4): neither end inside a number or a word of letters; Hangul may follow directly, as a
/// particle does.
fn whole(text: &str, part: &str) -> Vec<usize> {
    let letter = |c: Option<char>| c.is_some_and(char::is_alphabetic);
    let hangul = |c: Option<char>| c.is_some_and(|c| ('\u{AC00}'..='\u{D7A3}').contains(&c));
    let numbers: Vec<(usize, usize)> = number_spans(text).collect();
    let inside = |i: usize| numbers.iter().any(|&(a, b)| a < i && i < b);
    text.char_indices()
        .map(|(i, _)| i)
        .filter(|&i| {
            let end = i + part.len();
            text[i..].starts_with(part)
                && !inside(i)
                && !inside(end)
                && !(letter(text[..i].chars().next_back()) && letter(part.chars().next()))
                && !(letter(part.chars().next_back()) && letter(text[end..].chars().next()) && !hangul(text[end..].chars().next()))
        })
        .collect()
}

/// `text` with `value` in the place of `part` at each of `at`.
fn replaced(text: &str, at: &[usize], part: &str, value: &str) -> String {
    let (mut out, mut from) = (String::new(), 0);
    for &i in at {
        if i >= from {
            out.push_str(&text[from..i]);
            out.push_str(value);
            from = i + part.len();
        }
    }
    out.push_str(&text[from..]);
    out
}

/// Whether `value` says again what stands in `text` outside `part` (at `at`): two words in a row of it.
fn repeats(text: &str, at: &[usize], c: &Change) -> bool {
    let value = search::bigram::words(&c.value);
    let rest = replaced(text, at, &c.part, "\n");
    rest.split('\n').any(|r| search::bigram::words(r).windows(2).any(|two| value.windows(2).any(|p| p == two)))
}

/// What a check call's changes propose (0041 spec 4.4), each with the words of its `value` that `part` lacks: the stored title, body and words of a candidate with `part`
/// replaced where it stands whole. A change that names no candidate or one twice, or whose `part` is blank, stands whole in neither title nor
/// body or twice in one of them, or whose `value` says the rest of the item again or was given by nobody, is dropped: it counts nothing.
pub(super) fn changed(check: &Check, changes: &[Change]) -> Vec<(Proposal, String)> {
    changes
        .iter()
        .filter_map(|c| {
            if c.part.trim().is_empty() || changes.iter().filter(|o| o.id == c.id).count() > 1 {
                return None;
            }
            let item = check.candidates.iter().find(|o| o.id == c.id)?;
            let (title, body) = (whole(&item.title, &c.part), whole(&item.body, &c.part));
            if title.len() > 1 || body.len() > 1 || (title.is_empty() && body.is_empty()) {
                return None;
            }
            let had = search::bigram::words(&c.part);
            let new: Vec<String> = search::bigram::words(&c.value).into_iter().filter(|w| !had.contains(w)).collect();
            if repeats(&item.title, &title, c) || repeats(&item.body, &body, c) || !given(c, &new, &format!("{} {}", item.title, item.body), &check.said) {
                return None;
            }
            let put = |text: &str, at: &[usize]| replaced(text, at, &c.part, &c.value);
            let words = put(&item.words, &whole(&item.words, &c.part));
            let proposal = Proposal { kind: item.kind.clone(), title: put(&item.title, &title), body: put(&item.body, &body), words, replaces: c.id, quote: c.quote.clone() };
            Some((proposal, new.join(" ")))
        })
        .collect()
}

/// The proposals of an answer and what the input listed.
pub(super) struct Proposals {
    list: Vec<Prepared>,
    /// Those of the check call, each with its new words (0041 spec 4.4).
    changes: Vec<(Prepared, String)>,
    listed: Vec<Listed>,
    /// The standing decisions the input listed.
    standing: Vec<i64>,
    /// The turns of the group, and the last one with its close: the source of what is stored.
    turns: Vec<i64>,
    source: (i64, i64),
}

/// Where the numbers of a text stand (0041 spec 5.5): each runs from a digit to the last digit with only digits and `.`, `,`, `:`, `/` or `-`
/// between.
fn number_spans(text: &str) -> impl Iterator<Item = (usize, usize)> {
    let part = |c: char| c.is_numeric() || ".,:/-".contains(c);
    let mut from = 0;
    text.split_inclusive(move |c| !part(c)).filter_map(move |piece| {
        let start = from;
        from += piece.len();
        let run = piece.trim_end_matches(|c| !part(c));
        let first = run.find(char::is_numeric)?;
        Some((start + first, start + run.trim_end_matches(|c: char| !c.is_numeric()).len()))
    })
}

fn numbers(text: &str) -> impl Iterator<Item = &str> {
    number_spans(text).map(move |(a, b)| &text[a..b])
}

fn words_of(title: &str, body: &str) -> Vec<String> {
    let mut w = search::bigram::words(title);
    w.extend(search::bigram::words(body));
    w
}

/// Whether `quote` is typed user text of the session's transcript, by the check of the write path, in a record at or after the stored anchor of
/// the group's first turn `first`: words typed before these turns and pasted now do not count. What cannot be read, and a turn without an
/// anchor in this file, are no proof.
fn typed_by_the_user(core: &Core, p: &Pending, first: i64, quote: &str) -> bool {
    let mid = exclusion::mid_kind(&core.conn(), p.host.as_str(), &p.session_id);
    if p.path.is_empty() || !mid.is_ok_and(|m| !matches!(m.as_deref(), Some("fork" | "copy"))) {
        return false;
    }
    let anchor = core.conn().query_row(
        "SELECT anchor FROM turn WHERE host = ?1 AND session_id = ?2 AND turn = ?3 AND anchor_path = ?4",
        params![p.host.as_str(), p.session_id, first, p.path],
        |r| r.get::<_, i64>(0),
    );
    let Ok(from) = anchor else { return false };
    let judge = |ids: &[String]| exclusion::inherit(core, p.host, &p.session_id, ids).unwrap_or(exclusion::State::Unsure);
    let bound = evidence::Bound { host: p.host, session: p.session_id.clone(), project: p.project_id.clone(), worktree: p.worktree.clone(), pid: None, ctime: None, path: p.path.clone(), cand: None };
    let proof = evidence::verify_judged(bound, quote, core.settings.standing_quote_text_max as usize, from as u64, Some(&core.token), &judge);
    matches!(proof, evidence::Proof::Verified(v) if !v.chosen)
}

/// Reads for an answer's items and a check call's changes what the outcome transaction cannot: the path check and the quote's transcript. None
/// without either. `turns` holds the group's turns with their closes, oldest first, and `sent` the typed spans of the prompts the call sent.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(
    core: &Core,
    p: &Pending,
    items: &[Proposal],
    changes: &[(Proposal, String)],
    listed: &[Listed],
    standing: &[i64],
    turns: &[(i64, i64)],
    sent: &[SentLine],
    paths: Option<&PathCheck>,
) -> Option<Proposals> {
    let source = *turns.last().filter(|_| !items.is_empty() || !changes.is_empty())?;
    let first = turns[0].0;
    let tok = Some(core.token.as_str());
    // `judged`: a proposal that can take a place, so its quote is looked up
    let ready = |x: &Proposal, judged: bool| {
        let (title, body) = (stored(core, &x.title, false), stored(core, &x.body, true));
        let words: String = stored(core, &x.words, false).chars().take(sanitize::WORDS_MAX).collect();
        let replaced = shown(listed, x.replaces);
        // the replaced item (its line and its words) counts as text the input showed, since its other parts must stay; the path check reads
        // `\` as `/`
        let shown = replaced.map_or(String::new(), |o| format!("{} {}", o.line, o.words).replace('\\', "/"));
        let made_up_path = paths.is_some_and(|c| [&title, &body, &words].iter().any(|t| c.made_up(t, &shown)));
        let mut user_value = false;
        if judged
            && let Some(old) = replaced.filter(|o| o.confirmed)
            && let Ok(quote) = evidence::quote(&x.quote, tok)
        {
            let (has, had) = (words_of(&title, &body), words_of(&old.title, &old.body));
            let had_numbers: HashSet<&str> = numbers(&old.title).chain(numbers(&old.body)).collect();
            let added: Vec<&str> = numbers(&title).chain(numbers(&body)).filter(|n| !had_numbers.contains(n)).collect();
            // whole numbers of the quote and of the prompt it was cut from: a quote may start or end inside one
            let held = |run: &String| added.iter().all(|n| numbers(&quote).any(|q| q == *n) && numbers(run).any(|r| r == *n));
            // with every added number held, one added number is itself what the quote gives of the new value
            user_value = sent.iter().filter_map(|l| l.holds(&quote)).any(held)
                && (!added.is_empty() || search::bigram::words(&x.quote).iter().any(|w| has.contains(w) && !had.contains(w)))
                && typed_by_the_user(core, p, first, &x.quote);
        }
        Prepared { kind: x.kind.clone(), title, body, words: words.trim().to_string(), replaces: x.replaces, made_up_path, user_value }
    };
    let list = items.iter().enumerate().map(|(i, x)| ready(x, i < PROPOSALS)).collect();
    let changes = changes.iter().map(|(x, new)| (ready(x, true), new.clone())).collect();
    Some(Proposals { list, changes, listed: listed.to_vec(), standing: standing.to_vec(), turns: turns.iter().map(|t| t.0).collect(), source })
}

/// How a judged proposal ends.
#[derive(Clone, Copy)]
enum End {
    Stored,
    Corrected,
    /// Nothing new.
    Unchanged,
    /// Unchanged: the item's source is later than the group's.
    Older,
    Refused,
}

impl End {
    /// Its place in the counts of a run: stored, corrected, unchanged, refused.
    fn count(self) -> usize {
        match self {
            End::Stored => 0,
            End::Corrected => 1,
            End::Unchanged | End::Older => 2,
            End::Refused => 3,
        }
    }
}

/// Whether a new item would say a changed value a second time (0041 spec 4.4): it holds each of the change's `new` words, up to its ending, and
/// numbers, and in the same way a word of the changed item's title.
fn says_again(x: &Prepared, new: &str, title: &str) -> bool {
    let (said, words) = (words_of(&x.title, &x.body), search::bigram::words(new));
    let had: Vec<&str> = numbers(&x.title).chain(numbers(&x.body)).collect();
    !words.is_empty() && words.iter().all(|w| said.iter().any(|s| alike(s, w))) && numbers(new).all(|n| had.contains(&n)) && search::bigram::words(title).iter().any(|w| said.iter().any(|s| alike(s, w)))
}

/// Applies the changes, then the proposals, in order inside the outcome transaction, after the document's edit; the counts of stored, corrected,
/// unchanged and refused ones. A refused one leaves nothing; a database error fails the whole outcome.
pub(super) fn apply(core: &Core, tx: &Connection, p: &Pending, all: &Proposals, event_id: &str, w: i64) -> rusqlite::Result<[i64; 4]> {
    let forget_gen = digest::forget_gen(tx, &p.project_id)?;
    // a turn from before a forget, or the one that asked for it, may hold the text in other words
    let earlier = all.turns.iter().any(|t| *t < forget_gen);
    let mut counts = [0i64; 4];
    let (mut places, mut number) = (PROPOSALS, all.list.len());
    let mut taken = vec![false; all.list.len()];
    let mut named = Vec::new();
    // a change that applies, or loses to a later source, takes the place and the number of the answer's proposal for its item (0041 spec 4.4);
    // any other counts nothing and leaves that proposal to be judged. Unless it says nothing new, no new item says its new words beside the
    // changed one, also when that one had to stay
    for (x, new) in &all.changes {
        if places == 0 || earlier {
            break;
        }
        let own = (0..all.list.len()).find(|&i| !taken[i] && all.list[i].replaces == x.replaces);
        let end = judge_one(core, tx, p, all, x, &format!("{event_id}-{}", own.unwrap_or(number) + 1), w)?;
        if !matches!(end, End::Unchanged) {
            let title = shown(&all.listed, x.replaces).map_or("", |o| o.title.as_str());
            named.push((new, title, if matches!(end, End::Refused) { End::Refused } else { End::Unchanged }));
        }
        if !matches!(end, End::Corrected | End::Older) {
            continue;
        }
        counts[end.count()] += 1;
        places -= 1;
        match own {
            Some(i) => taken[i] = true,
            None => number += 1,
        }
    }
    for (i, x) in all.list.iter().enumerate().filter(|(i, _)| !taken[*i]) {
        let end = if places == 0 || earlier {
            End::Refused
        } else {
            places -= 1;
            match named.iter().find(|(new, title, _)| x.replaces == 0 && says_again(x, new, title)) {
                Some((.., end)) => *end,
                None => judge_one(core, tx, p, all, x, &format!("{event_id}-{}", i + 1), w)?,
            }
        };
        counts[end.count()] += 1;
    }
    Ok(counts)
}

fn judge_one(core: &Core, tx: &Connection, p: &Pending, all: &Proposals, x: &Prepared, event_id: &str, w: i64) -> rusqlite::Result<End> {
    let now = policy::clock(tx, w)?.now;
    let texts = [x.title.as_str(), &x.body, &x.words];
    let foreign = texts.iter().any(|t| t.chars().filter_map(language::script_of).any(|s| !core.language.allowed.contains(&s)));
    let long = sanitize::check_len("title", &x.title, sanitize::DECISION_TITLE_MAX).is_err() || sanitize::check_len("body", &x.body, sanitize::DECISION_BODY_MAX).is_err();
    if !KINDS.contains(&x.kind.as_str()) || x.title.trim().is_empty() || x.body.trim().is_empty() || foreign || long || x.made_up_path {
        return Ok(End::Refused);
    }
    let stored: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM memory INDEXED BY item_title WHERE project_id = ?1 AND title = ?2 AND body = ?3 AND kind <> 'checkpoint'
           AND state = 'active' AND expires_ms > ?4)",
        params![p.project_id, x.title, x.body, now],
        |r| r.get(0),
    )?;
    if stored {
        return Ok(End::Unchanged);
    }
    let said = words_of(&x.title, &x.body);
    let mut kind = x.kind.clone();
    let mut confirmed = false;
    if x.replaces == 0 {
        // nothing new: every word occurs in one item that was read for the input, shown or not
        for id in all.listed.iter().map(|o| o.id).chain(all.standing.iter().copied()) {
            let item: Option<(String, String)> = tx.query_row("SELECT title, body FROM memory WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
            if let Some((title, body)) = item {
                let has: HashSet<String> = words_of(&title, &body).into_iter().collect();
                if said.iter().all(|w| has.contains(w)) {
                    return Ok(End::Unchanged);
                }
            }
        }
    } else {
        let Some(old) = shown(&all.listed, x.replaces) else { return Ok(End::Refused) };
        if said == words_of(&old.title, &old.body) {
            return Ok(End::Unchanged);
        }
        // still the active item of its chain and as listed, not in conflict (which the listing's own conditions say), not from the CLI
        let held: Option<(String, i64, i64)> = tx
            .query_row(
                &format!("SELECT m.trust, coalesce(m.source_ms, m.created_ms), coalesce(m.source_turn, m.seq) FROM memory m JOIN ({LISTABLE} AND m.id = ?5) l ON l.id = m.id WHERE l.kind = ?6 AND l.title = ?7 AND l.body = ?8"),
                params![p.project_id, now, p.host.as_str(), p.session_id, old.id, old.kind, old.title, old.body],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((trust, since, number)) = held else { return Ok(End::Refused) };
        let sure: bool = tx.query_row("SELECT verification = 'confirmed' FROM memory WHERE id = ?1", [old.id], |r| r.get(0))?;
        if trust == "user" || sure != old.confirmed {
            return Ok(End::Refused);
        }
        // at one time the later in the one sequence is the newer: the turn that a summary stored it from, else the item itself, against
        // the group's last turn (0046 spec 3.4)
        if (since, number) > (all.source.1, all.source.0) {
            return Ok(End::Older);
        }
        if sure && !x.user_value {
            return Ok(End::Refused);
        }
        kind = old.kind.clone();
        confirmed = sure;
    }
    let git = scope::GitState { branch: p.stop_branch.clone(), head_sha: p.stop_head.clone() };
    let origin = Origin {
        project_id: &p.project_id,
        worktree_id: &p.stop_worktree,
        host: p.host.as_str(),
        session_id: Some(&p.session_id),
        trust: Trust::Agent,
        git: &git,
        daemon_token: Some(&core.token),
        language: None,
    };
    let d = ItemInput {
        kind: Some(&kind),
        id: (x.replaces != 0).then_some(x.replaces),
        title: &x.title,
        body: &x.body,
        words: Some(x.words.as_str()).filter(|w| !w.is_empty()),
        event_id: Some(event_id),
        ..ItemInput::default()
    };
    let by = Summary { source_turn: all.source.0, source_ms: all.source.1, confirmed };
    tx.execute_batch("SAVEPOINT summary_item")?;
    let out = policy::write_in(tx, &origin, &d, &policy::Intent::default(), &core.settings, w, Some(&by))?;
    let end = match out {
        Outcome::Written { replayed: false, .. } if x.replaces == 0 => End::Stored,
        Outcome::Written { replayed: false, .. } => End::Corrected,
        Outcome::Written { .. } | Outcome::Unchanged { .. } => End::Unchanged,
        _ => End::Refused,
    };
    if matches!(end, End::Stored | End::Corrected) {
        tx.execute_batch("RELEASE summary_item")?;
    } else {
        tx.execute_batch("ROLLBACK TO summary_item; RELEASE summary_item")?;
    }
    Ok(end)
}
