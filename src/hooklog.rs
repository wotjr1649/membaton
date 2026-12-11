//! `~/.membaton/logs/hook.log`: one line per event, `<UTC ISO time> <host> <event or helper> <cause>`.
//! Callers never pass a token or a derived credential.

use std::io::Write;
use std::path::Path;

pub fn line(now_ms: i64, host: &str, what: &str, cause: &str) -> String {
    let secs = now_ms.div_euclid(1000).rem_euclid(86_400);
    let cause = cause.replace(['\r', '\n'], " ");
    format!("{}T{:02}:{:02}:{:02}Z {host} {what} {cause}\n", crate::inject::ymd(now_ms), secs / 3600, secs / 60 % 60, secs % 60)
}

/// Past this size `hook.log` becomes `hook.log.1` (replacing the older one), so the log stays bounded.
pub const MAX_BYTES: u64 = 1 << 20;

/// Appends one line; a failure to log is ignored (a hook never blocks the host).
pub fn append(home: &Path, host: &str, what: &str, cause: &str) {
    if let Some(mut f) = open(home) {
        let _ = f.write_all(line(crate::auth::now_ms(), host, what, cause).as_bytes());
    }
}

/// `hook.log`, rotated first when full, opened for appending. Rotation runs under `logs/hook.log.lock` (0016 P0 row 9),
/// tried once: a writer that finds it held skips the rotation and appends, so no writer waits; the size is read again
/// under the lock, since another writer may have rotated in between.
pub fn open(home: &Path) -> Option<std::fs::File> {
    let dir = home.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("hook.log");
    let full = || std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES);
    if full() {
        #[cfg(debug_assertions)]
        test_hold(home, "full");
        if let Ok(Some(_held)) = crate::daemon::hold(&dir.join("hook.log.lock")) {
            #[cfg(debug_assertions)]
            test_hold(home, "locked");
            if full() {
                let _ = std::fs::rename(&path, dir.join("hook.log.1"));
            }
        }
    }
    std::fs::OpenOptions::new().create(true).append(true).open(&path).ok()
}

/// Debug builds, a test home (`MEMBATON_TEST_HOME` names `home`): while `test-hooklog-hold-<stage>` exists there, a writer
/// at `stage` writes `test-hooklog-at-<stage>-<pid>` and waits for `test-hooklog-go-<stage>-<pid>` (the rotation race tests).
#[cfg(debug_assertions)]
fn test_hold(home: &Path, stage: &str) {
    if std::env::var_os(crate::daemon::TEST_HOME_VAR).is_none_or(|v| Path::new(&v) != home) || !home.join(format!("test-hooklog-hold-{stage}")).exists() {
        return;
    }
    let pid = std::process::id();
    let _ = std::fs::write(home.join(format!("test-hooklog-at-{stage}-{pid}")), "");
    while !home.join(format!("test-hooklog-go-{stage}-{pid}")).exists() {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
