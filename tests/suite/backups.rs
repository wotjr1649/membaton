//! 0017 P7 (spec 9, plan table E): the tick deletes migration backups older than `retention.backup` after a successful prune,
//! and doctor reports what remains. Every fixture is a synthetic file in a task-created test home.
#![cfg(debug_assertions)]
use crate::common;

use common::{D, H, T0, TempDir, walk};
use membaton::core::Core;
use membaton::policy::{self, PruneOutcome};
use membaton::settings;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

/// The wall clock of the ticks here, inside a day of the high-water mark the test sets.
const NOW: i64 = T0 + 38 * D;
const AGE: i64 = 7 * D;
/// An age past `AGE` and every other setting used here.
const PAST: i64 = 31 * D;

/// Fields drop in order: the core (which holds the database open) goes before the folder it lives in.
struct Lab {
    core: Core,
    dir: TempDir,
}

fn lab_with(file: &str) -> Lab {
    let dir = TempDir::new("backups");
    std::fs::write(dir.path().join("token"), TOKEN).unwrap();
    std::fs::write(dir.path().join("settings.json"), file).unwrap();
    let core = Core::open(dir.path(), TOKEN.into(), settings::load_from_env(dir.path()).settings, common::loaded_git("git"), dir.path().join("user")).unwrap();
    policy::clock(&core.conn(), NOW).unwrap();
    Lab { dir, core }
}

fn lab() -> Lab {
    lab_with("{}")
}

fn put(path: &Path, mtime_ms: i64) {
    std::fs::write(path, b"synthetic").unwrap();
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(mtime_ms as u64)).unwrap();
}

fn junction(link: &Path, target: &Path) {
    let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
    assert!(made.status.success(), "a junction: {made:?}");
}

fn bak(v: u32, ms: i64) -> String {
    format!("membaton.db.v{v}-{ms}.bak")
}

impl Lab {
    fn home_at(&self, dir: &Path) -> membaton::daemon::Home {
        membaton::daemon::Home { dir: dir.to_path_buf(), test: true }
    }
    fn tick_at(&self, w: i64) -> membaton::core::Tick {
        self.core.tick(&self.home_at(self.dir.path()), w)
    }
    fn tick(&self) -> membaton::core::Tick {
        self.tick_at(NOW)
    }
    fn has(&self, name: &str) -> bool {
        self.dir.path().join(name).exists()
    }
    fn file(&self, name: &str, mtime_ms: i64) {
        put(&self.dir.path().join(name), mtime_ms);
    }
    /// The names in the folder with each file's size, sorted.
    fn listing(&self) -> Vec<(String, u64)> {
        let mut v: Vec<_> = std::fs::read_dir(self.dir.path()).unwrap().map(|e| e.unwrap()).filter(|e| e.path().is_file()).map(|e| (e.file_name().to_string_lossy().into_owned(), e.metadata().unwrap().len())).collect();
        v.sort();
        v
    }
    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("logs").join("hook.log")).unwrap_or_default()
    }
}

#[test]
fn a_successful_tick_keeps_only_the_newest_backup_and_deletes_it_once_older_than_the_setting() {
    let l = lab();
    let (older, newest) = (bak(13, NOW - 6 * D - 12 * H), bak(14, NOW - 6 * D - 12 * H));
    l.file(&older, NOW - 6 * D - 12 * H);
    l.file(&newest, NOW - 6 * D - 12 * H);
    let t = l.tick();
    assert!(matches!(t.prune, Some(PruneOutcome::Done { deleted: 0, .. })), "{t:?}");
    assert!(!l.has(&older), "two copies leave the newest, however young the other is");
    assert!(l.has(&newest), "the newest stays until it is older than the default of 7 days");
    let log = l.log();
    assert!(log.contains(&format!("tick backup: deleted {older}")) && !log.contains(&newest), "{log}");
    assert!(!log.contains(&l.dir.path().to_string_lossy().into_owned()), "no path in the log: {log}");
    l.tick_at(NOW + 13 * H);
    assert!(!l.has(&newest), "older than 7 days by then");
}

/// The newest is the one with the highest schema, then the latest time: a clock that was wrong does not reorder the schemas.
#[test]
fn the_newest_is_the_highest_schema_then_the_latest_time() {
    let l = lab();
    let ms = NOW - 2 * D;
    let names = [bak(14, ms - D), bak(13, ms), bak(13, ms - 1), bak(7, ms + D)];
    for n in &names {
        l.file(n, ms);
    }
    l.tick();
    assert_eq!(names.each_ref().map(|n| l.has(n)), [true, false, false, false]);
    let (early, late) = (bak(14, ms), bak(14, ms + 1));
    l.file(&late, ms);
    l.file(&early, ms);
    l.tick();
    assert!(l.has(&late) && !l.has(&early) && !l.has(&names[0]), "the same schema: the later time");
}

/// Both ages of the newest are strict and independent: the name time and the file's own time must each be more than the setting.
#[test]
fn both_ages_are_tested_strictly_and_independently() {
    // (name time, file time, deleted)
    let cases = [
        (NOW - AGE - 1, NOW - AGE - 1, true),
        (NOW - AGE, NOW - AGE - 1, false),
        (NOW - AGE - 1, NOW - AGE, false),
        (NOW - AGE, NOW - AGE, false),
        (NOW - AGE - 1, NOW - AGE + 1, false),
        (NOW - AGE + 1, NOW - AGE - 1, false),
        (NOW - AGE - 1, NOW + 1, false),
        (NOW + 1, NOW - AGE - 1, false),
        (NOW, NOW - AGE - 1, false),
        (i64::MAX, NOW - AGE - 1, false),
        (1, NOW - AGE - 1, true),
        (1, 1, true),
    ];
    let l = lab();
    for (name, file, deleted) in cases {
        l.file(&bak(14, name), file);
        l.tick();
        assert_eq!(!l.has(&bak(14, name)), deleted, "name {name} file {file}");
        let _ = std::fs::remove_file(l.dir.path().join(bak(14, name)));
    }
}

#[test]
fn collision_suffixes_are_deleted_and_every_impostor_stays() {
    let l = lab();
    let ms = NOW - PAST;
    let real = [format!("membaton.db.v7-{ms}.bak"), format!("membaton.db.v7-{ms}-1.bak"), format!("membaton.db.v7-{ms}-12.bak")];
    for n in &real {
        l.file(n, ms);
    }
    // one distinct time each, so a case variant is never the same file as another
    let impostors = [
        "MEMBATON.DB.v7-{}.bak", "membaton.db.V7-{}.bak", "membaton.db.v7-{}.BAK", "membaton.db.v7-{}.Bak", "membaton.db.v7-{}-0.bak", "membaton.db.v7-{}-01.bak",
        "membaton.db.v7-{}-1-2.bak", "membaton.db.v7-{}-.bak", "membaton.db.v7-0{}.bak", "membaton.db.v07-{}.bak", "membaton.db.v0-{}.bak", "membaton.db.v16-{}.bak",
        "membaton.db.v17-{}.bak", "membaton.db.v7-+{}.bak", "membaton.db.v4294967296-{}.bak", "membaton.db.v7-{}.bak.tmp", "membaton.db.v7-{}.bak.bak",
        "old.membaton.db.v7-{}.bak", "membaton.dbv7-{}.bak", "membaton.db-v7-{}.bak", "membaton.db.v7-{}-4294967296.bak", "membaton.db.v-{}.bak",
    ];
    for (i, p) in impostors.iter().enumerate() {
        l.file(&p.replace("{}", &(ms - i as i64 - 1).to_string()), ms);
    }
    for n in ["membaton.db.v7-0.bak", "membaton.db.v7-9223372036854775808.bak", "membaton.db.v7-99999999999999999999999.bak", "logs_2.sqlite", "membaton.db.old"] {
        l.file(n, ms);
    }
    let before = l.listing();
    l.tick();
    let after = l.listing();
    // the database's own files are SQLite's to create and remove (a checkpoint may remove the -wal): only the rest is compared
    let ours = |v: &[(String, u64)]| v.iter().filter(|b| !["membaton.db", "membaton.db-wal", "membaton.db-shm"].contains(&b.0.as_str())).cloned().collect::<Vec<_>>();
    let gone: Vec<_> = ours(&before).into_iter().filter(|b| !ours(&after).contains(b)).map(|b| b.0).collect();
    let mut want = real.to_vec();
    want.sort();
    assert_eq!(gone, want);
}

/// A junction or a folder with the name of a newer copy is no copy: the newest file is still the newest.
#[test]
fn a_name_that_is_no_file_of_ours_never_counts_as_the_newest() {
    let l = lab();
    let p = l.dir.path();
    let outside = TempDir::new("backups-newer");
    let copy = bak(13, NOW - D);
    l.file(&copy, NOW - D);
    junction(&p.join(bak(14, NOW - D)), outside.path());
    std::fs::create_dir(p.join(bak(14, NOW))).unwrap();
    l.tick();
    assert!(l.has(&copy));
    std::fs::remove_dir(p.join(bak(14, NOW - D))).unwrap();
}

#[test]
fn the_setting_is_the_one_the_daemon_started_with() {
    let l = lab_with(&json!({"retention": {"backup": "30d"}}).to_string());
    let a = bak(7, NOW - 29 * D);
    l.file(&a, NOW - 29 * D);
    l.tick();
    assert!(l.has(&a), "a value the user set holds");
    // changed after the start: the tick stops, and nothing goes by the old or the new value
    let b = bak(6, NOW - 40 * D);
    l.file(&b, NOW - 40 * D);
    std::fs::write(l.dir.path().join("settings.json"), json!({"retention": {"backup": "1d"}}).to_string()).unwrap();
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Stopped { .. })));
    assert!(l.has(&a) && l.has(&b), "stopped: nothing deleted");
    std::fs::write(l.dir.path().join("settings.json"), "{").unwrap();
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Stopped { .. })));
    assert!(l.has(&a) && l.has(&b), "a broken file stops it too");
    std::fs::write(l.dir.path().join("settings.json"), json!({"retention": {"backup": "30d"}}).to_string()).unwrap();
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Done { .. })));
    assert!(l.has(&a) && !l.has(&b), "back to the started value: the newest stays, the other goes");
}

const CHECK_KEY: &str = "backup_check_failed";

#[test]
fn the_first_tick_checks_the_database_with_nothing_due_and_ok_clears_the_key() {
    let l = lab();
    l.core.conn().execute("INSERT INTO meta(k, v) VALUES (?1, '1')", [CHECK_KEY]).unwrap();
    l.tick();
    assert_eq!(membaton::db::meta_get(&l.core.conn(), CHECK_KEY).unwrap(), None);
}

/// A table of the test's own holding a NULL that its schema then forbids: `PRAGMA quick_check` reports it, and nothing else reads it.
/// (A read-only connection does not report a broken CHECK.)
fn damage(l: &Lab, on: bool) {
    let c = rusqlite::Connection::open(l.dir.path().join("membaton.db")).unwrap();
    c.execute_batch(if on {
        "CREATE TABLE damaged(a INTEGER); INSERT INTO damaged VALUES (NULL); PRAGMA writable_schema=ON;
         UPDATE sqlite_schema SET sql='CREATE TABLE damaged(a INTEGER NOT NULL)' WHERE name='damaged'; PRAGMA writable_schema=RESET;"
    } else {
        "DROP TABLE damaged;"
    })
    .unwrap();
}

#[test]
fn a_failed_check_keeps_every_backup_while_the_daemon_lives_and_says_so() {
    let l = lab();
    let (a, b) = (bak(13, NOW - PAST), bak(14, NOW - PAST));
    l.file(&a, NOW - PAST);
    l.file(&b, NOW - PAST);
    damage(&l, true);
    assert!(matches!(l.tick().prune, Some(PruneOutcome::Done { .. })));
    assert!(l.has(&a) && l.has(&b), "all kept");
    assert!(membaton::db::meta_get(&l.core.conn(), CHECK_KEY).unwrap().is_some());
    damage(&l, false);
    l.tick();
    assert!(l.has(&a) && l.has(&b), "the same daemon still keeps them");
    let log = l.log();
    assert_eq!(log.matches("quick_check").count(), 1, "one line: {log}");
    assert!(!log.contains("damaged"), "no content: {log}");
    // the next daemon checks again
    let Lab { core, dir } = l;
    drop(core);
    let core = Core::open(dir.path(), TOKEN.into(), settings::load_from_env(dir.path()).settings, common::loaded_git("git"), dir.path().join("user")).unwrap();
    let l = Lab { core, dir };
    l.tick();
    assert!(!l.has(&a) && !l.has(&b));
    assert_eq!(membaton::db::meta_get(&l.core.conn(), CHECK_KEY).unwrap(), None);
}

#[test]
fn nothing_is_deleted_unless_a_prune_ran() {
    let l = lab();
    let old = bak(7, NOW - PAST);
    l.file(&old, NOW - PAST);
    // a clock more than a day from the high-water mark skips the prune
    assert!(l.tick_at(NOW + 2 * D).prune.is_none());
    assert!(l.has(&old), "clock skip");
    // an accepted jump holds it
    let off = NOW + 40 * D;
    policy::accept_jump(&l.core.conn(), off).unwrap();
    assert!(matches!(l.tick_at(off + H).prune, Some(PruneOutcome::Held { .. })));
    assert!(l.has(&old), "held");
    // a database error ends the prune
    l.core.conn().execute_batch("CREATE TRIGGER no_prune_ins BEFORE INSERT ON meta WHEN NEW.k = 'last_prune_ms' BEGIN SELECT RAISE(ABORT, 'blocked'); END; CREATE TRIGGER no_prune_upd BEFORE UPDATE ON meta WHEN NEW.k = 'last_prune_ms' BEGIN SELECT RAISE(ABORT, 'blocked'); END;").unwrap();
    walk(&l.core.conn(), off + D + H);
    assert!(l.tick_at(off + D + H).prune.is_none());
    assert!(l.has(&old), "failed prune");
    l.core.conn().execute_batch("DROP TRIGGER no_prune_ins; DROP TRIGGER no_prune_upd;").unwrap();
    // the explicit command prunes but never deletes a backup
    let w = off + D + H;
    let r = l.core.admin_memory("prune", &json!({}), w).unwrap();
    assert!(r["deleted"].is_number(), "{r}");
    assert!(l.has(&old), "the CLI prune");
    assert!(matches!(l.tick_at(w).prune, Some(PruneOutcome::Done { .. })));
    assert!(!l.has(&old), "the next eligible tick, with no rows to delete");
}

#[test]
fn files_in_use_links_folders_and_other_names_for_the_file_stay() {
    let l = lab();
    let p = l.dir.path();
    let old = NOW - PAST;
    let outside = TempDir::new("backups-outside");
    std::fs::write(outside.path().join("keep.txt"), b"keep").unwrap();
    // in use, whatever the sharing
    let (a, b, c) = (bak(1, old), bak(2, old), bak(3, old));
    l.file(&a, old);
    l.file(&b, old);
    l.file(&c, old);
    let shared = std::fs::File::open(p.join(&a)).unwrap();
    let exclusive = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().read(true).share_mode(0).open(p.join(&b)).unwrap()
    };
    // a junction and a folder with a backup's name, a second name, a read only file
    junction(&p.join(bak(5, old)), outside.path());
    std::fs::create_dir(p.join(bak(6, old))).unwrap();
    std::fs::write(p.join(bak(6, old)).join("inner"), b"x").unwrap();
    l.file(&bak(7, old), old);
    std::fs::hard_link(p.join(bak(7, old)), p.join("other-name.txt")).unwrap();
    l.file(&bak(1, old + 1), old);
    // the captured permissions are restored as they were; only a copy is made read only
    let original = std::fs::metadata(p.join(bak(1, old + 1))).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_readonly(true);
    std::fs::set_permissions(p.join(bak(1, old + 1)), read_only).unwrap();
    l.tick();
    for n in [&a, &b, &bak(5, old), &bak(6, old), &bak(7, old), &bak(1, old + 1)] {
        assert!(std::fs::symlink_metadata(p.join(n)).is_ok(), "{n} stays");
    }
    assert_eq!(std::fs::read(outside.path().join("keep.txt")).unwrap(), b"keep");
    assert!(p.join(bak(6, old)).join("inner").exists() && p.join("other-name.txt").exists());
    assert!(!l.has(&c), "the free one is deleted in the same pass");
    drop((shared, exclusive));
    std::fs::set_permissions(p.join(bak(1, old + 1)), original).unwrap();
    l.tick();
    assert!(!l.has(&a) && !l.has(&b) && !l.has(&bak(1, old + 1)), "free again: the next tick deletes them");
    assert!(l.has(&bak(7, old)), "two names still stay");
}

#[test]
fn a_home_reached_through_a_link_is_never_cleaned() {
    let l = lab();
    let old = NOW - PAST;
    l.file(&bak(7, old), old);
    let holder = TempDir::new("backups-link");
    let via = holder.path().join("via");
    junction(&via, l.dir.path());
    // the home is a link
    assert!(matches!(l.core.tick(&l.home_at(&via), NOW).prune, Some(PruneOutcome::Done { .. })));
    assert!(l.has(&bak(7, old)), "the folder is a link");
    assert!(l.log().contains("backup: cleanup skipped"), "{}", l.log());
    // a link above the home
    let home = l.dir.path().join("sub");
    std::fs::create_dir(&home).unwrap();
    put(&home.join(bak(7, old)), old);
    let through = holder.path().join("up");
    junction(&through, l.dir.path());
    l.core.tick(&l.home_at(&through.join("sub")), NOW);
    assert!(home.join(bak(7, old)).exists(), "a folder above it is a link");
    std::fs::remove_dir(&via).unwrap();
    std::fs::remove_dir(&through).unwrap();
    l.tick();
    assert!(!l.has(&bak(7, old)), "the same home by its own path is cleaned");
}

/// 0017 spec 9: Codex limits its own logs, so no log is deleted, and neither the MemBaton Codex home nor the user's is touched.
#[test]
fn no_codex_log_is_ever_deleted() {
    let l = lab();
    let p = l.dir.path();
    let old = NOW - 400 * D;
    let own: PathBuf = p.join("state").join("codex-home");
    std::fs::create_dir_all(own.join(".sandbox")).unwrap();
    let user = p.join("user").join(".codex");
    std::fs::create_dir_all(user.join(".sandbox")).unwrap();
    let logs = [own.join(".sandbox").join("sandbox.2025-01-02.log"), own.join("logs_2.sqlite"), user.join(".sandbox").join("sandbox.2025-01-02.log"), user.join("logs_2.sqlite")];
    for f in &logs {
        put(f, old);
    }
    l.file(&bak(7, old), old);
    l.tick();
    assert!(logs.iter().all(|f| f.exists()), "every log stays");
    assert!(!l.has(&bak(7, old)));
}

/// The tick may change its own SQLite sidecars, so the cleanup path is also run alone on inert sentinels with those exact names:
/// it never writes, renames or deletes anything but a verified old backup.
#[test]
fn clean_alone_never_changes_the_database_files_or_any_other_name() {
    let dir = TempDir::new("backups-sentinel");
    let p = dir.path();
    let old = NOW - 400 * D;
    let sentinels = ["membaton.db", "membaton.db-wal", "membaton.db-shm", "logs_2.sqlite", "settings.json", "membaton.db.old"];
    for n in sentinels {
        std::fs::write(p.join(n), format!("inert {n}")).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(p.join(n)).unwrap();
        f.set_modified(SystemTime::UNIX_EPOCH + Duration::from_millis(old as u64)).unwrap();
    }
    put(&p.join(bak(7, old)), old);
    // each entry opened for its metadata: a listing alone can carry a directory time NTFS has not refreshed yet
    let snap = || -> Vec<(String, Vec<u8>, SystemTime)> { sentinels.iter().map(|n| (n.to_string(), std::fs::read(p.join(n)).unwrap(), std::fs::symlink_metadata(p.join(n)).unwrap().modified().unwrap())).collect() };
    let before = snap();
    let mut gone = Vec::new();
    let c = membaton::backups::clean(p, "membaton.db", NOW, Duration::from_millis(AGE as u64), |n| gone.push(n.to_string())).unwrap();
    assert_eq!((gone, c.deleted, c.kept, c.unreadable), (vec![bak(7, old)], 1, 0, 0));
    assert_eq!(snap(), before, "no sentinel changed");
    let again = membaton::backups::clean(p, "membaton.db", NOW, Duration::from_millis(AGE as u64), |n| panic!("deleted {n}")).unwrap();
    assert_eq!((again.deleted, again.kept), (0, 0));
    assert_eq!(snap(), before);
    let mut left: Vec<String> = std::fs::read_dir(p).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    let mut want: Vec<String> = sentinels.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(left, want);
}

/// `reserve` counts its collision suffix with an i32 from 1, so 2147483647 is the last name it can write and 2147483648 is a name no
/// generator of ours makes: a deletion selector never accepts it, nor anything up to u32::MAX.
#[test]
fn only_a_collision_suffix_that_reserve_can_write_selects_a_backup() {
    let l = lab();
    let ms = NOW - PAST;
    let last = format!("membaton.db.v7-{ms}-2147483647.bak");
    let impossible = [format!("membaton.db.v7-{ms}-2147483648.bak"), format!("membaton.db.v7-{ms}-4294967295.bak")];
    l.file(&last, ms);
    for n in &impossible {
        l.file(n, ms);
    }
    l.tick();
    assert!(!l.has(&last), "the last suffix reserve can write is a backup");
    assert!(impossible.iter().all(|n| l.has(n)), "a suffix beyond i32::MAX is no backup of ours");
}
