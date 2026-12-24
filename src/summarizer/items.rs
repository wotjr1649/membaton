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

/// Live, ordinary, not in conflict: ?1 the project, ?2 now, ?3 and ?4 the session.
const LISTABLE: &str = "SELECT m.id, m.kind, m.title, m.body, m.verification = 'confirmed',
    EXISTS(SELECT 1 FROM item_shown s WHERE s.host = ?3 AND s.session_id = ?4 AND s.memory_id = m.id), m.by_summary, m.host, m.session_id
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
    /// Its line of the input, `\` read as `/` as the path check reads what was shown.
    line: String,
}

/// A candidate of the listing: the item, whether the session was given it, and its writer (host, session) where a summary stored it.
type Found = (Listed, bool, Option<(String, String)>);

fn listed(r: &rusqlite::Row) -> rusqlite::Result<Found> {
    let writer = if r.get(6)? { Some((r.get(7)?, r.get(8)?)) } else { None };
    Ok((Listed { id: r.get(0)?, kind: r.get(1)?, title: r.get(2)?, body: r.get(3)?, confirmed: r.get(4)?, line: String::new() }, r.get(5)?, writer))
}

/// The part `Known items:` of an input with the items it lists, empty without one: those the session was given or its summaries stored, newest
/// first, then what search finds for the group's newest prompts (`prompts`, newest first). An item that does not fit whole is left out.
pub(super) fn known(core: &Core, p: &Pending, prompts: &[String], w: i64) -> rusqlite::Result<(Vec<Listed>, String)> {
    let conn = core.conn();
    let now = policy::clock(&conn, w)?.now;
    let host = p.host.as_str();
    let mut found: Vec<Found> = conn
        .prepare(&format!(
            "{LISTABLE} AND m.id IN (SELECT memory_id FROM item_shown WHERE host = ?3 AND session_id = ?4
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
    let mut part = String::from("Known items:");
    let mut chars = part.chars().count();
    let mut items = Vec::new();
    for (mut x, given, writer) in found {
        if items.len() == KNOWN_MAX {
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
        let line = clean(core, &format!("- [{}] {}{marks}: {}: {}", x.id, x.kind, x.title, x.body)).replace("\r\n", " ").replace(['\r', '\n'], " ");
        let more = line.chars().count() + 1;
        if chars + more <= PART_CHARS {
            chars += more;
            part.push('\n');
            part.push_str(&line);
            x.line = line.replace('\\', "/");
            items.push(x);
        }
    }
    let part = if items.is_empty() { String::new() } else { format!("\n\n{part}") };
    Ok((items, part))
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

/// The proposals of an answer and what the input listed.
pub(super) struct Proposals {
    list: Vec<Prepared>,
    listed: Vec<Listed>,
    /// The standing decisions the input listed.
    standing: Vec<i64>,
    /// The turns of the group, and the last one with its close: the source of what is stored.
    turns: Vec<i64>,
    source: (i64, i64),
}

/// The numbers of a text (0041 spec 5.5): each runs from a digit to the last digit with only digits and `.`, `,`, `:`, `/` or `-` between.
fn numbers(text: &str) -> impl Iterator<Item = &str> {
    let run = text.split(|c: char| !(c.is_numeric() || ".,:/-".contains(c)));
    run.map(|r| r.trim_matches(|c: char| !c.is_numeric())).filter(|n| !n.is_empty())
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

/// Reads for an answer's items what the outcome transaction cannot: the path check and the quote's transcript. None without an item. `turns`
/// holds the group's turns with their closes, oldest first, and `sent` the typed spans of the prompts the call sent.
#[allow(clippy::too_many_arguments)]
pub(super) fn prepare(core: &Core, p: &Pending, items: &[Proposal], listed: &[Listed], standing: &[i64], turns: &[(i64, i64)], sent: &[SentLine], paths: Option<&PathCheck>) -> Option<Proposals> {
    let source = *turns.last().filter(|_| !items.is_empty())?;
    let first = turns[0].0;
    let tok = Some(core.token.as_str());
    let line = |s: &str| policy::red(&sanitize::sanitize(s, false), tok);
    let mut list = Vec::new();
    for (i, x) in items.iter().enumerate() {
        let (title, body) = (line(&x.title), policy::red(&sanitize::sanitize(&x.body, true), tok));
        let words: String = line(&x.words).chars().take(sanitize::WORDS_MAX).collect();
        let replaced = listed.iter().find(|o| o.id == x.replaces);
        // the replaced item's line counts as text the input showed, since its other parts must stay
        let shown = replaced.map_or("", |o| o.line.as_str());
        let made_up_path = paths.is_some_and(|c| [&title, &body, &words].iter().any(|t| c.made_up(t, shown)));
        let mut user_value = false;
        if i < PROPOSALS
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
        list.push(Prepared { kind: x.kind.clone(), title, body, words: words.trim().to_string(), replaces: x.replaces, made_up_path, user_value });
    }
    Some(Proposals { list, listed: listed.to_vec(), standing: standing.to_vec(), turns: turns.iter().map(|t| t.0).collect(), source })
}

/// How a judged proposal ends; the order of the counts of a run.
#[derive(Clone, Copy)]
enum End {
    Stored,
    Corrected,
    Unchanged,
    Refused,
}

/// Applies the proposals in order inside the outcome transaction, after the document's edit; the counts of stored, corrected, unchanged and
/// refused ones. A refused one leaves nothing; a database error fails the whole outcome.
pub(super) fn apply(core: &Core, tx: &Connection, p: &Pending, all: &Proposals, event_id: &str, w: i64) -> rusqlite::Result<[i64; 4]> {
    let forget_gen = digest::forget_gen(tx, &p.project_id)?;
    // a turn from before a forget, or the one that asked for it, may hold the text in other words
    let earlier = all.turns.iter().any(|t| *t < forget_gen);
    let mut counts = [0i64; 4];
    for (i, x) in all.list.iter().enumerate() {
        let end = if i >= PROPOSALS || earlier { End::Refused } else { judge_one(core, tx, p, all, x, &format!("{event_id}-{}", i + 1), w)? };
        counts[end as usize] += 1;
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
        // nothing new: every word occurs in one listed item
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
        let Some(old) = all.listed.iter().find(|o| o.id == x.replaces) else { return Ok(End::Refused) };
        if said == words_of(&old.title, &old.body) {
            return Ok(End::Unchanged);
        }
        // still the active item of its chain and as listed, not in conflict (which the listing's own conditions say), not from the CLI
        let held: Option<(String, i64)> = tx
            .query_row(
                &format!("SELECT m.trust, coalesce(m.source_ms, m.created_ms) FROM memory m JOIN ({LISTABLE} AND m.id = ?5) l ON l.id = m.id WHERE l.kind = ?6 AND l.title = ?7 AND l.body = ?8"),
                params![p.project_id, now, p.host.as_str(), p.session_id, old.id, old.kind, old.title, old.body],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((trust, since)) = held else { return Ok(End::Refused) };
        let sure: bool = tx.query_row("SELECT verification = 'confirmed' FROM memory WHERE id = ?1", [old.id], |r| r.get(0))?;
        if trust == "user" || sure != old.confirmed {
            return Ok(End::Refused);
        }
        if since > all.source.1 {
            return Ok(End::Unchanged);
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
