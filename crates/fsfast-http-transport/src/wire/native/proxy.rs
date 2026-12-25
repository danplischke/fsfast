//! Whether a proxy applies to a request. Proxies themselves are plan step
//! 3.3f: until then the answer only decides whether the request is refused,
//! so that a configured proxy is never bypassed.
//!
//! The rules for the environment are those of today's client (hyper-util's
//! matcher, plan 2.3), with our own correction that `*` in `NO_PROXY` covers
//! IP literals too. A host is "bypassed" here only where today's client
//! connects directly; a proxy value that today's client would ignore as
//! unusable counts as a proxy.

use std::net::IpAddr;

use url::Url;

use crate::config::ProxyConfig;

/// The proxy variables, as read when a client is built.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProxyVariables {
    /// `REQUEST_METHOD` is set (CGI): no proxy variable is used at all.
    pub(crate) cgi: bool,
    /// `ALL_PROXY`, else `all_proxy`.
    pub(crate) all: String,
    /// `HTTP_PROXY`, else `http_proxy`.
    pub(crate) http: String,
    /// `HTTPS_PROXY`, else `https_proxy`.
    pub(crate) https: String,
    /// `NO_PROXY`, else `no_proxy`.
    pub(crate) no: String,
}

impl ProxyVariables {
    /// The process's: the first variable of each pair that is set, also when
    /// it is empty.
    pub(crate) fn from_process() -> Self {
        let first = |names: [&str; 2]| {
            // dst-allow(environment): read once per client; tests pass their own values
            names
                .iter()
                .find_map(|n| std::env::var(n).ok())
                .unwrap_or_default()
        };
        ProxyVariables {
            // dst-allow(environment): as above
            cgi: std::env::var_os("REQUEST_METHOD").is_some(),
            all: first(["ALL_PROXY", "all_proxy"]),
            http: first(["HTTP_PROXY", "http_proxy"]),
            https: first(["HTTPS_PROXY", "https_proxy"]),
            no: first(["NO_PROXY", "no_proxy"]),
        }
    }
}

/// What a client's configuration says about proxies.
#[derive(Debug)]
pub(crate) enum ProxyRules {
    /// Never.
    Direct,
    /// Every request.
    Always,
    /// As the variables say.
    Environment(ProxyVariables),
}

impl ProxyRules {
    pub(crate) fn new(config: &ProxyConfig, env: &ProxyVariables) -> Self {
        match config {
            ProxyConfig::Disabled => ProxyRules::Direct,
            ProxyConfig::Url { .. } => ProxyRules::Always,
            ProxyConfig::Environment if env.cgi => ProxyRules::Direct,
            ProxyConfig::Environment => ProxyRules::Environment(env.clone()),
        }
    }

    /// Whether the request for `url` would go through a proxy.
    pub(crate) fn applies(&self, url: &Url) -> bool {
        match self {
            ProxyRules::Direct => false,
            ProxyRules::Always => true,
            ProxyRules::Environment(v) => {
                let own = match url.scheme() {
                    "https" => &v.https,
                    _ => &v.http,
                };
                (!own.is_empty() || !v.all.is_empty())
                    && !excluded(&v.no, url.host_str().unwrap_or(""))
            }
        }
    }
}

/// Whether the `NO_PROXY` list `no` covers `host` (an IPv6 literal with or
/// without its brackets).
fn excluded(no: &str, host: &str) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    let address = host.parse::<IpAddr>().ok();
    no.split(',').map(str::trim).any(|entry| {
        if entry == "*" {
            return true;
        }
        if let Some((net, bits)) = network(entry) {
            return address.is_some_and(|a| within(a, net, bits));
        }
        if let Ok(one) = entry.parse::<IpAddr>() {
            return address == Some(one);
        }
        address.is_none() && !entry.is_empty() && domain_covers(entry, host)
    })
}

/// `address/bits`, if `entry` is one.
fn network(entry: &str) -> Option<(IpAddr, u32)> {
    let (address, bits) = entry.split_once('/')?;
    let address: IpAddr = address.parse().ok()?;
    let bits: u32 = bits.parse().ok()?;
    (bits <= if address.is_ipv4() { 32 } else { 128 }).then_some((address, bits))
}

fn within(address: IpAddr, net: IpAddr, bits: u32) -> bool {
    let same = |a: u128, b: u128, width: u32| {
        // The host part is shifted out; a shift by the whole width is none.
        a.checked_shr(width - bits).unwrap_or(0) == b.checked_shr(width - bits).unwrap_or(0)
    };
    match (address, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => same(u32::from(a).into(), u32::from(n).into(), 32),
        (IpAddr::V6(a), IpAddr::V6(n)) => same(u128::from(a), u128::from(n), 128),
        _ => false,
    }
}

/// The name itself, or a subdomain of it; a leading dot in the entry changes
/// nothing.
fn domain_covers(entry: &str, host: &str) -> bool {
    let name = entry.strip_prefix('.').unwrap_or(entry);
    if host.eq_ignore_ascii_case(name) {
        return true;
    }
    let Some(at) = host.len().checked_sub(name.len()) else {
        return false;
    };
    let (Some(before), Some(tail)) = (host.as_bytes().get(..at), host.as_bytes().get(at..)) else {
        return false;
    };
    tail.eq_ignore_ascii_case(name.as_bytes()) && before.ends_with(b".")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applies(vars: &ProxyVariables, url: &str) -> bool {
        ProxyRules::new(&ProxyConfig::Environment, vars).applies(&Url::parse(url).unwrap())
    }

    // plan: E7
    // spec: none
    // The rules of today's client (plan 2.3; hyper-util 0.1.21,
    // client/proxy/matcher.rs, read on 2026-12-25). The comparison with that
    // matcher as a dev-dependency is step 3.3f.
    #[test]
    fn a_host_is_bypassed_only_where_todays_client_connects_directly() {
        let vars = ProxyVariables {
            http: "http://proxy:1".into(),
            https: "http://proxy:2".into(),
            no: " example.com, .corp.test,10.0.0.0/8, 192.168.1.1,::1,fd00::/8".into(),
            ..ProxyVariables::default()
        };
        for direct in [
            "http://example.com/",
            "https://a.example.com/",
            "http://EXAMPLE.com:8080/",
            "http://corp.test/",
            "http://x.corp.test/",
            "http://10.255.0.1/",
            "http://192.168.1.1/",
            "http://[::1]:9/",
            "http://[fd12::5]/",
        ] {
            assert!(!applies(&vars, direct), "{direct}");
        }
        for proxied in [
            "http://notexample.com/",
            "http://example.com.evil.test/",
            "http://11.0.0.1/",
            "http://192.168.1.2/",
            "http://[::2]/",
            "http://[fe80::1]/",
            "https://other.test/",
        ] {
            assert!(applies(&vars, proxied), "{proxied}");
        }
        // Which variable counts for which scheme.
        let http_only = ProxyVariables {
            http: "proxy:1".into(),
            ..ProxyVariables::default()
        };
        assert!(applies(&http_only, "http://a.test/"));
        assert!(!applies(&http_only, "https://a.test/"));
        let all = ProxyVariables {
            all: "socks5://proxy:1".into(),
            ..ProxyVariables::default()
        };
        assert!(applies(&all, "http://a.test/") && applies(&all, "https://a.test/"));
        // `*` covers names and addresses; CGI uses no variable.
        let star = ProxyVariables {
            no: "a.test, *".into(),
            ..all.clone()
        };
        assert!(!applies(&star, "http://127.0.0.1/") && !applies(&star, "https://b.test/"));
        let cgi = ProxyVariables { cgi: true, ..all };
        assert!(!applies(&cgi, "http://a.test/"));
    }
}
