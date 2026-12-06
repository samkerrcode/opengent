//! Network rules for sandboxed commands: what a domain rule is, which hosts and ports it
//! covers, and which addresses are never reachable whatever the rules say.
//!
//! A rule is one of:
//! - `example.com` — that host only;
//! - `*.example.com` — any host below it (`a.example.com`, `a.b.example.com`), not
//!   `example.com` itself;
//! - a public IP address (`203.0.113.9`, `[2001:db8::1]`).
//!
//! Without a port a rule covers ports 80 and 443; `example.com:8443` covers that port only.
//! Rules are checked against the name a command asked for, before anything is resolved
//! (a DNS lookup can itself carry data out); the addresses a name resolves to are then
//! checked with [`is_public`], so no rule can open a local, private, link-local or cloud
//! metadata address.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// Most entries one list (Settings' or a chat's or agent's) may hold.
pub const MAX_DOMAINS: usize = 200;
/// Ports a rule without its own covers.
pub const DEFAULT_PORTS: [u16; 2] = [80, 443];
/// Longest entry accepted, before parsing.
const MAX_ENTRY: usize = 300;

/// A host a command asked to reach: a DNS name (lowercase, no trailing dot) or an address.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Host {
    Name(String),
    Ip(IpAddr),
}

impl Host {
    /// A host as written in a request or a rule, without brackets or port: a name of DNS
    /// labels (letters, digits, `-`, `_`; ASCII only) or a plain IP address. Case and one
    /// trailing dot are dropped. A name whose last label is a number (digits, or `0x` and hex
    /// digits) isn't a name (it would be read as an address in some other spelling), so it's
    /// refused.
    pub fn parse(s: &str) -> Result<Self, String> {
        if let Ok(ip) = s.parse::<IpAddr>() {
            return Ok(Self::Ip(canonical_ip(ip)));
        }
        let name = s.strip_suffix('.').unwrap_or(s).to_ascii_lowercase();
        if name.is_empty() {
            return Err("the host name is empty".into());
        }
        if !name.is_ascii() {
            return Err(format!(
                "`{s}` isn't ASCII: write an international domain name in its xn-- form"
            ));
        }
        if name.len() > 253 {
            return Err(format!("`{s}` is too long for a host name"));
        }
        for label in name.split('.') {
            let valid = !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
            if !valid {
                return Err(format!("`{s}` isn't a valid host name"));
            }
        }
        // As in the URL standard: a last label of digits, or `0x` and hex digits, makes
        // the whole host a number to some resolvers.
        let last = name.rsplit('.').next().unwrap_or_default();
        let hex = last
            .strip_prefix("0x")
            .map(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        if hex == Some(true) || last.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("`{s}` isn't a valid host name or IP address"));
        }
        Ok(Self::Name(name))
    }
}

/// An IPv4 address written as IPv6 (`::ffff:a.b.c.d`) is that IPv4 address.
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        v4 => v4,
    }
}

impl fmt::Display for Host {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Name(n) => f.write_str(n),
            Self::Ip(IpAddr::V6(ip)) => write!(f, "[{ip}]"),
            Self::Ip(ip) => write!(f, "{ip}"),
        }
    }
}

/// Where a request goes: a host and a port.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Target {
    pub host: Host,
    pub port: u16,
}

impl Target {
    /// `host:port` (or `[v6]:port`), as in an HTTP `CONNECT` request or a URL's authority.
    /// `default_port` is used when none is written; `None` makes the port required.
    pub fn parse_authority(s: &str, default_port: Option<u16>) -> Result<Self, String> {
        let (host, port) = split_host_port(s)?;
        let port = match port {
            Some(p) => parse_port(p)?,
            None => default_port.ok_or_else(|| format!("`{s}` has no port"))?,
        };
        Ok(Self {
            host: Host::parse(host)?,
            port,
        })
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.host, self.port)
    }
}

/// Splits `host[:port]` / `[v6][:port]`. A bare IPv6 address (several colons, no brackets)
/// is all host.
fn split_host_port(s: &str) -> Result<(&str, Option<&str>), String> {
    if let Some(rest) = s.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| format!("`{s}` has an unclosed `[`"))?;
        if host.parse::<Ipv6Addr>().is_err() {
            return Err(format!("`{host}` in brackets isn't an IPv6 address"));
        }
        return match after {
            "" => Ok((host, None)),
            _ => match after.strip_prefix(':') {
                Some(port) => Ok((host, Some(port))),
                None => Err(format!("`{s}` has text after the address")),
            },
        };
    }
    match s.matches(':').count() {
        0 => Ok((s, None)),
        1 => {
            let (host, port) = s.split_once(':').expect("one colon");
            Ok((host, Some(port)))
        }
        _ if s.parse::<Ipv6Addr>().is_ok() => Ok((s, None)),
        _ => Err(format!("`{s}` isn't a valid host")),
    }
}

fn parse_port(p: &str) -> Result<u16, String> {
    // Digits only: `u16::from_str` also takes a leading `+`.
    if p.is_empty() || p.len() > 5 || !p.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{p}` isn't a port"));
    }
    match p.parse::<u16>() {
        Ok(0) | Err(_) => Err(format!("`{p}` isn't a port (1–65535)")),
        Ok(port) => Ok(port),
    }
}

/// What a rule names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Pattern {
    /// This host only.
    Exact(Host),
    /// Any name below this domain (never the domain itself).
    Below(String),
}

/// One allowed or blocked entry, parsed from its text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DomainRule {
    pattern: Pattern,
    port: Option<u16>,
}

impl DomainRule {
    /// Whether this rule covers `target`.
    pub fn matches(&self, target: &Target) -> bool {
        let port_ok = match self.port {
            Some(p) => p == target.port,
            None => DEFAULT_PORTS.contains(&target.port),
        };
        port_ok
            && match (&self.pattern, &target.host) {
                (Pattern::Exact(h), host) => h == host,
                (Pattern::Below(domain), Host::Name(name)) => name
                    .strip_suffix(domain.as_str())
                    .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
                (Pattern::Below(_), Host::Ip(_)) => false,
            }
    }

    /// The rule that covers exactly `target`: its host, and its port unless that's one a
    /// rule covers by default.
    pub fn exact(target: &Target) -> Self {
        Self {
            pattern: Pattern::Exact(target.host.clone()),
            port: (!DEFAULT_PORTS.contains(&target.port)).then_some(target.port),
        }
    }
}

impl FromStr for DomainRule {
    type Err = String;

    /// Takes what a user is likely to paste: surrounding spaces, any case, a `http://` or
    /// `https://` prefix and a path after the host are dropped.
    fn from_str(entry: &str) -> Result<Self, String> {
        let s = entry.trim();
        if s.is_empty() {
            return Err("enter a domain, like example.com or *.example.com".into());
        }
        if s.len() > MAX_ENTRY {
            return Err("that entry is too long".into());
        }
        let lower = s.to_ascii_lowercase();
        let s = ["https://", "http://"]
            .iter()
            .find_map(|scheme| lower.strip_prefix(scheme))
            .unwrap_or(&lower);
        let s = s.split(['/', '?', '#']).next().unwrap_or_default();
        if s.contains('@') {
            return Err(format!(
                "`{entry}` has a user name in it; enter only the domain"
            ));
        }
        let (wildcard, rest) = match s.strip_prefix("*.") {
            Some(rest) => (true, rest),
            None if s == "*" || s.starts_with('*') => {
                return Err(
                    "a rule can't allow every domain; use *.example.com for a domain's \
                     subdomains"
                        .into(),
                )
            }
            None => (false, s),
        };
        let (host, port) = split_host_port(rest)?;
        let port = port.map(parse_port).transpose()?;
        let host = Host::parse(host)?;
        if let Host::Name(name) = &host {
            if name == "localhost" || name.ends_with(".localhost") {
                return Err(format!(
                    "`{entry}` is this computer, which commands can never reach"
                ));
            }
        }
        let pattern = match (wildcard, host) {
            (false, Host::Ip(ip)) if !is_public(ip) => {
                return Err(format!(
                    "`{entry}` is a local or private address, which commands can never reach"
                ))
            }
            (false, host) => Pattern::Exact(host),
            (true, Host::Ip(_)) => {
                return Err("`*.` goes before a domain name, not an address".into())
            }
            (true, Host::Name(name)) => {
                if !name.contains('.') {
                    return Err(format!(
                        "`*.{name}` would cover a whole top-level domain; name a domain \
                         like *.example.com"
                    ));
                }
                Pattern::Below(name)
            }
        };
        Ok(Self { pattern, port })
    }
}

impl fmt::Display for DomainRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pattern {
            Pattern::Exact(host) => write!(f, "{host}")?,
            Pattern::Below(domain) => write!(f, "*.{domain}")?,
        }
        if let Some(port) = self.port {
            write!(f, ":{port}")?;
        }
        Ok(())
    }
}

/// Parses `entries` into their canonical text (lowercase, no scheme or path), dropping
/// duplicates and keeping the order. The first invalid entry fails the whole list.
pub fn normalize_domains(entries: &[String]) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for entry in entries {
        let rule: DomainRule = entry.parse()?;
        let text = rule.to_string();
        if !out.contains(&text) {
            out.push(text);
        }
    }
    if out.len() > MAX_DOMAINS {
        return Err(format!("a list can hold at most {MAX_DOMAINS} domains"));
    }
    Ok(out)
}

/// The rules among `entries` that parse. Stored lists are validated when saved, so a bad
/// entry means a file edited by hand or by a newer build; it's left out with a warning.
pub fn parse_rules<'a>(entries: impl IntoIterator<Item = &'a String>) -> Vec<DomainRule> {
    entries
        .into_iter()
        .filter_map(|e| match e.parse() {
            Ok(rule) => Some(rule),
            Err(error) => {
                tracing::warn!(entry = %e, %error, "network rule ignored");
                None
            }
        })
        .collect()
}

/// Whether a command may ever connect to `ip`: a global unicast address. Loopback,
/// private (RFC 1918, unique local), shared (CGNAT), link-local (cloud metadata services
/// among them), multicast, documentation and other special-purpose ranges are refused,
/// as are IPv6 forms that embed an IPv4 address that is.
pub fn is_public(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(a == 0 // "this network"
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b)) // shared address space (CGNAT)
        || (a == 169 && b == 254) // link-local, cloud metadata
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // documentation
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // documentation
        || (a == 203 && b == 0 && c == 113) // documentation
        || a >= 224) // multicast, reserved, broadcast
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // Forms that carry an IPv4 address: decide by that address.
    let embedded = |hi: u16, lo: u16| Ipv4Addr::from(((hi as u32) << 16) | lo as u32);
    if s[..6] == [0, 0, 0, 0, 0, 0] {
        // Unspecified, loopback and the deprecated IPv4-compatible form.
        return false;
    }
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return is_public_v4(embedded(s[6], s[7])); // NAT64
    }
    if s[0] == 0x2002 {
        return is_public_v4(embedded(s[1], s[2])); // 6to4
    }
    !((s[0] & 0xfe00) == 0xfc00 // unique local (fc00::/7), AWS metadata among them
        || (s[0] & 0xffc0) == 0xfe80 // link-local
        || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
        || (s[0] & 0xff00) == 0xff00 // multicast
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x2001 && s[1] < 0x0200) // IETF special purpose (Teredo among them)
        || (s[0] == 0x0100 && s[1..4] == [0, 0, 0]) // discard
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 1)) // local-use NAT64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(s: &str) -> DomainRule {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    fn target(s: &str) -> Target {
        Target::parse_authority(s, None).unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn entries_are_normalized() {
        for (input, canonical) in [
            ("Example.COM", "example.com"),
            ("  example.com.  ", "example.com"),
            ("https://pypi.org/simple/", "pypi.org"),
            ("HTTP://Example.com:8443/x?y#z", "example.com:8443"),
            ("*.GitHub.com", "*.github.com"),
            ("*.example.com:8080", "*.example.com:8080"),
            ("api_1.example.com", "api_1.example.com"),
            ("8.8.8.8", "8.8.8.8"),
            ("8.8.8.8:853", "8.8.8.8:853"),
            ("[2606:4700::1111]:443", "[2606:4700::1111]:443"),
            ("2606:4700::1111", "[2606:4700::1111]"),
            ("[::ffff:8.8.8.8]", "8.8.8.8"),
            ("xn--bcher-kva.example", "xn--bcher-kva.example"),
        ] {
            assert_eq!(rule(input).to_string(), canonical, "{input}");
        }
        assert_eq!(
            normalize_domains(&["a.com".into(), "A.com".into(), "b.com:81".into()]).unwrap(),
            ["a.com", "b.com:81"]
        );
    }

    #[test]
    fn bad_entries_are_refused_with_a_reason() {
        for bad in [
            "",
            "*",
            "*.com",
            "**.example.com",
            "*example.com",
            "ex*ample.com",
            "user@example.com",
            "https://user:pw@example.com",
            "exa mple.com",
            "-example.com",
            "example-.com",
            "example..com",
            "bücher.example",
            "example.com:0",
            "example.com:65536",
            "example.com:+80",
            "example.com:",
            "127.0.0.1",
            "localhost",
            "LocalHost.:8080",
            "*.localhost",
            "localhost.:80x",
            "10.1.2.3",
            "169.254.169.254",
            "[::1]",
            "[fd00:ec2::254]",
            "*.8.8.8.8",
            "1.2.3",
            "0x7f.0.0.1",
            "2130706433",
            "[example.com]",
            "%65xample.com",
        ] {
            assert!(bad.parse::<DomainRule>().is_err(), "accepted `{bad}`");
        }
        let long = "a".repeat(64) + ".com";
        assert!(long.parse::<DomainRule>().is_err());
        let too_many: Vec<String> = (0..=MAX_DOMAINS).map(|i| format!("d{i}.com")).collect();
        assert!(normalize_domains(&too_many).is_err());
    }

    #[test]
    fn rules_cover_their_host_and_ports() {
        let exact = rule("example.com");
        assert!(exact.matches(&target("example.com:443")));
        assert!(exact.matches(&target("EXAMPLE.com.:80")));
        assert!(!exact.matches(&target("example.com:8443")));
        assert!(!exact.matches(&target("www.example.com:443")));
        assert!(!exact.matches(&target("badexample.com:443")));
        assert!(!exact.matches(&target("example.com.evil.net:443")));

        let below = rule("*.example.com");
        assert!(below.matches(&target("a.example.com:443")));
        assert!(below.matches(&target("a.b.example.com:80")));
        assert!(!below.matches(&target("example.com:443")));
        assert!(!below.matches(&target("badexample.com:443")));
        assert!(!below.matches(&target("a.example.com.evil.net:443")));

        let port = rule("example.com:8443");
        assert!(port.matches(&target("example.com:8443")));
        assert!(!port.matches(&target("example.com:443")));

        let ip = rule("8.8.8.8");
        assert!(ip.matches(&target("8.8.8.8:443")));
        assert!(ip.matches(&target("[::ffff:8.8.8.8]:443")));
        assert!(!ip.matches(&target("8.8.4.4:443")));
        let v6 = rule("[2606:4700::1111]");
        assert!(v6.matches(&target("[2606:4700:0::1111]:443")));

        assert_eq!(DomainRule::exact(&target("a.com:443")).to_string(), "a.com");
        assert_eq!(
            DomainRule::exact(&target("a.com:8080")).to_string(),
            "a.com:8080"
        );
    }

    #[test]
    fn authorities_parse_strictly() {
        assert_eq!(
            Target::parse_authority("Example.com", Some(80)).unwrap(),
            target("example.com:80")
        );
        assert_eq!(target("[::1]:8080").host, Host::Ip("::1".parse().unwrap()));
        for bad in [
            "example.com",
            "example.com:",
            "example.com:99999",
            "[::1",
            "[::1]x",
            "a:b:c",
            ":443",
            "exa mple.com:443",
            "example.com:443:1",
        ] {
            assert!(
                Target::parse_authority(bad, None).is_err(),
                "accepted `{bad}`"
            );
        }
        // Spellings some resolvers read as addresses aren't names.
        for odd in [
            "2130706433:80",
            "0x7f000001:80",
            "127.1:80",
            "1.2.3.4.5:80",
            "a.0x:80",
            "a.0x7f:80",
        ] {
            assert!(
                Target::parse_authority(odd, None).is_err(),
                "accepted `{odd}`"
            );
        }
    }

    #[test]
    fn only_global_addresses_are_public() {
        for public in [
            "8.8.8.8",
            "1.1.1.1",
            "172.32.0.1",
            "100.128.0.1",
            "2606:4700::1111",
            "2002:0808:0808::1",
            "64:ff9b::808:808",
        ] {
            assert!(is_public(public.parse().unwrap()), "{public}");
        }
        for private in [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "100.100.100.200",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.1",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
            "::127.0.0.1",
            "fc00::1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2002:7f00:0001::1",
            "2002:0a00:0001::1",
            "64:ff9b::7f00:1",
            "64:ff9b:1::1",
            "100::1",
        ] {
            assert!(!is_public(private.parse().unwrap()), "{private}");
        }
    }
}
