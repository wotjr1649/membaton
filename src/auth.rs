//! Authentication (spec section 2): the master token file, the `/health` proof and the
//! MCP-only derived credential `mcp1.<exp_ms>.<hmac>`.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::path::{Path, PathBuf};

type HmacSha256 = Hmac<Sha256>;

/// Lifetime of a derived credential the header helper builds.
pub const DERIVED_LIFETIME_MS: i64 = 3_600_000;
/// The daemon rejects an `exp_ms` further ahead of its wall clock than lifetime + 5 minutes.
pub const DERIVED_MAX_AHEAD_MS: i64 = DERIVED_LIFETIME_MS + 300_000;

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes.iter().flat_map(|b| [DIGITS[(b >> 4) as usize] as char, DIGITS[(b & 15) as usize] as char]).collect()
}

/// Exactly `len` ASCII hex digits (either case).
pub fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `len` bytes from the system RNG.
pub fn random_bytes(len: usize) -> Vec<u8> {
    use windows_sys::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
    let mut buf = vec![0u8; len];
    // SAFETY: the buffer is valid for `len` bytes; a null algorithm handle is allowed with this flag.
    let status = unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), len as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status >= 0, "BCryptGenRandom failed: {status:#x}");
    buf
}

// reading: the HMAC key is the token as written in the file and sent as Bearer (64 ASCII hex characters).
fn mac(key: &[u8], msg: &[u8]) -> HmacSha256 {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    m.update(msg);
    m
}

pub fn hmac_hex(key: &str, msg: &str) -> String {
    hex(&mac(key.as_bytes(), msg.as_bytes()).finalize().into_bytes())
}

/// Constant-time equality: HMACs of both values under one key, compared with `verify_slice`.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    const KEY: &[u8] = b"membaton-compare-v1";
    mac(KEY, a).verify_slice(&mac(KEY, b).finalize().into_bytes()).is_ok()
}

pub fn token_path(home: &Path) -> PathBuf {
    home.join("token")
}

/// Reads the master token: trailing whitespace is trimmed and exactly 64 hex characters are required.
/// The daemon only reads it; `ensure` creates it (later stage).
pub fn read_token(home: &Path) -> Result<String, String> {
    let path = token_path(home);
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read the token file {}: {e}", path.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("the token file {} is not 64 hex characters", path.display()))?;
    let t = text.trim_end();
    if is_hex(t, 64) {
        Ok(t.to_string())
    } else {
        Err(format!("the token file {} is not 64 hex characters", path.display()))
    }
}

/// `HMAC-SHA256(token, "membaton-health-v1|" + c)` in hex.
pub fn health_proof(token: &str, c: &str) -> String {
    hmac_hex(token, &format!("membaton-health-v1|{c}"))
}

/// `mcp1.<exp_ms>.<hex of HMAC-SHA256(token, "membaton-mcp-v1|" + exp_ms)>`.
pub fn derive(token: &str, exp_ms: i64) -> String {
    format!("mcp1.{exp_ms}.{}", hmac_hex(token, &format!("membaton-mcp-v1|{exp_ms}")))
}

/// The master token, compared in constant time.
pub fn check_master(token: &str, presented: &str) -> bool {
    ct_eq(token.as_bytes(), presented.as_bytes())
}

/// A derived credential that is valid at `now_ms`: not expired, not further out than
/// `DERIVED_MAX_AHEAD_MS`, and with the right HMAC.
pub fn check_derived(token: &str, presented: &str, now_ms: i64) -> bool {
    let Some((exp, sig)) = presented.strip_prefix("mcp1.").and_then(|r| r.split_once('.')) else {
        return false;
    };
    // reading: exp_ms is plain decimal digits; the HMAC message uses it exactly as sent.
    if exp.is_empty() || exp.len() > 15 || !exp.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let exp_ms: i64 = exp.parse().unwrap_or(0);
    if exp_ms <= now_ms || exp_ms > now_ms + DERIVED_MAX_AHEAD_MS {
        return false;
    }
    ct_eq(sig.as_bytes(), hmac_hex(token, &format!("membaton-mcp-v1|{exp}")).as_bytes())
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}
