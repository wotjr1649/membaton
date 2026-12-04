//! The proxy rule (spec section 2, U18, U22) over environment pairs.
use membaton::hookcli::{first_time, marker_name, session_start_output};
use membaton::proxy::{NOTICE, uncovered_in};
use membaton::scope::Host;

fn u(h: Host, vars: &[(&str, &str)]) -> bool {
    uncovered_in(h, vars.iter().map(|(a, b)| (a.to_string(), b.to_string())))
}

#[test]
fn each_variable_alone_per_host() {
    for (name, claude, codex) in [("HTTP_PROXY", true, true), ("HTTPS_PROXY", true, false), ("ALL_PROXY", true, true)] {
        assert_eq!(u(Host::Claude, &[(name, "http://p:1")]), claude, "claude {name}");
        assert_eq!(u(Host::Codex, &[(name, "http://p:1")]), codex, "codex {name}");
    }
    assert!(!u(Host::Claude, &[]) && !u(Host::Codex, &[]), "nothing set");
    assert!(!u(Host::Claude, &[("NO_PROXY", "x")]), "NO_PROXY alone is not a proxy");
}

#[test]
fn lowercase_and_mixed_case_names_are_read() {
    for name in ["http_proxy", "https_proxy", "all_proxy", "Http_Proxy"] {
        assert!(u(Host::Claude, &[(name, "http://p:1")]), "{name}");
    }
    assert!(!u(Host::Claude, &[("http_proxy", "p"), ("no_proxy", "127.0.0.1")]));
    assert!(!u(Host::Claude, &[("HTTP_PROXY", "p"), ("No_Proxy", "127.0.0.1")]));
}

#[test]
fn no_proxy_is_split_on_commas_and_trimmed_and_only_127_0_0_1_covers() {
    let covered = |np: &str| !u(Host::Claude, &[("HTTP_PROXY", "p"), ("NO_PROXY", np)]);
    for np in ["127.0.0.1", " 127.0.0.1 ", "localhost, 127.0.0.1", "a.example ,127.0.0.1, b.example", "127.0.0.1,"] {
        assert!(covered(np), "{np:?} covers");
    }
    for np in ["*", "localhost", "127.0.0.0/8", "127.0.0.1:41000", "127.0.0.10", "0127.0.0.1", "", "127.0.0.1 x", "::1"] {
        assert!(!covered(np), "{np:?} stays uncovered");
    }
}

#[test]
fn an_empty_variable_is_not_set() {
    assert!(!u(Host::Claude, &[("HTTP_PROXY", "")]));
    assert!(!u(Host::Codex, &[("ALL_PROXY", ""), ("HTTP_PROXY", "")]));
    assert!(u(Host::Codex, &[("ALL_PROXY", "p"), ("HTTP_PROXY", "")]));
    // an empty NO_PROXY covers nothing
    assert!(u(Host::Claude, &[("HTTP_PROXY", "p"), ("NO_PROXY", "")]));
}

#[test]
fn notice_output_forms() {
    assert_eq!(session_start_output(None, "plain"), "plain");
    assert_eq!(session_start_output(None, ""), "");
    let v: serde_json::Value = serde_json::from_str(&session_start_output(Some(NOTICE), "")).unwrap();
    assert_eq!(v, serde_json::json!({"systemMessage": NOTICE}));
    let v: serde_json::Value = serde_json::from_str(&session_start_output(Some(NOTICE), "inj")).unwrap();
    assert_eq!(v, serde_json::json!({"systemMessage": NOTICE, "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": "inj"}}));
}

#[test]
fn markers_are_per_host_and_session_and_old_ones_go() {
    use sha2::{Digest, Sha256};
    let want = format!("proxy-{}", &membaton::auth::hex(&Sha256::digest(b"claude|s1"))[..16]);
    assert_eq!(marker_name("proxy-", Host::Claude, "s1"), want);
    assert_ne!(marker_name("proxy-", Host::Codex, "s1"), want);
    assert!(marker_name("notice-", Host::Codex, "s1").starts_with("notice-") && marker_name("notice-", Host::Codex, "s1").len() == 7 + 16);
    let dir = std::env::temp_dir().join(format!("membaton-test-markers-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(8 * 86_400);
    for n in ["notice-old", "proxy-old", "other-old"] {
        std::fs::File::create(dir.join(n)).unwrap().set_modified(old).unwrap();
    }
    std::fs::File::create(dir.join("proxy-fresh")).unwrap();
    assert!(first_time(&dir, "proxy-new"), "the first call creates the marker");
    assert!(!first_time(&dir, "proxy-new"), "the second finds it");
    let left: std::collections::BTreeSet<String> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["other-old", "proxy-fresh", "proxy-new"].map(String::from).into_iter().collect());
    let _ = std::fs::remove_dir_all(&dir);
}
