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
