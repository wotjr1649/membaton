//! Windows local time for display and daily accounting (0017 P8e, U123 and U127). Stored and wire times stay UTC milliseconds;
//! this module only presents them and places the daily accounting window.
//!
//! A [Zone] is one snapshot of the current Windows dynamic time-zone configuration, or [Zone::Unavailable] when it cannot be read;
//! an operation takes one snapshot and uses it throughout. The offset is derived at the represented instant by the system's own
//! conversion (historical and fractional offsets included); no zone is inferred from a locale. The daily window ([Window]) is a
//! half-open UTC interval persisted in `meta`: it moves only at its end, or to the first valid midnight of a changed zone at or
//! after that end (a failure to detect the zone changes nothing until the end is due, then accounting uses UTC).

use crate::db;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::sync::Arc;
use windows_sys::Win32::Foundation::SYSTEMTIME;
#[cfg(debug_assertions)]
use windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation;
use windows_sys::Win32::System::Time::{DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx, TIME_ZONE_ID_INVALID};

pub const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;
/// Scan step when a day start is searched; a repeated hour or a gap is never shorter.
const STEP: i64 = 15 * 60_000;
/// The first instant Windows time-zone conversion accepts (1601-01-01) and the end of year 9999.
const MIN_MS: i64 = -11_644_473_600_000;
const MAX_MS: i64 = 253_402_300_799_999;
/// The `meta` key of the persisted window.
const KEY: &str = "day_window";
/// The zone identity of UTC accounting that no Windows setting named: a legacy window, a new store with no known zone, a failure that lasted.
const UTC_IDENT: &str = "!utc";
/// Windows' key name of Korea's zone, the only one shown as KST.
const KOREA: &str = "Korea Standard Time";

type Conv = Arc<dyn Fn(i64) -> Option<i64> + Send + Sync>;

/// A readable zone: its identity, whether it is Korea's, and the offset in milliseconds at a UTC instant (None: not representable).
#[derive(Clone)]
pub struct Known {
    ident: String,
    kst: bool,
    conv: Conv,
}

#[derive(Clone)]
pub enum Zone {
    /// The configuration could not be read (or converted): shown as UTC, accounted in UTC once a pending reset is due.
    Unavailable,
    Known(Known),
}

fn civil_days(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn days_civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn system_time(ms: i64) -> Option<SYSTEMTIME> {
    if !(MIN_MS..=MAX_MS).contains(&ms) {
        return None;
    }
    let (days, rem) = (ms.div_euclid(DAY), ms.rem_euclid(DAY));
    let (y, m, d) = days_civil(days);
    Some(SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: (days + 4).rem_euclid(7) as u16,
        wDay: d as u16,
        wHour: (rem / HOUR) as u16,
        wMinute: (rem / 60_000 % 60) as u16,
        wSecond: (rem / 1000 % 60) as u16,
        wMilliseconds: (rem % 1000) as u16,
    })
}

fn local_ms(t: &SYSTEMTIME) -> i64 {
    civil_days(i64::from(t.wYear), i64::from(t.wMonth), i64::from(t.wDay)) * DAY + i64::from(t.wHour) * HOUR + i64::from(t.wMinute) * 60_000 + i64::from(t.wSecond) * 1000 + i64::from(t.wMilliseconds)
}

fn text(w: &[u16]) -> String {
    String::from_utf16_lossy(&w[..w.iter().position(|&c| c == 0).unwrap_or(w.len())])
}

fn ymd(ms: i64) -> String {
    let (y, m, d) = days_civil(ms.div_euclid(DAY));
    format!("{y:04}-{m:02}-{d:02}")
}

impl Zone {
    /// The current zone configuration of this PC, read once: the caller keeps the snapshot for the whole operation. Debug builds
    /// first look at this thread's test zone ([set_test_zone]).
    pub fn detect() -> Zone {
        #[cfg(debug_assertions)]
        if let Some(z) = TEST_ZONE.with(|t| t.borrow().clone()) {
            return z;
        }
        // SAFETY: all-zero is a valid DYNAMIC_TIME_ZONE_INFORMATION (integers and arrays).
        let mut tz: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a writable DYNAMIC_TIME_ZONE_INFORMATION.
        if unsafe { GetDynamicTimeZoneInformation(&mut tz) } == TIME_ZONE_ID_INVALID {
            return Zone::Unavailable;
        }
        let z = Zone::windows(tz);
        // a configuration that cannot convert the present is not a usable zone
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
        if z.offset(now).is_some() { z } else { Zone::Unavailable }
    }

    fn windows(tz: DYNAMIC_TIME_ZONE_INFORMATION) -> Zone {
        let key = text(&tz.TimeZoneKeyName);
        let date = |s: &SYSTEMTIME| format!("{}.{}.{}.{}.{}", s.wMonth, s.wDay, s.wDayOfWeek, s.wHour, s.wMinute);
        // a configuration without a key name is identified by its rules
        let ident = if key.is_empty() {
            format!("rules:{}:{}:{}:{}:{}:{}:{}:{}", tz.Bias, tz.StandardBias, tz.DaylightBias, date(&tz.StandardDate), date(&tz.DaylightDate), text(&tz.StandardName), text(&tz.DaylightName), tz.DynamicDaylightTimeDisabled)
        } else {
            format!("{key}:{}", tz.DynamicDaylightTimeDisabled)
        };
        let conv: Conv = Arc::new(move |utc| {
            let st = system_time(utc)?;
            let mut local = st;
            // SAFETY: valid pointers to a zone, a UTC time and a writable local time.
            if unsafe { SystemTimeToTzSpecificLocalTimeEx(&tz, &st, &mut local) } == 0 {
                return None;
            }
            Some(local_ms(&local) - utc).filter(|o| o.unsigned_abs() <= 26 * HOUR as u64)
        });
        Zone::Known(Known { ident, kst: key == KOREA, conv })
    }

    /// Debug builds only: a zone registered in Windows by its key name (reads the system's table, changes nothing).
    #[cfg(debug_assertions)]
    pub fn windows_named(key: &str) -> Option<Zone> {
        (0..)
            .map_while(|i| {
                // SAFETY: all-zero is a valid DYNAMIC_TIME_ZONE_INFORMATION.
                let mut tz: DYNAMIC_TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
                // SAFETY: a writable DYNAMIC_TIME_ZONE_INFORMATION; a non-zero result ends the enumeration.
                (unsafe { EnumDynamicTimeZoneInformation(i, &mut tz) } == 0).then_some(tz)
            })
            .find(|tz| text(&tz.TimeZoneKeyName).eq_ignore_ascii_case(key))
            .map(Zone::windows)
    }

    /// Debug builds only: a zone defined by its offset in milliseconds at a UTC instant (rules Windows does not have, such as a skipped date).
    #[cfg(debug_assertions)]
    pub fn synthetic(ident: &str, kst: bool, offset: impl Fn(i64) -> Option<i64> + Send + Sync + 'static) -> Zone {
        Zone::Known(Known { ident: ident.into(), kst, conv: Arc::new(offset) })
    }

    /// The zone the accounting uses: this one, or UTC while it cannot be read.
    fn accounting(&self) -> Zone {
        match self {
            Zone::Known(_) => self.clone(),
            Zone::Unavailable => Zone::Known(Known { ident: UTC_IDENT.into(), kst: false, conv: Arc::new(|_| Some(0)) }),
        }
    }

    fn ident(&self) -> &str {
        match self {
            Zone::Known(k) => &k.ident,
            Zone::Unavailable => UTC_IDENT,
        }
    }

    fn offset(&self, utc: i64) -> Option<i64> {
        match self {
            Zone::Known(k) if (MIN_MS..=MAX_MS).contains(&utc) => (k.conv)(utc),
            _ => None,
        }
    }

    /// The local civil day number (days since 1970-01-01) of a UTC instant.
    fn day_no(&self, utc: i64) -> Option<i64> {
        Some(utc.checked_add(self.offset(utc)?)?.div_euclid(DAY))
    }

    /// The first instant at which the local date is D or later: the first valid instant of D (a skipped midnight), its first
    /// occurrence (a repeated one), or the start of the next date (a date the zone skipped).
    fn first_of(&self, d: i64) -> Option<i64> {
        let base = d.checked_mul(DAY)?;
        let mut a = base.checked_sub(self.offset(base)?)?.checked_sub(6 * HOUR)?;
        let mut back = 0;
        while self.day_no(a)? >= d {
            // the estimate was late (an offset that moved): look earlier, a bounded number of times
            back += 1;
            a = a.checked_sub(6 * HOUR).filter(|_| back <= 8)?;
        }
        let (origin, mut b) = (a, a);
        while self.day_no(b)? < d {
            a = b;
            b = b.checked_add(STEP).filter(|b| b - origin <= 4 * DAY)?;
        }
        // a is before the date, b at or after it, within one step: the instant to the millisecond
        while b - a > 1 {
            let m = a + (b - a) / 2;
            if self.day_no(m)? >= d { b = m } else { a = m }
        }
        Some(b)
    }

    /// The first instant of the local date of `t`.
    fn day_start(&self, t: i64) -> Option<i64> {
        self.first_of(self.day_no(t)?)
    }

    /// The first valid local midnight at or after `r` (equal counts; a repeated midnight counts once, a skipped date never).
    fn start_from(&self, r: i64) -> Option<i64> {
        let d0 = self.day_no(r)?;
        for d in d0..=d0.checked_add(4)? {
            let s = self.first_of(d)?;
            if s >= r {
                return Some(s);
            }
        }
        None
    }

    /// `YYYY-MM-DD HH:MM +09:00` of a UTC instant in this zone (the offset, and KST after it for Korea); the UTC time with the label
    /// UTC when the zone cannot place it.
    pub fn at(&self, utc: i64) -> String {
        let shown = |ms: i64, tail: &str| {
            let min = ms.rem_euclid(DAY) / 60_000;
            format!("{} {:02}:{:02}{tail}", ymd(ms), min / 60, min % 60)
        };
        match (self, self.offset(utc)) {
            (Zone::Known(k), Some(o)) => {
                let m = (o + 30_000).div_euclid(60_000);
                shown(utc + o, &format!(" {}{:02}:{:02}{}", if m < 0 { '-' } else { '+' }, m.unsigned_abs() / 60, m.unsigned_abs() % 60, if k.kst { " KST" } else { "" }))
            }
            _ if (MIN_MS..=MAX_MS).contains(&utc) => shown(utc, " UTC"),
            _ => "an unrepresentable time".into(),
        }
    }

    /// The offset and label of a UTC instant as `at` shows them after the time (`+09:00 KST`, `UTC`).
    pub fn label(&self, utc: i64) -> String {
        let shown = self.at(utc);
        // an unrepresentable instant has no time to take the label from
        if shown.as_bytes().get(4) == Some(&b'-') { shown[17..].to_string() } else { "unknown".into() }
    }

    /// The `n` local calendar dates ending with the one of `now`, newest first, each as its half-open UTC range (a date the zone
    /// skipped is an empty range; UTC while the zone cannot be read). Empty when any boundary cannot be placed, so a series is
    /// complete or unknown, never shorter. Reporting only.
    pub fn calendar_days(&self, now: i64, n: i64) -> Vec<(i64, i64)> {
        let a = self.accounting();
        let bounds = a.day_no(now).and_then(|today| (0..=n).map(|j| a.first_of(today.checked_add(1)?.checked_sub(j)?)).collect::<Option<Vec<_>>>());
        bounds.map_or_else(Vec::new, |b| b.windows(2).map(|p| (p[1], p[0])).collect())
    }

    /// `YYYY-MM-DD` of a UTC instant in this zone; the UTC date with the label UTC when the zone cannot place it.
    pub fn date(&self, utc: i64) -> String {
        match (self, self.offset(utc)) {
            (Zone::Known(_), Some(o)) => ymd(utc + o),
            _ if (MIN_MS..=MAX_MS).contains(&utc) => format!("{} UTC", ymd(utc)),
            _ => "an unrepresentable date".into(),
        }
    }

    /// Both instants have the same date in this zone (in UTC while it cannot place them).
    pub fn same_day(&self, a: i64, b: i64) -> bool {
        let day = |t: i64| self.day_no(t).unwrap_or_else(|| t.div_euclid(DAY));
        day(a) == day(b)
    }
}

#[cfg(debug_assertions)]
thread_local! {
    static TEST_ZONE: std::cell::RefCell<Option<Zone>> = const { std::cell::RefCell::new(None) };
}

/// Debug builds only: the zone `Zone::detect` returns on this thread until the guard drops (no process-wide state).
#[cfg(debug_assertions)]
pub fn set_test_zone(z: Zone) -> TestZone {
    TestZone(TEST_ZONE.with(|t| t.replace(Some(z))))
}

#[cfg(debug_assertions)]
pub struct TestZone(Option<Zone>);

#[cfg(debug_assertions)]
impl Drop for TestZone {
    fn drop(&mut self) {
        TEST_ZONE.with(|t| *t.borrow_mut() = self.0.take());
    }
}

/// The persisted accounting window: a half-open UTC interval `[start, end)` with a nondecreasing identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub id: i64,
    pub start: i64,
    pub end: i64,
    /// The zone the end was placed in (Windows' key name with its daylight switch, or UTC_IDENT).
    pub zone: String,
    /// The stored window could not be read: it counts as no allowance, never as a fresh one.
    pub broken: bool,
    /// The clock read is before the window's start (set back): the grant is kept and the automatic summaries under a finite daily
    /// limit wait until the clock catches up (not stored).
    pub behind: bool,
    /// The clock read is outside the window (`behind`, or its end is due and could not be moved): calls made now are not dated
    /// inside it, so no allowance is given (not stored).
    pub outside: bool,
}

/// Stored times beyond this are not a window (arithmetic on them could overflow).
const SANE: i64 = i64::MAX / 4;

impl Window {
    fn broken(now: i64) -> Window {
        Window { id: now.div_euclid(DAY), start: i64::MIN, end: now, zone: String::new(), broken: true, behind: false, outside: false }
    }

    fn parse(s: &str) -> Option<Window> {
        let v: Value = serde_json::from_str(s).ok()?;
        let n = |k: &str| v[k].as_i64();
        let w = Window { id: n("id")?, start: n("start")?, end: n("end")?, zone: v["zone"].as_str()?.to_string(), broken: false, behind: false, outside: false };
        let sane = |t: i64| (-SANE..=SANE).contains(&t);
        (w.id >= 0 && sane(w.start) && sane(w.end) && w.start < w.end && !w.zone.is_empty()).then_some(w)
    }

    fn put(&self, conn: &Connection) -> rusqlite::Result<()> {
        let v = json!({"id": self.id, "start": self.start, "end": self.end, "zone": self.zone});
        conn.execute("INSERT INTO meta(k, v) VALUES (?1, ?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", [KEY, &v.to_string()])?;
        Ok(())
    }

    /// Whether a call dated `at` counts in this window.
    pub fn counts(&self, at: i64) -> bool {
        (self.start..self.end).contains(&at)
    }

    /// The reached calls dated in this window.
    pub fn calls(&self, conn: &Connection) -> rusqlite::Result<i64> {
        conn.query_row("SELECT count(*) FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= ?1 AND at_ms < ?2", [self.start, self.end], |r| r.get(0))
    }

}

/// The accounting window at `now` for this zone snapshot, written when `write` and it changed (a read-only caller never writes).
/// A new store starts on the current local day (UTC while the zone is unknown); a store that already holds the earlier UTC
/// accounting (a reached call, a daily notice mark or a receipt of today's UTC day) keeps that day and moves it to local midnight
/// as a zone change. An unreadable stored window is returned `broken`, never as a new store.
pub fn window(conn: &Connection, zone: &Zone, now: i64, write: bool) -> rusqlite::Result<Window> {
    let (mut w, fresh) = match db::meta_get(conn, KEY)? {
        Some(s) => match Window::parse(&s) {
            Some(w) => (w, false),
            None => return Ok(Window::broken(now)),
        },
        None => (fresh(conn, zone, now)?, true),
    };
    let before = w.clone();
    advance(&mut w, zone, now);
    if write && (fresh || w != before) {
        w.put(conn)?;
    }
    w.behind = now < w.start;
    w.outside = w.behind || now >= w.end;
    Ok(w)
}

/// Starts the current window for a store that has none, in the caller's transaction (a reached manual attempt dated `at` that comes
/// first). An existing window, even a future one, is left as it is.
pub fn start_missing(conn: &Connection, zone: &Zone, at: i64) -> rusqlite::Result<()> {
    if db::meta_get(conn, KEY)?.is_none() {
        window(conn, zone, at, true)?;
    }
    Ok(())
}

/// The window a store without one starts on.
fn fresh(conn: &Connection, zone: &Zone, now: i64) -> rusqlite::Result<Window> {
    let (id, u) = (now.div_euclid(DAY), now.div_euclid(DAY).saturating_mul(DAY));
    // the earlier accounting is in use: a reached call of today's UTC day, a daily notice shown in it, or a receipt of its day number
    let used: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM summary_log WHERE latency_ms IS NOT NULL AND at_ms >= ?1 AND at_ms < ?3)
             OR EXISTS(SELECT 1 FROM meta WHERE k LIKE 'summary\\_notice\\_cap\\_%' ESCAPE '\\' AND CAST(v AS INTEGER) >= ?1)
             OR EXISTS(SELECT 1 FROM meta WHERE k LIKE 'summary\\_notice\\_stop\\_%' ESCAPE '\\' AND CAST(substr(v, instr(v, ' ') + 1) AS INTEGER) >= ?1)
             OR EXISTS(SELECT 1 FROM session WHERE wait_issued_day = ?2 OR wait_ack_day = ?2)
             OR EXISTS(SELECT 1 FROM notice_seen WHERE kind IN ('expiry', 'handoff') AND mark = ?2)",
        rusqlite::params![u, id, u.saturating_add(DAY)],
        |r| r.get(0),
    )?;
    let utc = Window { id, start: u, end: u.saturating_add(DAY), zone: UTC_IDENT.into(), broken: false, behind: false, outside: false };
    if used {
        return Ok(utc);
    }
    let a = zone.accounting();
    Ok(match (a.day_start(now), a.start_from(now.saturating_add(1))) {
        (Some(start), Some(end)) if start <= now => Window { start, end, zone: a.ident().into(), ..utc },
        _ => utc,
    })
}

fn advance(w: &mut Window, zone: &Zone, now: i64) {
    // a zone that cannot place this instant is no zone for it
    let zone = if zone.day_no(now).is_none() { &Zone::Unavailable } else { zone };
    let a = zone.accounting();
    if a.ident() != w.zone && (matches!(zone, Zone::Known(_)) || now >= w.end) {
        // a failure waits for the reset it is due at; a readable zone moves the reset to its own first midnight at or after it
        let Some(end) = a.start_from(w.end) else { return };
        (w.end, w.zone) = (end, a.ident().into());
    }
    if a.ident() == w.zone && now >= w.end {
        let (Some(start), Some(end), Some(id)) = (a.day_start(now), a.start_from(now.saturating_add(1)), w.id.checked_add(1)) else { return };
        (w.id, w.start, w.end) = (id, start.max(w.end), end);
    }
}

/// The UTC instant of a log line's `YYYY-MM-DDTHH:MM:SSZ` timestamp, by the strict UTC parser MCP uses for `since` (month lengths, leap
/// years, seconds 00 to 59). Only the exact 20-byte form (the date alone is none) and the years 1601 through 9999 that can be shown.
pub fn log_instant(s: &str) -> Option<i64> {
    if s.len() != 20 {
        return None;
    }
    crate::mcp::parse_since(s).filter(|t| (MIN_MS..=MAX_MS).contains(t))
}
