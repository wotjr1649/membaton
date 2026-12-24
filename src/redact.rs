//! Secret redaction (spec section 12). Hand-written matchers, no regex crate.
//! Best effort: it can miss things (see the entropy rule's known limit).

use std::ops::Range;
use unicode_normalization::UnicodeNormalization;

pub const MARKER: &str = "[REDACTED]";

pub struct Opts<'a> {
    /// The high-entropy rule is off for `topic_key` and `branch`.
    pub entropy: bool,
    /// The MemBaton daemon token, when known.
    pub daemon_token: Option<&'a str>,
}

impl Opts<'_> {
    pub const TEXT: Opts<'static> = Opts { entropy: true, daemon_token: None };
    pub const KEY: Opts<'static> = Opts { entropy: false, daemon_token: None };
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub start: usize,
    pub end: usize,
    pub rule: &'static str,
}

// ---- API key prefixes ----

type Charset = fn(u8) -> bool;
fn alnum(b: u8) -> bool { b.is_ascii_alphanumeric() }
fn urlsafe(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'-' || b == b'_' }
fn slack(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'-' }
fn upper_digit(b: u8) -> bool { b.is_ascii_uppercase() || b.is_ascii_digit() }
fn hex(b: u8) -> bool { b.is_ascii_hexdigit() }
fn dotted(b: u8) -> bool { urlsafe(b) || b == b'.' }
fn alnum_us(b: u8) -> bool { b.is_ascii_alphanumeric() || b == b'_' }
fn urlsafe_eq(b: u8) -> bool { urlsafe(b) || b == b'=' }
fn hex_dash(b: u8) -> bool { hex(b) || b == b'-' }
fn b64(b: u8) -> bool { b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') }
fn b64_us(b: u8) -> bool { b64(b) || b == b'_' }

struct Prefix {
    prefix: &'static str,
    set: Charset,
    min_tail: usize,
    max_tail: usize,
    need_digit: bool,
}

const fn p(prefix: &'static str, set: Charset, min_tail: usize, max_tail: usize, need_digit: bool) -> Prefix {
    Prefix { prefix, set, min_tail, max_tail, need_digit }
}
const ANY: usize = usize::MAX;

/// The API key prefix list. The tail is the maximal run of the charset after the prefix.
const PREFIXES: &[Prefix] = &[
    p("sk-", urlsafe, 20, ANY, true), // OpenAI, Anthropic (sk-ant-), and other vendors' sk-or-style keys
    p("ghp_", alnum, 36, ANY, false), // GitHub tokens
    p("gho_", alnum, 36, ANY, false),
    p("ghu_", alnum, 36, ANY, false),
    p("ghs_", alnum, 36, ANY, false),
    p("ghr_", alnum, 36, ANY, false),
    p("github_pat_", urlsafe, 22, ANY, false),
    p("AKIA", upper_digit, 16, 16, false), // AWS access key ids
    p("ASIA", upper_digit, 16, 16, false),
    p("AGPA", upper_digit, 16, 16, false),
    p("AIDA", upper_digit, 16, 16, false),
    p("AROA", upper_digit, 16, 16, false),
    p("ANPA", upper_digit, 16, 16, false),
    p("ANVA", upper_digit, 16, 16, false),
    p("AIPA", upper_digit, 16, 16, false),
    p("AIza", urlsafe, 35, 35, false), // Google API key
    p("ya29.", dotted, 30, ANY, false), // Google OAuth access token
    p("xoxb-", slack, 10, ANY, false), // Slack
    p("xoxa-", slack, 10, ANY, false),
    p("xoxp-", slack, 10, ANY, false),
    p("xoxr-", slack, 10, ANY, false),
    p("xoxs-", slack, 10, ANY, false),
    p("xapp-", slack, 10, ANY, false),
    p("sk_live_", alnum, 16, ANY, false), // Stripe
    p("sk_test_", alnum, 16, ANY, false),
    p("rk_live_", alnum, 16, ANY, false),
    p("rk_test_", alnum, 16, ANY, false),
    p("glpat-", urlsafe, 20, ANY, true), // GitLab
    p("npm_", alnum, 36, 36, false),
    p("pypi-", urlsafe, 50, ANY, false),
    p("hf_", alnum, 30, ANY, false), // Hugging Face
    p("gsk_", alnum, 40, ANY, false), // Groq
    p("xai-", urlsafe, 40, ANY, false),
    p("nvapi-", urlsafe, 40, ANY, false),
    p("pplx-", alnum, 32, ANY, false),
    p("r8_", alnum, 30, ANY, false), // Replicate
    p("SG.", dotted, 60, ANY, false), // SendGrid
    p("shpat_", hex, 32, 32, false), // Shopify
    p("dop_v1_", hex, 64, 64, false), // DigitalOcean
    p("doo_v1_", hex, 64, 64, false),
    p("dor_v1_", hex, 64, 64, false),
    p("xoxe-", slack, 10, ANY, false), // Slack refresh token
    p("whsec_", alnum, 32, ANY, false), // Stripe webhook signing secret (the publishable pk_ keys are public by design)
    p("gldt-", urlsafe, 20, ANY, true), // GitLab deploy and runner tokens
    p("glrt-", urlsafe, 20, ANY, true),
    p("dckr_pat_", urlsafe, 27, ANY, false), // Docker
    p("lin_api_", alnum, 40, 40, false), // Linear
    p("ntn_", alnum, 46, ANY, false), // Notion
    p("secret_", alnum, 43, 43, false),
    p("shpca_", hex, 32, 32, false), // Shopify
    p("shppa_", hex, 32, 32, false),
    p("shpss_", hex, 32, 32, false),
    p("dapi", hex, 32, 32, false), // Databricks
    p("hvs.", urlsafe, 90, ANY, false), // Vault
    p("hvb.", urlsafe, 138, ANY, false),
    p("rc_live_", urlsafe, 24, ANY, false), // RunCrate
    p("sbp_", hex, 40, 40, false), // Supabase
    p("sntryu_", hex, 64, 64, false), // Sentry
    p("sntrys_", b64_us, 64, ANY, false),
    p("glsa_", alnum_us, 41, 41, false), // Grafana
    p("glc_", b64, 32, ANY, false),
    p("PMAK-", hex_dash, 59, 59, false), // Postman
    p("pul-", hex, 40, 40, false), // Pulumi
    p("dp.pt.", alnum, 43, 43, false), // Doppler
    p("HRKU-AA", urlsafe, 58, ANY, false), // Heroku
    p("ATATT3", urlsafe_eq, 186, ANY, false), // Atlassian
];

fn boundary_before(b: &[u8], i: usize) -> bool {
    i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_')
}

fn run_len(b: &[u8], from: usize, set: Charset) -> usize {
    b[from..].iter().take_while(|&&c| set(c)).count()
}

fn find_prefixes(s: &str, out: &mut Vec<Match>, alive: &dyn Fn() -> bool) -> bool {
    let b = s.as_bytes();
    for i in 0..b.len() {
        if i % crate::sanitize::LOOK_EVERY == 0 && !alive() {
            return false;
        }
        if !boundary_before(b, i) {
            continue;
        }
        for pr in PREFIXES {
            if !b[i..].starts_with(pr.prefix.as_bytes()) {
                continue;
            }
            let from = i + pr.prefix.len();
            let n = run_len(b, from, pr.set);
            if n >= pr.min_tail && n <= pr.max_tail && (!pr.need_digit || b[from..from + n].iter().any(u8::is_ascii_digit)) {
                out.push(Match { start: i, end: from + n, rule: "prefix" });
            }
        }
    }
    true
}

// ---- JWT, PEM, connection strings ----

fn find_jwt(s: &str, out: &mut Vec<Match>) {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s[i..].find("eyJ") {
        let a = i + off;
        i = a + 3;
        if !boundary_before(b, a) {
            continue;
        }
        let n1 = run_len(b, a, urlsafe);
        let d1 = a + n1;
        if n1 < 8 || b.get(d1) != Some(&b'.') {
            continue;
        }
        let n2 = run_len(b, d1 + 1, urlsafe);
        let d2 = d1 + 1 + n2;
        if n2 < 5 || b.get(d2) != Some(&b'.') {
            continue;
        }
        let end = d2 + 1 + run_len(b, d2 + 1, urlsafe);
        out.push(Match { start: a, end, rule: "jwt" });
        i = end;
    }
}

fn find_pem(s: &str, out: &mut Vec<Match>) {
    let mut i = 0;
    while let Some(off) = s[i..].find("-----BEGIN ") {
        let a = i + off;
        let end = match s[a + 11..].find("-----END ") {
            Some(e) => {
                let footer = a + 11 + e + 9;
                s[footer..].find("-----").map_or(s.len(), |x| footer + x + 5)
            }
            None => s.len(),
        };
        out.push(Match { start: a, end, rule: "pem" });
        i = end.max(a + 11);
    }
}

/// `scheme://user:pass@host`: the `user:pass` part is redacted.
fn find_conn_strings(s: &str, out: &mut Vec<Match>) {
    let mut i = 0;
    while let Some(off) = s[i..].find("://") {
        let a = i + off + 3;
        i = a;
        let rest = &s[a..];
        let stop = rest.find(|c: char| c == '@' || c == '/' || c == '?' || c == '#' || c.is_whitespace());
        if let Some(e) = stop {
            let info = &rest[..e];
            if rest[e..].starts_with('@') && info.split_once(':').is_some_and(|(_, pw)| !pw.is_empty()) {
                out.push(Match { start: a, end: a + e, rule: "connstring" });
            }
        }
    }
}

// ---- key names, .env lines, daemon token ----

const KEYWORDS: &[&str] = &["password", "passwd", "_pwd", "secret", "secretaccesskey", "secret_access_key", "token", "api_key", "api-key", "apikey", "비밀번호", "암호", "토큰"];

fn is_quote(c: char) -> bool {
    matches!(c, '"' | '\'' | '`')
}

/// `keyword [quote] [spaces] (: or =) [spaces] [quote] value`, redacting a value of 8 or more characters.
fn find_keyword_values(s: &str, out: &mut Vec<Match>) {
    let lower = s.to_ascii_lowercase(); // same byte offsets as s
    for kw in KEYWORDS {
        for (a, _) in lower.match_indices(kw) {
            let mut j = a + kw.len();
            let skip = |j: &mut usize, f: &dyn Fn(char) -> bool| {
                while let Some(c) = s[*j..].chars().next().filter(|&c| f(c)) {
                    *j += c.len_utf8();
                }
            };
            if s[j..].starts_with(is_quote) {
                j += 1;
            }
            skip(&mut j, &|c| c == ' ' || c == '\t');
            if !s[j..].starts_with([':', '=']) {
                continue;
            }
            j += 1;
            skip(&mut j, &|c| c == ' ' || c == '\t');
            if s[j..].starts_with(is_quote) {
                j += 1;
            }
            let len = s[j..].find(|c: char| c.is_whitespace() || is_quote(c)).unwrap_or(s.len() - j);
            let value = &s[j..j + len];
            if value.chars().count() >= 8 && !value.starts_with("[REDACTED") {
                out.push(Match { start: j, end: j + len, rule: "keyword" });
            }
        }
    }
}

/// `pos` moved past the characters that satisfy `f`.
fn skip_while(s: &str, mut pos: usize, f: impl Fn(char) -> bool) -> usize {
    while let Some(c) = s[pos..].chars().next().filter(|&c| f(c)) {
        pos += c.len_utf8();
    }
    pos
}

/// `Cookie:` and `Set-Cookie:` values, a session credential whatever the cookie is named. After a colon the value is a
/// `name=value` list; after `=` it needs 8 characters. It runs to the end of the line or a quote.
fn find_cookies(s: &str, out: &mut Vec<Match>) {
    let lower = s.to_ascii_lowercase();
    for (a, _) in lower.match_indices("cookie") {
        if !boundary_before(s.as_bytes(), a) {
            continue;
        }
        let mut j = a + 6;
        if s[j..].starts_with(is_quote) {
            j += 1;
        }
        j = skip_while(s, j, |c| c == ' ' || c == '\t');
        let Some(sep) = s[j..].chars().next().filter(|c| matches!(c, ':' | '=')) else { continue };
        j = skip_while(s, j + 1, |c| c == ' ' || c == '\t');
        j = skip_while(s, j, is_quote);
        let len = s[j..].find(['\n', '\r', '"', '\'', '`', '<', '\\']).unwrap_or(s.len() - j);
        let (v, n) = (&s[j..j + len], s[j..j + len].chars().count());
        if n >= 4 && (v.contains('=') || (sep == '=' && n >= 8)) && !v.starts_with("[REDACTED") {
            out.push(Match { start: j, end: j + len, rule: "cookie" });
        }
    }
}

/// `Authorization: Bearer <value>` and `Basic <value>` (also as a quoted JSON key).
fn find_authorization(s: &str, out: &mut Vec<Match>) {
    let lower = s.to_ascii_lowercase();
    for (a, _) in lower.match_indices("authorization") {
        let mut j = skip_while(s, a + 13, is_quote);
        j = skip_while(s, j, |c| c == ' ' || c == '\t');
        if !s[j..].starts_with([':', '=']) {
            continue;
        }
        j = skip_while(s, j + 1, |c| c == ' ' || c == '\t');
        j = skip_while(s, j, is_quote);
        let Some(scheme) = ["bearer", "basic"].into_iter().find(|w| lower[j..].starts_with(w)) else { continue };
        let from = skip_while(s, j + scheme.len(), |c| c == ' ' || c == '\t');
        if from == j + scheme.len() {
            continue;
        }
        let len = s[from..].find(|c: char| c.is_whitespace() || is_quote(c) || c == '\\').unwrap_or(s.len() - from);
        if len >= 8 && !s[from..].starts_with("[REDACTED") {
            out.push(Match { start: from, end: from + len, rule: "authorization" });
        }
    }
}

/// `--token abc123...`, `--client-secret ...`, `--api-key ...` with a space (the `=` form is the keyword rule's): a value of
/// 8 or more characters holding a digit, so prose after a flag name stays. A kept paste tag stands before a flag as a space does.
fn find_cli_flags(s: &str, tags: &[Range<usize>], out: &mut Vec<Match>) {
    let b = s.as_bytes();
    for (a, _) in s.match_indices("--") {
        if a > 0 && !(b[a - 1].is_ascii_whitespace() || is_quote(b[a - 1] as char) || tags.binary_search_by_key(&a, |t| t.end).is_ok()) {
            continue;
        }
        let name_len = b[a + 2..].iter().take_while(|c| c.is_ascii_alphanumeric() || **c == b'-' || **c == b'_').count();
        let name = s[a + 2..a + 2 + name_len].to_ascii_lowercase();
        if !["token", "secret", "api-key", "api_key", "apikey"].iter().any(|k| name.ends_with(k)) {
            continue;
        }
        let sp = b[a + 2 + name_len..].iter().take_while(|c| **c == b' ' || **c == b'\t').count();
        if sp == 0 || sp > 8 {
            continue;
        }
        let j = skip_while(s, a + 2 + name_len + sp, is_quote);
        let len = s[j..].find(|c: char| c.is_whitespace() || is_quote(c)).unwrap_or(s.len() - j);
        let v = &s[j..j + len];
        if v.len() >= 8 && !v.starts_with('-') && v.bytes().any(|c| c.is_ascii_digit()) && !v.starts_with("[REDACTED") {
            out.push(Match { start: j, end: j + len, rule: "cli-flag" });
        }
    }
}

/// Slack and Discord webhook URLs: the last path segment is the secret.
fn find_webhooks(s: &str, out: &mut Vec<Match>) {
    let path_at = |from: usize| s[from..].find(|c: char| c.is_whitespace() || is_quote(c) || matches!(c, '<' | '?' | '#' | '\\')).map_or(s.len(), |e| from + e);
    for (a, _) in s.match_indices("hooks.slack.com/") {
        let end = path_at(a + 16);
        let segs: Vec<&str> = s[a + 16..end].split('/').collect();
        let last = segs[segs.len() - 1];
        if segs.len() >= 4 && matches!(segs[0], "services" | "workflows" | "triggers") && last.len() >= 20 && last.bytes().all(|c| c.is_ascii_alphanumeric()) {
            out.push(Match { start: end - last.len(), end, rule: "webhook" });
        }
    }
    for (a, _) in s.match_indices("/webhooks/") {
        // discord.com/api[/vN]/webhooks/<id>/<token>
        let head = &s[..a];
        let head = head.rsplit_once("/v").filter(|(_, v)| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit())).map_or(head, |(h, _)| h);
        if !(head.ends_with("discord.com/api") || head.ends_with("discordapp.com/api")) {
            continue;
        }
        let end = path_at(a + 10);
        let segs: Vec<&str> = s[a + 10..end].split('/').collect();
        if segs.len() >= 2 && (17..=20).contains(&segs[0].len()) && segs[0].bytes().all(|c| c.is_ascii_digit()) && segs[1].len() >= 60 && segs[1].bytes().all(urlsafe) {
            out.push(Match { start: a + 10 + segs[0].len() + 1, end: a + 10 + segs[0].len() + 1 + segs[1].len(), rule: "webhook" });
        }
    }
}

/// Lines of the form `NAME=value` (optionally after `export `); the value is redacted. A line also begins right behind a kept opening paste
/// tag, and such a value ends at the next kept tag: what is typed behind a closing tag stays.
fn find_env_lines(s: &str, tags: &[Range<usize>], out: &mut Vec<Match>) {
    let mut pos = 0;
    for line in s.split('\n') {
        let start = pos;
        pos += line.len() + 1;
        // trimmed here once: again at every tag it would be quadratic in the length of the line
        let body = line.trim_end();
        let end = start + body.len();
        // a value from the start of the line runs to its end, so it holds whatever a tag further on would begin
        if env_value(body, start, out) {
            continue;
        }
        let mut within = tags[tags.partition_point(|t| t.end <= start)..].iter().take_while(|t| t.start < end).peekable();
        while let Some(tag) = within.next() {
            if !s[tag.start..].starts_with("</") {
                env_value(&s[tag.end..within.peek().map_or(end, |next| next.start)], tag.end, out);
            }
        }
    }
}

/// The value of a `NAME=value` line that begins at `start` with `line`; whether there was one.
fn env_value(line: &str, start: usize, out: &mut Vec<Match>) -> bool {
    let body = line.trim_end();
    let mut j = body.len() - body.trim_start().len();
    if body[j..].starts_with("export ") {
        j += 7;
    }
    let name_len = body[j..].bytes().take_while(|&c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_').count();
    let k = j + name_len;
    if name_len >= 3 && body.as_bytes()[j].is_ascii_uppercase() && body[k..].starts_with('=') {
        let value = &body[k + 1..];
        if !value.is_empty() && !value.starts_with(char::is_whitespace) && !value.starts_with("[REDACTED") {
            out.push(Match { start: start + k + 1, end: start + body.len(), rule: "env" });
            return true;
        }
    }
    false
}

fn find_daemon_token(s: &str, token: Option<&str>, out: &mut Vec<Match>) {
    if let Some(t) = token.filter(|t| t.len() >= 8) {
        out.extend(s.match_indices(t).map(|(a, m)| Match { start: a, end: a + m.len(), rule: "daemon-token" }));
    }
    // The MCP-only derived credential: mcp1.<exp_ms>.<64 hex>
    let b = s.as_bytes();
    for (a, _) in s.match_indices("mcp1.") {
        if !boundary_before(b, a) {
            continue;
        }
        let d = run_len(b, a + 5, |c| c.is_ascii_digit());
        let h = a + 5 + d + 1;
        if d > 0 && b.get(a + 5 + d) == Some(&b'.') && run_len(b, h, hex) >= 64 {
            out.push(Match { start: a, end: h + run_len(b, h, hex), rule: "daemon-token" });
        }
    }
}

// ---- high entropy ----

fn entropy(b: &[u8]) -> f64 {
    let mut counts = [0usize; 256];
    for &c in b {
        counts[c as usize] += 1;
    }
    let n = b.len() as f64;
    counts.iter().filter(|&&c| c > 0).map(|&c| { let p = c as f64 / n; -p * p.log2() }).sum()
}

fn is_uuid_at(b: &[u8], i: usize) -> bool {
    const DASH: [usize; 4] = [8, 13, 18, 23];
    b.len() >= i + 36 && (0..36).all(|k| if DASH.contains(&k) { b[i + k] == b'-' } else { b[i + k].is_ascii_hexdigit() })
}

fn has_class(b: &[u8]) -> (bool, bool, bool) {
    (b.iter().any(u8::is_ascii_uppercase), b.iter().any(u8::is_ascii_lowercase), b.iter().any(u8::is_ascii_digit))
}

fn is_run_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, b'+' | b'/' | b'_' | b'=' | b'.' | b'-')
}

fn find_high_entropy(s: &str, out: &mut Vec<Match>, alive: &dyn Fn() -> bool) -> bool {
    let b = s.as_bytes();
    let (mut i, mut steps) = (0, 0usize);
    while i < b.len() {
        steps += 1;
        if steps % 1024 == 0 && !alive() {
            return false;
        }
        if !is_run_byte(b[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && is_run_byte(b[i]) {
            i += 1;
        }
        let mut end = i;
        while end > start && b[end - 1] == b'.' {
            end -= 1; // a sentence's full stop is not part of the token
        }
        let run = &b[start..end];
        if run.len() < 24 {
            continue;
        }
        // UUID-format parts are cut out (they also separate pieces).
        let (mut pieces, mut cur, mut no_uuid) = (Vec::new(), Vec::new(), Vec::new());
        let mut k = 0;
        while k < run.len() {
            if k % crate::sanitize::LOOK_EVERY == 0 && !alive() {
                return false;
            }
            if is_uuid_at(run, k) {
                pieces.push(std::mem::take(&mut cur));
                k += 36;
                continue;
            }
            no_uuid.push(run[k]);
            if run[k] == b'/' || run[k] == b'.' {
                pieces.push(std::mem::take(&mut cur));
            } else {
                cur.push(run[k]);
            }
            k += 1;
        }
        pieces.push(cur);
        let piece_hit = pieces.iter().any(|p| {
            p.len() >= 24 && p.iter().any(u8::is_ascii_alphabetic) && p.iter().any(u8::is_ascii_digit) && entropy(p) >= 4.2
        });
        let pad = no_uuid.iter().rev().take_while(|&&c| c == b'=').count();
        let (up, lo, dg) = has_class(&no_uuid);
        let b64_hit = pad <= 2
            && no_uuid.len() >= 32
            && no_uuid[..no_uuid.len() - pad].iter().all(|&c| c.is_ascii_alphanumeric() || c == b'+' || c == b'/')
            && up && lo && dg
            && entropy(&no_uuid) >= 4.5;
        if piece_hit || b64_hit {
            out.push(Match { start, end, rule: if piece_hit { "entropy" } else { "entropy-base64" } });
        }
    }
    true
}

// ---- tags of a pasted block ----

/// The paste tags that no redaction and no removal of an injected block takes (0044 spec 1.4), else pasted text could turn into typed words:
/// those of [crate::evidence::paste_tags] whose id no rule redacts on its own.
pub(crate) fn kept_tags(s: &str, o: &Opts) -> Vec<Range<usize>> {
    crate::evidence::paste_tags(s).filter(|(_, id)| find(id, o).is_empty()).map(|(tag, _)| tag).collect()
}

/// Every match with the kept tags taken out of it: what it covers beside them stays redacted. A rest that is only the marker is no match, so
/// a redacted text does not count as changed by a second look.
fn leave_tags(s: &str, tags: &[Range<usize>], m: Vec<Match>) -> Vec<Match> {
    if tags.is_empty() {
        return m;
    }
    let mut out = Vec::with_capacity(m.len());
    for x in m {
        let mut at = x.start;
        for tag in tags[tags.partition_point(|t| t.end <= x.start)..].iter().take_while(|t| t.start < x.end) {
            if tag.start > at && &s[at..tag.start] != MARKER {
                out.push(Match { start: at, end: tag.start, rule: x.rule });
            }
            at = tag.end;
        }
        if x.end > at && &s[at..x.end] != MARKER {
            out.push(Match { start: at, ..x });
        }
    }
    out
}

// ---- entry points ----

/// Every match of every rule, in no particular order, possibly overlapping.
pub fn find(s: &str, o: &Opts) -> Vec<Match> {
    find_within(s, o, &|| true).unwrap_or_default()
}

/// `find` that gives up, with None, as soon as `alive` says the time is up: looked at between the rules and inside the two that walk
/// every byte. The same rules in the same order, never a partial list.
pub fn find_within(s: &str, o: &Opts, alive: &dyn Fn() -> bool) -> Option<Vec<Match>> {
    let mut m = Vec::new();
    let tags = kept_tags(s, o);
    let flags = |s: &str, m: &mut Vec<Match>| find_cli_flags(s, &tags, m);
    if !find_prefixes(s, &mut m, alive) {
        return None;
    }
    type Rule<'a> = &'a dyn Fn(&str, &mut Vec<Match>);
    let rules: [Rule; 8] = [
        &find_jwt,
        &find_pem,
        &find_conn_strings,
        &find_keyword_values,
        &find_cookies,
        &find_authorization,
        &flags,
        &find_webhooks,
    ];
    for rule in rules {
        if !alive() {
            return None;
        }
        rule(s, &mut m);
    }
    if !alive() {
        return None;
    }
    find_env_lines(s, &tags, &mut m);
    find_daemon_token(s, o.daemon_token, &mut m);
    if o.entropy && !find_high_entropy(s, &mut m, alive) {
        return None;
    }
    alive().then(|| leave_tags(s, &tags, m))
}

fn apply(s: &str, mut m: Vec<Match>) -> String {
    m.sort_by_key(|x| (x.start, std::cmp::Reverse(x.end)));
    let (mut out, mut at) = (String::with_capacity(s.len()), 0);
    for x in m {
        if x.end <= at {
            continue;
        }
        out.push_str(&s[at..x.start.max(at)]);
        out.push_str(MARKER);
        at = x.end;
    }
    out.push_str(&s[at..]);
    out
}

/// The kept parts of a redaction: (output byte offset, byte offset in the input, byte length).
pub type Kept = Vec<(usize, usize, usize)>;

/// `apply` with its provenance: the output and its kept parts as (output byte offset, byte offset in `s`, byte length); what lies between
/// two parts is a replacement marker.
fn apply_map(s: &str, mut m: Vec<Match>) -> (String, Kept) {
    m.sort_by_key(|x| (x.start, std::cmp::Reverse(x.end)));
    let (mut out, mut parts, mut at) = (String::with_capacity(s.len()), Vec::new(), 0);
    let keep = |from: usize, to: usize, out: &mut String, parts: &mut Kept| {
        if to > from {
            parts.push((out.len(), from, to - from));
            out.push_str(&s[from..to]);
        }
    };
    for x in m {
        if x.end <= at {
            continue;
        }
        keep(at, x.start.max(at), &mut out, &mut parts);
        out.push_str(MARKER);
        at = x.end;
    }
    keep(at, s.len(), &mut out, &mut parts);
    (out, parts)
}

/// `redact(s, o)` with where its text comes from: the kept parts of `s` as (output byte offset, byte offset in `s`, byte length), the
/// replacement markers in between. None when the result is no rewriting of `s`: the NFKC copy matched where `s` did not, and its
/// redacted text is the result. For the code that must know which retained text is the writer's own (0017 spec 7), never for output.
pub fn trace(s: &str, o: &Opts) -> Option<(String, Kept)> {
    if cfg!(debug_assertions) && std::env::var("MEMBATON_TEST_NO_REDACT").as_deref() == Ok("1") {
        return Some((s.to_string(), if s.is_empty() { Vec::new() } else { vec![(0, 0, s.len())] }));
    }
    let (r, parts) = apply_map(s, find(s, o));
    let n: String = r.nfkc().collect();
    (n == r || find(&n, o).is_empty()).then_some((r, parts))
}

/// Redacts `s`, then runs the patterns again on its NFKC copy. If only the copy matches
/// (full-width bypass), the result is the redacted NFKC copy.
/// Debug builds: `MEMBATON_TEST_NO_REDACT=1` turns redaction off.
pub fn redact(s: &str, o: &Opts) -> String {
    redact_within(s, o, &|| true).unwrap_or_default()
}

/// `redact` that gives up, with None, as soon as `alive` says the time is up (see `find_within`; the NFKC copy is walked with looks too):
/// the same text as `redact` when it finishes, never a partly redacted one.
pub fn redact_within(s: &str, o: &Opts, alive: &dyn Fn() -> bool) -> Option<String> {
    if cfg!(debug_assertions) && std::env::var("MEMBATON_TEST_NO_REDACT").as_deref() == Ok("1") {
        return Some(s.to_string());
    }
    let r = apply(s, find_within(s, o, alive)?);
    let mut n = String::with_capacity(r.len());
    let cut = std::cell::Cell::new(false);
    for (i, c) in crate::sanitize::watched(&r, alive, &cut).nfkc().enumerate() {
        if i % crate::sanitize::LOOK_EVERY == 0 && !alive() {
            return None;
        }
        n.push(c);
    }
    if cut.get() {
        return None;
    }
    if n == r {
        return Some(r);
    }
    let m = find_within(&n, o, alive)?;
    Some(if m.is_empty() { r } else { apply(&n, m) })
}
