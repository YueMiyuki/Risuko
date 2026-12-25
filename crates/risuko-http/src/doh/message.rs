use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use super::MAX_TTL;
use crate::error::{Error, Result};

pub(super) const TYPE_A: u16 = 1;
pub(super) const TYPE_AAAA: u16 = 28;
const CLASS_IN: u16 = 1;

pub(super) fn encode_query(id: u16, host: &str, qtype: u16) -> Result<Vec<u8>> {
    let mut buf = Vec::with_capacity(host.len() + 32);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(&0x0100u16.to_be_bytes());
    buf.extend_from_slice(&1u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());
    buf.extend_from_slice(&0u16.to_be_bytes());

    for label in host.trim_end_matches('.').split('.') {
        if label.is_empty() {
            return Err(Error::Url(format!("invalid hostname for DoH: {host}")));
        }
        if label.len() > 63 {
            return Err(Error::Url(format!("DNS label too long in {host}")));
        }
        buf.push(label.len() as u8);
        buf.extend_from_slice(label.as_bytes());
    }
    buf.push(0);

    buf.extend_from_slice(&qtype.to_be_bytes());
    buf.extend_from_slice(&CLASS_IN.to_be_bytes());
    Ok(buf)
}

pub(super) fn parse_response(buf: &[u8], want_type: u16) -> Result<(Vec<IpAddr>, Duration)> {
    if buf.len() < 12 {
        return Err(Error::Decode("DNS response too short".into()));
    }
    let flags = u16::from_be_bytes([buf[2], buf[3]]);
    let rcode = flags & 0x000F;
    if rcode == 3 {
        return Err(Error::NoRecords);
    }
    if rcode != 0 {
        return Err(Error::Decode(format!("DNS rcode {rcode}")));
    }
    let qdcount = u16::from_be_bytes([buf[4], buf[5]]);
    let ancount = u16::from_be_bytes([buf[6], buf[7]]);

    let mut pos = 12usize;

    for _ in 0..qdcount {
        pos = skip_name(buf, pos)?;
        pos = pos
            .checked_add(4)
            .filter(|&p| p <= buf.len())
            .ok_or_else(|| Error::Decode("truncated question".into()))?;
    }

    let mut addrs = Vec::new();
    let mut min_ttl = MAX_TTL;

    for _ in 0..ancount {
        pos = skip_name(buf, pos)?;
        if pos + 10 > buf.len() {
            return Err(Error::Decode("truncated answer header".into()));
        }
        let rtype = u16::from_be_bytes([buf[pos], buf[pos + 1]]);
        let ttl = u32::from_be_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]);
        let rdlength = u16::from_be_bytes([buf[pos + 8], buf[pos + 9]]) as usize;
        pos += 10;
        if pos + rdlength > buf.len() {
            return Err(Error::Decode("truncated rdata".into()));
        }
        let rdata = &buf[pos..pos + rdlength];
        let truncated = || Error::Decode("truncated rdata".into());

        if rtype == want_type {
            match (want_type, rdlength) {
                (TYPE_A, 4) => {
                    let octets: [u8; 4] = rdata.try_into().map_err(|_| truncated())?;
                    addrs.push(IpAddr::V4(Ipv4Addr::from(octets)));
                    min_ttl = min_ttl.min(Duration::from_secs(ttl.into()));
                }
                (TYPE_AAAA, 16) => {
                    let octets: [u8; 16] = rdata.try_into().map_err(|_| truncated())?;
                    addrs.push(IpAddr::V6(Ipv6Addr::from(octets)));
                    min_ttl = min_ttl.min(Duration::from_secs(ttl.into()));
                }
                _ => {}
            }
        }
        pos += rdlength;
    }

    Ok((addrs, min_ttl))
}

fn skip_name(buf: &[u8], mut pos: usize) -> Result<usize> {
    loop {
        let len = *buf
            .get(pos)
            .ok_or_else(|| Error::Decode("name past end".into()))?;
        match len & 0xC0 {
            0x00 => {
                if len == 0 {
                    return Ok(pos + 1);
                }
                pos = pos
                    .checked_add(1 + len as usize)
                    .filter(|&p| p <= buf.len())
                    .ok_or_else(|| Error::Decode("label past end".into()))?;
            }
            0xC0 => {
                if pos + 2 > buf.len() {
                    return Err(Error::Decode("truncated pointer".into()));
                }
                return Ok(pos + 2);
            }
            _ => return Err(Error::Decode("invalid label length".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_query_basic() {
        let q = encode_query(0x1234, "example.com", TYPE_A).unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]);
        assert_eq!(&q[2..4], &[0x01, 0x00]);
        assert_eq!(&q[4..6], &[0x00, 0x01]);
        assert_eq!(q[12], 7);
        assert_eq!(&q[13..20], b"example");
        assert_eq!(q[20], 3);
        assert_eq!(&q[21..24], b"com");
        assert_eq!(q[24], 0);
        assert_eq!(&q[25..27], &[0x00, 0x01]);
        assert_eq!(&q[27..29], &[0x00, 0x01]);
    }

    #[test]
    fn encode_query_rejects_empty_label() {
        assert!(encode_query(1, "a..b", TYPE_A).is_err());
    }

    #[test]
    fn encode_query_trailing_dot_ok() {
        let a = encode_query(1, "example.com", TYPE_A).unwrap();
        let b = encode_query(1, "example.com.", TYPE_A).unwrap();
        assert_eq!(a, b);
    }

    fn build_a_response(host: &str, ips: &[(Ipv4Addr, u32)]) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(&0x1234u16.to_be_bytes());
        buf.extend_from_slice(&0x8180u16.to_be_bytes());
        buf.extend_from_slice(&1u16.to_be_bytes());
        buf.extend_from_slice(&(ips.len() as u16).to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        buf.extend_from_slice(&0u16.to_be_bytes());
        for label in host.split('.') {
            buf.push(label.len() as u8);
            buf.extend_from_slice(label.as_bytes());
        }
        buf.push(0);
        buf.extend_from_slice(&TYPE_A.to_be_bytes());
        buf.extend_from_slice(&CLASS_IN.to_be_bytes());
        for (ip, ttl) in ips {
            buf.extend_from_slice(&0xC00Cu16.to_be_bytes());
            buf.extend_from_slice(&TYPE_A.to_be_bytes());
            buf.extend_from_slice(&CLASS_IN.to_be_bytes());
            buf.extend_from_slice(&ttl.to_be_bytes());
            buf.extend_from_slice(&4u16.to_be_bytes());
            buf.extend_from_slice(&ip.octets());
        }
        buf
    }

    #[test]
    fn parse_response_single_a() {
        let resp = build_a_response("example.com", &[(Ipv4Addr::new(93, 184, 216, 34), 300)]);
        let (addrs, ttl) = parse_response(&resp, TYPE_A).unwrap();
        assert_eq!(addrs, vec![IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34))]);
        assert_eq!(ttl, Duration::from_secs(300));
    }

    #[test]
    fn parse_response_multiple_a_min_ttl() {
        let resp = build_a_response(
            "example.com",
            &[
                (Ipv4Addr::new(1, 1, 1, 1), 600),
                (Ipv4Addr::new(2, 2, 2, 2), 120),
            ],
        );
        let (addrs, ttl) = parse_response(&resp, TYPE_A).unwrap();
        assert_eq!(addrs.len(), 2);
        assert_eq!(ttl, Duration::from_secs(120));
    }

    #[test]
    fn parse_response_filters_other_family() {
        let resp = build_a_response("example.com", &[(Ipv4Addr::new(1, 1, 1, 1), 300)]);
        let (addrs, _) = parse_response(&resp, TYPE_AAAA).unwrap();
        assert!(addrs.is_empty());
    }

    #[test]
    fn parse_response_rejects_servfail() {
        let mut resp = build_a_response("example.com", &[]);
        resp[3] |= 0x02;
        assert!(parse_response(&resp, TYPE_A).is_err());
    }

    #[test]
    fn parse_response_maps_nxdomain_to_no_records() {
        let mut resp = build_a_response("example.com", &[]);
        resp[3] |= 0x03;
        assert!(matches!(
            parse_response(&resp, TYPE_A),
            Err(Error::NoRecords)
        ));
    }

    #[test]
    fn parse_response_too_short() {
        assert!(parse_response(&[0u8; 4], TYPE_A).is_err());
    }
}
