//! Network rules for sandboxed commands: what a domain rule is, which hosts and ports it
//! covers, and which addresses are never reachable whatever the rules say.
//!
//! A rule is one of:
//! - `example.com` — that host only;
//! - `*.example.com` — any host below it (`a.example.com`, `a.b.example.com`), not
//!   `example.com` itself;
//! - an IP address (`8.8.8.8`, `[2606:4700::1111]`), public or on a private network
//!   (`192.168.1.20`);
//! - a private network range (`192.168.1.0/24`, `fd00::/8`).
//!
//! - a service on this computer: `localhost` with its ports (`localhost:5432`), the only
//!   way to reach loopback.
//!
//! Without ports a rule covers 80 and 443; `example.com:8443`, `:5432,6379` or `:8000-8100`
//! cover those ports only ([`Ports`]). Blocked entries without ports cover every port. Rules
//! are checked against the name a command asked for, before anything is resolved (a DNS
//! lookup can itself carry data out).
//! Every address the proxy would connect to is then checked by its [`AddressKind`]: a
//! public one may be reached, a private one only when an allowed entry names that address
//! or its range, on the entry's ports if it lists any and on every port if not
//! ([`DomainRule::grants_address`]; a name alone never opens a private
//! network, since whoever controls the name's DNS chooses its addresses), and a reserved one
//! (this computer, link-local and cloud metadata, multicast, …) never.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::str::FromStr;

/// Most entries one list (Settings' or a chat's or agent's) may hold.
pub const MAX_DOMAINS: usize = 200;
/// Ports a rule without its own covers.
pub const DEFAULT_PORTS: [u16; 2] = [80, 443];
/// Longest entry accepted, before parsing.
const MAX_ENTRY: usize = 300;
/// Most ports and ranges one entry lists.
const MAX_PORT_ITEMS: usize = 16;
/// Most ports one `localhost` entry covers: each is opened in the sandbox itself.
pub const MAX_LOCAL_PORTS: u32 = 64;

/// The ports a rule lists: sorted, merged, inclusive ranges.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ports(Vec<(u16, u16)>);

impl Ports {
    fn one(port: u16) -> Self {
        Self(vec![(port, port)])
    }

    /// `5432`, `80,443`, `8000-8100` or a mix, comma separated.
    fn parse(s: &str) -> Result<Self, String> {
        let items: Vec<&str> = s.split(',').map(str::trim).collect();
        if items.len() > MAX_PORT_ITEMS {
            return Err(format!(
                "an entry lists at most {MAX_PORT_ITEMS} ports or ranges"
            ));
        }
        let mut ranges = Vec::new();
        for item in items {
            let (lo, hi) = match item.split_once('-') {
                Some((lo, hi)) => (parse_port(lo.trim())?, parse_port(hi.trim())?),
                None => {
                    let p = parse_port(item)?;
                    (p, p)
                }
            };
            if lo > hi {
                return Err(format!("`{item}` isn't a port range (low-high)"));
            }
            ranges.push((lo, hi));
        }
        ranges.sort_unstable();
        let mut merged: Vec<(u16, u16)> = Vec::new();
        for (lo, hi) in ranges {
            match merged.last_mut() {
                Some(last) if lo <= last.1.saturating_add(1) => last.1 = last.1.max(hi),
                _ => merged.push((lo, hi)),
            }
        }
        Ok(Self(merged))
    }

    pub fn contains(&self, port: u16) -> bool {
        self.0.iter().any(|&(lo, hi)| (lo..=hi).contains(&port))
    }

    /// The inclusive ranges.
    pub fn ranges(&self) -> &[(u16, u16)] {
        &self.0
    }

    fn count(&self) -> u32 {
        self.0.iter().map(|&(lo, hi)| u32::from(hi - lo) + 1).sum()
    }
}

impl fmt::Display for Ports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, &(lo, hi)) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(",")?;
            }
            if lo == hi {
                write!(f, "{lo}")?;
            } else {
                write!(f, "{lo}-{hi}")?;
            }
        }
        Ok(())
    }
}

/// Whether `host` is this computer: the name `localhost` (or one below it) or a loopback
/// address. Such hosts are never resolved.
pub fn is_local_host(host: &Host) -> bool {
    match host {
        Host::Name(n) => n == "localhost" || n.ends_with(".localhost"),
        Host::Ip(ip) => address_kind(*ip) == AddressKind::Loopback,
    }
}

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
pub(crate) fn canonical_ip(ip: IpAddr) -> IpAddr {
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

/// An address range: `addr` with all but its first `prefix` bits zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Net {
    addr: IpAddr,
    prefix: u8,
}

impl Net {
    fn new(addr: IpAddr, prefix: u8) -> Result<Self, String> {
        let addr = match addr {
            IpAddr::V4(a) if prefix <= 32 => {
                IpAddr::V4(Ipv4Addr::from(mask(u32::from(a).into(), prefix, 32) as u32))
            }
            IpAddr::V6(a) if prefix <= 128 => {
                IpAddr::V6(Ipv6Addr::from(mask(u128::from(a), prefix, 128)))
            }
            _ => return Err(format!("/{prefix} is too long a prefix for {addr}")),
        };
        Ok(Self { addr, prefix })
    }

    /// Whether `ip` is in this range (same family only).
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, canonical_ip(ip)) {
            (IpAddr::V4(n), IpAddr::V4(a)) => {
                mask(u32::from(a).into(), self.prefix, 32) == u32::from(n).into()
            }
            (IpAddr::V6(n), IpAddr::V6(a)) => {
                mask(u128::from(a), self.prefix, 128) == u128::from(n)
            }
            _ => false,
        }
    }

    fn contains_net(&self, other: &Net) -> bool {
        self.prefix <= other.prefix && self.contains(other.addr)
    }

    fn is_single(&self) -> bool {
        self.prefix == if self.addr.is_ipv4() { 32 } else { 128 }
    }
}

/// `bits` (an address of `width` bits) with all but its first `prefix` bits zero.
fn mask(bits: u128, prefix: u8, width: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        bits & (u128::MAX << (width - prefix)) & (u128::MAX >> (128 - width))
    }
}

/// The private networks a range entry must lie in.
fn private_nets() -> [Net; 5] {
    let net = |a: &str, p| Net::new(a.parse().expect("literal"), p).expect("literal");
    [
        net("10.0.0.0", 8),
        net("172.16.0.0", 12),
        net("192.168.0.0", 16),
        net("100.64.0.0", 10),
        net("fc00::", 7),
    ]
}

/// What a rule names.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Pattern {
    /// This host only.
    Exact(Host),
    /// Any name below this domain (never the domain itself).
    Below(String),
    /// Any address in this private range.
    Range(Net),
    /// This computer: `localhost` and the loopback addresses (always with ports).
    Local,
}

/// One allowed or blocked entry, parsed from its text.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DomainRule {
    pattern: Pattern,
    /// `None`: 80 and 443 (allowed), every port (blocked).
    ports: Option<Ports>,
}

impl DomainRule {
    /// Whether this rule names `host`, whatever the port.
    fn covers(&self, host: &Host) -> bool {
        match (&self.pattern, host) {
            (Pattern::Exact(h), host) => h == host,
            (Pattern::Below(domain), Host::Name(name)) => name
                .strip_suffix(domain.as_str())
                .is_some_and(|sub| sub.len() > 1 && sub.ends_with('.')),
            (Pattern::Range(net), Host::Ip(ip)) => net.contains(*ip),
            (Pattern::Local, host) => is_local_host(host),
            (Pattern::Below(_), Host::Ip(_)) | (Pattern::Range(_), Host::Name(_)) => false,
        }
    }

    /// As an allowed entry: whether it covers `target` (without ports, on 80 and 443).
    pub fn matches(&self, target: &Target) -> bool {
        let port_ok = match &self.ports {
            Some(p) => p.contains(target.port),
            None => DEFAULT_PORTS.contains(&target.port),
        };
        port_ok && self.covers(&target.host)
    }

    /// As a blocked entry: whether it covers `target` (without ports, on every port).
    pub fn blocks(&self, target: &Target) -> bool {
        self.lists_or_omits(target.port) && self.covers(&target.host)
    }

    /// As an allowed entry: whether the blocked entry `block` covers all that it opens, so
    /// that it opens nothing. What several blocked entries only cover together isn't seen.
    pub fn is_blocked_by(&self, block: &Self) -> bool {
        let hosts = match (&self.pattern, &block.pattern) {
            (Pattern::Exact(host), _) => block.covers(host),
            (Pattern::Below(domain), Pattern::Below(blocked)) => {
                domain == blocked || block.covers(&Host::Name(domain.clone()))
            }
            (Pattern::Range(net), Pattern::Range(blocked)) => blocked.contains_net(net),
            (Pattern::Local, Pattern::Local) => true,
            _ => false,
        };
        let ports = match (&self.ports, &block.ports) {
            (_, None) => true,
            (Some(own), Some(blocked)) => own
                .ranges()
                .iter()
                .all(|&(lo, hi)| (lo..=hi).all(|p| blocked.contains(p))),
            // An address entry without ports opens every port to names that resolve to it
            // (`grants_address`).
            (None, Some(blocked)) => {
                matches!(
                    self.pattern,
                    Pattern::Exact(Host::Name(_)) | Pattern::Below(_)
                ) && DEFAULT_PORTS.iter().all(|&p| blocked.contains(p))
            }
        };
        hosts && ports
    }

    /// Whether this rule lists `port`, or no ports at all.
    fn lists_or_omits(&self, port: u16) -> bool {
        self.ports.as_ref().is_none_or(|p| p.contains(port))
    }

    /// As an allowed entry: whether it opens `address`, which an allowed name resolved to (or
    /// a command named). A private address: an entry that is that address or a range holding
    /// it, on the ports it lists; without ports, on any (the name's rule decided the port). A
    /// loopback address: a `localhost` entry listing that port.
    pub fn grants_address(&self, address: SocketAddr) -> bool {
        let ip = canonical_ip(address.ip());
        match self.pattern {
            Pattern::Exact(Host::Ip(_)) | Pattern::Range(_) => {
                self.lists_or_omits(address.port()) && self.covers(&Host::Ip(ip))
            }
            Pattern::Local => self.matches(&Target {
                host: Host::Ip(ip),
                port: address.port(),
            }),
            Pattern::Exact(Host::Name(_)) | Pattern::Below(_) => false,
        }
    }

    /// For a `localhost` entry, its ports: the sandbox opens them to direct connections.
    pub fn local_ports(&self) -> Option<&Ports> {
        match self.pattern {
            Pattern::Local => self.ports.as_ref(),
            _ => None,
        }
    }

    /// The rule that covers exactly `target`: its host, and its port unless that's one a
    /// rule covers by default.
    pub fn exact(target: &Target) -> Self {
        Self {
            pattern: Pattern::Exact(target.host.clone()),
            ports: (!DEFAULT_PORTS.contains(&target.port)).then(|| Ports::one(target.port)),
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
        let without_scheme = ["https://", "http://"]
            .iter()
            .find_map(|scheme| lower.strip_prefix(scheme));
        // A range (`10.0.0.0/8`), only without a scheme: in a URL, `/` starts the path.
        if without_scheme.is_none() {
            if let Some(rule) = parse_range(&lower, entry)? {
                return Ok(rule);
            }
        }
        let s = without_scheme.unwrap_or(&lower);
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
        let (host, ports) = split_host_port(rest)?;
        let ports = ports.map(Ports::parse).transpose()?;
        let host = Host::parse(host)?;
        if is_local_host(&host) {
            return local_rule(entry, wildcard, &host, ports);
        }
        let pattern = match (wildcard, host) {
            (false, Host::Ip(ip)) if address_kind(ip) == AddressKind::Reserved => {
                return Err(reserved_entry(entry))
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
        Ok(Self { pattern, ports })
    }
}

/// A rule for this computer: only `localhost` (or a loopback address) with ports, each
/// opened in the sandbox.
fn local_rule(
    entry: &str,
    wildcard: bool,
    host: &Host,
    ports: Option<Ports>,
) -> Result<DomainRule, String> {
    if wildcard || matches!(host, Host::Name(n) if n != "localhost") {
        return Err(format!(
            "`{entry}`: write a service on this computer as localhost with its port, like \
             localhost:5432"
        ));
    }
    let Some(ports) = ports else {
        return Err(format!(
            "`{entry}`: add the port of the service on this computer, like localhost:5432 \
             (every other port stays closed)"
        ));
    };
    if ports.count() > MAX_LOCAL_PORTS {
        return Err(format!(
            "`{entry}`: an entry for this computer covers at most {MAX_LOCAL_PORTS} ports"
        ));
    }
    Ok(DomainRule {
        pattern: Pattern::Local,
        ports: Some(ports),
    })
}

fn reserved_entry(entry: &str) -> String {
    format!(
        "`{entry}` is this computer, a link-local or cloud metadata address, or another \
         reserved address, which commands can never reach"
    )
}

/// `entry` (lowercase, no scheme) as a range rule, if it is one: `addr/len`, with a
/// `:port` after (`[v6]/len:port` for IPv6). A single address (`/32`, `/128`) is that
/// address's rule. Ranges must lie inside a private network: public addresses are allowed
/// one at a time.
fn parse_range(s: &str, entry: &str) -> Result<Option<DomainRule>, String> {
    let Some((addr, rest)) = s.split_once('/') else {
        return Ok(None);
    };
    let bare = addr
        .strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .unwrap_or(addr);
    let Ok(ip) = bare.parse::<IpAddr>() else {
        return Ok(None);
    };
    let invalid = || format!("`{entry}` isn't a valid address range, like 192.168.1.0/24");
    let (len, ports) = match rest.split_once(':') {
        Some((len, ports)) => (len, Some(Ports::parse(ports)?)),
        None => (rest, None),
    };
    if len.is_empty() || len.len() > 3 || !len.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    if canonical_ip(ip) != ip {
        return Err(format!("`{entry}`: write an IPv4 range in IPv4 form"));
    }
    let net = Net::new(ip, len.parse().map_err(|_| invalid())?)?;
    if net.is_single() {
        return match address_kind(net.addr) {
            AddressKind::Reserved => Err(reserved_entry(entry)),
            AddressKind::Loopback => local_rule(entry, false, &Host::Ip(net.addr), ports).map(Some),
            _ => Ok(Some(DomainRule {
                pattern: Pattern::Exact(Host::Ip(net.addr)),
                ports,
            })),
        };
    }
    if !private_nets().iter().any(|p| p.contains_net(&net)) {
        return Err(format!(
            "`{entry}`: a range must lie inside a private network (10.0.0.0/8, \
             172.16.0.0/12, 192.168.0.0/16, 100.64.0.0/10 or fc00::/7); allow public \
             addresses one at a time"
        ));
    }
    Ok(Some(DomainRule {
        pattern: Pattern::Range(net),
        ports,
    }))
}

impl fmt::Display for DomainRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.pattern {
            Pattern::Exact(host) => write!(f, "{host}")?,
            Pattern::Below(domain) => write!(f, "*.{domain}")?,
            Pattern::Range(net) => match (net.addr, &self.ports) {
                (IpAddr::V6(a), Some(_)) => write!(f, "[{a}]/{}", net.prefix)?,
                (a, _) => write!(f, "{a}/{}", net.prefix)?,
            },
            Pattern::Local => f.write_str("localhost")?,
        }
        if let Some(ports) = &self.ports {
            write!(f, ":{ports}")?;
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

/// What an address is to a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressKind {
    /// A global unicast address: reachable for an allowed name.
    Public,
    /// This computer (`127.0.0.0/8`, `::1`): reachable only on the ports a `localhost` entry
    /// lists.
    Loopback,
    /// On a private network (RFC 1918, shared address space as used by CGNAT and
    /// Tailscale, unique local IPv6): reachable only where an allowed entry names the address
    /// or its range.
    Private,
    /// Never reachable: the unspecified address (which reaches this computer), link-local (cloud metadata
    /// among it) and known cloud metadata and host services, multicast and broadcast,
    /// documentation and the other special-purpose ranges, and IPv6 forms that embed an IPv4
    /// address that isn't public.
    Reserved,
}

pub fn address_kind(ip: IpAddr) -> AddressKind {
    match canonical_ip(ip) {
        IpAddr::V4(v4) => kind_v4(v4),
        IpAddr::V6(v6) => kind_v6(v6),
    }
}

/// Whether `ip` is a global unicast address.
pub fn is_public(ip: IpAddr) -> bool {
    address_kind(ip) == AddressKind::Public
}

fn kind_v4(ip: Ipv4Addr) -> AddressKind {
    let [a, b, c, _] = ip.octets();
    if a == 127 {
        return AddressKind::Loopback;
    }
    let reserved = a == 0 // "this network"
        || (a == 169 && b == 254) // link-local, cloud metadata
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 192 && b == 0 && c == 2) // documentation
        || (a == 192 && b == 88 && c == 99) // 6to4 relay anycast
        || (a == 198 && (b == 18 || b == 19)) // benchmarking
        || (a == 198 && b == 51 && c == 100) // documentation
        || (a == 203 && b == 0 && c == 113) // documentation
        || a >= 224 // multicast, reserved, broadcast
        || ip == Ipv4Addr::new(100, 100, 100, 200) // Alibaba Cloud metadata
        || ip == Ipv4Addr::new(168, 63, 129, 16); // Azure host services
    if reserved {
        AddressKind::Reserved
    } else if a == 10
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 100 && (64..128).contains(&b))
    {
        AddressKind::Private
    } else {
        AddressKind::Public
    }
}

fn kind_v6(ip: Ipv6Addr) -> AddressKind {
    let s = ip.segments();
    // Forms that carry an IPv4 address: public only if that address is (a private one
    // can't be allowed in this spelling).
    let embedded = |hi: u16, lo: u16| match kind_v4(Ipv4Addr::from(((hi as u32) << 16) | lo as u32))
    {
        AddressKind::Public => AddressKind::Public,
        _ => AddressKind::Reserved,
    };
    if ip == Ipv6Addr::LOCALHOST {
        return AddressKind::Loopback;
    }
    if s[..6] == [0, 0, 0, 0, 0, 0] {
        // Unspecified and the deprecated IPv4-compatible form.
        return AddressKind::Reserved;
    }
    if s[0] == 0x64 && s[1] == 0xff9b && s[2..6] == [0, 0, 0, 0] {
        return embedded(s[6], s[7]); // NAT64
    }
    if s[0] == 0x2002 {
        return embedded(s[1], s[2]); // 6to4
    }
    let reserved = (s[0] & 0xffc0) == 0xfe80 // link-local
        || (s[0] & 0xffc0) == 0xfec0 // site-local (deprecated)
        || (s[0] & 0xff00) == 0xff00 // multicast
        || (s[0] == 0x2001 && s[1] == 0x0db8) // documentation
        || (s[0] == 0x2001 && s[1] < 0x0200) // IETF special purpose (Teredo among them)
        || (s[0] == 0x0100 && s[1..4] == [0, 0, 0]) // discard
        || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 1) // local-use NAT64
        || s == [0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254]; // AWS metadata
    if reserved {
        AddressKind::Reserved
    } else if (s[0] & 0xfe00) == 0xfc00 {
        AddressKind::Private // unique local
    } else {
        AddressKind::Public
    }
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
            ("10.1.2.3", "10.1.2.3"),
            ("192.168.1.20:8080", "192.168.1.20:8080"),
            ("10.1.2.3/8", "10.0.0.0/8"),
            ("192.168.1.0/24:8080", "192.168.1.0/24:8080"),
            ("100.64.0.0/10", "100.64.0.0/10"),
            ("192.168.1.20/32", "192.168.1.20"),
            ("FD00::/8", "fd00::/8"),
            ("[fd00::]/8:443", "[fd00::]/8:443"),
            ("fd00::/8:443", "[fd00::]/8:443"),
            ("[fd12::1]", "[fd12::1]"),
            ("localhost:5432", "localhost:5432"),
            ("LocalHost.:8080", "localhost:8080"),
            ("127.0.0.1:5432", "localhost:5432"),
            ("[::1]:3000", "localhost:3000"),
            ("127.0.0.1/32:3000", "localhost:3000"),
            ("localhost:6379, 5432", "localhost:5432,6379"),
            ("localhost:3000-3009", "localhost:3000-3009"),
            ("example.com:8000-8100,443", "example.com:443,8000-8100"),
            ("example.com:80,81,82", "example.com:80-82"),
            ("example.com:5432,5432", "example.com:5432"),
            ("db.example.com:5432", "db.example.com:5432"),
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
            "*.localhost",
            "localhost.:80x",
            "169.254.169.254",
            "100.100.100.200",
            "168.63.129.16",
            "[::1]",
            "[fd00:ec2::254]",
            "0.0.0.0/0",
            "8.8.8.0/24",
            "10.0.0.0/7",
            "10.0.0.0/33",
            "10.0.0.0/",
            "10.0.0.0/8x",
            "10.0.0.0/8:0",
            "127.0.0.0/8",
            "169.254.0.0/16",
            "127.0.0.1/32",
            "fc00::/6",
            "[::ffff:10.0.0.0]/104",
            "localhost:1-1000",
            "sub.localhost:80",
            "*.localhost:80",
            "127.0.0.0/8:80",
            "example.com:90-80",
            "example.com:80,",
            "example.com:1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17",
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
    fn an_allowed_entry_a_block_covers_whole_opens_nothing() {
        let rule = |s: &str| s.parse::<DomainRule>().unwrap();
        for (allowed, block, whole) in [
            ("a.example.com", "a.example.com", true),
            ("a.example.com:8080", "a.example.com", true),
            ("a.example.com", "*.example.com", true),
            ("*.a.example.com", "*.example.com", true),
            ("*.example.com", "*.example.com", true),
            ("a.example.com", "a.example.com:80,443", true),
            ("10.1.0.0/16", "10.0.0.0/8", true),
            ("10.1.2.3", "10.0.0.0/8", true),
            ("localhost:5432", "localhost:5430-5440", true),
            // Something is left.
            ("a.example.com", "a.example.com:443", false),
            ("a.example.com:8080", "a.example.com:80,443", false),
            ("example.com", "*.example.com", false),
            ("*.example.com", "a.example.com", false),
            ("*.example.com", "*.a.example.com", false),
            ("*.badexample.com", "*.example.com", false),
            ("10.0.0.0/8", "10.1.0.0/16", false),
            ("10.1.2.3", "10.0.0.0/8:80,443", false),
            ("localhost:5432-5433", "localhost:5432", false),
        ] {
            let (a, b) = (rule(allowed), rule(block));
            assert_eq!(a.is_blocked_by(&b), whole, "{allowed} under {block}");
        }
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

        let range = rule("192.168.1.0/24");
        assert!(range.matches(&target("192.168.1.7:443")));
        assert!(range.matches(&target("[::ffff:192.168.1.7]:80")));
        assert!(!range.matches(&target("192.168.1.7:8080")));
        assert!(!range.matches(&target("192.168.2.7:443")));
        assert!(!range.matches(&target("nas.lan:443")));
        assert!(rule("fd00::/8").matches(&target("[fd12::1]:443")));

        // Blocked entries without a port cover every port.
        assert!(exact.blocks(&target("example.com:8443")));
        assert!(!port.blocks(&target("example.com:443")));
        assert!(range.blocks(&target("192.168.1.7:22")));

        // Only an address or a range opens a private address a name resolved to.
        let ip = |s: &str| SocketAddr::new(s.parse().unwrap(), 443);
        assert!(range.grants_address(ip("192.168.1.7")));
        assert!(range.grants_address(ip("::ffff:192.168.1.7")));
        assert!(!range.grants_address(ip("192.168.2.7")));
        assert!(!exact.grants_address(ip("192.168.1.7")));
        assert!(!rule("*.lan.example").grants_address(ip("192.168.1.7")));
        assert!(!range.grants_address(ip("127.0.0.1")));
        // Without ports it opens every port; with ports, only those.
        let at = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert!(range.grants_address(at("192.168.1.7:5000")));
        for (entry, open, closed) in [
            ("192.168.1.7:8080", "192.168.1.7:8080", "192.168.1.7:443"),
            ("192.168.1.7/32:8080", "192.168.1.7:8080", "192.168.1.7:80"),
            (
                "192.168.1.0/24:22,8000-8100",
                "192.168.1.9:8050",
                "192.168.1.9:8101",
            ),
            (
                "192.168.1.0/24:8080",
                "[::ffff:192.168.1.9]:8080",
                "[::ffff:192.168.1.9]:443",
            ),
            ("[fd12::1]:8080", "[fd12::1]:8080", "[fd12::1]:443"),
            ("[fd00::]/8:8080", "[fd12::1]:8080", "[fd12::1]:443"),
        ] {
            assert!(rule(entry).grants_address(at(open)), "{entry}: {open}");
            assert!(!rule(entry).grants_address(at(closed)), "{entry}: {closed}");
        }
        assert!(!rule("192.168.1.7:8080").grants_address(at("192.168.1.8:8080")));

        // This computer: only the listed ports, by name or address.
        let local = rule("localhost:5432,6379");
        for t in [
            "localhost:5432",
            "127.0.0.1:6379",
            "[::1]:5432",
            "[::ffff:127.0.0.1]:5432",
        ] {
            assert!(local.matches(&target(t)), "{t}");
        }
        assert!(!local.matches(&target("localhost:5433")));
        assert!(!local.matches(&target("localhost:443")));
        assert!(!local.matches(&target("example.com:5432")));
        assert!(local.grants_address(at("127.0.0.1:5432")));
        assert!(local.grants_address(at("[::1]:6379")));
        assert!(!local.grants_address(at("127.0.0.1:22")));
        assert!(!local.grants_address(at("192.168.1.7:5432")));
        assert_eq!(
            local.local_ports().unwrap().ranges(),
            [(5432, 5432), (6379, 6379)]
        );
        assert!(exact.local_ports().is_none());
        assert!(!rule("example.com:5432").grants_address(at("127.0.0.1:5432")));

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
    fn addresses_are_public_private_or_reserved() {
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
            "10.0.0.1",
            "100.64.0.1",
            "100.127.255.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "::ffff:10.0.0.1",
            "fc00::1",
            "fd12:3456::1",
        ] {
            let ip: IpAddr = private.parse().unwrap();
            assert_eq!(address_kind(ip), AddressKind::Private, "{private}");
        }
        for local in ["127.0.0.1", "127.255.255.254", "::1", "::ffff:127.0.0.1"] {
            let ip: IpAddr = local.parse().unwrap();
            assert_eq!(address_kind(ip), AddressKind::Loopback, "{local}");
        }
        for reserved in [
            "0.0.0.0",
            "100.100.100.200",
            "168.63.129.16",
            "169.254.169.254",
            "192.0.0.1",
            "192.0.2.1",
            "198.18.0.1",
            "198.51.100.1",
            "203.0.113.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::127.0.0.1",
            "fd00:ec2::254",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "2001::1",
            "2002:7f00:0001::1",
            "2002:0a00:0001::1",
            "64:ff9b::7f00:1",
            "64:ff9b::a00:1",
            "64:ff9b:1::1",
            "100::1",
        ] {
            let ip: IpAddr = reserved.parse().unwrap();
            assert_eq!(address_kind(ip), AddressKind::Reserved, "{reserved}");
        }
    }
}
