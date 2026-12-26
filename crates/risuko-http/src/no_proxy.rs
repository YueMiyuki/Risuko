use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NoProxy {
    entries: Vec<Entry>,
    normalized: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    rule: Rule,
    port: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Rule {
    Any,
    // Also covers every subdomain, and never an address literal
    Name(String),
    // `prefix` is absent for a single address written without one
    Network { addr: IpAddr, prefix: Option<u8> },
}

impl NoProxy {
    pub fn normalize(value: impl AsRef<str>) -> String {
        Self::parse(value).normalized
    }

    // The first entry that is left out because it is neither a name nor an address
    pub fn refused(value: &str) -> Option<&str> {
        raw_entries(value).find(|raw| parse_entry(raw).is_none())
    }

    pub fn parse(value: impl AsRef<str>) -> Self {
        let mut entries: Vec<Entry> = Vec::new();
        for entry in raw_entries(value.as_ref()).filter_map(parse_entry) {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        let normalized = entries
            .iter()
            .map(Entry::to_string)
            .collect::<Vec<_>>()
            .join(",");
        Self {
            entries,
            normalized,
        }
    }

    pub fn normalized(&self) -> &str {
        &self.normalized
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn matches_url(&self, url: &Url) -> bool {
        url.host_str()
            .is_some_and(|host| self.matches_host_port(host, url.port_or_known_default()))
    }

    pub fn matches_host_port(&self, host: &str, port: Option<u16>) -> bool {
        if self.entries.is_empty() {
            return false;
        }
        let host = normalize_host(host);
        if let Ok(ip) = host.parse() {
            return self.matches_ip(ip, port);
        }
        !host.is_empty()
            && self.for_port(port).any(|rule| match rule {
                Rule::Any => true,
                Rule::Name(name) => host
                    .strip_suffix(name.as_str())
                    .is_some_and(|head| head.is_empty() || head.ends_with('.')),
                Rule::Network { .. } => false,
            })
    }

    pub(crate) fn matches_ip(&self, ip: IpAddr, port: Option<u16>) -> bool {
        self.for_port(port).any(|rule| match rule {
            Rule::Any => true,
            Rule::Name(_) => false,
            Rule::Network { addr, prefix } => {
                ip.is_ipv4() == addr.is_ipv4() && mask(ip, prefix.unwrap_or(bits(ip))) == *addr
            }
        })
    }

    fn for_port(&self, port: Option<u16>) -> impl Iterator<Item = &Rule> {
        self.entries
            .iter()
            .filter(move |entry| entry.port.is_none() || entry.port == port)
            .map(|entry| &entry.rule)
    }
}

impl std::fmt::Display for NoProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.normalized)
    }
}

impl std::fmt::Display for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.rule {
            Rule::Any => f.write_str("*")?,
            Rule::Name(name) => f.write_str(name)?,
            Rule::Network { addr, prefix } => {
                match addr {
                    IpAddr::V6(v6) if self.port.is_some() => write!(f, "[{v6}]")?,
                    addr => write!(f, "{addr}")?,
                }
                if let Some(prefix) = prefix {
                    write!(f, "/{prefix}")?;
                }
            }
        }
        match self.port {
            Some(port) => write!(f, ":{port}"),
            None => Ok(()),
        }
    }
}

fn raw_entries(value: &str) -> impl Iterator<Item = &str> {
    let parts = value.split([',', '\r', '\n']).map(str::trim);
    parts.filter(|raw| !raw.is_empty())
}

pub(crate) fn normalize_host(host: &str) -> String {
    crate::dial::unbracket(host)
        .trim_matches('.')
        .to_ascii_lowercase()
}

fn parse_entry(raw: &str) -> Option<Entry> {
    if raw == "*" {
        return Some(Entry {
            rule: Rule::Any,
            port: None,
        });
    }
    let (host, port) = split_host_port(raw)?;
    if host.is_empty() || host.contains(['\\', '?', '#', '@']) {
        return None;
    }
    let (address, prefix) = match host.split_once('/') {
        Some((address, prefix)) => (address, Some(prefix)),
        None => (host.as_str(), None),
    };
    if let Ok(addr) = address.parse::<IpAddr>() {
        let prefix = match prefix {
            Some(text) => Some(text.parse::<u8>().ok().filter(|p| *p <= bits(addr))?),
            None => None,
        };
        let addr = mask(addr, prefix.unwrap_or(bits(addr)));
        return Some(Entry {
            rule: Rule::Network { addr, prefix },
            port,
        });
    }
    if prefix.is_some() || raw.starts_with('[') {
        return None;
    }
    let name = normalize_host(host.strip_prefix("*.").unwrap_or(&host));
    is_host_name(&name).then_some(Entry {
        rule: Rule::Name(name),
        port,
    })
}

fn is_host_name(name: &str) -> bool {
    let is_label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && label
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    // All digits is a mistyped address rather than a name
    name.len() <= 253
        && name.split('.').all(is_label)
        && !(name.contains('.') && name.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        && !name.bytes().all(|b| b.is_ascii_digit())
}

fn split_host_port(raw: &str) -> Option<(String, Option<u16>)> {
    if raw.starts_with('[') {
        let close = raw.find(']')?;
        let host = &raw[1..close];
        let rest = &raw[close + 1..];
        if rest.is_empty() {
            return Some((host.to_string(), None));
        }
        if let Some(port_text) = rest.strip_prefix(':') {
            return Some((host.to_string(), Some(parse_port(port_text)?)));
        }
        let cidr = rest.strip_prefix('/')?;
        let (prefix, port) = if let Some((prefix, port_text)) = cidr.rsplit_once(':') {
            (prefix, Some(parse_port(port_text)?))
        } else {
            (cidr, None)
        };
        if prefix.is_empty() {
            return None;
        }
        return Some((format!("{host}/{prefix}"), port));
    }

    if let Some(slash) = raw.find('/') {
        let (network, suffix) = raw.split_at(slash);
        let suffix = &suffix[1..];
        if let Some((prefix, port_text)) = suffix.rsplit_once(':') {
            if !port_text.is_empty() {
                return Some((format!("{network}/{prefix}"), Some(parse_port(port_text)?)));
            }
        }
        return Some((raw.to_string(), None));
    }

    if raw.matches(':').count() == 1 {
        let (host, port_text) = raw.rsplit_once(':')?;
        return Some((host.to_string(), Some(parse_port(port_text)?)));
    }

    Some((raw.to_string(), None))
}

fn parse_port(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let port = text.parse::<u16>().ok()?;
    (port > 0).then_some(port)
}

fn bits(addr: IpAddr) -> u8 {
    if addr.is_ipv4() {
        32
    } else {
        128
    }
}

fn mask(addr: IpAddr, prefix: u8) -> IpAddr {
    let host_bits = u32::from(bits(addr) - prefix);
    match addr {
        IpAddr::V4(v4) => {
            let mask = u32::MAX.checked_shl(host_bits).unwrap_or(0);
            IpAddr::V4(Ipv4Addr::from(u32::from(v4) & mask))
        }
        IpAddr::V6(v6) => {
            let mask = u128::MAX.checked_shl(host_bits).unwrap_or(0);
            IpAddr::V6(Ipv6Addr::from(u128::from(v6) & mask))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_hosts_ports_and_duplicates() {
        let bypass =
            NoProxy::parse(" *.Example.COM,example.com, EXAMPLE.com:443\n[2001:DB8::1]:8443 ");
        assert_eq!(
            bypass.normalized(),
            "example.com,example.com:443,[2001:db8::1]:8443"
        );
    }

    #[test]
    fn drops_invalid_entries() {
        let bypass = NoProxy::parse(
            "bad host,a.*.com,*.,[example.com],example.com:0,example.com:nope,10.0.0.0/33,2001:db8::/129,001.002.003.004",
        );
        assert!(bypass.is_empty());
        assert_eq!(NoProxy::refused("a.com,\n, b c ,?"), Some("b c"));
    }

    #[test]
    fn host_rules_never_match_ip_literals() {
        assert!(NoProxy::parse("1").is_empty());
        let bypass = NoProxy::parse("1,example.com,internal");
        assert!(!bypass.matches_host_port("10.0.0.1", None));
        assert!(!bypass.matches_ip("10.0.0.1".parse().unwrap(), None));
        assert!(bypass.matches_host_port("a.example.com", None));
    }

    #[test]
    fn host_matches_exact_and_subdomains_but_not_suffix_spoof() {
        let bypass = NoProxy::parse("example.com");
        assert!(bypass.matches_host_port("example.com", Some(443)));
        assert!(bypass.matches_host_port("a.example.com", Some(443)));
        assert!(!bypass.matches_host_port("notexample.com", Some(443)));
    }

    #[test]
    fn port_restriction_is_honored() {
        let bypass = NoProxy::parse("example.com:8080");
        assert!(bypass.matches_host_port("example.com", Some(8080)));
        assert!(!bypass.matches_host_port("example.com", Some(8081)));
        assert!(!bypass.matches_host_port("example.com", None));
    }

    #[test]
    fn signed_port_is_rejected() {
        let bypass = NoProxy::parse("example.com:+80,example.org:8080");
        assert_eq!(bypass.normalized(), "example.org:8080");
        assert!(!bypass.matches_host_port("example.com", Some(80)));
        assert!(bypass.matches_host_port("example.org", Some(8080)));
    }

    #[test]
    fn ipv4_and_ipv6_and_cidr_match() {
        let bypass = NoProxy::parse("127.0.0.1,2001:db8::1,10.10.0.0/16,2001:db8:abcd::/48");
        assert!(bypass.matches_host_port("127.0.0.1", Some(1)));
        assert!(bypass.matches_host_port("[2001:DB8::1]", Some(1)));
        assert!(bypass.matches_host_port("10.10.42.7", Some(1)));
        assert!(bypass.matches_host_port("2001:db8:abcd::42", Some(1)));
        assert!(!bypass.matches_host_port("10.11.0.1", Some(1)));
    }

    #[test]
    fn bracketed_ipv6_cidr_port_is_supported() {
        let bypass = NoProxy::parse("[2001:db8::]/32:8443");
        assert_eq!(bypass.normalized(), "[2001:db8::]/32:8443");
        assert!(bypass.matches_host_port("2001:db8::42", Some(8443)));
        assert!(!bypass.matches_host_port("2001:db8::42", Some(443)));
    }

    #[test]
    fn localhost_and_loopback_require_explicit_bypass() {
        let bypass = NoProxy::default();
        assert!(!bypass.matches_host_port("localhost", Some(1)));
        assert!(!bypass.matches_host_port("api.localhost", Some(1)));
        assert!(!bypass.matches_host_port("127.42.1.2", Some(1)));
        assert!(!bypass.matches_host_port("::1", Some(1)));

        let bypass = NoProxy::parse("localhost,127.0.0.0/8,::1");
        assert!(bypass.matches_host_port("localhost", Some(1)));
        assert!(bypass.matches_host_port("127.42.1.2", Some(1)));
        assert!(bypass.matches_host_port("::1", Some(1)));
    }

    #[test]
    fn wildcard_matches_everything() {
        let bypass = NoProxy::parse("*");
        assert!(bypass.matches_host_port("example.net", Some(443)));
    }

    #[test]
    fn url_uses_known_default_port() {
        let bypass = NoProxy::parse("example.com:80");
        let url = Url::parse("http://example.com/path").unwrap();
        assert!(bypass.matches_url(&url));
    }
}
