//! Port choice, netsh parsing, the daemon.lock reader and the credential functions (M2a).
mod common;

use common::TempDir;
use membaton::auth;
use membaton::daemon::{self, LockState};
use membaton::port::{self, Choice, choose_port};

const NETSH_EXCLUDED_EN: &str = "
Protocol tcp Port Exclusion Ranges

Start Port    End Port
----------    --------
      5357        5357
     50000       50059     *

* - Administered port exclusions.

";

const NETSH_EXCLUDED_KO: &str = "
프로토콜 tcp 포트 제외 범위

시작 포트    끝 포트      
----------    --------      
     50000       50059     *

* - 관리 포트 제외입니다.

";

const NETSH_DYNAMIC_EN: &str = "
Protocol tcp Dynamic Port Range
---------------------------------
Start Port      : 49152
Number of Ports : 16384

";

const NETSH_DYNAMIC_KO: &str = "
프로토콜 tcp 동적 포트 범위
---------------------------------
시작 포트: 1024
포트 수: 13977

";

#[test]
fn per_user_port_vector() {
    assert_eq!(port::per_user_port("S-1-5-21-1000-2000-3000-1001"), 46371);
}

#[test]
fn user_sid_has_sid_format() {
    let sid = port::user_sid().unwrap();
    assert!(sid.starts_with("S-1-"), "{sid}");
    assert!(sid[4..].split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())), "{sid}");
}

#[test]
fn netsh_excluded_ranges_parse_in_english_and_korean() {
    assert_eq!(port::parse_excluded(NETSH_EXCLUDED_EN), vec![(5357, 5357), (50000, 50059)]);
    assert_eq!(port::parse_excluded(NETSH_EXCLUDED_KO), vec![(50000, 50059)]);
    assert_eq!(port::parse_excluded(""), vec![]);
}

#[test]
fn netsh_dynamic_range_parses_in_english_and_korean() {
    assert_eq!(port::parse_dynamic(NETSH_DYNAMIC_EN), Some((49152, 16384)));
    assert_eq!(port::parse_dynamic(NETSH_DYNAMIC_KO), Some((1024, 13977)));
    assert_eq!(port::parse_dynamic("no numbers here"), None);
}

const DYN: (u16, u32) = (49152, 16384);
fn free(_: u16) -> bool {
    true
}
fn none(_: u16) -> bool {
    false
}
fn pick(stored: Option<u16>, per_user: u16, excluded: &[(u16, u16)], dynamic: (u16, u32), bind: &dyn Fn(u16) -> bool, holds: &dyn Fn(u16) -> bool) -> Choice {
    choose_port(stored, per_user, excluded, dynamic, bind, holds).unwrap()
}

#[test]
fn choose_port_takes_the_per_user_port_when_it_passes() {
    assert_eq!(pick(None, 46371, &[], DYN, &free, &none), Choice { port: 46371, notes: vec![] });
}

#[test]
fn choose_port_moves_past_an_excluded_range() {
    let c = pick(None, 46371, &[(46300, 46400)], DYN, &free, &none);
    assert_eq!(c.port, 46401);
    assert!(c.notes[0].contains("excluded port range (46300-46400)"), "{:?}", c.notes);
}

#[test]
fn choose_port_moves_past_the_dynamic_range() {
    let c = pick(None, 46371, &[], (46000, 1000), &free, &none);
    assert_eq!(c.port, 47000);
    assert!(c.notes[0].contains("dynamic port range (46000-46999)"), "{:?}", c.notes);
}

#[test]
fn choose_port_moves_past_a_listener() {
    let c = pick(None, 46371, &[], DYN, &|p| p != 46371 && p != 46372, &none);
    assert_eq!(c.port, 46373);
    assert!(c.notes[0].contains("in use"), "{:?}", c.notes);
}

#[test]
fn choose_port_moves_past_a_real_listener() {
    let avoid = port::per_user_port(&port::user_sid().unwrap());
    let (p, _held) = (45000..48000)
        .filter(|&p| p != avoid && p + 1 != avoid)
        .find_map(|p| port::bind_exclusive(p).ok().filter(|_| port::test_bind(p + 1).is_ok()).map(|l| (p, l)))
        .expect("a free port pair");
    assert_eq!(port::test_bind(p).unwrap_err().raw_os_error(), Some(10048));
    let c = pick(None, p, &[], DYN, &|q| port::test_bind(q).is_ok(), &none);
    assert_eq!(c.port, p + 1);
}

#[test]
fn choose_port_wraps_around() {
    let c = pick(None, 48998, &[(48998, 48999)], DYN, &free, &none);
    assert_eq!(c.port, 41000);
}

#[test]
fn choose_port_keeps_a_stored_port_that_binds_or_the_daemon_holds() {
    assert_eq!(pick(Some(45555), 46371, &[], DYN, &free, &none), Choice { port: 45555, notes: vec![] });
    assert_eq!(pick(Some(45555), 46371, &[], DYN, &none, &|p| p == 45555), Choice { port: 45555, notes: vec![] });
    // kept with a warning inside an excluded or the dynamic range
    let c = pick(Some(50010), 46371, &[(50000, 50059)], DYN, &free, &none);
    assert_eq!(c.port, 50010);
    assert!(c.notes[0].starts_with("warning:") && c.notes[0].contains("excluded"), "{:?}", c.notes);
    let c = pick(Some(1500), 46371, &[], (1024, 13977), &none, &|p| p == 1500);
    assert_eq!(c.port, 1500);
    assert!(c.notes[0].starts_with("warning:") && c.notes[0].contains("dynamic"), "{:?}", c.notes);
}

#[test]
fn choose_port_replaces_a_stored_port_in_use() {
    let c = pick(Some(45555), 46371, &[], DYN, &|p| p != 45555, &none);
    assert_eq!(c.port, 46371);
    assert!(c.notes[0].contains("stored daemon.port 45555 is in use"), "{:?}", c.notes);
}

#[test]
fn choose_port_fails_when_no_port_passes() {
    let e = choose_port(None, 46371, &[], DYN, &none, &none).unwrap_err();
    assert!(e.contains("no port in 41000-48999"), "{e}");
    let e = choose_port(Some(45555), 46371, &[(41000, 48999)], DYN, &free, &none);
    assert_eq!(e.unwrap().port, 45555); // a stored port that binds is kept even when excluded
    assert!(choose_port(None, 46371, &[(41000, 48999)], DYN, &free, &free).is_err());
}

#[test]
fn lock_content_parses_only_when_complete() {
    assert_eq!(daemon::parse_lock(b"1234\n46371\n"), Some((1234, 46371)));
    for partial in [&b""[..], b"1234", b"1234\n", b"1234\n463", b"1234\n46371", b"x\n1\n", b"1\n\n"] {
        assert_eq!(daemon::parse_lock(partial), None, "{partial:?}");
    }
}

#[test]
fn lock_reader_sees_free_starting_and_running() {
    use std::io::Write;
    let dir = TempDir::new("lock");
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Free); // no file
    std::fs::write(daemon::lock_path(dir.path()), "1\n2\n").unwrap();
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Free); // stale content, lock free
    let lock = daemon::acquire(dir.path()).unwrap().expect("lock");
    assert!(daemon::acquire(dir.path()).unwrap().is_none(), "a second holder");
    assert_eq!(std::fs::read(daemon::lock_path(dir.path())).unwrap(), b"", "truncated");
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Starting);
    let mut f = std::fs::OpenOptions::new().write(true).open(daemon::lock_path(dir.path())).unwrap();
    f.write_all(b"77\n463").unwrap();
    drop(f);
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Starting); // partial port line
    lock.publish(4242, 46371).unwrap();
    assert_eq!(std::fs::read(daemon::lock_path(dir.path())).unwrap(), b"4242\n46371\n");
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Running { pid: 4242, port: 46371 });
    drop(lock);
    assert_eq!(daemon::read_lock(dir.path()).unwrap(), LockState::Free);
}

const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn token_file_is_trimmed_and_must_be_64_hex() {
    let dir = TempDir::new("token");
    let p = auth::token_path(dir.path());
    assert!(auth::read_token(dir.path()).is_err(), "missing file");
    std::fs::write(&p, format!("{TOKEN} \r\n\t")).unwrap();
    assert_eq!(auth::read_token(dir.path()).unwrap(), TOKEN);
    for bad in [&TOKEN[..63], &format!("{TOKEN}0"), &format!("{}g", &TOKEN[..63]), &format!(" {TOKEN}")] {
        std::fs::write(&p, bad).unwrap();
        assert!(auth::read_token(dir.path()).is_err(), "{bad}");
    }
}

#[test]
fn credentials_and_proof() {
    assert_eq!(auth::hex(&[0x00, 0xab, 0xff]), "00abff");
    assert!(auth::is_hex("00AbfF", 6) && !auth::is_hex("00abfg", 6) && !auth::is_hex("00ab", 6));
    assert!(auth::ct_eq(b"same", b"same") && !auth::ct_eq(b"same", b"sama") && !auth::ct_eq(b"a", b"a\0"));
    let now = 1_800_000_000_000;
    let cred = auth::derive(TOKEN, now + auth::DERIVED_LIFETIME_MS);
    assert!(cred.starts_with(&format!("mcp1.{}.", now + auth::DERIVED_LIFETIME_MS)) && cred.len() == 5 + 13 + 1 + 64);
    assert!(auth::check_derived(TOKEN, &cred, now));
    assert!(!auth::check_derived(TOKEN, &cred, now + auth::DERIVED_LIFETIME_MS), "expired");
    assert!(auth::check_derived(TOKEN, &auth::derive(TOKEN, now + 65 * 60_000), now), "at the limit");
    assert!(!auth::check_derived(TOKEN, &auth::derive(TOKEN, now + 65 * 60_000 + 1), now), "beyond the limit");
    assert!(!auth::check_derived(&TOKEN.replace('0', "1"), &cred, now), "another token");
    assert!(!auth::check_derived(TOKEN, TOKEN, now), "the master token");
    assert!(!auth::check_derived(TOKEN, &cred.replace("mcp1.", "mcp1.+"), now));
    assert!(auth::check_master(TOKEN, TOKEN) && !auth::check_master(TOKEN, &cred) && !auth::check_master(TOKEN, ""));
    // proof = HMAC-SHA256(token, "membaton-health-v1|" + c), hex
    let c = "00112233445566778899aabbccddeeff";
    // vectors computed with Python's hmac module
    assert_eq!(auth::health_proof(TOKEN, c), "9b182fa4f51ad9eec409cce7ba97f3d900519324fd7d22cc9d9a8679eada050c");
    assert_eq!(auth::derive(TOKEN, 1_800_003_600_000), "mcp1.1800003600000.7da758d690b73ce88835eb86b42560133126fa9675460b407f56c132df987f6e");
}
