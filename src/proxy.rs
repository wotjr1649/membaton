//! The proxy rule (spec section 2, U18): a proxy setting is uncovered when a variable the host may
//! apply to `http://` URLs is non-empty and no `NO_PROXY` entry equals `127.0.0.1`.

use crate::scope::Host;

pub const NOTICE: &str = "MemBaton tools are off for this session: a proxy variable is set and NO_PROXY does not list 127.0.0.1. Add 127.0.0.1 to NO_PROXY and start a new session.";

fn names(host: Host) -> &'static [&'static str] {
    match host {
        Host::Claude => &["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"],
        Host::Codex => &["HTTP_PROXY", "ALL_PROXY"],
    }
}

/// The rule over (name, value) pairs; names compare without case and an empty value is not set.
pub fn uncovered_in(host: Host, vars: impl IntoIterator<Item = (String, String)>) -> bool {
    let (mut proxied, mut covered) = (false, false);
    for (n, v) in vars.into_iter().filter(|(_, v)| !v.is_empty()) {
        proxied |= names(host).iter().any(|x| x.eq_ignore_ascii_case(&n));
        covered |= n.eq_ignore_ascii_case("NO_PROXY") && v.split(',').any(|e| e.trim() == "127.0.0.1");
    }
    proxied && !covered
}

/// The rule over this process's environment.
pub fn uncovered(host: Host) -> bool {
    uncovered_in(host, std::env::vars_os().map(|(n, v)| (n.to_string_lossy().into_owned(), v.to_string_lossy().into_owned())))
}
