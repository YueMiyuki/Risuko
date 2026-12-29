use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub(crate) const V4_LEN: usize = 6;
pub(crate) const V6_LEN: usize = 18;

pub(crate) fn decode(entry: &[u8]) -> Option<SocketAddr> {
    let (ip, port) = entry.split_last_chunk::<2>()?;
    let ip = match ip.len() {
        4 => IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(ip).ok()?)),
        16 => IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(ip).ok()?)),
        _ => return None,
    };
    Some(SocketAddr::new(ip, u16::from_be_bytes(*port)))
}

pub(crate) fn decode_list(list: &[u8], is_ipv6: bool) -> impl Iterator<Item = SocketAddr> + '_ {
    let stride = if is_ipv6 { V6_LEN } else { V4_LEN };
    list.chunks_exact(stride).filter_map(decode)
}

pub(crate) fn encode(addr: SocketAddr) -> Vec<u8> {
    let mut out = match addr {
        SocketAddr::V4(addr) => addr.ip().octets().to_vec(),
        SocketAddr::V6(addr) => addr.ip().octets().to_vec(),
    };
    out.extend_from_slice(&addr.port().to_be_bytes());
    out
}
