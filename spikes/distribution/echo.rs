// Test-only fake membaton.exe for the 0003 D0 shell checks: copies stdin to stdout byte for byte and exits 0.
use std::io::{copy, stdin, stdout};

fn main() {
    let _ = copy(&mut stdin().lock(), &mut stdout().lock());
}
