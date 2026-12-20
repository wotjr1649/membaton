use membaton::release::{self, Version};

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn json(version: &str, api: &str, url: &str, sha: &str) -> String {
    format!(r#"{{"version": "{version}", "api": {api}, "url": "{url}", "sha256": "{sha}"}}"#)
}

fn url(v: &str) -> String {
    format!("https://github.com/wotjr1649/membaton/releases/download/v{v}/membaton.exe")
}

fn err(s: &str) -> String {
    release::parse(s.as_bytes()).unwrap_err()
}

#[test]
fn valid_release_parses() {
    let r = release::parse(json("1.20.3", "2", &url("1.20.3"), SHA).as_bytes()).unwrap();
    assert_eq!(r.version, Version(1, 20, 3));
    assert_eq!(r.api, 2);
    assert_eq!(r.sha256, SHA);
}

#[test]
fn each_rejection_names_its_cause() {
    let big = format!("{}{}", json("1.0.0", "1", &url("1.0.0"), SHA), " ".repeat(4096));
    assert_eq!(err(&big), "release.json is over 4 KB");
    assert_eq!(err("{"), "release.json is not valid JSON");
    for v in ["1.0", "1.0.0.0", "1.0.x", "-1.0.0", "+1.0.0", "1..0", " 1.0.0", "99999999999999999999.0.0"] {
        assert_eq!(err(&json(v, "1", &url(v), SHA)), "release.json has an invalid version", "{v}");
    }
    for a in ["0", "-1", "1.5", "\"1\""] {
        assert_eq!(err(&json("1.0.0", a, &url("1.0.0"), SHA)), "release.json has an invalid api", "{a}");
    }
    let upper = SHA.to_uppercase();
    let non_hex = format!("{}g", &SHA[1..]);
    for s in [&SHA[1..], upper.as_str(), non_hex.as_str()] {
        assert_eq!(err(&json("1.0.0", "1", &url("1.0.0"), s)), "release.json has an invalid sha256");
    }
    for u in [url("1.0.1"), url("1.0.0").replace("https", "http"), format!("{}?x", url("1.0.0")), url("1.0.0").replace("wotjr1649", "other")] {
        assert_eq!(err(&json("1.0.0", "1", &u, SHA)), "release.json has a url not built from its version", "{u}");
    }
}

#[test]
fn exactly_4096_bytes_is_valid() {
    let base = json("1.0.0", "1", &url("1.0.0"), SHA);
    let padded = format!("{base}{}", " ".repeat(4096 - base.len()));
    assert_eq!(padded.len(), 4096);
    assert!(release::parse(padded.as_bytes()).is_ok());
}

#[test]
fn versions_compare_numerically_by_field() {
    let p = |s| Version::parse(s).unwrap();
    assert!(p("0.10.0") > p("0.9.9"));
    assert!(p("1.0.0") > p("0.99.99"));
    assert!(p("1.2.10") > p("1.2.9"));
    assert_eq!(p("01.2.3"), p("1.2.3"));
    assert_eq!(p("1.2.3").to_string(), "1.2.3");
    assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
}

#[test]
fn read_rejects_an_oversized_file_and_a_missing_one() {
    let dir = std::env::temp_dir().join(format!("membaton-release-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("release.json");
    std::fs::write(&f, vec![b' '; 5000]).unwrap();
    assert_eq!(release::read(&f).unwrap_err(), "release.json is over 4 KB");
    std::fs::remove_file(&f).unwrap();
    assert!(release::read(&f).unwrap_err().starts_with("release.json cannot be read"));
    std::fs::remove_dir(&dir).unwrap();
}

/// The DLL names in a PE32+ file's import and delay-import directories.
fn pe_imports(b: &[u8]) -> Vec<String> {
    let u16_at = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
    let pe = u32_at(0x3C);
    assert_eq!(&b[pe..pe + 4], b"PE\0\0");
    let (sections, opt_size, opt) = (u16_at(pe + 6), u16_at(pe + 20), pe + 24);
    assert_eq!(u16_at(opt), 0x20B, "PE32+");
    let table = opt + opt_size;
    let offset = |rva: usize| {
        (0..sections)
            .map(|i| table + i * 40)
            .find_map(|s| {
                let (va, size, raw) = (u32_at(s + 12), u32_at(s + 8).max(u32_at(s + 16)), u32_at(s + 20));
                (rva >= va && rva < va + size).then(|| rva - va + raw)
            })
            .expect("an RVA inside a section")
    };
    let name = |rva: usize| {
        let o = offset(rva);
        String::from_utf8_lossy(&b[o..o + b[o..].iter().position(|&c| c == 0).unwrap()]).into_owned()
    };
    let mut out = Vec::new();
    // data directory 1 (imports, 20-byte descriptors, name at +12) and 13 (delay imports, 32 bytes, name at +4)
    for (dir, size, at) in [(1, 20, 12), (13, 32, 4)] {
        let rva = u32_at(opt + 112 + dir * 8);
        if rva == 0 {
            continue;
        }
        let mut d = offset(rva);
        while b[d..d + size].iter().any(|&c| c != 0) {
            out.push(name(u32_at(d + at)));
            d += size;
        }
    }
    out
}

#[test]
fn the_exe_needs_no_visual_cpp_runtime() {
    let imports = pe_imports(&std::fs::read(env!("CARGO_BIN_EXE_membaton")).unwrap());
    assert!(imports.iter().any(|n| n.eq_ignore_ascii_case("KERNEL32.dll")), "{imports:?}");
    let crt: Vec<&String> = imports.iter().filter(|n| {
        let n = n.to_ascii_lowercase();
        n.starts_with("vcruntime") || n.starts_with("msvcp") || n.starts_with("api-ms-win-crt-")
    }).collect();
    assert!(crt.is_empty(), "the exe imports the C runtime {crt:?}: .cargo/config.toml must keep +crt-static");
}
