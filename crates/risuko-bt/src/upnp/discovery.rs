use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use url::Url;

use super::soap::{http_client, Service};
use super::xml::{elements, unescape};

const SSDP_MCAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
pub(super) const ST_WAN_IP: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";
const ST_WAN_PPP: &str = "urn:schemas-upnp-org:service:WANPPPConnection:1";
const ST_ROOT: &str = "upnp:rootdevice";
const MAX_DESCRIPTION_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone)]
pub(super) struct DiscoverResponse {
    pub(super) location: Url,
    pub(super) received_from: SocketAddrV4,
}

const MAX_DISCOVERED_ENDPOINTS: usize = 8;

pub(super) fn location_belongs_to_responder(location: &Url, responder: Ipv4Addr) -> bool {
    let on_lan = crate::net::is_lan(responder.into()) || crate::net::is_shared_cgnat(responder);
    on_lan && location.scheme() == "http" && location.host() == Some(url::Host::Ipv4(responder))
}

pub(super) fn keeps_response(
    kept_from_gateway: usize,
    kept_others: usize,
    responder: Ipv4Addr,
    gateway: Option<Ipv4Addr>,
) -> bool {
    let kept = if Some(responder) == gateway {
        kept_from_gateway
    } else {
        kept_others
    };
    kept < MAX_DISCOVERED_ENDPOINTS
}

pub(super) async fn ssdp_discover(
    timeout: Duration,
    gateway: Option<Ipv4Addr>,
) -> std::io::Result<Vec<DiscoverResponse>> {
    let sock = bind_ssdp_socket()?;
    let sock = UdpSocket::from_std(sock.into())?;

    for st in [ST_WAN_IP, ST_ROOT] {
        let msg = ssdp_m_search(st);
        let _ = sock.send_to(msg.as_bytes(), SSDP_MCAST).await;
    }

    let mut seen = std::collections::HashSet::<String>::new();
    let mut responses = Vec::new();
    let mut from_gateway = 0usize;
    let mut others = 0usize;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = vec![0u8; 2048];
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            break;
        }
        let remaining = deadline - now;
        match tokio::time::timeout(remaining, sock.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                let SocketAddr::V4(from) = from else { continue };
                let Ok(parsed) = parse_ssdp_response(&buf[..n], from) else {
                    continue;
                };
                let responder = *from.ip();
                if !location_belongs_to_responder(&parsed.location, responder)
                    || !keeps_response(from_gateway, others, responder, gateway)
                {
                    continue;
                }
                if seen.insert(parsed.location.to_string()) {
                    if Some(responder) == gateway {
                        from_gateway += 1;
                    } else {
                        others += 1;
                    }
                    responses.push(parsed);
                    if others >= MAX_DISCOVERED_ENDPOINTS && (from_gateway > 0 || gateway.is_none())
                    {
                        break;
                    }
                }
            }
            Ok(Err(_)) | Err(_) => break,
        }
    }
    responses.sort_by_key(|r| Some(*r.received_from.ip()) != gateway);
    Ok(responses)
}

fn bind_ssdp_socket() -> std::io::Result<Socket> {
    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&SocketAddr::from(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)).into())?;
    sock.set_multicast_ttl_v4(2)?;
    Ok(sock)
}

fn ssdp_m_search(st: &str) -> String {
    format!(
        "M-SEARCH * HTTP/1.1\r\n\
         HOST: 239.255.255.250:1900\r\n\
         MAN: \"ssdp:discover\"\r\n\
         MX: 2\r\n\
         ST: {st}\r\n\
         \r\n"
    )
}

pub(super) fn parse_ssdp_response(
    buf: &[u8],
    from: SocketAddrV4,
) -> std::io::Result<DiscoverResponse> {
    let mut headers = [httparse::EMPTY_HEADER; 24];
    let mut resp = httparse::Response::new(&mut headers);
    resp.parse(buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e}")))?;
    if resp.code != Some(200) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("SSDP status {:?}", resp.code),
        ));
    }
    let mut location: Option<&[u8]> = None;
    for h in resp.headers.iter() {
        if h.name.eq_ignore_ascii_case("location") {
            location = Some(h.value);
        }
    }
    let location = location.ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing LOCATION header")
    })?;
    let s = std::str::from_utf8(location)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "non-utf8 LOCATION"))?;
    let url = Url::parse(s.trim())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{e}")))?;
    Ok(DiscoverResponse {
        location: url,
        received_from: from,
    })
}

pub(super) fn find_wan_service(description: &str, location: &Url) -> Option<Service> {
    [ST_WAN_IP, ST_WAN_PPP].into_iter().find_map(|wanted| {
        elements(description, "service")
            .filter(|service| elements(service, "serviceType").next() == Some(wanted))
            .filter_map(|service| {
                let path = unescape(elements(service, "controlURL").next()?);
                location.join(&path).ok()
            })
            .find(|url| url.scheme() == "http" && url.host() == location.host())
            .map(|control_url| Service {
                control_url,
                service_type: wanted,
            })
    })
}

pub(super) async fn fetch_wan_service(location: &Url) -> std::io::Result<Option<Service>> {
    let description = http_client()
        .map_err(std::io::Error::other)?
        .get(location.clone())
        .send()
        .await
        .map_err(std::io::Error::other)?
        .text_limited(MAX_DESCRIPTION_BYTES)
        .await
        .map_err(std::io::Error::other)?;
    Ok(find_wan_service(&description, location))
}
