//! 0017 P5: standing decisions in the session-start block, its labels and notices, on a database with synthetic rows.
use crate::common;

use common::*;
use membaton::inject::{self, StartCtx};
use membaton::policy;
use membaton::scope::{self, GitState, Host, Session};
use membaton::settings::Settings;
use rusqlite::{Connection, params};

const END: i64 = policy::STANDING_EXPIRES;

fn session(c: &Connection, sid: &str) -> Session {
    c.execute(
        "INSERT INTO session(host, session_id, worktree_id, project_id, cwd, started_ms, last_seen_ms, cursor_seq, hook_seq)
         VALUES ('codex', ?1, 'w', 'p', 'x', 0, 0, 0, 0)",
        params![sid],
    )
    .unwrap();
    scope::load_session(c, Host::Codex, sid).unwrap().unwrap()
}

fn start(c: &mut Connection, ses: &Session, s: &Settings, w: i64) -> String {
    let git = GitState::new("main", Some(sha('a')));
    inject::session_start(c, &StartCtx { session: ses, git: &git, settings: s }, Default::default(), None, None, false, w).unwrap()
}

/// An active decision of the given trust, verified at `verified`; standing ones carry the end-of-year-9999 expiry.
fn put(c: &Connection, seq: i64, trust: &str, title: &str, verified: i64, standing: bool, expires: i64) -> i64 {
    let id = insert_decision(c, "p", seq, &format!("t{seq}"), title, "body of it", if standing { END } else { expires });
    c.execute("UPDATE memory SET trust=?2, verified_ms=?3, standing=?4 WHERE id=?1", params![id, trust, verified, standing]).unwrap();
    id
}

fn lines_of(out: &str) -> Vec<&str> {
    out.lines().collect()
}

/// The decision lines of a block (every group): a line is "- <title>" and nothing else in the block starts that way.
fn decision_lines(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("- ")).collect()
}

/// How many decision lines show exactly this title, over all groups: a first occurrence alone cannot exclude a duplicate.
fn shown(out: &str, title: &str) -> usize {
    decision_lines(out).iter().filter(|l| **l == format!("- {title} — body of it") || l.starts_with(&format!("- {title} [")) || **l == format!("- {title}")).count()
}

fn at(out: &str, needle: &str) -> usize {
    out.find(needle).unwrap_or_else(|| panic!("{needle:?} missing in {out}"))
}

#[test]
fn standing_decisions_form_their_own_group_first_and_never_enter_the_ordinary_groups() {
    let mut d = db();
    let s = Settings::default();
    let now = T0 + 400 * D;
    walk(&d.conn, now);
    let ses = session(&d.conn, "a");
    // verified times and sequences decide the standing order: newest verification first, a tie by the greater sequence
    put(&d.conn, 1, "agent", "Standing old", now - 5 * D, true, 0);
    put(&d.conn, 2, "agent", "Standing tie low", now - 2 * D, true, 0);
    put(&d.conn, 3, "user", "Standing tie high", now - 2 * D, true, 0);
    put(&d.conn, 4, "user", "Cli plain", now - D, false, now + 300 * D);
    put(&d.conn, 5, "agent", "Agent plain", now - D, false, now + 300 * D);
    let out = start(&mut d.conn, &ses, &s, now);
    let (heading, cli, agent) = (at(&out, "Standing decisions (quoted from the user):"), at(&out, "Decisions entered through the CLI:"), at(&out, "Decisions written by agents:"));
    assert!(heading < cli && cli < agent, "{out}");
    let (a, b, c) = (at(&out, "- Standing tie high"), at(&out, "- Standing tie low"), at(&out, "- Standing old"));
    assert!(heading < a && a < b && b < c && c < cli, "standing by newest verification, a tie by sequence: {out}");
    assert!(at(&out, "- Cli plain") > cli && at(&out, "- Agent plain") > agent, "{out}");
    assert!(!lines_of(&out).iter().any(|l| l.starts_with("- Standing") && l.contains("[expiring]")), "a standing decision never expires: {out}");
    // every displayed title once across all groups, and no other decision line
    for title in ["Standing old", "Standing tie low", "Standing tie high", "Cli plain", "Agent plain"] {
        assert_eq!(shown(&out, title), 1, "{title} once in {out}");
    }
    assert_eq!(decision_lines(&out).len(), 5, "{out}");
    assert!(!out.contains("more decisions"), "nothing is omitted: {out}");
}

#[test]
fn the_line_limit_and_every_fit_leave_exact_omitted_totals_and_each_title_once() {
    let mut d = db();
    let now = T0 + 400 * D;
    walk(&d.conn, now);
    let ses = session(&d.conn, "a");
    let (mut standing, mut cli, mut agent) = (vec![], vec![], vec![]);
    for i in 0..4 {
        put(&d.conn, 10 + i, "agent", &format!("Stand {i}"), now - (i + 1) * D, true, 0);
        standing.push(format!("Stand {i}"));
    }
    for i in 0..6 {
        put(&d.conn, 20 + i, "user", &format!("Cli {i}"), now - (i + 1) * D, false, now + 300 * D);
        cli.push(format!("Cli {i}"));
    }
    for i in 0..8 {
        put(&d.conn, 40 + i, "agent", &format!("Agent {i}"), now - (i + 1) * D, false, now + 300 * D);
        agent.push(format!("Agent {i}"));
    }
    let total = (standing.len() + cli.len() + agent.len()) as i64;
    let omitted_of = |out: &str| -> i64 { out.lines().find_map(|l| l.strip_suffix(" more decisions (use memory_recall)")).map_or(0, |n| n.parse().unwrap()) };
    // the line limit: standing fills first, then the CLI group, the agent group gets what is left; the omitted count is exact
    let s = Settings { session_start_decisions: 7, ..Settings::default() };
    let out = start(&mut d.conn, &ses, &s, now);
    assert_eq!(decision_lines(&out).len(), 7, "{out}");
    assert_eq!(omitted_of(&out), total - 7, "{out}");
    for t in &standing {
        assert_eq!(shown(&out, t), 1, "{t} in {out}");
    }
    for t in cli.iter().take(3) {
        assert_eq!(shown(&out, t), 1, "{t} in {out}");
    }
    assert!(agent.iter().all(|t| shown(&out, t) == 0), "the agent group has no room: {out}");
    // control: with a fresh session at every budget, shown lines plus the omitted count are the live total after fitting, a title shows at
    // most once, and the reduction takes agent lines, then CLI lines, then standing lines from each group's end
    // The smallest complete answer is the data block around the omission line alone: 38 + 1 characters of opening tag, the 64 of the
    // intro line and its newline, the body "18 more decisions (use memory_recall)" of 37 and its newline, and 39 of closing tag = 180
    // characters = ceil(180 * 2 / 7) = 52 tokens. From 52 up it fits and the omitted count is exact (at 52 there are no lines and all
    // 18 are omitted); at 51 and below nothing at all is said, and nothing is recorded as delivered.
    let floor = inject::est_tokens(&membaton::sanitize::data_block(&format!("{total} more decisions (use memory_recall)")));
    assert_eq!(floor, 52, "the arithmetic above");
    let mut budgets = vec![100_000u32, 400, 250, 180, 120, 80, 50, 30, 15, 1];
    budgets.extend([floor as u32 - 1, floor as u32, floor as u32 + 1]);
    for max in budgets {
        let mut d = db();
        walk(&d.conn, now);
        let ses = session(&d.conn, "a");
        for i in 0..4 {
            put(&d.conn, 10 + i, "agent", &format!("Stand {i}"), now - (i + 1) * D, true, 0);
        }
        for i in 0..6 {
            put(&d.conn, 20 + i, "user", &format!("Cli {i}"), now - (i + 1) * D, false, now + 300 * D);
        }
        for i in 0..8 {
            put(&d.conn, 40 + i, "agent", &format!("Agent {i}"), now - (i + 1) * D, false, now + 300 * D);
        }
        let s = Settings { session_start_decisions: 18, session_start_max_tokens: max, ..Settings::default() };
        let out = start(&mut d.conn, &ses, &s, now);
        if (max as usize) < floor {
            assert_eq!(out, "", "budget {max} is below the smallest complete answer");
            let rows: i64 = d.conn.query_row("SELECT count(*) FROM delivery", [], |r| r.get(0)).unwrap();
            assert_eq!(rows, 0, "budget {max}: nothing said, nothing delivered");
            continue;
        }
        let lines = decision_lines(&out);
        assert_eq!(lines.len() as i64 + omitted_of(&out), total, "budget {max}: {out}");
        if max as usize == floor {
            assert_eq!((lines.len(), omitted_of(&out)), (0, total), "at the smallest complete answer only the count remains: {out}");
        }
        for t in standing.iter().chain(&cli).chain(&agent) {
            assert!(shown(&out, t) <= 1, "{t} at most once at {max}: {out}");
        }
        let kept = |names: &[String]| names.iter().filter(|t| shown(&out, t) == 1).count();
        let (k_standing, k_cli, k_agent) = (kept(&standing), kept(&cli), kept(&agent));
        assert_eq!(k_standing + k_cli + k_agent, lines.len(), "every line is one of the seeded titles at {max}: {out}");
        if k_standing < standing.len() {
            assert_eq!((k_cli, k_agent), (0, 0), "standing lines go last at {max}: {out}");
        }
        if k_cli < cli.len() {
            assert_eq!(k_agent, 0, "agent lines go before CLI lines at {max}: {out}");
        }
    }
}

#[test]
fn labels_flip_at_the_exact_day_for_standing_and_ordinary_and_a_flag_labels_early() {
    let now = T0 + 400 * D;
    // (days since verification, standing, expected label)
    let cases: [(i64, bool, bool); 8] = [(59, false, false), (60, false, true), (179, true, false), (180, true, true), (179, false, true), (59, true, false), (181, true, true), (0, true, false)];
    for (days, standing, labelled) in cases {
        let mut d = db();
        walk(&d.conn, now);
        let ses = session(&d.conn, "a");
        put(&d.conn, 1, "agent", "Probe", now - days * D, standing, now + 300 * D);
        let out = start(&mut d.conn, &ses, &Settings::default(), now);
        assert_eq!(out.lines().any(|l| l.starts_with("- Probe") && l.contains("[reverify]")), labelled, "{days} days, standing {standing}: {out}");
        assert!(!out.lines().any(|l| l.starts_with("- Probe") && l.contains("[expiring]")), "the legend line is not a label: {out}");
    }
    // a standing row labels early on a conflict or drift flag (any worktree) and on an age flag alone; ordinary rows have no flags
    for kind in ["conflict", "drift", "age"] {
        let mut d = db();
        walk(&d.conn, now);
        let ses = session(&d.conn, "a");
        let id = put(&d.conn, 1, "agent", "Probe", now - D, true, 0);
        put(&d.conn, 2, "agent", "Clean", now - D, true, 0);
        d.conn.execute("INSERT INTO decision_flag(memory_id, kind, worktree_id, at_ms) VALUES (?1, ?2, ?3, 0)", params![id, kind, if kind == "drift" { "other-wt" } else { "" }]).unwrap();
        let out = start(&mut d.conn, &ses, &Settings::default(), now);
        assert!(out.lines().any(|l| l.starts_with("- Probe") && l.contains("[reverify]")), "{kind}: {out}");
        assert!(out.lines().any(|l| l.starts_with("- Clean") && !l.contains("[reverify]")), "{out}");
    }
    // an expiring ordinary decision still carries its own label
    let mut d = db();
    walk(&d.conn, now);
    let ses = session(&d.conn, "a");
    put(&d.conn, 1, "agent", "Soon", now - D, false, now + 14 * D);
    put(&d.conn, 2, "agent", "Later", now - D, false, now + 14 * D + 1);
    let out = start(&mut d.conn, &ses, &Settings::default(), now);
    assert!(out.lines().any(|l| l.starts_with("- Soon") && l.contains("[expiring]")) && out.lines().any(|l| l.starts_with("- Later") && !l.contains("[expiring]")), "{out}");
}

#[test]
fn a_standing_decision_is_marked_in_a_delta_line_and_never_twice() {
    let mut d = db();
    let now = T0 + 10 * D;
    walk(&d.conn, now);
    let a = session(&d.conn, "a");
    let b = session(&d.conn, "b");
    // session b writes two decisions after a's cursor: one standing, one ordinary
    for (seq, title, standing) in [(1, "Std rule", true), (2, "Plain rule", false)] {
        let id = put(&d.conn, seq + 100, "agent", title, now, standing, now + 300 * D);
        d.conn.execute("UPDATE memory SET host = 'codex', session_id = 'b' WHERE id = ?1", [id]).unwrap();
    }
    let _ = b;
    let cx = inject::PromptCtx { session: &a, settings: &Settings::default(), git: None, record: Default::default() };
    let ans = inject::prompt_answer(&mut d.conn, &cx, now).unwrap();
    let lines: Vec<&str> = ans.output.lines().filter(|l| l.starts_with("- [")).collect();
    assert_eq!(lines.len(), 2, "{}", ans.output);
    assert!(lines.iter().filter(|l| l.contains("Std rule")).all(|l| l.starts_with("- [standing decision · codex] ")), "{lines:?}");
    assert!(lines.iter().filter(|l| l.contains("Plain rule")).all(|l| l.starts_with("- [decision · codex] ")), "{lines:?}");
}

#[test]
fn a_decisions_limit_of_zero_shows_no_decision_line_and_a_late_start_adds_no_duplicate() {
    let mut d = db();
    let now = T0 + 10 * D;
    walk(&d.conn, now);
    let a = session(&d.conn, "a");
    put(&d.conn, 1, "user", "Std", now - D, true, now + 300 * D);
    put(&d.conn, 2, "agent", "Plain", now - D, false, now + 300 * D);
    let s = Settings { session_start_decisions: 0, ..Settings::default() };
    let out = start(&mut d.conn, &a, &s, now);
    assert!(!out.contains("Std") && !out.contains("Plain") && !out.contains("Standing decisions"), "{out}");
    assert!(out.lines().any(|l| l == "2 more decisions (use memory_recall)"), "both live decisions are counted as omitted: {out}");
    // the same start again (a resend or a late start) shows each title once and the counts stay exact
    let s = Settings::default();
    let first = start(&mut d.conn, &a, &s, now);
    let again = start(&mut d.conn, &a, &s, now);
    for out in [&first, &again] {
        assert_eq!(shown(out, "Std"), 1, "{out}");
        assert_eq!(shown(out, "Plain"), 1, "{out}");
    }
    // only the random nonce of the data block differs
    let plain = |s: &str| {
        let at = s.find("nonce=").unwrap() + 6;
        s.replace(&s[at..at + 16], "N")
    };
    assert_eq!(plain(&first), plain(&again), "a resend is the same answer");
}
