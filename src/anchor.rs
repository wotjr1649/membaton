//! Anchors of an item (0034 spec 4): runs of lines of a tracked text file, kept as digests only. A write reads the cited lines and a read looks
//! whether the same run still stands anywhere in the file. Both read outside the database connection.

use crate::review::{is_link, meta, plain_root};
use crate::scope::Git;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::{Duration, Instant};

pub const MAX_ANCHORS: usize = 5;
pub const MAX_LINES: i64 = 200;
const MAX_FILE: u64 = 1024 * 1024;
/// What all the checks of one answer may take together.
pub const BUDGET: Duration = Duration::from_millis(200);
/// How many runs of one file are compared between two looks at the time.
const LOOK_EVERY: usize = 1000;

/// A cited run of lines as a writer gives it: the path, the first line (from 1) and the count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cite {
    pub path: String,
    pub line: i64,
    pub lines: i64,
}

/// What is stored of one: no text of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Relative to the worktree, with `/`.
    pub path: String,
    pub lines: i64,
    /// Over the digests of the lines, each without its line end.
    pub sha: String,
    /// The first line's digest.
    pub first_sha: String,
}

fn hex(d: &[u8]) -> String {
    d.iter().map(|b| format!("{b:02x}")).collect()
}

fn line_digest(line: &str) -> [u8; 32] {
    Sha256::digest(line.as_bytes()).into()
}

fn run_digest(lines: &[[u8; 32]]) -> String {
    let mut h = Sha256::new();
    lines.iter().for_each(|d| h.update(d));
    hex(&h.finalize())
}

/// The path with `/`, when it is relative and names no other folder than one below: no `..`, drive, stream or device syntax, and no segment
/// that Windows would read as another name.
fn relative(path: &str) -> Option<String> {
    let p = path.replace('\\', "/");
    let ok = !p.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c)) && p.split('/').all(|s| !s.is_empty() && !s.ends_with(['.', ' ']));
    ok.then_some(p)
}

/// The text of `path` under `root`: None when there is no such file, Err when it cannot be judged (a reparse point, a failed read, too large,
/// not UTF-8).
fn text(root: &Path, path: &str) -> Result<Option<String>, ()> {
    if !plain_root(root) {
        return Err(());
    }
    let mut cur = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(seg) = parts.next() {
        cur.push(seg);
        match meta(&cur) {
            Ok(m) if is_link(&m) => return Err(()),
            Ok(m) if parts.peek().is_some() && m.is_dir() => {}
            Ok(m) if parts.peek().is_none() && m.is_file() => {
                if m.len() > MAX_FILE {
                    return Err(());
                }
            }
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        }
    }
    let bytes = std::fs::read(&cur).map_err(|_| ())?;
    String::from_utf8(bytes).map(Some).map_err(|_| ())
}

/// Reads each cited run from the worktree at `root`; a refusal names the anchor by its number and echoes nothing of it.
pub fn read(git: &Git, root: &Path, cites: &[Cite], token: Option<&str>) -> Result<Vec<Anchor>, String> {
    if cites.len() > MAX_ANCHORS {
        return Err(format!("at most {MAX_ANCHORS} anchors"));
    }
    cites
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let bad = |why: &str| format!("anchor {}: {why}", i + 1);
            if !(1..=MAX_LINES).contains(&c.lines) || c.line < 1 {
                return Err(bad("line is from 1 and lines from 1 to 200"));
            }
            let path = relative(&c.path).ok_or_else(|| bad("path is relative to the worktree, without .."))?;
            if crate::policy::red(&crate::sanitize::sanitize(&path, false), token) != path {
                return Err(bad("path holds something that would be redacted"));
            }
            match git.run(root, &["ls-files", "--error-unmatch", "--", &format!(":(literal){path}")]) {
                Some((true, _)) => {}
                _ => return Err(bad("not a file git tracks here")),
            }
            let text = text(root, &path).ok().flatten().ok_or_else(|| bad("not a plain UTF-8 text file of at most 1 MiB"))?;
            let run: Vec<[u8; 32]> = text.lines().skip((c.line - 1) as usize).take(c.lines as usize).map(line_digest).collect();
            if run.len() != c.lines as usize {
                return Err(bad("the file has no such lines"));
            }
            Ok(Anchor { path, lines: c.lines, sha: run_digest(&run), first_sha: hex(&run[0]) })
        })
        .collect()
}

/// Whether the anchor's run stands anywhere in the file under `root`; None when that cannot be judged or `late` says the time is up (asked
/// before the file is read and every 1000 runs within it).
pub fn holds(root: &Path, a: &Anchor, late: &dyn Fn() -> bool) -> Option<bool> {
    if late() {
        return None;
    }
    let Some(text) = text(root, &a.path).ok()? else { return Some(false) };
    let lines: Vec<[u8; 32]> = text.lines().map(line_digest).collect();
    for (i, run) in lines.windows(a.lines.max(1) as usize).enumerate() {
        if i > 0 && i % LOOK_EVERY == 0 && late() {
            return None;
        }
        // only runs that begin with the first line are hashed
        if hex(&run[0]) == a.first_sha && run_digest(run) == a.sha {
            return Some(true);
        }
    }
    Some(false)
}

/// `holds` for each anchor of one answer, all within [`BUDGET`]; no worktree (None) judges nothing.
pub fn check(root: Option<&Path>, anchors: &[Anchor]) -> Vec<Option<bool>> {
    let deadline = Instant::now() + BUDGET;
    anchors.iter().map(|a| root.and_then(|r| holds(r, a, &|| Instant::now() >= deadline))).collect()
}

/// The items of `cited` with a run that is gone, all within one [`BUDGET`]: one not checked in time is not drifted.
pub fn drifted(root: Option<&Path>, cited: &[(i64, Vec<Anchor>)]) -> std::collections::HashSet<i64> {
    let all: Vec<Anchor> = cited.iter().flat_map(|(_, a)| a.iter().cloned()).collect();
    let mut checked = check(root, &all).into_iter();
    cited.iter().filter(|(_, a)| checked.by_ref().take(a.len()).fold(false, |gone, h| gone | (h == Some(false)))).map(|(id, _)| *id).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    /// A check that runs out of time says nothing, before a file and inside one.
    #[test]
    fn a_check_out_of_time_is_no_evidence() {
        let dir = std::env::temp_dir().join(format!("membaton-test-{}-anchor", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // canonical, so no link above the root is judged
        let root = dunce::canonicalize(&dir).unwrap();
        std::fs::write(root.join("f"), "x\n".repeat(3000) + "y\n").unwrap();
        let a = Anchor { path: "f".into(), lines: 1, sha: run_digest(&[line_digest("y")]), first_sha: hex(&line_digest("y")) };
        assert_eq!(holds(&root, &a, &|| false), Some(true));
        assert_eq!(holds(&root, &a, &|| true), None);
        let looked = Cell::new(0);
        assert_eq!(holds(&root, &a, &|| { looked.set(looked.get() + 1); looked.get() > 1 }), None);
        assert_eq!(looked.get(), 2, "once before the file and once at its 1000th run");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
