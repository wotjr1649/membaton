//! Migration backups beside the database and the Codex logs of MemBaton's own Codex home (0017 spec 9, plan table E).
//!
//! The tick deletes a backup through [`clean`]; nothing else here changes a file. Doctor reads with [`stock`] and
//! [`codex_logs`], which print counts and sizes only. A folder is held, with every folder above it checked, before anything in it
//! is listed; a name is trusted only when it is exactly one that `db::make_backup` and `reserve` (or Codex's daily rotation)
//! produce; every fact a delete or a size relies on is read from the one handle opened for it. Listings are streamed, never cut
//! at a number: what could not be read or verified is counted and reported.

use crate::db::SCHEMA_VERSION;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::Duration;
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FILE_TYPE_DISK, FileDispositionInfo, GetFileInformationByHandle, GetFileType, GetFinalPathNameByHandleW, SetFileInformationByHandle,
    VOLUME_NAME_DOS,
};

/// Milliseconds from 1601-01-01 (FILETIME) to 1970-01-01.
const EPOCH_MS: i64 = 11_644_473_600_000;

/// A decimal number exactly as `format!` writes it: no sign, no leading zero, no overflow.
fn canonical<T: std::str::FromStr + std::fmt::Display>(s: &str) -> Option<T> {
    let n: T = s.parse().ok()?;
    (n.to_string() == s).then_some(n)
}

/// The time in the name of a backup; see [`name_key`].
pub fn name_time(db_name: &str, name: &str) -> Option<i64> {
    name_key(db_name, name).map(|k| k.1)
}

/// The schema, time and collision suffix (0: none) in the name of `<db>.v<from>-<ms>.bak` or `<db>.v<from>-<ms>-<i>.bak` (`i` from 1 up to i32::MAX: `reserve` counts with an
/// i32, never writes 0 and cannot write more), in exactly the case and digits `make_backup` writes, from a schema below the current
/// one. Anything else is no backup of ours.
/// Their order is the order of age: the newest has the highest schema, then the latest time (0041 spec 1.2).
fn name_key(db_name: &str, name: &str) -> Option<(u32, i64, i32)> {
    let rest = name.strip_prefix(db_name)?.strip_prefix(".v")?.strip_suffix(".bak")?;
    let (from, rest) = rest.split_once('-')?;
    let (ms, collision) = rest.split_once('-').map_or((rest, None), |(ms, i)| (ms, Some(i)));
    let collision = match collision {
        Some(i) => canonical::<i32>(i).filter(|&i| i >= 1)?,
        None => 0,
    };
    let (from, ms): (u32, i64) = (canonical(from)?, canonical(ms)?);
    ((1..SCHEMA_VERSION.parse().ok()?).contains(&from) && ms > 0).then_some((from, ms, collision))
}

/// Whether `name` is one of Codex's rotated sandbox logs, `sandbox.<YYYY-MM-DD>.log` with a date that exists (leap years included).
pub fn is_sandbox_log(name: &str) -> bool {
    let Some(date) = name.strip_prefix("sandbox.").and_then(|r| r.strip_suffix(".log")) else { return false };
    let b = date.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return false;
    }
    // ASCII digits only past this point
    let n = |r: std::ops::Range<usize>| date[r].parse::<u32>().unwrap_or(0);
    let (year, month, day) = (n(0..4), n(5..7), n(8..10));
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => 28 + u32::from(leap),
        _ => return false,
    };
    // a day that exists in the Gregorian calendar, not before the Unix epoch
    year >= 1970 && (1..=days).contains(&day)
}

/// Whether `t` is strictly more than `age` before `now`; a time in the future, or one that overflows, never is.
fn older(now: i64, t: i64, age: i64) -> bool {
    now.checked_sub(t).is_some_and(|a| a > age)
}

fn modified_ms(t: FILETIME) -> Option<i64> {
    let ticks = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    // zero is "not set", and a time before 1970 is no time a backup of ours can have: both are unknown, never ancient
    i64::try_from(ticks / 10_000).ok()?.checked_sub(EPOCH_MS).filter(|&ms| ticks != 0 && ms > 0)
}

fn info(f: &File) -> Option<BY_HANDLE_FILE_INFORMATION> {
    // SAFETY: an all-zero struct is a valid output buffer, and the handle is open for the call
    let mut i: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    (unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut i) } != 0).then_some(i)
}

/// The resolved path of an open handle (`\\?\D:\...`), as UTF-16 without the end.
fn final_path(f: &File) -> Option<Vec<u16>> {
    let mut b = vec![0u16; 32_768];
    // SAFETY: the buffer is as long as the length passed
    let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle(), b.as_mut_ptr(), b.len() as u32, FILE_NAME_NORMALIZED | VOLUME_NAME_DOS) } as usize;
    (n != 0 && n < b.len()).then(|| {
        b.truncate(n);
        b
    })
}

/// A folder from its attributes: a directory and no reparse point.
fn plain_folder(attrs: u32) -> bool {
    attrs & FILE_ATTRIBUTE_DIRECTORY != 0 && attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0
}

/// A regular file from its attributes: no directory, no reparse point.
fn plain_file(attrs: u32) -> bool {
    attrs & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) == 0
}

/// Why a folder or file was not taken. Only `Missing` (the system said there is nothing there) means empty; the others are never
/// reported as empty. No variant carries a path or text.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Fail {
    Missing,
    /// A reparse point, not a folder, another name or volume than the one asked for, a second name: not what it must be.
    Link,
    /// Access denied, a sharing violation or any other error.
    Unavailable,
}

/// What doctor and the tick are told when a folder exists but is not read: a link (or not a plain folder), or one that cannot be opened.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Problem {
    Link,
    Unavailable,
}

impl Fail {
    fn problem(self) -> Option<Problem> {
        match self {
            Fail::Missing => None,
            Fail::Link => Some(Problem::Link),
            Fail::Unavailable => Some(Problem::Unavailable),
        }
    }
}

fn kind(e: &std::io::Error) -> Fail {
    if e.kind() == std::io::ErrorKind::NotFound { Fail::Missing } else { Fail::Unavailable }
}

/// A folder handle: no delete sharing, so the folder cannot be renamed or replaced (nor anything above it) while it is held, and
/// not followed if it is a link. Its facts come from the handle: it must be a folder and no reparse point. The handle asks for
/// `FILE_LIST_DIRECTORY`: one opened for attributes alone takes no part in the sharing checks and would hold nothing.
fn open_dir(path: &Path) -> Result<(File, BY_HANDLE_FILE_INFORMATION), Fail> {
    let f = OpenOptions::new()
        .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| kind(&e))?;
    let i = info(&f).ok_or(Fail::Unavailable)?;
    if !plain_folder(i.dwFileAttributes) {
        return Err(Fail::Link);
    }
    Ok((f, i))
}

/// What the size of one file came to.
enum Seen {
    /// Not there (the system said so).
    Absent,
    Size(u64),
    /// There, but a link, a second name, another volume, in a sharing conflict or otherwise not verified.
    Unverified,
}

/// A held folder whose every folder above it was held and checked first.
struct Folder {
    path: PathBuf,
    _held: Vec<File>,
    serial: u32,
    resolved: Vec<u16>,
}

impl Folder {
    /// Holds each folder from the root down to `path`, checking each from its handle before the next is looked at, so nothing below a
    /// rejected folder is ever queried. Not held: the first folder that is missing, a link, or cannot be opened.
    fn hold(path: &Path) -> Result<Folder, Fail> {
        if !path.is_absolute() {
            return Err(Fail::Unavailable);
        }
        let mut chain: Vec<&Path> = path.ancestors().collect();
        chain.reverse();
        let (mut held, mut leaf) = (Vec::new(), None);
        for p in chain {
            let (f, i) = open_dir(p)?;
            leaf = Some(i.dwVolumeSerialNumber);
            held.push(f);
        }
        let serial = leaf.ok_or(Fail::Unavailable)?;
        let resolved = final_path(held.last().ok_or(Fail::Unavailable)?).ok_or(Fail::Unavailable)?;
        Ok(Folder { path: path.to_path_buf(), _held: held, serial, resolved })
    }

    /// The folder `name` directly below this one, held the same way and required to resolve to exactly this folder plus `name` on the
    /// same volume. This folder stays held by the caller.
    fn child(&self, name: &str) -> Result<Folder, Fail> {
        let path = self.path.join(name);
        let (f, i) = open_dir(&path)?;
        let resolved = final_path(&f).ok_or(Fail::Unavailable)?;
        if resolved != self.name_path(name) || i.dwVolumeSerialNumber != self.serial {
            return Err(Fail::Link);
        }
        Ok(Folder { path, _held: vec![f], serial: self.serial, resolved })
    }

    /// The resolved path this folder gives `name`.
    fn name_path(&self, name: &str) -> Vec<u16> {
        let mut p = self.resolved.clone();
        p.push(u16::from(b'\\'));
        p.extend(name.encode_utf16());
        p
    }

    /// The file `name` opened without following a link, with the facts read from that handle: a regular single-name disk file of this
    /// folder's volume whose resolved path is this folder plus `name`.
    fn open(&self, name: &str, access: u32, share: u32) -> Result<(File, BY_HANDLE_FILE_INFORMATION), Fail> {
        let f = OpenOptions::new().access_mode(access | FILE_READ_ATTRIBUTES).share_mode(share).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(self.path.join(name)).map_err(|e| kind(&e))?;
        let i = info(&f).ok_or(Fail::Unavailable)?;
        // SAFETY: the handle is open
        let disk = unsafe { GetFileType(f.as_raw_handle()) } == FILE_TYPE_DISK;
        if plain_file(i.dwFileAttributes) && disk && i.nNumberOfLinks == 1 && i.dwVolumeSerialNumber == self.serial && final_path(&f) == Some(self.name_path(name)) {
            Ok((f, i))
        } else {
            Err(Fail::Link)
        }
    }

    /// The size of the file, read from its verified handle; sharing stays open for every other process.
    fn size(&self, name: &str) -> Seen {
        match self.open(name, 0, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE) {
            Ok((_f, i)) => Seen::Size((u64::from(i.nFileSizeHigh) << 32) | u64::from(i.nFileSizeLow)),
            Err(Fail::Missing) => Seen::Absent,
            Err(_) => Seen::Unverified,
        }
    }

    /// Deletes `name` if it is verified (`open`, exclusively), not read only and, with `aged` (`now`, `age`), its own modification time is
    /// known and older than `age`. The delete goes through that handle, so nothing is opened between the check and the delete. Any doubt
    /// skips it.
    fn delete(&self, name: &str, aged: Option<(i64, i64)>) -> bool {
        let Ok((f, i)) = self.open(name, DELETE, 0) else { return false };
        if i.dwFileAttributes & FILE_ATTRIBUTE_READONLY != 0 || aged.is_some_and(|(now, age)| !modified_ms(i.ftLastWriteTime).is_some_and(|m| older(now, m, age))) {
            return false;
        }
        let d = FILE_DISPOSITION_INFO { DeleteFile: 1 };
        // SAFETY: the pointer and size describe `d`, and the handle has delete access
        unsafe { SetFileInformationByHandle(f.as_raw_handle(), FileDispositionInfo, std::ptr::from_ref(&d).cast(), size_of::<FILE_DISPOSITION_INFO>() as u32) != 0 }
    }

    /// Calls `f` with each entry name that is valid UTF-8 (no other name is ours), one at a time with nothing kept; returns how many
    /// entries could not be read, a folder that cannot be listed counting as one. The listing is never cut at a number.
    fn each(&self, mut f: impl FnMut(&str)) -> usize {
        let Ok(list) = std::fs::read_dir(&self.path) else { return 1 };
        let mut bad = 0;
        for e in list {
            match e {
                Ok(e) => e.file_name().to_str().into_iter().for_each(&mut f),
                Err(_) => bad += 1,
            }
        }
        bad
    }
}

/// What doctor shows of a folder's files: those verified (count, bytes, oldest name time), those of the right name that could not be
/// verified, and the entries that could not be read. Nothing is dropped silently.
#[derive(Debug, Default, PartialEq)]
pub struct Tally {
    pub count: usize,
    pub bytes: u64,
    pub oldest_ms: Option<i64>,
    pub unverified: usize,
    pub unreadable: usize,
}

impl Tally {
    fn add(&mut self, seen: Seen, ms: Option<i64>) {
        match seen {
            Seen::Size(len) => {
                self.count += 1;
                self.bytes = self.bytes.saturating_add(len);
                self.oldest_ms = self.oldest_ms.zip(ms).map(|(a, b)| a.min(b)).or(self.oldest_ms).or(ms);
            }
            Seen::Unverified => self.unverified += 1,
            Seen::Absent => {}
        }
    }
}

/// The held folder, or None when there is nothing there; a folder that exists but cannot be held is a problem, never "empty".
fn held(path: &Path) -> Result<Option<Folder>, Problem> {
    match Folder::hold(path) {
        Ok(f) => Ok(Some(f)),
        Err(f) => f.problem().map_or(Ok(None), Err),
    }
}

/// The backups beside the database, read only, after every folder from the root down is held and found plain; nothing is listed
/// below a folder that is not. A missing folder has none.
pub fn stock(dir: &Path, db_name: &str) -> Result<Tally, Problem> {
    let mut t = Tally::default();
    let Some(folder) = held(dir)? else { return Ok(t) };
    t.unreadable = folder.each(|name| {
        if let Some(ms) = name_time(db_name, name) {
            t.add(folder.size(name), Some(ms));
        }
    });
    Ok(t)
}

/// The diagnostic database (`logs_2.sqlite` and its sidecars) and the rotated sandbox logs of MemBaton's own Codex home, read only.
#[derive(Debug, Default, PartialEq)]
pub struct CodexLogs {
    pub db: Tally,
    pub sandbox: Tally,
    /// A folder on the way exists but is a link or cannot be opened: what lies below it was not looked at.
    pub problem: Option<Problem>,
}

/// Sizes only, and only below folders held with the whole chain above them plain; the Codex home is checked before anything under it
/// is queried, and a name that is not exact is not counted.
pub fn codex_logs(codex_home: &Path) -> CodexLogs {
    let mut out = CodexLogs::default();
    let home = match held(codex_home) {
        Ok(Some(h)) => h,
        Ok(None) => return out,
        Err(p) => {
            out.problem = Some(p);
            return out;
        }
    };
    for name in ["logs_2.sqlite", "logs_2.sqlite-wal", "logs_2.sqlite-shm"] {
        out.db.add(home.size(name), None);
    }
    match home.child(".sandbox") {
        Ok(sandbox) => {
            out.sandbox.unreadable = sandbox.each(|name| {
                if is_sandbox_log(name) {
                    out.sandbox.add(sandbox.size(name), None);
                }
            });
        }
        Err(f) => out.problem = f.problem(),
    }
    out
}

/// What one tick's cleanup did.
#[derive(Debug, Default, PartialEq)]
pub struct Cleaned {
    pub deleted: usize,
    /// Old by name but kept: too young by its own time, in use, a link, read only or otherwise not verified.
    pub kept: usize,
    pub unreadable: usize,
}

/// Keeps the newest migration backup beside the database (`name_key`, among the names that are a verified file) and deletes every
/// older one; deletes the newest once its name time and own modification time are both strictly more than `age` before `now_ms`
/// (0041 spec 1.2). `on_delete` gets each name. Every folder from the root down is held and checked before the folder is listed; an
/// error when that fails. The listing is streamed. A backup in use, a link, a folder and a name that is not exactly ours stay. The caller holds no database connection (file work only) and runs it only after a prune that ran.
pub fn clean(dir: &Path, db_name: &str, now_ms: i64, age: Duration, mut on_delete: impl FnMut(&str)) -> Result<Cleaned, Problem> {
    // an age too long for a millisecond count leaves every backup young
    let age = i64::try_from(age.as_millis()).unwrap_or(i64::MAX);
    let mut c = Cleaned::default();
    let Some(folder) = held(dir)? else { return Ok(c) };
    let mut newest = None;
    folder.each(|name| {
        if let Some(key) = name_key(db_name, name)
            && matches!(folder.size(name), Seen::Size(_))
        {
            newest = newest.max(Some(key));
        }
    });
    c.unreadable = folder.each(|name| {
        let Some(key) = name_key(db_name, name) else { return };
        // one that appeared between the two listings and is no older than the newest seen is judged as the newest
        let superseded = newest.is_some_and(|n| key < n);
        if superseded || older(now_ms, key.1, age) {
            if folder.delete(name, (!superseded).then_some((now_ms, age))) {
                c.deleted += 1;
                on_delete(name);
            } else {
                c.kept += 1;
            }
        }
    });
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const DB: &str = "membaton.db";
    const D: i64 = 86_400_000;
    const NOW: i64 = 1_800_000_000_000;

    /// A folder of its own. A pid is reused once its process ends, so a folder an ended run left with this name is skipped, never
    /// reused; the folder goes with the value, also when a test fails.
    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Dir {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            loop {
                let p = std::env::temp_dir().join(format!("membaton-test-{}-bakunit-{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
                match std::fs::create_dir(&p) {
                    Ok(()) => return Dir(p),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => panic!("{}: {e}", p.display()),
                }
            }
        }
        fn sub(&self, name: &str) -> PathBuf {
            // backslashes only: the path is also handed to cmd
            let p = self.0.join(name.replace('/', "\\"));
            std::fs::create_dir_all(&p).unwrap();
            p
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn put(path: &Path, mtime_ms: i64) {
        std::fs::write(path, b"synthetic").unwrap();
        let f = OpenOptions::new().write(true).open(path).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(mtime_ms as u64)).unwrap();
    }

    fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(made.status.success(), "a junction: {made:?}");
    }

    const OLD: i64 = NOW - 31 * D;

    fn old_name() -> String {
        format!("{DB}.v7-{OLD}.bak")
    }

    #[test]
    fn a_name_is_ours_only_in_the_exact_form_make_backup_and_reserve_write() {
        for ok in [format!("{DB}.v7-{OLD}.bak"), format!("{DB}.v1-5.bak"), format!("{DB}.v7-{OLD}-1.bak"), format!("{DB}.v7-{OLD}-12.bak"), format!("{DB}.v7-9223372036854775807.bak"), format!("{DB}.v7-{OLD}-2147483647.bak"), format!("{DB}.v11-{OLD}.bak"), format!("{DB}.v12-{OLD}.bak")] {
            assert!(name_time(DB, &ok).is_some(), "{ok}");
        }
        assert_eq!(name_time(DB, &format!("{DB}.v7-{OLD}-3.bak")), Some(OLD));
        assert_eq!(name_time(DB, &format!("{DB}.v9-{OLD}.bak")), Some(OLD), "schema 9 is below the current schema");
        for bad in [
            format!("{DB}.v7-{OLD}-0.bak"),
            format!("{DB}.v7-{OLD}-01.bak"),
            format!("{DB}.v7-{OLD}-1-2.bak"),
            format!("{DB}.v7-{OLD}-.bak"),
            format!("{DB}.v7-{OLD}-2147483648.bak"),
            format!("{DB}.v7-{OLD}-4294967295.bak"),
            format!("{DB}.v7-{OLD}-4294967296.bak"),
            format!("{DB}.v7-0{OLD}.bak"),
            format!("{DB}.v7-+{OLD}.bak"),
            format!("{DB}.v7--{OLD}.bak"),
            format!("{DB}.v07-{OLD}.bak"),
            format!("{DB}.v0-{OLD}.bak"),
            format!("{DB}.v16-{OLD}.bak"),
            format!("{DB}.v17-{OLD}.bak"),
            format!("{DB}.v4294967296-{OLD}.bak"),
            format!("{DB}.v-{OLD}.bak"),
            format!("{DB}.v7-0.bak"),
            format!("{DB}.v7-9223372036854775808.bak"),
            format!("{DB}.v7-99999999999999999999999999.bak"),
            format!("{DB}.v7-{OLD}.BAK"),
            format!("{DB}.V7-{OLD}.bak"),
            format!("MEMBATON.DB.v7-{OLD}.bak"),
            format!("{DB}.v7-{OLD}.bak.bak"),
            format!("{DB}.v7-{OLD}.bak.tmp"),
            format!("x{DB}.v7-{OLD}.bak"),
            format!("{DB}v7-{OLD}.bak"),
            format!("{DB}-wal"),
            format!("{DB}-shm"),
            DB.to_string(),
            String::new(),
        ] {
            assert_eq!(name_time(DB, &bad), None, "{bad}");
        }
    }

    #[test]
    fn age_is_strict_and_never_overflows() {
        assert!(!older(100, 70, 30), "exactly the age is not older");
        assert!(older(100, 69, 30));
        assert!(!older(100, 101, 0), "a future time is never old");
        assert!(!older(i64::MIN, 1, 0) && !older(i64::MAX, -1, 0) && !older(0, i64::MAX, i64::MAX));
    }

    #[test]
    fn an_age_too_long_to_count_keeps_everything_and_the_exact_age_deletes() {
        let d = Dir::new();
        put(&d.0.join(old_name()), OLD);
        assert_eq!(clean(&d.0, DB, NOW, Duration::MAX, |_| panic!("deleted")), Ok(Cleaned::default()));
        assert!(d.0.join(old_name()).exists());
        let mut gone = Vec::new();
        let c = clean(&d.0, DB, NOW, Duration::from_millis(30 * D as u64), |n| gone.push(n.to_string()));
        assert_eq!((gone, c), (vec![old_name()], Ok(Cleaned { deleted: 1, kept: 0, unreadable: 0 })));
        assert!(!d.0.join(old_name()).exists());
    }

    #[test]
    fn rotated_sandbox_logs_are_recognised_exactly() {
        for ok in [
            "sandbox.2026-12-14.log", "sandbox.1970-01-01.log", "sandbox.2026-01-31.log", "sandbox.2026-04-30.log", "sandbox.2024-02-29.log", "sandbox.2000-02-29.log",
            "sandbox.2026-02-28.log", "sandbox.2026-12-31.log",
        ] {
            assert!(is_sandbox_log(ok), "{ok}");
        }
        for impossible in [
            "sandbox.2026-02-31.log", "sandbox.2026-02-29.log", "sandbox.2023-02-29.log", "sandbox.2100-02-29.log", "sandbox.1900-02-29.log", "sandbox.2024-02-30.log",
            "sandbox.2026-04-31.log", "sandbox.2026-06-31.log", "sandbox.2026-09-31.log", "sandbox.2026-11-31.log", "sandbox.1969-12-31.log", "sandbox.0001-01-01.log",
            "sandbox.0000-01-01.log",
        ] {
            assert!(!is_sandbox_log(impossible), "{impossible}");
        }
        for bad in [
            "sandbox.log", "sandbox..log", "sandbox.2026-12-14.log.1", "sandbox.2026-12-14.txt", "Sandbox.2026-12-14.log", "sandbox.2026-12-14", "sandbox.2026-13-01.log",
            "sandbox.2026-00-10.log", "sandbox.2026-12-00.log", "sandbox.2026-12-32.log", "sandbox.2026-1-2.log", "sandbox.2026/12/14.log", "sandbox.20261214.log",
            "sandbox.2026-12-14x.log", "sandbox.+026-12-14.log", "sandbox.2026-12-1+.log", "xsandbox.2026-12-14.log", "sandbox_2026-12-14.log", "",
        ] {
            assert!(!is_sandbox_log(bad), "{bad}");
        }
    }

    #[test]
    fn the_listing_is_never_cut_at_a_number() {
        let d = Dir::new();
        for i in 0..10_050 {
            File::create(d.0.join(format!("a{i}"))).unwrap();
        }
        // sorts after every filler name, so a cap on entries read would never reach it
        put(&d.0.join(old_name()), OLD);
        put(&d.0.join(format!("{DB}.v7-{}.bak", NOW - D)), NOW - D);
        let t = stock(&d.0, DB).unwrap();
        assert_eq!((t.count, t.bytes, t.oldest_ms, t.unverified, t.unreadable), (2, 18, Some(OLD), 0, 0));
        let mut gone = Vec::new();
        let c = clean(&d.0, DB, NOW, Duration::from_millis(30 * D as u64), |n| gone.push(n.to_string())).unwrap();
        assert_eq!((gone, c.deleted, c.kept), (vec![old_name()], 1, 0));
    }

    #[test]
    fn a_folder_or_a_folder_above_it_that_is_a_link_is_never_listed_nor_queried_below() {
        let d = Dir::new();
        let outside = d.sub("outside");
        put(&outside.join(old_name()), OLD);
        let sandbox = outside.join(".sandbox");
        std::fs::create_dir(&sandbox).unwrap();
        put(&sandbox.join("sandbox.2020-01-01.log"), OLD);
        put(&outside.join("logs_2.sqlite"), OLD);
        std::fs::create_dir(outside.join("sub")).unwrap();
        let link = d.0.join("link");
        junction(&link, &outside);
        let age = Duration::from_millis(30 * D as u64);
        // the folder itself is a link
        assert_eq!(clean(&link, DB, NOW, age, |_| panic!("deleted")), Err(Problem::Link));
        assert_eq!(stock(&link, DB), Err(Problem::Link));
        assert_eq!(codex_logs(&link), CodexLogs { problem: Some(Problem::Link), ..CodexLogs::default() });
        // a link above it: whether or not anything lies below, the answer is the link, never "empty" and never a look below
        for below in [PathBuf::from("sub"), PathBuf::from("missing"), Path::new("sub").join("deeper")] {
            let p = link.join(&below);
            assert_eq!(stock(&p, DB), Err(Problem::Link), "{below:?}");
            assert_eq!(clean(&p, DB, NOW, age, |_| panic!("deleted")), Err(Problem::Link), "{below:?}");
            assert_eq!(codex_logs(&p).problem, Some(Problem::Link), "{below:?}");
        }
        assert_eq!(Folder::hold(&link.join("missing")).err(), Some(Fail::Link));
        // a plain Codex home whose own .sandbox is a link: the database files are read, the sandbox is not
        let home = d.sub("plain/codex-home");
        std::fs::write(home.join("logs_2.sqlite"), b"123").unwrap();
        junction(&home.join(".sandbox"), &sandbox);
        let l = codex_logs(&home);
        assert_eq!((l.problem, l.db.count, l.db.bytes, l.sandbox), (Some(Problem::Link), 1, 3, Tally::default()));
        assert!(outside.join(old_name()).exists() && sandbox.join("sandbox.2020-01-01.log").exists());
        std::fs::remove_dir(home.join(".sandbox")).unwrap();
        std::fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn a_missing_folder_is_empty_but_a_folder_that_cannot_be_opened_is_not() {
        let d = Dir::new();
        let age = Duration::from_millis(30 * D as u64);
        assert_eq!(stock(&d.0.join("none"), DB), Ok(Tally::default()));
        assert_eq!(stock(&d.0.join("none/deeper"), DB), Ok(Tally::default()));
        assert_eq!(clean(&d.0.join("none"), DB, NOW, age, |_| panic!("deleted")), Ok(Cleaned::default()));
        assert_eq!(codex_logs(&d.0.join("none")), CodexLogs::default());
        assert_eq!(Folder::hold(&d.0.join("none")).err(), Some(Fail::Missing));
        // a sharing violation on the folder is not "nothing there"
        let home = d.sub("home");
        let hold_dir = |p: &Path| OpenOptions::new().access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).share_mode(0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(p).unwrap();
        {
            let _x = hold_dir(&home);
            assert_eq!(stock(&home, DB), Err(Problem::Unavailable));
            assert_eq!(clean(&home, DB, NOW, age, |_| panic!("deleted")), Err(Problem::Unavailable));
            assert_eq!(codex_logs(&home), CodexLogs { problem: Some(Problem::Unavailable), ..CodexLogs::default() });
        }
        assert_eq!(stock(&home, DB), Ok(Tally::default()));
        // the same for the .sandbox folder and for a file
        let sandbox = d.sub("home/.sandbox");
        std::fs::write(sandbox.join("sandbox.2026-01-02.log"), b"ab").unwrap();
        std::fs::write(home.join("logs_2.sqlite"), b"12345").unwrap();
        {
            let _x = hold_dir(&sandbox);
            let l = codex_logs(&home);
            assert_eq!((l.problem, l.db.count, l.db.bytes, l.sandbox), (Some(Problem::Unavailable), 1, 5, Tally::default()));
        }
        // a size is read with attribute access alone, which no sharing mode blocks: a database Codex holds open is still measured
        let _locked = OpenOptions::new().read(true).share_mode(0).open(home.join("logs_2.sqlite")).unwrap();
        let l = codex_logs(&home);
        assert_eq!((l.problem, l.db.count, l.db.bytes, l.db.unverified, l.sandbox.count, l.sandbox.bytes), (None, 1, 5, 0, 1, 2));
    }

    #[test]
    fn the_attribute_guards_reject_links_and_folders_directly() {
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
        let (dir, link, ro, normal) = (FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_NORMAL);
        // synthetic flags: a file symbolic link cannot be created without privilege, so the guard is checked on the flags themselves
        assert!(plain_file(normal) && plain_file(0) && plain_file(ro), "a regular file, read only or not");
        assert!(!plain_file(link) && !plain_file(normal | link) && !plain_file(dir) && !plain_file(dir | link), "a link, a folder");
        assert!(plain_folder(dir) && plain_folder(dir | ro), "a plain folder");
        assert!(!plain_folder(dir | link) && !plain_folder(normal) && !plain_folder(link), "a folder link, a file");
    }

    #[test]
    fn an_unknown_file_time_is_never_ancient() {
        let ft = |ticks: u64| FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
        let epoch_ticks = EPOCH_MS as u64 * 10_000;
        assert_eq!(modified_ms(ft(0)), None, "zero is not set");
        assert_eq!(modified_ms(ft(10_000)), None, "1601");
        assert_eq!(modified_ms(ft(epoch_ticks)), None, "exactly 1970");
        assert_eq!(modified_ms(ft(epoch_ticks - 10_000)), None, "before 1970");
        assert_eq!(modified_ms(ft(epoch_ticks + 10_000)), Some(1));
        assert!(modified_ms(ft(u64::MAX)).is_some_and(|ms| !older(NOW, ms, 0)), "a far future time is never old");
        // through a real file: a time before 1970 keeps even a very old name
        let d = Dir::new();
        let path = d.0.join(old_name());
        std::fs::write(&path, b"x").unwrap();
        OpenOptions::new().write(true).open(&path).unwrap().set_modified(SystemTime::UNIX_EPOCH - Duration::from_secs(86_400)).unwrap();
        let folder = Folder::hold(&d.0).unwrap();
        assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))));
        assert!(path.exists());
    }

    #[test]
    fn codex_logs_count_only_exact_regular_files_and_report_the_rest() {
        let d = Dir::new();
        let home = d.sub("codex-home");
        let sandbox = d.sub("codex-home/.sandbox");
        let outside = d.sub("outside");
        std::fs::write(outside.join("target"), b"0123456789").unwrap();
        std::fs::write(home.join("logs_2.sqlite"), b"12345").unwrap();
        std::fs::write(home.join("logs_2.sqlite-wal"), b"123").unwrap();
        std::fs::hard_link(outside.join("target"), home.join("logs_2.sqlite-shm")).unwrap();
        std::fs::write(sandbox.join("sandbox.2026-01-02.log"), b"abcd").unwrap();
        std::fs::write(sandbox.join("sandbox.2026-01-03.log"), b"ab").unwrap();
        for ignored in ["sandbox.log", "sandbox.2026-13-03.log", "Sandbox.2026-01-04.log", "sandbox.2026-01-05.log.1", "other.log"] {
            std::fs::write(sandbox.join(ignored), b"zzzzzzzzzz").unwrap();
        }
        std::fs::create_dir(sandbox.join("sandbox.2026-01-06.log")).unwrap();
        junction(&sandbox.join("sandbox.2026-01-07.log"), &outside);
        std::fs::hard_link(outside.join("target"), sandbox.join("sandbox.2026-01-08.log")).unwrap();
        let l = codex_logs(&home);
        assert_eq!((l.db.count, l.db.bytes, l.db.unverified), (2, 8, 1));
        assert_eq!((l.sandbox.count, l.sandbox.bytes, l.sandbox.unverified, l.sandbox.unreadable), (2, 6, 3, 0));
        assert_eq!(l.problem, None);
        assert_eq!(std::fs::read(outside.join("target")).unwrap(), b"0123456789");
    }

    #[test]
    fn a_name_replaced_after_the_listing_is_never_followed_or_deleted() {
        let d = Dir::new();
        let outside = d.sub("outside");
        let secret = outside.join("keep.txt");
        std::fs::write(&secret, b"keep").unwrap();
        let home = d.sub("home");
        let path = home.join(old_name());
        let age = 30 * D;
        for (case, replace) in [
            ("a junction", Box::new(|p: &Path, secret: &Path| junction(p, secret.parent().unwrap())) as Box<dyn Fn(&Path, &Path)>),
            ("a folder", Box::new(|p: &Path, _: &Path| std::fs::create_dir(p).unwrap())),
            ("a young file", Box::new(|p: &Path, _: &Path| put(p, NOW - D))),
            ("a hard link", Box::new(|p: &Path, secret: &Path| std::fs::hard_link(secret, p).unwrap())),
        ] {
            put(&path, OLD);
            let folder = Folder::hold(&home).unwrap();
            let mut listed = Vec::new();
            assert_eq!(folder.each(|n| listed.push(n.to_string())), 0);
            assert_eq!(listed, [old_name()], "{case}");
            // the file the listing saw is replaced under the same name before the delete is tried
            std::fs::remove_file(&path).unwrap_or_else(|_| std::fs::remove_dir(&path).unwrap());
            replace(&path, &secret);
            assert!(!folder.delete(&listed[0], Some((NOW, age))), "{case}: not deleted");
            assert!(std::fs::symlink_metadata(&path).is_ok(), "{case}: the replacement is left as it is");
            assert_eq!(std::fs::read(&secret).unwrap(), b"keep", "{case}: the target is untouched");
            drop(folder);
            let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
        }
    }

    #[test]
    fn a_plain_old_file_is_deleted_through_its_own_handle() {
        let d = Dir::new();
        put(&d.0.join(old_name()), OLD);
        let folder = Folder::hold(&d.0).unwrap();
        assert!(folder.delete(&old_name(), Some((NOW, 30 * D))));
        assert!(!d.0.join(old_name()).exists());
    }

    #[test]
    fn a_file_open_elsewhere_in_any_mode_is_in_use() {
        let d = Dir::new();
        let path = d.0.join(old_name());
        put(&path, OLD);
        let folder = Folder::hold(&d.0).unwrap();
        {
            let _shared = File::open(&path).unwrap();
            assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))), "open with the default sharing");
        }
        {
            let _writer = OpenOptions::new().write(true).share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | 4).open(&path).unwrap();
            assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))), "open for writing with full sharing");
        }
        {
            let _exclusive = OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))), "open exclusively");
        }
        assert!(path.exists());
        assert!(folder.delete(&old_name(), Some((NOW, 30 * D))), "free again");
    }

    #[test]
    fn a_read_only_or_multiply_linked_file_stays() {
        let d = Dir::new();
        let path = d.0.join(old_name());
        put(&path, OLD);
        let folder = Folder::hold(&d.0).unwrap();
        std::fs::hard_link(&path, d.0.join("other.txt")).unwrap();
        assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))), "two names");
        std::fs::remove_file(d.0.join("other.txt")).unwrap();
        // the captured permissions are restored as they were; only a copy is made read only
        let original = std::fs::metadata(&path).unwrap().permissions();
        let mut read_only = original.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&path, read_only).unwrap();
        assert!(!folder.delete(&old_name(), Some((NOW, 30 * D))), "read only");
        std::fs::set_permissions(&path, original).unwrap();
        assert!(folder.delete(&old_name(), Some((NOW, 30 * D))));
    }

    #[test]
    fn the_held_folder_and_the_folders_above_it_cannot_be_renamed() {
        let d = Dir::new();
        let home = d.sub("mid").join("home");
        std::fs::create_dir_all(&home).unwrap();
        let folder = Folder::hold(&home).unwrap();
        assert!(std::fs::rename(&home, d.0.join("mid").join("home2")).is_err(), "the folder itself");
        assert!(std::fs::rename(d.0.join("mid"), d.0.join("mid2")).is_err(), "the folder above it");
        drop(folder);
        assert!(std::fs::rename(&home, d.0.join("mid").join("home2")).is_ok(), "free after the hold");
    }

    #[test]
    fn a_folder_is_held_only_when_it_and_every_folder_above_it_are_plain() {
        let d = Dir::new();
        let real = d.sub("real").join("home");
        std::fs::create_dir_all(&real).unwrap();
        let link = d.0.join("link");
        junction(&link, &d.0.join("real"));
        assert!(Folder::hold(&real).is_ok());
        assert_eq!(Folder::hold(&link).err(), Some(Fail::Link), "a junction as the folder");
        assert_eq!(Folder::hold(&link.join("home")).err(), Some(Fail::Link), "a junction above the folder");
        assert_eq!(Folder::hold(Path::new("relative")).err(), Some(Fail::Unavailable));
        put(&d.0.join("file"), OLD);
        assert_eq!(Folder::hold(&d.0.join("file")).err(), Some(Fail::Link), "a file");
        assert_eq!(Folder::hold(&d.0.join("missing")).err(), Some(Fail::Missing));
        std::fs::remove_dir(&link).unwrap();
    }
}
