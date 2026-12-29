use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::Proxy;
use crate::dial::unbracket;
use crate::error::{Error, Result};
use crate::udp::ProxyDatagramSource;

pub(crate) const CONNECT: u8 = 1;
pub(crate) const UDP_ASSOCIATE: u8 = 3;
// Type, host length, a host of 255 bytes and the port
pub(crate) const MAX_ADDRESS: usize = 1 + 1 + 255 + 2;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Target<'a> {
    Ip(SocketAddr),
    Host(&'a str, u16),
}

impl<'a> Target<'a> {
    pub(crate) fn new(host: &'a str, port: u16) -> Self {
        let host = unbracket(host);
        match host.parse::<IpAddr>() {
            Ok(ip) => Self::Ip(SocketAddr::new(ip, port)),
            Err(_) => Self::Host(host, port),
        }
    }
}

pub(crate) fn write_address(target: Target<'_>, out: &mut [u8; MAX_ADDRESS]) -> Result<usize> {
    let (end, port) = match target {
        Target::Ip(SocketAddr::V4(addr)) => {
            out[0] = 1;
            out[1..5].copy_from_slice(&addr.ip().octets());
            (5, addr.port())
        }
        Target::Ip(SocketAddr::V6(addr)) => {
            out[0] = 4;
            out[1..17].copy_from_slice(&addr.ip().octets());
            (17, addr.port())
        }
        Target::Host(host, port) => {
            let len = u8::try_from(host.len())
                .map_err(|_| Error::ProxyProtocol("SOCKS5 hostname exceeds 255 bytes".into()))?;
            if len == 0 {
                return Err(Error::ProxyProtocol(
                    "empty SOCKS5 destination hostname".into(),
                ));
            }
            out[0] = 3;
            out[1] = len;
            out[2..2 + host.len()].copy_from_slice(host.as_bytes());
            (2 + host.len(), port)
        }
    };
    out[end..end + 2].copy_from_slice(&port.to_be_bytes());
    Ok(end + 2)
}

fn address_length(kind: u8, next: Option<u8>) -> Result<usize> {
    match kind {
        1 => Ok(1 + 4 + 2),
        4 => Ok(1 + 16 + 2),
        3 => next
            .map(|len| 2 + usize::from(len) + 2)
            .ok_or_else(|| Error::ProxyProtocol("missing SOCKS5 hostname length".into())),
        kind => Err(Error::ProxyProtocol(format!(
            "unsupported SOCKS5 address type {kind}"
        ))),
    }
}

// Returns the address at the start of `bytes` and how many bytes it took
pub(crate) fn read_address(bytes: &[u8]) -> Result<(ProxyDatagramSource, usize)> {
    let truncated = || Error::ProxyProtocol("truncated SOCKS5 address".into());
    let kind = *bytes.first().ok_or_else(truncated)?;
    let length = address_length(kind, bytes.get(1).copied())?;
    let address = bytes.get(..length).ok_or_else(truncated)?;
    let (body, port) = address[1..].split_at(length - 3);
    let port = u16::from_be_bytes([port[0], port[1]]);
    let ip = match kind {
        1 => IpAddr::V4(Ipv4Addr::from(
            <[u8; 4]>::try_from(body).map_err(|_| truncated())?,
        )),
        4 => IpAddr::V6(Ipv6Addr::from(
            <[u8; 16]>::try_from(body).map_err(|_| truncated())?,
        )),
        _ => {
            let host = std::str::from_utf8(&body[1..])
                .map_err(|e| Error::ProxyProtocol(format!("invalid SOCKS5 hostname: {e}")))?;
            return Ok((ProxyDatagramSource::Host(host.to_string(), port), length));
        }
    };
    Ok((ProxyDatagramSource::Ip(SocketAddr::new(ip, port)), length))
}

async fn send(stream: &mut TcpStream, bytes: &[u8], step: &str) -> Result<()> {
    stream
        .write_all(bytes)
        .await
        .map_err(|e| Error::ProxyProtocol(format!("SOCKS5 {step}: {e}")))
}

async fn receive(stream: &mut TcpStream, buf: &mut [u8], step: &str) -> Result<()> {
    stream
        .read_exact(buf)
        .await
        .map(drop)
        .map_err(|e| Error::ProxyProtocol(format!("SOCKS5 {step}: {e}")))
}

pub(crate) async fn negotiate(stream: &mut TcpStream, proxy: &Proxy) -> Result<()> {
    let credentials = proxy.credentials();
    let greeting: &[u8] = match credentials {
        Some(_) => &[5, 2, 0, 2],
        None => &[5, 1, 0],
    };
    send(stream, greeting, "greeting").await?;

    let mut selected = [0u8; 2];
    receive(stream, &mut selected, "greeting response").await?;
    if selected[0] != 5 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 version".into()));
    }
    match (selected[1], credentials) {
        (0, _) => Ok(()),
        (2, Some((user, password))) => authenticate(stream, &user, &password).await,
        (2, None) => Err(Error::ProxyAuthentication(
            "proxy requires username/password authentication".into(),
        )),
        (0xff, _) => Err(Error::ProxyAuthentication(
            "proxy offered no supported authentication method".into(),
        )),
        (method, _) => Err(Error::ProxyProtocol(format!(
            "unsupported SOCKS5 authentication method {method}"
        ))),
    }
}

async fn authenticate(stream: &mut TcpStream, user: &str, password: &str) -> Result<()> {
    let mut request = vec![1];
    for (name, field) in [("username", user), ("password", password)] {
        let len = u8::try_from(field.len())
            .map_err(|_| Error::ProxyAuthentication(format!("{name} exceeds 255 bytes")))?;
        request.push(len);
        request.extend_from_slice(field.as_bytes());
    }
    let failed = |e: std::io::Error| Error::ProxyAuthentication(e.to_string());
    stream.write_all(&request).await.map_err(failed)?;
    let mut response = [0u8; 2];
    stream.read_exact(&mut response).await.map_err(failed)?;
    match response[1] {
        0 => Ok(()),
        status => Err(Error::ProxyAuthentication(format!(
            "proxy rejected credentials (status {status})"
        ))),
    }
}

// Sends one command and returns the address the proxy bound for it
pub(crate) async fn request(
    stream: &mut TcpStream,
    command: u8,
    target: Target<'_>,
) -> Result<ProxyDatagramSource> {
    let mut address = [0u8; MAX_ADDRESS];
    let length = write_address(target, &mut address)?;
    let mut message = vec![5, command, 0];
    message.extend_from_slice(&address[..length]);
    send(stream, &message, "request").await?;

    let mut head = [0u8; 3];
    receive(stream, &mut head, "response").await?;
    if head[0] != 5 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 version".into()));
    }
    if head[1] != 0 {
        return Err(reply_error(head[1]));
    }
    if head[2] != 0 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 reserved byte".into()));
    }
    receive(stream, &mut address[..2], "response").await?;
    let length = address_length(address[0], Some(address[1]))?;
    receive(stream, &mut address[2..length], "response").await?;
    Ok(read_address(&address[..length])?.0)
}

fn reply_error(reply: u8) -> Error {
    let description = match reply {
        1 => "general SOCKS server failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown SOCKS5 reply",
    };
    Error::ProxyProtocol(format!("SOCKS5 request failed ({reply}): {description}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_round_trip_and_long_names_are_refused() {
        let longest = "a".repeat(255);
        let mut out = [0u8; MAX_ADDRESS];
        for (target, expected) in [
            (
                Target::new("[::1]", 80),
                ProxyDatagramSource::Ip("[::1]:80".parse().unwrap()),
            ),
            (
                Target::new("10.0.0.1", 81),
                ProxyDatagramSource::Ip("10.0.0.1:81".parse().unwrap()),
            ),
            (
                Target::new(&longest, 82),
                ProxyDatagramSource::Host(longest.clone(), 82),
            ),
        ] {
            let length = write_address(target, &mut out).unwrap();
            assert_eq!(read_address(&out[..length]).unwrap(), (expected, length));
            assert!(read_address(&out[..length - 1]).is_err());
        }
        assert!(write_address(Target::Host("", 1), &mut out).is_err());
        assert!(write_address(Target::Host(&"a".repeat(256), 1), &mut out).is_err());
    }
}
