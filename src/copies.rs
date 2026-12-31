//! Handoff entries that restate an item in other words (0088 spec 1): looked for when the item is corrected, retired or forgotten, and never
//! stored. A guess removes no entry with a rule that the old item held and the new one lacks; what it cannot tell stays.

use crate::policy::Row;
use crate::search::bigram::{alike, number_spans, numbers, words};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashSet};
use std::ops::Range;

/// An entry says an item with at least these many different long words, of which so many of a hundred are the item's, and so many of all its
/// words (0088 spec 1.3).
const LONG_MIN: usize = 3;
const LONG_SHARE: usize = 75;
const SHARE: usize = 60;
/// The most old words of a place that says which value changed (0088 spec 1.4).
const PLACE_MAX: usize = 6;

/// A text that entries are compared with.
struct Text {
    words: HashSet<String>,
    numbers: HashSet<String>,
}

impl Text {
    fn new(title: &str, body: &str) -> Text {
        Text { words: words(title).into_iter().chain(words(body)).collect(), numbers: numbers(title).chain(numbers(body)).map(str::to_string).collect() }
    }

    /// Whether `e` says this item (0088 spec 1.3).
    fn said_by(&self, e: &Entry) -> bool {
        // (words, those of the item): of all, and of the long ones
        let count = |long: bool| e.words.iter().filter(|w| !long || !short(w)).fold((0, 0), |(n, had), w| (n + 1, had + usize::from(self.words.contains(w))));
        let (all, long) = (count(false), count(true));
        long.0 >= LONG_MIN && long.1 * 100 >= long.0 * LONG_SHARE && all.1 * 100 >= all.0 * SHARE && numbers(&e.text).all(|n| self.numbers.contains(n))
    }
}

/// An entry of `agreed` or `tried` that records no item.
struct Entry {
    id: i64,
    text: String,
    words: BTreeSet<String>,
    user: bool,
    /// Its position, as (time, number).
    at: (i64, i64),
}

/// The entries that can be copies of the items of `chains` (0088 spec 1.2): unexpired ones of the project's unexpired documents, ended works
/// included, that a summary wrote in one transaction with a row of such a chain. Who added an entry is the actor of the greatest revision below its
/// id, among all works of the worktree.
fn entries(conn: &Connection, project: &str, chains: &[Option<i64>], now: i64) -> rusqlite::Result<Vec<Entry>> {
    conn.prepare_cached(
        "SELECT i.id, i.text, coalesce(i.basis = 'user', 0), coalesce(i.pos_ms, i.written_ms), coalesce(i.pos, i.id)
           FROM handoff h JOIN handoff_item i ON i.work_id = h.id
          WHERE h.project_id = ?1 AND h.expires_ms > ?2 AND coalesce(i.expires_ms, h.expires_ms) > ?2
            AND i.section IN ('agreed', 'tried') AND i.source_memory_id IS NULL
            AND EXISTS(SELECT 1 FROM memory m INDEXED BY chain_history
                        WHERE m.thread IN (SELECT value FROM json_each(?3)) AND m.by_summary = 1
                          AND m.host = i.host AND m.session_id = i.session_id AND m.created_ms = i.written_ms)
            AND 'summarizer' = (SELECT r.actor FROM handoff_rev r JOIN handoff g ON g.id = r.work_id
                                 WHERE g.worktree_id = h.worktree_id AND r.revision < i.id ORDER BY r.revision DESC LIMIT 1)",
    )?
    .query_map(params![project, now, serde_json::json!(chains).to_string()], |r| {
        let text: String = r.get(1)?;
        Ok(Entry { id: r.get(0)?, words: words(&text).into_iter().collect(), text, user: r.get(2)?, at: (r.get(3)?, r.get(4)?) })
    })?
    .collect()
}

/// Those live items of the project that may say an entry of `found`, but for those of `chain` and the rows `gone` (0088 spec 1.5.4).
fn others(conn: &Connection, project: &str, chain: Option<i64>, gone: &[i64], found: &[&Entry], now: i64) -> rusqlite::Result<Vec<Text>> {
    let long: Vec<Vec<&String>> = found.iter().map(|e| e.words.iter().filter(|w| !short(w)).collect()).collect();
    // a word of an item stands in its `norm_text` as it is, so what lacks too many there need not be cut into words
    let may = |norm: &str| long.iter().any(|l| l.iter().filter(|w| norm.contains(w.as_str())).count() * 100 >= l.len() * LONG_SHARE);
    let mut st = conn.prepare_cached("SELECT id, thread, title, body, norm_text FROM memory WHERE project_id = ?1 AND kind <> 'checkpoint' AND state = 'active' AND expires_ms > ?2")?;
    let mut rows = st.query(params![project, now])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        let thread: Option<i64> = r.get(1)?;
        if !gone.contains(&r.get(0)?) && (chain.is_none() || thread != chain) && may(r.get_ref(4)?.as_str()?) {
            out.push(Text::new(r.get_ref(2)?.as_str()?, r.get_ref(3)?.as_str()?));
        }
    }
    Ok(out)
}

/// The ids of `found` that no other live item says too.
fn alone(conn: &Connection, project: &str, chain: Option<i64>, gone: &[i64], found: Vec<&Entry>, now: i64) -> rusqlite::Result<Vec<i64>> {
    if found.is_empty() {
        return Ok(Vec::new());
    }
    let others = others(conn, project, chain, gone, &found, now)?;
    Ok(found.into_iter().filter(|e| !others.iter().any(|o| o.said_by(e))).map(|e| e.id).collect())
}

/// Whether a word says nothing by itself: at most three bytes and no digit.
fn short(w: &str) -> bool {
    w.len() <= 3 && !w.contains(char::is_numeric)
}

/// The numbers of a word, each with the character after it.
fn values(w: &str) -> impl Iterator<Item = (&str, Option<char>)> {
    number_spans(w).map(move |(a, b)| (&w[a..b], w[b..].chars().next()))
}

/// Whether `w` is in a text of these words (0088 spec 1.4): equal or alike to one of them; a word with a number by its numbers alone, each
/// whole and with the same character after it.
fn is_in<S: AsRef<str>>(w: &str, text: &[S]) -> bool {
    if values(w).next().is_some() {
        return values(w).all(|n| text.iter().any(|t| values(t.as_ref()).any(|m| m == n)));
    }
    text.iter().any(|t| alike(w, t.as_ref()))
}

/// Whether a text holds a side, given by its own words (0088 spec 1.4).
fn holds<S: AsRef<str>>(own: &[&str], text: &[S]) -> bool {
    let there = |w: &&&str| is_in(w, text);
    let mut valued = own.iter().filter(|w| values(w).next().is_some()).peekable();
    !own.is_empty() && own.iter().filter(there).count() * 2 >= own.len() && (valued.peek().is_none() || valued.any(|w| is_in(w, text)))
}

/// A run of old words between two aligned ones, with the new words that stand between the same two.
#[derive(Debug, PartialEq)]
struct Place {
    old: Range<usize>,
    new: Range<usize>,
}

/// Where two texts differ, by a longest common subsequence; of two equally long the one that drops the old word first.
fn places(old: &[String], new: &[String]) -> Vec<Place> {
    let wide = new.len() + 1;
    let mut left = vec![0u16; (old.len() + 1) * wide];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            left[i * wide + j] = if old[i] == new[j] { left[(i + 1) * wide + j + 1] + 1 } else { left[(i + 1) * wide + j].max(left[i * wide + j + 1]) };
        }
    }
    let (mut i, mut j, mut from, mut out) = (0, 0, (0, 0), Vec::new());
    loop {
        let end = i == old.len() && j == new.len();
        if end || (i < old.len() && j < new.len() && old[i] == new[j]) {
            if from != (i, j) {
                out.push(Place { old: from.0..i, new: from.1..j });
            }
            if end {
                return out;
            }
            (i, j) = (i + 1, j + 1);
            from = (i, j);
        } else if j == new.len() || (i < old.len() && left[(i + 1) * wide + j] >= left[i * wide + j + 1]) {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// The different words of `side` that `other` lacks.
fn own<'a>(side: &'a [String], other: &[String]) -> Vec<&'a str> {
    side.iter().filter(|w| !other.contains(w)).map(String::as_str).collect::<BTreeSet<_>>().into_iter().collect()
}

/// Whose a correction is, and since when it holds.
pub(crate) struct Correction<'a> {
    /// By the CLI or `confirmed`: the user's own.
    pub user: bool,
    /// The typed spans of the prompts a summary was sent: a new value that one of them holds is the user's too.
    pub typed: &'a [String],
    /// The source of a summary's write, the close of its group's last turn with its number: an entry that this summary said or said again, and one
    /// of a later position, stays.
    pub until: Option<(i64, i64)>,
}

/// The entries that go with a correction of the live rows `old` of the chain `thread` to `title` and `body` (0088 spec 1.5).
pub(crate) fn corrected(conn: &Connection, project: &str, thread: i64, old: &[&Row], (title, body): (&str, &str), by: &Correction, now: i64) -> rusqlite::Result<Vec<i64>> {
    let old: Vec<&&Row> = old.iter().filter(|r| r.body != body).collect();
    if old.is_empty() {
        return Ok(Vec::new());
    }
    let entries = entries(conn, project, &[Some(thread)], now)?;
    let mut found: Vec<&Entry> = Vec::new();
    let new = words(body);
    let after: Vec<String> = words(title).into_iter().chain(new.iter().cloned()).collect();
    let typed: Vec<Vec<String>> = by.typed.iter().map(|t| words(t)).collect();
    for r in &old {
        let (was, had) = (Text::new(&r.title, &r.body), words(&r.body));
        let before: Vec<&String> = was.words.iter().collect();
        let places: Vec<(Vec<&str>, Vec<&str>, Place)> = places(&had, &new)
            .into_iter()
            .filter(|p| (1..=PLACE_MAX).contains(&p.old.len()) && !p.new.is_empty())
            .map(|p| (own(&had[p.old.clone()], &new[p.new.clone()]).into_iter().filter(|w| !short(w)).collect(), own(&new[p.new.clone()], &had[p.old.clone()]), p))
            .filter(|(gone, ..): &(Vec<&str>, _, _)| !gone.is_empty())
            .collect();
        let goes = |e: &&Entry| {
            let has: Vec<&String> = e.words.iter().collect();
            was.said_by(e)
                && by.until.is_none_or(|at| e.at < at)
                && places.iter().any(|(gone, came, p)| {
                    let kept = |w: &&&String| !short(w) && !is_in(w, gone) && !gone.iter().any(|g| is_in(g, &[w])) && is_in(w, &before);
                    // the user's own word for the value, and one of the item's words beside it
                    let beside = || p.new.start.checked_sub(1).into_iter().chain((p.new.end < new.len()).then_some(p.new.end)).map(|i| new[i].as_str()).filter(|w| !short(w));
                    holds(gone, &has)
                        && !holds(came, &has)
                        && has.iter().filter(kept).all(|w| is_in(w, &after))
                        && (!e.user || by.user || typed.iter().any(|t| holds(came, t) && beside().any(|w| is_in(w, t))))
                })
        };
        found.extend(entries.iter().filter(goes));
    }
    let mut ids = alone(conn, project, Some(thread), &[], found, now)?;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// The entries that go with the retired or forgotten rows `gone`, of which only items count (0088 spec 1.6), without the user's where the act
/// is an agent's own.
pub(crate) fn withdrawn(conn: &Connection, project: &str, gone: &[i64], user: bool, now: i64) -> rusqlite::Result<Vec<i64>> {
    let mut st = conn.prepare_cached("SELECT thread, title, body FROM memory WHERE id = ?1 AND kind <> 'checkpoint'")?;
    let mut chains = Vec::new();
    let mut texts = Vec::new();
    for id in gone {
        let row: Option<(Option<i64>, String, String)> = st.query_row([id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        if let Some((thread, title, body)) = row {
            chains.push(thread);
            texts.push(Text::new(&title, &body));
        }
    }
    if texts.is_empty() {
        return Ok(Vec::new());
    }
    let entries = entries(conn, project, &chains, now)?;
    let found = entries.iter().filter(|e| (user || !e.user) && texts.iter().any(|t| t.said_by(e))).collect();
    alone(conn, project, None, gone, found, now)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<String> {
        words(s)
    }

    #[test]
    fn a_place_is_what_stands_between_two_aligned_words() {
        let (old, new) = (w("followed up after 14 days by email"), w("followed up after 7 days by email, changed from 14 days"));
        let found = places(&old, &new);
        assert_eq!(found[0], Place { old: 3..4, new: 3..4 });
        assert_eq!(found[1], Place { old: 7..7, new: 7..11 }, "what is added at the end has no old word");
        assert!(places(&old, &old).is_empty());
        // equally long ones: the old word is dropped first
        assert_eq!(places(&w("aa bb"), &w("bb aa")), [Place { old: 0..1, new: 0..0 }, Place { old: 2..2, new: 1..2 }]);
    }

    #[test]
    fn a_number_is_in_a_text_only_with_the_same_character_after_it() {
        for (word, text, yes) in [("30g씩", "한 번에 30g 준다", true), ("2시", "2번 항목", false), ("5만", "보증금은 5만 원", true), ("14", "after 14 days", true), ("14", "a 14-day limit", false), ("3시", "3시간", true), ("tuesday", "Tuesdays only", true)] {
            assert_eq!(is_in(&w(word)[0], &w(text)), yes, "{word} in {text}");
        }
        assert!(!holds(&[], &w("anything")), "a side without a word of its own is not held");
        assert!(!holds(&["first", "tuesday", "4"], &w("the first tuesday")), "none of its numbers is there");
    }
}
