//! Release data (0003 spec section 1): `release.json` read, validated and compared with the running exe.

use serde_json::Value;
use std::path::Path;

/// `release.json` is valid only within this size.
pub const MAX_BYTES: usize = 4096;
pub const URL_PREFIX: &str = "https://github.com/wotjr1649/membaton/releases/download/v";

/// Three numeric fields, compared numerically field by field (derived order on the tuple).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u64, pub u64, pub u64);

impl Version {
    /// `X.Y.Z`, each field ASCII digits only.
    pub fn parse(s: &str) -> Option<Version> {
        let mut it = s.split('.').map(|f| {
            if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                f.parse::<u64>().ok()
            }
        });
        let v = Version(it.next()??, it.next()??, it.next()??);
        if it.next().is_some() { None } else { Some(v) }
    }

    /// The running exe's version (`Cargo.toml`).
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml version is X.Y.Z")
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub api: u64,
    pub url: String,
    pub sha256: String,
}

/// Validates `release.json` bytes; the error names the cause.
pub fn parse(bytes: &[u8]) -> Result<Release, String> {
    if bytes.len() > MAX_BYTES {
        return Err("release.json is over 4 KB".into());
    }
    let v: Value = serde_json::from_slice(bytes).map_err(|_| "release.json is not valid JSON".to_string())?;
    let version = v["version"].as_str().and_then(Version::parse).ok_or("release.json has an invalid version")?;
    let api = v["api"].as_u64().filter(|&a| a >= 1).ok_or("release.json has an invalid api")?;
    let sha256 = v["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
        .ok_or("release.json has an invalid sha256")?
        .to_string();
    let url = v["url"].as_str().unwrap_or("");
    if url != format!("{URL_PREFIX}{version}/membaton.exe") {
        return Err("release.json has a url not built from its version".into());
    }
    Ok(Release { version, api, url: url.to_string(), sha256 })
}

/// Reads and validates a `release.json` file (read at most one byte past the limit).
pub fn read(path: &Path) -> Result<Release, String> {
    use std::io::Read;
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_end(&mut buf))
        .map_err(|e| format!("release.json cannot be read ({e})"))?;
    parse(&buf)
}
