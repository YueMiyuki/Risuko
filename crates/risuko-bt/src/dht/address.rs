use std::net::{IpAddr, SocketAddr};

pub(super) fn valid_routing_addr(addr: SocketAddr) -> bool {
    addr.port() != 0
        && !addr.ip().is_unspecified()
        && !addr.ip().is_multicast()
        && !matches!(addr, SocketAddr::V4(v4) if v4.ip().is_broadcast())
        && !matches!(addr, SocketAddr::V6(v6) if v6.ip().to_ipv4_mapped().is_some())
}

pub(crate) fn public_dht_endpoint(addr: SocketAddr) -> bool {
    valid_routing_addr(addr) && public_ip(addr.ip())
}

pub(crate) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => risuko_util::is_public_ipv4(ip),
        IpAddr::V6(ip) => {
            if ip.to_ipv4().is_some() {
                return false;
            }
            let segments = ip.segments();
            let documentation =
                segments[0] == 0x2001 && (segments[1] == 0x0db8 || segments[1] == 0x0002);
            let orchid = segments[0] == 0x2001
                && ((segments[1] & 0xfff0) == 0x0010 || (segments[1] & 0xfff0) == 0x0020);
            let discard_only =
                segments[0] == 0x0100 && segments[1..4].iter().all(|segment| *segment == 0);
            !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_loopback()
                && !ip.is_unicast_link_local()
                && !ip.is_unique_local()
                && !documentation
                && !orchid
                && !discard_only
        }
    }
}
