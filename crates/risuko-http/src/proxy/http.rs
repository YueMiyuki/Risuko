use std::net::Ipv6Addr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::Proxy;
use crate::error::{Error, Result};
use crate::io::{BoxedIo, PrefixedIo};

const MAX_RESPONSE_HEAD: usize = 16 * 1024;

pub(crate) async fn connect(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    proxy: &Proxy,
) -> Result<BoxedIo> {
    let authority = if host.parse::<Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy.http_basic_authorization() {
        request.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(|e| Error::ProxyProtocol(format!("CONNECT write: {e}")))?;

    let mut head = Vec::with_capacity(1024);
    let end = loop {
        let n = stream
            .read_buf(&mut head)
            .await
            .map_err(|e| Error::ProxyProtocol(format!("CONNECT read: {e}")))?;
        if n == 0 {
            return Err(Error::ProxyProtocol("proxy closed during CONNECT".into()));
        }
        if let Some(at) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
        if head.len() > MAX_RESPONSE_HEAD {
            return Err(Error::ProxyProtocol("CONNECT response too large".into()));
        }
    };
    let leftover = head.split_off(end);
    check_status(&head)?;
    Ok(BoxedIo::new(PrefixedIo::new(leftover, stream)))
}

fn check_status(head: &[u8]) -> Result<()> {
    let head = std::str::from_utf8(head)
        .map_err(|e| Error::ProxyProtocol(format!("invalid CONNECT response: {e}")))?;
    let line = head.lines().next().unwrap_or_default();
    let mut parts = line.split_whitespace();
    let is_http = parts.next().is_some_and(|v| v.starts_with("HTTP/"));
    match parts.next().and_then(|code| code.parse::<u16>().ok()) {
        Some(200..=299) if is_http => Ok(()),
        Some(407) if is_http => Err(Error::ProxyAuthentication(
            "HTTP proxy rejected CONNECT credentials (status 407)".into(),
        )),
        Some(_) if is_http => Err(Error::ProxyProtocol(format!("CONNECT failed: {line}"))),
        _ => Err(Error::ProxyProtocol(format!(
            "invalid CONNECT status line: {line}"
        ))),
    }
}
