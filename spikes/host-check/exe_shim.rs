// Test-only shim for the Codex header helper given as an absolute .exe (plan M0c C7).
// It reads <its own name>.args next to it (one argument per line: program first) and runs that command,
// so the Python probe can stand behind a path without arguments. Its own arguments follow those (0003 D0's fake membaton.exe).
use std::{env, fs, process::{exit, Command}};

fn main() {
    let exe = env::current_exe().expect("current_exe");
    let spec = fs::read_to_string(exe.with_extension("args")).expect("args file");
    let mut parts = spec.lines().map(str::trim_end).filter(|l| !l.is_empty());
    let prog = parts.next().expect("program line");
    let code = Command::new(prog).args(parts).args(env::args_os().skip(1)).status().map(|s| s.code().unwrap_or(1)).unwrap_or(1);
    exit(code);
}
