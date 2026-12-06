// Test-only fake membaton.exe (0003 plan D2): copies stdin to stdout byte for byte, writes its arguments
// to args.txt beside itself and exits 0.
use std::io::{copy, stdin, stdout};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::fs::write(exe.with_file_name("args.txt"), args.join(" "));
    }
    let _ = copy(&mut stdin().lock(), &mut stdout().lock());
}
