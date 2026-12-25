use std::net::IpAddr;

use url::{Host, Url};

pub fn is_allowed_destination(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_private()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !crate::net::is_shared_cgnat(ip)
        }
        IpAddr::V6(ip) => {
            if ip.is_unspecified() || ip.is_loopback() {
                return false;
            }
            if let Some(ipv4) = ip.to_ipv4() {
                return is_allowed_destination(IpAddr::V4(ipv4));
            }
            let segments = ip.segments();
            !ip.is_unicast_link_local()
                && !ip.is_unique_local()
                && !ip.is_multicast()
                && (segments[0] & 0xffc0) != 0xfec0
                && !is_disallowed_ipv6_special_prefix(segments)
        }
    }
}

fn is_disallowed_ipv6_special_prefix(segments: [u16; 8]) -> bool {
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        if segments[2..6] == [0, 0, 0, 0] {
            let embedded = std::net::Ipv4Addr::new(
                (segments[6] >> 8) as u8,
                segments[6] as u8,
                (segments[7] >> 8) as u8,
                segments[7] as u8,
            );
            return !is_allowed_destination(IpAddr::V4(embedded));
        }
        if segments[2] == 0x0001 {
            return true;
        }
    }
    segments[0] == 0x2002
        || (segments[0] == 0x2001
            && (segments[1] == 0x0000 || (segments[1] == 0x0002 && segments[2] == 0x0000)))
}

// Announce URLs may name a tracker on the local network or this machine
pub(crate) fn is_allowed_announce_destination(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_unspecified()
                && !ip.is_link_local()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && !crate::net::is_shared_cgnat(ip)
        }
        IpAddr::V6(ip) => {
            if ip.is_unspecified() {
                return false;
            }
            if let Some(ipv4) = ip.to_ipv4() {
                return is_allowed_announce_destination(IpAddr::V4(ipv4));
            }
            let segments = ip.segments();
            !ip.is_unicast_link_local()
                && !ip.is_multicast()
                && (segments[0] & 0xffc0) != 0xfec0
                && !is_disallowed_ipv6_special_prefix(segments)
        }
    }
}

const INTERNAL_DOMAIN_SUFFIXES: [&str; 6] = [
    "localhost",
    "local",
    "internal",
    "localdomain",
    "lan",
    "home.arpa",
];

pub(crate) fn has_internal_suffix(name: &str) -> bool {
    INTERNAL_DOMAIN_SUFFIXES.iter().any(|suffix| {
        name.strip_suffix(suffix)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

pub fn is_allowed_webseed_url(url: &Url) -> bool {
    url.host().is_some_and(|host| is_allowed_host(&host))
}

pub(crate) fn is_allowed_host<S: AsRef<str>>(host: &Host<S>) -> bool {
    match host {
        Host::Ipv4(ip) => is_allowed_destination(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_allowed_destination(IpAddr::V6(*ip)),
        Host::Domain(name) => {
            let name = name.as_ref().trim_end_matches('.');
            name.contains('.') && !has_internal_suffix(name)
        }
    }
}
