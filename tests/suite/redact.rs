use membaton::redact::{MARKER, Opts, find, redact};
use std::path::{Path, PathBuf};

const T: &Opts = &Opts::TEXT;

fn red(s: &str) -> String {
    redact(s, T)
}

/// Asserts that `secret` is gone and the marker is there.
fn gone(input: &str, secret: &str) {
    let out = red(input);
    assert!(!out.contains(secret), "not redacted: {input:?} -> {out:?}");
    assert!(out.contains(MARKER), "{out:?}");
}

fn kept(input: &str) {
    assert_eq!(red(input), input, "false positive");
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    fn token(&mut self, alphabet: &[u8], n: usize) -> String {
        (0..n).map(|_| alphabet[(self.next() % alphabet.len() as u64) as usize] as char).collect()
    }
}

const B62: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64URL: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn rate(rng: &mut Rng, alphabet: &[u8], len: usize, n: usize) -> f64 {
    let hit = (0..n)
        .filter(|_| {
            let t = rng.token(alphabet, len);
            !red(&format!("value {t} end")).contains(&t)
        })
        .count();
    hit as f64 / n as f64
}

#[test]
fn api_key_prefixes() {
    let cases = [
        "sk-ant-api03-Xk2mQ9vLp0aRt7WzYb4NcDe8FgHj3Ks",
        "sk-proj-abcDEF123456ghiJKL789mnoPQR",
        "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8",
        "github_pat_11ABCDEFG0abcdefghijkl_mnopqrstuvwxyz0123456789",
        "AKIAIOSFODNN7EXAMPLE",
        "AIzaSyA1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q",
        "xoxb-123456789012-abcdefghijkl",
        "sk_live_4eC39HqLyjWDarjtT1zdp7dc",
        "glpat-abcd1234efgh5678ijkl",
        "hf_abcdEFGHijklMNOPqrstUVWXyz0123456789",
        "npm_abcdefghijklmnopqrstuvwxyz0123456789",
    ];
    for k in cases {
        gone(&format!("key is {k} ok"), k);
        assert_eq!(red(&format!("key is {k}, ok")), format!("key is {MARKER}, ok"), "{k}");
    }
    // a prefix inside a longer word is not a key
    kept("the task-based-approach-document-number-1 is fine");
    kept("risk-assessment-framework-v2");
    kept("sk-short");
}

#[test]
fn jwt_pem_and_connection_strings() {
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.dBjftJeZ4CVPmB92K27uhbUJU1p1r";
    assert_eq!(red(&format!("bearer {jwt} now")), format!("bearer {MARKER} now"));
    let pem = "x\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\nabc\n-----END RSA PRIVATE KEY-----\ny";
    assert_eq!(red(pem), format!("x\n{MARKER}\ny"));
    assert_eq!(red("-----BEGIN PRIVATE KEY-----\ntruncated"), MARKER);
    assert_eq!(red("db postgres://admin:hunter22pw@db.local:5432/app ok"), format!("db postgres://{MARKER}@db.local:5432/app ok"));
    assert_eq!(red("redis://:s3cr3tpass@cache"), format!("redis://{MARKER}@cache"));
    kept("see https://user@example.com/path and https://example.com:8080/a@b");
}

#[test]
fn key_name_values() {
    assert_eq!(red("password=hunter2hunter2"), format!("password={MARKER}"));
    assert_eq!(red("DB_PASSWORD: hunter2hunter2 next"), format!("DB_PASSWORD: {MARKER} next"));
    assert_eq!(red(r#"{"api_key": "abcd1234efgh", "x": 1}"#), format!(r#"{{"api_key": "{MARKER}", "x": 1}}"#));
    assert_eq!(red("?api-key=abcd1234&x=1"), format!("?api-key={MARKER}"));
    assert_eq!(red("비밀번호: abcd1234efgh"), format!("비밀번호: {MARKER}"));
    assert_eq!(red("토큰=abcd1234efgh"), format!("토큰={MARKER}"));
    assert_eq!(red("Secret = abcdefgh12"), format!("Secret = {MARKER}"));
    gone("client_secret=abcdefgh12", "abcdefgh12");
    // fewer than 8 characters, whitespace or no separator: kept
    kept("password=short");
    kept("token: two words here");
    kept("the token expires in a day");
    kept("password: [REDACTED]");
}

/// 0044 spec 1.4: a redaction that runs over a tag of a pasted block takes as much text as before and leaves the tag.
#[test]
fn a_line_of_many_paste_tags_is_read_in_one_pass() {
    // the end of the line trimmed again at every tag takes minutes
    let s = format!("{}{}", r#"<pasted_content id="a">"#.repeat(16_000), " ".repeat(500_000));
    let started = std::time::Instant::now();
    assert_eq!(red(&s), s);
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
}

#[test]
fn a_redaction_takes_no_paste_tag_with_it() {
    let (open, close) = (r#"<pasted_content id="a1_-">"#, r#"</pasted_content id="a1_-">"#);
    // outside the tags, byte for byte as without them
    let body = "token: abcdefgh12345\nDB_PASS=hunter2x\nplain words https://u:pw@host/x";
    assert_eq!(red(&format!("see {open}\n{body}\n{close} end")), format!("see {open}\n{}\n{close} end", red(body)));
    assert_eq!(red(&format!("{open}\nDB_PASS=abc12345{close} typed")), format!("{open}\nDB_PASS={MARKER}{close}{MARKER}"));
    assert_eq!(red(&format!("{open}\n-----BEGIN KEY-----\nMIIDdz\n{close} thanks")), format!("{open}\n{MARKER}{close}{MARKER}"));
    // right behind a kept tag a line and a word begin
    assert_eq!(red(&format!("{open}DB_PASS=hunter2x\n{close} end")), format!("{open}DB_PASS={MARKER}\n{close} end"));
    assert_eq!(red(&format!("run {open}export DB_PASS=hunter2x")), format!("run {open}export DB_PASS={MARKER}"));
    assert_eq!(red(&format!("run {open}--token abcdefgh7 end")), format!("run {open}--token {MARKER} end"));
    // behind a closing tag the user types on: no line begins there
    for typed in [" PORT=8080 is fixed, keep it", "PORT=8080으로 하자"] {
        let s = format!("{open}x{close}{typed}");
        assert_eq!(red(&s), s);
    }
    // behind an opening tag the value ends at the next tag
    assert_eq!(red(&format!("{open}PORT=8080 is fixed{close} keep it")), format!("{open}PORT={MARKER}{close} keep it"));
    // a rest that is only the marker is no new match: the text stays a rewriting of itself and keeps its provenance
    let done = format!("on\u{2026} {open}\nA_B={close} please");
    assert!(membaton::redact::trace(&done, T).is_some(), "{:?}", red(&done));
    // an id that a rule redacts on its own stays redacted
    let token = r#"<pasted_content id="xoxb-0123456789">"#;
    assert_eq!(red(&format!("see {token}")), format!("see <pasted_content id=\"{MARKER}\">"));
    // an id that is no id of a wrapper keeps nothing back
    for id in ["a b", "seventeen-letters", ""] {
        assert_eq!(red(&format!("DB_PASS=abc12345<pasted_content id=\"{id}\">")), format!("DB_PASS={MARKER}"), "{id:?}");
    }
}

#[test]
fn env_lines() {
    assert_eq!(red("A=1\nDATABASE_URL=sqlite:///x.db\nb=2"), format!("A=1\nDATABASE_URL={MARKER}\nb=2"));
    assert_eq!(red("  export AWS_REGION=eu-west-1"), format!("  export AWS_REGION={MARKER}"));
    kept("set FOO= later");
    kept("use RUST_LOG=debug inline"); // not at the start of a line
}

#[test]
fn daemon_token() {
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let o = Opts { entropy: false, daemon_token: Some(token) };
    assert_eq!(redact(&format!("t={token}."), &o), format!("t={MARKER}."));
    let derived = format!("mcp1.1799999999999.{token}");
    assert_eq!(redact(&format!("h {derived} e"), &Opts::KEY), format!("h {MARKER} e"));
    assert_eq!(redact("a mcp1.123 b", &Opts::KEY), "a mcp1.123 b");
}

#[test]
fn high_entropy_rules_and_key_fields() {
    let t = "Xk2mQ9vLp0aRt7WzYb4NcDe8FgHj3Ks";
    gone(&format!("see {t}."), t);
    assert_eq!(red(&format!("see {t}.")), format!("see {MARKER}."));
    // the whole run goes, joined by - or _ too
    assert_eq!(red("x a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5-tail"), format!("x {MARKER}"));
    // topic_key and branch: no entropy rule, but the other patterns still apply
    assert_eq!(redact(t, &Opts::KEY), t);
    assert_eq!(redact("sk-ant-api03-Xk2mQ9vLp0aRt7WzYb4NcDe8", &Opts::KEY), MARKER);
    // base64 with padding or slashes: the whole run
    gone("v QUJDREVGR0hJSktMTW5vcHFyc3R1dnd4eXowMTIzNDU2Nzg5Kz+/abcdef== e", "QUJD");
    // a hexadecimal secret is a known miss
    kept("deadbeef0123456789abcdef0123456789abcdef0123456789");
}

#[test]
fn evidence_json_is_redacted_too() {
    let ev = r#"{"cmd":"curl https://u:pw123456@h.example/x","out":"token=abcd1234efgh","k":"sk-ant-api03-Xk2mQ9vLp0aRt7WzYb4NcDe8"}"#;
    let out = red(ev);
    for s in ["pw123456", "abcd1234efgh", "Xk2mQ9vLp0aRt7Wz"] {
        assert!(!out.contains(s), "{out}");
    }
    assert!(serde_json::from_str::<serde_json::Value>(&out).is_ok(), "still JSON: {out}");
}

#[test]
fn full_width_colon_note_is_stored() {
    kept("토큰：24시간 만료");
    kept("토큰: 24시간 만료");
}

#[test]
fn full_width_bypass_is_redacted_through_the_nfkc_copy() {
    let fw_key = "ｓｋ－ａｎｔ－ａｐｉ０３－Ｘｋ２ｍＱ９ｖＬｐ０ａＲｔ７Ｗｚ";
    let out = red(&format!("k {fw_key} e"));
    assert!(!out.contains('ｓ') && !out.contains("Ｘｋ"), "{out}");
    assert_eq!(out, format!("k {MARKER} e"));
    // the field is stored as the redacted NFKC copy
    assert_eq!(red("ｐａｓｓｗｏｒｄ＝hunter2hunter2 ｘ"), format!("password={MARKER} x"));
    // nothing matches: the field is left as written (no NFKC conversion)
    assert_eq!(red("ｘ ㄱ"), "ｘ ㄱ");
    // a normal secret plus a full-width one in the same field
    let out = red("sk-ant-api03-Xk2mQ9vLp0aRt7WzYb4NcDe8 ｔｏｋｅｎ＝abcd1234efgh");
    assert!(!out.contains("Xk2m") && !out.contains("abcd1234"), "{out}");
}

#[test]
fn uuids_paths_urls_branches_and_kebab_keys_are_kept() {
    for s in [
        "550e8400-e29b-41d4-a716-446655440000",
        "conversation-turn-550e8400-e29b-41d4-a716-446655440000",
        "session_550e8400-e29b-41d4-a716-446655440000/x",
        "D:/work/membaton/docs/changes/0001-membaton-poc/spec.md",
        "C:\\Users\\alice\\.membaton\\settings.json",
        "src/search/bigram.rs and tests/common/mod.rs",
        "https://modelcontextprotocol.io/specification/2026-07-28/basic/transports",
        "https://github.com/modelcontextprotocol/rust-sdk/issues/116",
        "feature/m1a-core-library-search-and-redaction",
        "fix/issue-1234-daemon-token-compare-constant-time",
        "decision-auth-session-lifetime-and-retention-policy",
        "use-sqlite-wal-with-secure-delete-and-fts5-index",
        "0.43.0 3.54.1 v2.0.0-rc1 1799999999999",
    ] {
        kept(s);
    }
}

#[test]
fn random_tokens_of_40_plus_characters_are_redacted() {
    let mut rng = Rng(0x4D45_4D42_4154_4F4E);
    let n = 4000;
    for (name, alphabet, len) in [("base64", B64, 40), ("base64", B64, 44), ("base64url", B64URL, 43), ("base62", B62, 43)] {
        let r = rate(&mut rng, alphabet, len, n);
        println!("{name} {len}: {:.2}%", r * 100.0);
        assert!(r >= 0.99, "{name} {len}: {r}");
    }
}

#[test]
fn print_miss_rates_for_shorter_random_tokens() {
    let mut rng = Rng(0x4D45_4D42_4154_4F4E ^ 0xFFFF);
    println!("redaction rate (%) of random tokens, 4000 samples each");
    println!("len  base62 base64url base64");
    for len in 24..=42 {
        let (a, b, c) = (rate(&mut rng, B62, len, 4000), rate(&mut rng, B64URL, len, 4000), rate(&mut rng, B64, len, 4000));
        println!("{len:>3}  {:>5.1}  {:>5.1}  {:>5.1}", a * 100.0, b * 100.0, c * 100.0);
    }
}

fn md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            md_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "md") {
            out.push(p);
        }
    }
}

fn looks_like_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    (0..b.len().saturating_sub(35)).any(|i| {
        (0..36).all(|k| if [8, 13, 18, 23].contains(&k) { b[i + k] == b'-' } else { b[i + k].is_ascii_hexdigit() })
    })
}

fn is_kebab(s: &str) -> bool {
    s.contains('-') && s.split('-').all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

/// The matched text is one of the strings that must never be redacted.
fn forbidden(m: &str) -> bool {
    looks_like_uuid(m) || m.contains(['/', '\\']) || m.contains("://") || is_kebab(m)
}

#[test]
fn no_false_positives_over_this_repositorys_docs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    let mut files = Vec::new();
    md_files(&root, &mut files);
    assert!(!files.is_empty());
    let (mut bad, mut other) = (Vec::new(), Vec::new());
    let mut lines = 0;
    for f in &files {
        let text = std::fs::read_to_string(f).unwrap();
        for (n, line) in text.lines().enumerate() {
            lines += 1;
            for m in find(line, T) {
                let hit = &line[m.start..m.end];
                let item = format!("{}:{} [{}] {hit:?}", f.strip_prefix(&root).unwrap().display(), n + 1, m.rule);
                if forbidden(hit) { bad.push(item) } else { other.push(item) }
            }
        }
    }
    println!("{} files, {lines} lines; {} other redactions:", files.len(), other.len());
    for o in &other {
        println!("  {o}");
    }
    assert!(bad.is_empty(), "redactions of UUIDs, paths, URLs, branch names or kebab keys:\n{}", bad.join("\n"));
}

/// The vendor prefixes and key shapes added after comparing the list with another tool's (0009 B9): each is found by
/// the prefix rule and its whole token replaced; ordinary text near it is kept.
#[test]
fn added_vendor_prefixes() {
    let rep = |s: &str, n: usize| s.repeat(n);
    let hexs = rep("0123456789abcdef", 4);
    let cases = [
        "xoxe-1234567890-abcdefghij".to_string(),
        format!("whsec_{}", rep("aB3dE6gH", 4)),
        "gldt-abcd1234efgh5678ijkl".to_string(),
        "glrt-abcd1234efgh5678ijkl".to_string(),
        format!("dckr_pat_{}", rep("Ab1_", 7)),
        format!("lin_api_{}", rep("a1B2c3D4e5", 4)),
        format!("ntn_{}", rep("a1B2c3D4e5", 5)),
        format!("secret_{}aB3", rep("aB3dE6gH9j", 4)),
        format!("doo_v1_{hexs}"),
        format!("dor_v1_{hexs}"),
        format!("shpca_{}", &hexs[..32]),
        format!("shppa_{}", &hexs[..32]),
        format!("shpss_{}", &hexs[..32]),
        format!("dapi{}", &hexs[..32]),
        format!("hvs.{}", rep("aB3-dE6_", 12)),
        format!("hvb.{}", rep("aB3-dE6_", 18)),
        format!("rc_live_{}", rep("aB3dE6gH", 3)),
        format!("sbp_{}", &hexs[..40]),
        format!("sntryu_{hexs}"),
        format!("sntrys_{}", rep("aB3+dE6/", 8)),
        format!("glsa_{}_deadbeef", rep("aB3dE6gH", 4)),
        format!("glc_{}", rep("aB3dE6gH", 5)),
        format!("PMAK-{}-{}", &hexs[..24], &hexs[..34]),
        format!("pul-{}", &hexs[..40]),
        format!("dp.pt.{}", rep("aB3dE6gH9j", 4) + "aB3"),
        format!("HRKU-AA{}", rep("aB3-dE6_", 8)),
        format!("ATATT3{}", rep("aB3-dE6_", 24)),
    ];
    for k in &cases {
        let text = format!("key {k}, ok");
        assert!(find(&text, T).iter().any(|m| m.rule == "prefix" && text[m.start..m.end] == *k), "prefix rule missed {k}");
        assert_eq!(red(&text), format!("key {MARKER}, ok"), "{k}");
    }
    for ok in [
        "dapi is the short name of the API doc, dapifoo bar",
        "the secret_santa_gift_exchange_is_on_friday_next_week",
        "ntn_ and glc_ and sbp_ are prefixes only",
        "https://hvs.example.com/path and pul-request-review-notes-for-the-release",
        "dp.pt.example; rc_live_ tag; xoxe- alone; whsec_ alone",
        "토큰 설계 문서와 비밀번호 정책을 정리했다. 쿠키 정책: 세션 만료는 30분이다",
    ] {
        kept(ok);
    }
}

#[test]
fn cookie_authorization_flag_pwd_and_aws_key_shapes() {
    assert_eq!(red("Cookie: sessionid=abc123def456; theme=dark\nnext"), format!("Cookie: {MARKER}\nnext"));
    assert_eq!(red("Set-Cookie: sid=zzzz9999; Path=/"), format!("Set-Cookie: {MARKER}"));
    assert_eq!(red(r#"{"cookie": "sid=zzzz9999"}"#), format!(r#"{{"cookie": "{MARKER}"}}"#));
    assert_eq!(red("cookie=abcd1234efgh"), format!("cookie={MARKER}"));
    assert_eq!(red("Authorization: Bearer abcdef123456 -v"), format!("Authorization: Bearer {MARKER} -v"));
    assert_eq!(red("authorization: Basic dXNlcjpwYXNzd29yZA=="), format!("authorization: Basic {MARKER}"));
    assert_eq!(red(r#"{"Authorization": "Bearer abc12345xyz"}"#), format!(r#"{{"Authorization": "Bearer {MARKER}"}}"#));
    assert_eq!(red("curl --api-key a1b2c3d4e5f6 https://x"), format!("curl --api-key {MARKER} https://x"));
    assert_eq!(red("run --client-secret 'p4ssw0rdvalue' now"), format!("run --client-secret '{MARKER}' now"));
    assert_eq!(red("db_pwd=hunter2hunter2"), format!("db_pwd={MARKER}"));
    for (text, secret) in [
        ("aws_secret_access_key = wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "wJalrXUtnFEMI"),
        (r#"{"SecretAccessKey": "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY"}"#, "wJalrXUtnFEMI"),
        ("aws_session_token = IQoJb3JpZ2luX2VjEXAMPLE", "IQoJb3Jp"),
        // split so the repository's own secret scan does not read the fixture as a token
        (concat!(r#"{"SessionToken": "IQoJb3JpZ2luX2Vj"#, r#"EXAMPLE"}"#), "IQoJb3Jp"),
    ] {
        gone(text, secret);
    }
    // ordinary text, Korean included, is kept
    for ok in [
        "Cookie: chocolate chip is the flavour",
        "cookies: we use two of them",
        "Authorization: required for the admin pages",
        "Authorization: Bearer scheme is described in the doc",
        "use --token to pass it, or --token refresh-flow-notes",
        "pwd: /home/user/project and OLDPWD notes",
        "the secret access key rotation policy",
        "쿠키: 세션 만료 설정 문서 / 인증 헤더: 설명",
    ] {
        kept(ok);
    }
}

#[test]
fn slack_and_discord_webhook_urls_lose_their_last_segment() {
    // assembled at run time so push protection does not read the fake fixture as a live webhook
    let slack = format!("https://hooks.slack.com/services/{}/{}/{}", "T01234567", "B01234567", "AbCdEfGhIjKlMnOpQrStUvWx");
    assert_eq!(red(&format!("post to {slack} now")), format!("post to https://hooks.slack.com/services/T01234567/B01234567/{MARKER} now"));
    let hook_id = "AbCdEf_hIjKlMn-pQrStUvWxYz".repeat(3);
    let discord = format!("https://discord.com/api/v10/webhooks/123456789012345678/{hook_id}");
    assert_eq!(red(&format!("hook {discord}")), format!("hook https://discord.com/api/v10/webhooks/123456789012345678/{MARKER}"));
    assert_eq!(red("https://discordapp.com/api/webhooks/123456789012345678/".to_string().as_str()), "https://discordapp.com/api/webhooks/123456789012345678/");
    for ok in ["https://hooks.slack.com/services/ is the documented prefix", "https://hooks.slack.com/services/T0/B0/short", "see /webhooks/ in the router"] {
        kept(ok);
    }
}
