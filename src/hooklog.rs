//! `~/.membaton/logs/hook.log`: one line per event, `<UTC ISO time> <host> <event or helper> <cause>`.
//! Callers never pass a token or a derived credential.

use std::io::Write;
use std::path::Path;

pub fn line(now_ms: i64, host: &str, what: &str, cause: &str) -> String {
    let secs = now_ms.div_euclid(1000).rem_euclid(86_400);
    let cause = cause.replace(['\r', '\n'], " ");
    format!("{}T{:02}:{:02}:{:02}Z {host} {what} {cause}\n", crate::inject::ymd(now_ms), secs / 3600, secs / 60 % 60, secs % 60)
}

/// Appends one line; a failure to log is ignored (a hook never blocks the host).
pub fn append(home: &Path, host: &str, what: &str, cause: &str) {
    let dir = home.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("hook.log")) {
        let _ = f.write_all(line(crate::auth::now_ms(), host, what, cause).as_bytes());
    }
}
