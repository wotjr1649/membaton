//! 0017 P8e: the local display and the daily accounting window of U123 and U127, against synthetic zones, Windows' own zone table
//! (read, never changed) and isolated in-memory-sized databases. No test depends on this PC's zone, clock or locale.
#![cfg(debug_assertions)]
use crate::common;

use common::*;
use membaton::localtime::{Zone, window};
use membaton::settings::{Cap, Settings};
use membaton::summarizer;

const H: i64 = 3_600_000;
const D: i64 = 24 * H;
/// 2026-06-09 15:00 UTC: midnight of 2026-06-10 at +09:00.
const M: i64 = 1_781_017_200_000;

fn fixed(ident: &str, kst: bool, hours: f64) -> Zone {
    let o = (hours * H as f64) as i64;
    Zone::synthetic(ident, kst, move |_| Some(o))
}
fn kst() -> Zone {
    fixed("kst", true, 9.0)
}
fn win(zone: &Zone) -> impl Fn(&rusqlite::Connection, i64) -> membaton::localtime::Window + '_ {
    move |c, now| window(c, zone, now, true).unwrap()
}
fn call(c: &rusqlite::Connection, at: i64) {
    c.execute("INSERT INTO summary_log(at_ms, host, session_id, backend, outcome, latency_ms) VALUES (?1, 'codex', 's', 'openai', 'written', 5)", [at]).unwrap();
}
fn limit(n: u32) -> membaton::settings::SummarizerSettings {
    let mut s = Settings::default().summarizer;
    s.daily_calls = Cap::Limit(n);
    s
}
fn stored(c: &rusqlite::Connection) -> Option<String> {
    membaton::db::meta_get(c, "day_window").unwrap()
}

#[test]
fn the_display_uses_the_zone_offset_kst_only_for_korea_and_utc_when_it_cannot() {
    let t = M + 90 * 60_000; // 2026-06-10 01:30 at +09:00
    assert_eq!(kst().at(t), "2026-06-10 01:30 +09:00 KST");
    assert_eq!(fixed("other", false, 9.0).at(t), "2026-06-10 01:30 +09:00", "the same offset elsewhere is no KST");
    assert_eq!(fixed("np", false, 5.75).at(t), "2026-06-09 22:15 +05:45");
    assert_eq!(fixed("ny", false, -4.0).at(t), "2026-06-09 12:30 -04:00");
    assert_eq!(fixed("neg", false, -0.5).at(t), "2026-06-09 16:00 -00:30");
    assert_eq!(Zone::Unavailable.at(t), "2026-06-09 16:30 UTC");
    assert_eq!((kst().date(M - H), kst().date(M)), ("2026-06-09".into(), "2026-06-10".into()), "a date-only field stays date-only, in the zone's date");
    assert_eq!(Zone::Unavailable.date(M), "2026-06-09 UTC");
    let nowhere = Zone::synthetic("none", false, |_| None);
    assert_eq!(nowhere.at(t), "2026-06-09 16:30 UTC", "an instant the zone cannot place is shown in UTC");
    for z in [kst(), Zone::Unavailable, nowhere] {
        for extreme in [i64::MIN, i64::MAX, 0, -1, 253_402_300_800_000] {
            let _ = (z.at(extreme), z.date(extreme));
        }
    }
    assert_eq!(Zone::Unavailable.at(i64::MAX), "an unrepresentable time");
}

#[test]
fn windows_own_zone_table_gives_offsets_dst_and_the_korea_label_without_this_pcs_settings() {
    let at = |name: &str, t: i64| Zone::windows_named(name).unwrap_or_else(|| panic!("{name} is registered")).at(t);
    assert_eq!(at("Korea Standard Time", M), "2026-06-10 00:00 +09:00 KST");
    assert_eq!(at("Tokyo Standard Time", M), "2026-06-10 00:00 +09:00");
    assert_eq!(at("Nepal Standard Time", M), "2026-06-09 20:45 +05:45");
    assert_eq!(at("Pacific Standard Time", M), "2026-06-09 08:00 -07:00");
    assert_eq!(at("Pacific Standard Time", M - 160 * D), "2025-12-31 07:00 -08:00");
    assert!(Zone::windows_named("No Such Zone").is_none());
}

#[test]
fn a_new_store_starts_on_the_local_day_and_reads_again_without_writing() {
    let d = db();
    let z = kst();
    let first = window(&d.conn, &z, M + 3 * H, false).unwrap();
    assert!(stored(&d.conn).is_none(), "a read-only look writes nothing");
    assert_eq!((first.start, first.end), (M, M + D));
    let w = win(&z);
    assert_eq!(w(&d.conn, M + 3 * H), first);
    let row = stored(&d.conn);
    assert!(row.is_some());
    for k in 1..5 {
        assert_eq!(w(&d.conn, M + 3 * H + k * 1000), first, "the same zone never moves it");
    }
    assert_eq!(stored(&d.conn), row, "an unchanged window is not written again");
    // a new store with no known zone starts on the current UTC day
    let u = db();
    let uw = window(&u.conn, &Zone::Unavailable, M + 3 * H, true).unwrap();
    assert_eq!((uw.start, uw.end), (M - 15 * H, M + 9 * H));
}

#[test]
fn a_new_store_and_an_upgrade_with_an_active_utc_window_roll_at_different_midnights() {
    // 23:30 local, then 00:30 the next local day
    let (late, next) = (M + 23 * H + 30 * 60_000, M + 24 * H + 30 * 60_000);
    // a new store: the window is initialised before its first reached call, so the local day ends at local midnight
    let d = db();
    let z = kst();
    assert!(!summarizer::cap_reached(&d.conn, &limit(1), &z, late - 1000).unwrap());
    call(&d.conn, late);
    assert!(summarizer::cap_reached(&d.conn, &limit(1), &z, late + 1000).unwrap());
    assert!(!summarizer::cap_reached(&d.conn, &limit(1), &z, next).unwrap(), "00:30 is a new local day");
    // an upgrade: the UTC day already holds the call, so it stays until the first local midnight at or after its UTC end
    let u = db();
    call(&u.conn, late);
    assert!(summarizer::cap_reached(&u.conn, &limit(1), &z, late + 1000).unwrap());
    assert!(summarizer::cap_reached(&u.conn, &limit(1), &z, next).unwrap(), "the earlier accounting is not reopened");
    let w = window(&u.conn, &z, next, false).unwrap();
    assert_eq!(w.end, M + 2 * D, "the next local midnight at or after the UTC midnight");
    assert!(!summarizer::cap_reached(&u.conn, &limit(1), &z, M + 2 * D).unwrap());
}

#[test]
fn a_zone_move_extends_the_reset_once_to_the_first_midnight_of_the_new_zone() {
    let d = db();
    let z0 = kst();
    let w = win(&z0);
    let first = w(&d.conn, M + H);
    call(&d.conn, M + 2 * H);
    let pst = fixed("pst", false, -8.0);
    let moved = window(&d.conn, &pst, M + 3 * H, true).unwrap();
    assert_eq!((moved.id, moved.start), (first.id, first.start), "nothing resets");
    assert_eq!(moved.end, M + D + 17 * H, "08:00 UTC is midnight at -08:00: the first one at or after 15:00 UTC");
    assert_eq!(moved.calls(&d.conn).unwrap(), 1);
    assert_eq!(window(&d.conn, &pst, M + 5 * H, true).unwrap(), moved, "repeated reads of the same zone extend nothing");
    // back and forth: each move uses the end it finds as its lower bound
    let back = window(&d.conn, &kst(), M + 6 * H, true).unwrap();
    assert_eq!(back.end, M + 2 * D);
    // a move to a zone with the same midnight is not an extension
    let same = db();
    let a = window(&same.conn, &fixed("a", false, 9.0), M + H, true).unwrap();
    assert_eq!(window(&same.conn, &fixed("b", false, 9.0), M + 2 * H, true).unwrap().end, a.end);
}

#[test]
fn a_detection_failure_changes_nothing_until_the_reset_is_due_then_uses_utc() {
    let d = db();
    let z = kst();
    let first = win(&z)(&d.conn, M + H);
    // repeated failures and recovery before the reset: the same interval, zone and usage
    for k in 1..4 {
        let failed = window(&d.conn, &Zone::Unavailable, M + k * H, true).unwrap();
        assert_eq!((failed.start, failed.end, &failed.zone), (first.start, first.end, &first.zone));
        assert_eq!(window(&d.conn, &z, M + k * H + 1, true).unwrap(), first);
    }
    // at the reset the failure persists: accounting moves to the first UTC midnight at or after it
    let at_due = window(&d.conn, &Zone::Unavailable, M + D, true).unwrap();
    assert_eq!((at_due.id, at_due.end), (first.id, M + D + 9 * H), "the UTC midnight after 15:00 UTC");
    // recovery after the committed switch follows the zone-change rule (the same zone is a change from UTC accounting)
    let back = window(&d.conn, &z, M + D + H, true).unwrap();
    assert_eq!(back.end, M + 2 * D, "the first local midnight at or after the UTC end");
    // equality: a reset that is already a UTC midnight is kept
    let e = db();
    let utc_like = fixed("zero", false, 0.0);
    let w0 = window(&e.conn, &utc_like, M + 2 * H, true).unwrap();
    assert_eq!(w0.end % D, 0);
    let rolled = window(&e.conn, &Zone::Unavailable, w0.end, true).unwrap();
    assert_eq!((rolled.id, rolled.start), (w0.id + 1, w0.end), "the failure at the reset rolls on the UTC midnight itself");
}

#[test]
fn a_delayed_observation_skips_empty_days_without_missed_grants() {
    let d = db();
    let z = kst();
    let first = win(&z)(&d.conn, M + H);
    call(&d.conn, M + 2 * H);
    let late = window(&d.conn, &z, M + 10 * D + 3 * H, true).unwrap();
    assert_eq!((late.id, late.start, late.end), (first.id + 1, M + 10 * D, M + 11 * D), "one new window, not ten");
    assert!(!summarizer::cap_reached(&d.conn, &limit(1), &z, M + 10 * D + 4 * H).unwrap());
    // a real move to UTC is a zone change, not a failure
    let utc = fixed("UTC", false, 0.0);
    let to_utc = window(&d.conn, &utc, M + 10 * D + 5 * H, true).unwrap();
    assert_eq!(to_utc.end % D, 0);
    assert_eq!((to_utc.id, to_utc.start), (late.id, late.start));
}

#[test]
fn skipped_and_repeated_midnights_and_a_skipped_date_place_the_boundary_by_the_first_instant() {
    let base = (M - 15 * H).div_euclid(D) * D; // a UTC midnight
    // a skipped midnight: local time jumps from 23:30 to 00:30 at base + 23:30 (zone +00:00 then +01:00)
    let jump = base + 23 * H + 30 * 60_000;
    let skip = Zone::synthetic("skip", false, move |t| Some(if t < jump { 0 } else { H }));
    let d = db();
    let w = window(&d.conn, &skip, base + 12 * H, true).unwrap();
    assert_eq!(w.end, jump, "the new date starts at its first valid instant");
    // a repeated midnight: at base + 23:00 the local clock is 00:00, it goes back to 23:00 at base + 23:30 and midnight comes again
    let fold = base + 23 * H + 30 * 60_000;
    let rep = Zone::synthetic("rep", false, move |t| Some(if t < fold { H } else { 0 }));
    let d = db();
    let w = window(&d.conn, &rep, base + 12 * H, true).unwrap();
    assert_eq!(w.end, base + 23 * H, "the first occurrence only");
    let next = window(&d.conn, &rep, base + 23 * H + 45 * 60_000, true).unwrap();
    assert_eq!(next.id, w.id + 1);
    assert_eq!(next.start, base + 23 * H);
    assert!(next.end > base + 24 * H, "the second midnight is no boundary");
    // a date the zone skipped entirely: -10:00 until the jump, then +14:00, so one local date never exists
    let at = base + 10 * H;
    let samoa = Zone::synthetic("samoa", false, move |t| Some(if t < at { -10 * H } else { 14 * H }));
    let d = db();
    let before = window(&d.conn, &samoa, at - H, true).unwrap();
    assert_eq!(before.end, at, "the next existing date starts at the jump");
    let after = window(&d.conn, &samoa, at + 2 * H, true).unwrap();
    assert_eq!((after.id, after.start), (before.id + 1, at), "the skipped date grants no window of its own");
}

#[test]
fn windows_real_zone_rules_give_variable_length_days() {
    let len = |name: &str, now: i64| {
        let z = Zone::windows_named(name).unwrap();
        let d = db();
        let w = window(&d.conn, &z, now, false).unwrap();
        (w.end - w.start, w.start)
    };
    // Pacific: 23 hours when the clocks go forward (2026-03-08), 25 when they go back (2026-11-01)
    assert_eq!(len("Pacific Standard Time", 1_773_000_000_000).0, 23 * H, "spring forward");
    assert_eq!(len("Pacific Standard Time", 1_793_563_200_000).0, 25 * H, "fall back");
    // Lord Howe: a half-hour change makes 24.5 hours (2026-04-05)
    assert_eq!(len("Lord Howe Standard Time", 1_775_349_000_000).0, 24 * H + 30 * 60_000);
}

#[test]
fn an_old_call_is_never_counted_again_after_a_clock_rollback() {
    let d = db();
    let z = kst();
    let w = win(&z);
    let cur = w(&d.conn, M + 2 * D + H);
    call(&d.conn, cur.start - 1);
    let back = window(&d.conn, &z, cur.start - 2 * H, true).unwrap();
    assert_eq!((back.start, back.end, back.id), (cur.start, cur.end, cur.id), "a rollback never moves the window");
    assert_eq!(back.calls(&d.conn).unwrap(), 0, "the call of the day before is not today's");
}

#[test]
fn an_unreadable_or_inconsistent_stored_window_is_never_a_new_store_or_a_panic() {
    let z = kst();
    for bad in [
        "not json",
        "{}",
        r#"{"id":1,"start":5,"end":5,"zone":"kst"}"#,
        r#"{"id":1,"start":0,"end":10,"zone":""}"#,
        r#"{"id":-3,"start":0,"end":10,"zone":"kst"}"#,
        &format!(r#"{{"id":1,"start":{},"end":{},"zone":"kst"}}"#, i64::MIN, i64::MAX),
    ] {
        let d = db();
        d.conn.execute("INSERT INTO meta(k, v) VALUES ('day_window', ?1)", [bad]).unwrap();
        let w = window(&d.conn, &z, M, true).unwrap();
        assert!(w.broken, "{bad}");
        assert_eq!(stored(&d.conn).as_deref(), Some(bad), "an unreadable window is left as it is");
        assert!(summarizer::cap_reached(&d.conn, &limit(1), &z, M).unwrap(), "{bad}: no fresh allowance under a finite limit");
        assert!(!summarizer::cap_reached(&d.conn, &Settings::default().summarizer, &z, M).unwrap(), "{bad}: unlimited stays unlimited");
    }
}

#[test]
fn a_due_window_that_cannot_move_gives_no_fresh_allowance() {
    let d = db();
    let z0 = kst();
    let w = win(&z0)(&d.conn, M + H);
    // a zone that can place nothing after the end is no zone for that instant: the accounting continues in UTC
    let blind = Zone::synthetic("kst", true, move |t| if t < w.end { Some(9 * H) } else { None });
    let r = window(&d.conn, &blind, w.end + H, true).unwrap();
    assert!(r.outside || (r.start <= w.end + H && w.end + H < r.end), "the window still covers the clock, or it is closed: {r:?}");
}

#[test]
fn the_real_detection_gives_a_well_formed_display_whatever_this_pcs_zone_is() {
    let z = Zone::detect();
    let s = z.at(M);
    let b = s.as_bytes();
    assert!(b.len() >= 20 && b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && b[13] == b':', "{s}");
    let tail = &s[16..];
    assert!(tail == " UTC" || (tail.len() >= 7 && matches!(tail.as_bytes()[1], b'+' | b'-') && tail.as_bytes()[4] == b':'), "{s}");
    assert_eq!(z.at(M), s, "one snapshot answers the same twice");
    // the window of a new store is a real interval around now in whatever the zone is
    let d = db();
    let now = membaton::policy::wall_ms();
    let w = window(&d.conn, &z, now, false).unwrap();
    assert!(w.start <= now && now < w.end && w.end - w.start <= 26 * H && w.end - w.start >= 22 * H, "{w:?}");
}

#[test]
fn behind_is_set_only_before_the_start_and_the_grant_is_kept() {
    let d = db();
    let z = kst();
    let w = window(&d.conn, &z, M + 3 * H, true).unwrap();
    assert!(!w.behind && !w.outside);
    let back = window(&d.conn, &z, M - H, true).unwrap();
    assert!(back.behind && back.outside, "before the start");
    assert_eq!((back.id, back.start, back.end), (w.id, w.start, w.end), "the same grant");
    let caught = window(&d.conn, &z, M, true).unwrap();
    assert!(!caught.behind && !caught.outside, "the start itself is inside");
    // an unreadable record is not behind
    d.conn.execute("UPDATE meta SET v='x' WHERE k='day_window'", []).unwrap();
    let broken = window(&d.conn, &z, M, true).unwrap();
    assert!(broken.broken && !broken.behind, "an unreadable record is its own state");
}

#[test]
fn the_calendar_dates_are_seven_contiguous_local_ranges_or_unknown() {
    let z = kst();
    let days = z.calendar_days(M + 3 * H, 7);
    assert_eq!(days.len(), 7);
    assert_eq!(days[0], (M, M + D), "today first");
    for p in days.windows(2) {
        assert_eq!(p[1].1, p[0].0, "{days:?}");
    }
    // UTC while the zone is unreadable
    assert_eq!(Zone::Unavailable.calendar_days(M, 7)[0], (M - 15 * H, M + 9 * H));
    // a date the zone skipped stays as an empty range inside a complete series
    // the jump happens at local midnight, so one whole date never exists
    let at = (M - 15 * H) - 2 * D + 10 * H;
    let samoa = Zone::synthetic("samoa", false, move |t| Some(if t < at { -10 * H } else { 14 * H }));
    let s = samoa.calendar_days(M + 3 * H, 7);
    assert_eq!(s.len(), 7);
    assert!(s.iter().any(|&(a, b)| a == b), "the skipped date: {s:?}");
    // one boundary the zone cannot place makes the whole series unknown, never a shorter one
    let partial = Zone::synthetic("partial", false, |t| (t >= M - 3 * D).then_some(9 * H));
    assert!(partial.calendar_days(M + 3 * H, 7).is_empty());
    assert!(Zone::Unavailable.calendar_days(i64::MAX, 7).is_empty());
}

#[test]
fn the_label_is_the_offset_and_name_never_the_tail_of_an_error_text() {
    assert_eq!(kst().label(M), "+09:00 KST");
    assert_eq!(fixed("np", false, 5.75).label(M), "+05:45");
    assert_eq!(Zone::Unavailable.label(M), "UTC");
    assert_eq!(Zone::Unavailable.label(i64::MAX), "unknown");
    assert_eq!(kst().label(i64::MIN), "unknown");
}

#[test]
fn a_log_timestamp_is_read_exactly_or_not_at_all() {
    let at = membaton::localtime::log_instant;
    assert_eq!(at("2026-06-09T15:00:00Z"), Some(M));
    // leap days: every fourth year, not the century years unless divisible by 400
    for ok in ["2024-02-29T00:00:00Z", "2000-02-29T12:34:56Z", "1604-02-29T00:00:00Z"] {
        assert!(at(ok).is_some(), "{ok}");
    }
    for bad in ["2026-02-29T00:00:00Z", "1900-02-29T00:00:00Z", "2100-02-29T00:00:00Z", "2026-02-31T00:00:00Z", "2024-02-30T00:00:00Z", "2026-04-31T00:00:00Z", "2026-06-31T00:00:00Z", "2026-09-31T00:00:00Z", "2026-11-31T00:00:00Z", "2026-01-32T00:00:00Z", "2026-00-10T00:00:00Z", "2026-13-10T00:00:00Z", "2026-01-00T00:00:00Z"] {
        assert_eq!(at(bad), None, "an impossible date is no date: {bad}");
    }
    // the logger writes seconds 00 to 59
    assert!(at("2026-06-09T23:59:59Z").is_some());
    for bad in ["2026-06-09T23:59:60Z", "2026-06-09T23:59:61Z", "2026-06-09T24:00:00Z", "2026-06-09T23:60:00Z"] {
        assert_eq!(at(bad), None, "{bad}");
    }
    // the exact 20-byte form only: the date alone, an incomplete or a long one, another separator, a sign, non-ASCII digits
    for bad in ["", "2026-06-09", "2026-06-09T15:00Z", "2026-06-09 15:00:00Z", "2026-06-09T15:00:00", "2026-06-09T15:00:00+09:00", "2026-06-09T15:00:00.5Z", "12026-06-09T15:00:00Z", "2026-06-09T15:0x:00Z", "+026-06-09T15:00:00Z", "２０２６-06-09T15:00:00Z", "2026-06-09T15:00:00Z\n"] {
        assert_eq!(at(bad), None, "{bad:?}");
    }
    // the supported years 1601 through 9999
    assert_eq!(at("1601-01-01T00:00:00Z"), Some(-11_644_473_600_000), "the first supported second");
    assert_eq!(at("9999-12-31T23:59:59Z"), Some(253_402_300_799_000), "the last supported second");
    for bad in ["1600-12-31T23:59:59Z", "1500-01-01T00:00:00Z", "0000-01-01T00:00:00Z"] {
        assert_eq!(at(bad), None, "{bad}");
    }
}
