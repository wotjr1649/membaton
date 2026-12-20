//! Processes known by identity (pid and creation time), shared by the tests that start child trees and must see them end.
use membaton::proc::Process;
use std::path::Path;
use std::time::{Duration, Instant};

/// The identity a grandchild recorded: its pid and creation time.
pub fn read_id(p: &Path) -> (u32, i64) {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let t = std::fs::read_to_string(p).unwrap_or_default();
        let mut w = t.split_whitespace();
        if let (Some(Ok(pid)), Some(Ok(ctime))) = (w.next().map(str::parse), w.next().map(str::parse)) {
            return (pid, ctime);
        }
        assert!(Instant::now() < until, "no identity in {}", p.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The process of identity `id`, opened so it can be ended through this handle; None when no process has that pid and
/// creation time (it has ended, or its pid was reused by another process).
pub fn same(id: (u32, i64)) -> Option<Process> {
    Process::open_to_end(id.0).filter(|p| p.ctime() == Some(id.1))
}

/// A recorded grandchild, held open from the first look to its end so its pid cannot be reused in between. Dropping it
/// (success, failure or unwind) ends it through this handle when it still runs and checks its end; an identity already
/// gone is never ended.
pub struct Grandchild(pub Option<Process>);

impl Grandchild {
    pub fn new(id: (u32, i64)) -> Grandchild {
        Grandchild(same(id))
    }

    /// Whether it ends within `wait` (it may take a moment after its job is terminated).
    pub fn ends_within(&self, wait: Duration) -> bool {
        self.0.as_ref().is_none_or(|p| p.wait(wait))
    }
}

impl Drop for Grandchild {
    fn drop(&mut self) {
        let Some(p) = &self.0 else { return };
        if !p.wait(Duration::ZERO) {
            p.end();
        }
        if !p.wait(Duration::from_secs(10)) && !std::thread::panicking() {
            panic!("the grandchild {} was not ended", p.pid());
        }
    }
}
