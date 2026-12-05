use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use network_interface::{NetworkInterface, NetworkInterfaceConfig};
use parking_lot::Mutex;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use url::Url;

use super::external_ip::{ExternalIp, Route, Source};

const SSDP_MCAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(239, 255, 255, 250), 1900);
const ST_WAN_IP: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";
const ST_WAN_PPP: &str = "urn:schemas-upnp-org:service:WANPPPConnection:1";
const ST_ROOT: &str = "upnp:rootdevice";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapProto {
    Tcp,
    Udp,
}

impl MapProto {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MapProto::Tcp => "TCP",
            MapProto::Udp => "UDP",
        }
    }
}

const DISCOVER_INTERVAL: Duration = Duration::from_secs(60);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(3);
const MAPPING_DESCRIPTION: &str = "risuko";
const RETIRE_WAIT: Duration = Duration::from_secs(10);

pub struct ForwarderHandle<M> {
    shutdown: Option<mpsc::Sender<()>>,
    join: Option<JoinHandle<()>>,
    active: Arc<Mutex<Vec<M>>>,
    attempts: Arc<AtomicUsize>,
}

impl<M> ForwarderHandle<M> {
    pub(crate) fn spawn<F>(
        active: Arc<Mutex<Vec<M>>>,
        after: Option<JoinHandle<()>>,
        run: impl FnOnce(Arc<AtomicUsize>, mpsc::Receiver<()>) -> F + Send + 'static,
    ) -> Self
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let (shutdown, mut shutdown_rx) = mpsc::channel(1);
        let attempts = Arc::new(AtomicUsize::new(0));
        let task_attempts = attempts.clone();
        let join = tokio::spawn(async move {
            if let Some(previous) = after {
                let _ = tokio::time::timeout(RETIRE_WAIT, previous).await;
            }
            if shutdown_rx.try_recv().is_err() {
                run(task_attempts, shutdown_rx).await;
            }
        });
        Self {
            shutdown: Some(shutdown),
            join: Some(join),
            active,
            attempts,
        }
    }

    pub fn mapping_count(&self) -> usize {
        self.active.lock().len()
    }

    pub fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }

    pub(crate) fn retire(mut self) -> Option<JoinHandle<()>> {
        self.stop()
    }

    fn stop(&mut self) -> Option<JoinHandle<()>> {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.try_send(());
        }
        self.join.take()
    }
}

impl<M> Drop for ForwarderHandle<M> {
    fn drop(&mut self) {
        if let Some(h) = self.stop() {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
            });
        }
    }
}

pub(crate) type UpnpHandle = ForwarderHandle<ActiveMapping>;

pub(crate) fn spawn(
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    after: Option<JoinHandle<()>>,
) -> UpnpHandle {
    let active = Arc::new(Mutex::new(Vec::new()));
    let task_active = active.clone();
    ForwarderHandle::spawn(active, after, move |attempts, shutdown| {
        run_forever(ports, lease, task_active, attempts, shutdown)
    })
}

#[derive(Debug, Clone)]
pub(crate) struct ActiveMapping {
    control_url: Url,
    service_type: String,
    port: u16,
    proto: MapProto,
    internal_ip: Ipv4Addr,
}

async fn run_forever(
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    active: Arc<Mutex<Vec<ActiveMapping>>>,
    attempts: Arc<AtomicUsize>,
    mut shutdown: mpsc::Receiver<()>,
) {
    let renewal = lease
        .checked_div(2)
        .unwrap_or(DISCOVER_INTERVAL)
        .max(Duration::from_secs(30));
    let mut failures = 0u32;
    let mut delay = Duration::ZERO;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(delay) => {
                match discover_and_map(&ports, lease, &active).await {
                    Ok(mapped) if mapped > 0 => failures = 0,
                    Ok(_) => failures = failures.saturating_add(1),
                    Err(e) => {
                        tracing::debug!("upnp discover/map pass failed: {e}");
                        failures = failures.saturating_add(1);
                    }
                }
                attempts.fetch_add(1, Ordering::Relaxed);
                delay = next_pass_delay(failures, renewal);
            }
            _ = shutdown.recv() => {
                break;
            }
        }
    }
    let snapshot: Vec<ActiveMapping> = active.lock().drain(..).collect();
    for m in snapshot {
        let _ = tokio::time::timeout(Duration::from_millis(500), release_mapping(&m)).await;
    }
}

async fn release_mapping(m: &ActiveMapping) {
    match get_specific_port_mapping(&m.control_url, &m.service_type, m.port, m.proto).await {
        Ok(Some(owner)) if owner == m.internal_ip => {
            let _ = delete_port_mapping(&m.control_url, &m.service_type, m.port, m.proto).await;
        }
        _ => {}
    }
}

pub(crate) fn next_pass_delay(failures: u32, renewal: Duration) -> Duration {
    match failures {
        0 => renewal,
        1 => DISCOVER_INTERVAL,
        2 => Duration::from_secs(300),
        _ => Duration::from_secs(1800),
    }
}

async fn discover_and_map(
    ports: &[(u16, MapProto)],
    lease: Duration,
    active: &Arc<Mutex<Vec<ActiveMapping>>>,
) -> std::io::Result<usize> {
    let mut mapped = 0usize;
    let default_gateway = tokio::task::spawn_blocking(crate::natpmp::default_gateway_ipv4)
        .await
        .ok()
        .flatten();
    let endpoints = ssdp_discover(DISCOVER_TIMEOUT, default_gateway).await?;
    if endpoints.is_empty() {
        return Ok(0);
    }
    let mut ifaces: Option<Vec<NetworkInterface>> = None;
    for ep in endpoints {
        let root = match fetch_root_desc(&ep.location).await {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!("upnp fetch_root_desc {}: {e}", ep.location);
                continue;
            }
        };
        let Some((control_url, service_type)) = find_wan_service(&root, &ep.location) else {
            continue;
        };
        let gateway = *ep.received_from.ip();
        let Some(local_ip) = route_local_ipv4(gateway).or_else(|| {
            let list = ifaces.get_or_insert_with(|| NetworkInterface::show().unwrap_or_default());
            pick_local_ipv4(list, gateway)
        }) else {
            continue;
        };
        let external_ip = get_external_ip(&control_url, &service_type).await.ok();
        if let Some(reported) = external_ip {
            if votes_as_gateway(gateway, default_gateway) {
                report_external_address(ExternalIp::shared(), gateway, reported);
            }
        }
        for &(port, proto) in ports {
            match add_port_mapping_compat(
                &control_url,
                &service_type,
                &local_ip,
                port,
                proto,
                lease,
                MAPPING_DESCRIPTION,
            )
            .await
            {
                Ok(()) => {
                    mapped += 1;
                    tracing::info!(
                        "upnp mapped {} {} via {} (external {:?})",
                        proto.as_str(),
                        port,
                        control_url,
                        external_ip
                    );
                    let mut g = active.lock();
                    let key = (control_url.clone(), port, proto);
                    g.retain(|m| (m.control_url.clone(), m.port, m.proto) != key);
                    g.push(ActiveMapping {
                        control_url: control_url.clone(),
                        service_type: service_type.clone(),
                        port,
                        proto,
                        internal_ip: local_ip,
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        "upnp AddPortMapping {} {} failed via {}: {e}",
                        proto.as_str(),
                        port,
                        control_url
                    );
                }
            }
        }
    }
    Ok(mapped)
}

pub(crate) fn report_external_address(
    external: &ExternalIp,
    gateway: Ipv4Addr,
    reported: Ipv4Addr,
) {
    external.vote(
        IpAddr::V4(reported),
        Source::Gateway,
        IpAddr::V4(gateway),
        Route::Direct,
    );
}

#[derive(Debug, Clone)]
struct DiscoverResponse {
    location: Url,
    received_from: SocketAddrV4,
}

const MAX_DISCOVERED_ENDPOINTS: usize = 8;

fn location_belongs_to_responder(location: &Url, responder: Ipv4Addr) -> bool {
    let on_lan = crate::net::is_lan(responder.into()) || crate::net::is_shared_cgnat(responder);
    on_lan && location.scheme() == "http" && location.host() == Some(url::Host::Ipv4(responder))
}

fn keeps_response(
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

fn votes_as_gateway(responder: Ipv4Addr, gateway: Option<Ipv4Addr>) -> bool {
    gateway == Some(responder)
}

async fn ssdp_discover(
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

fn parse_ssdp_response(buf: &[u8], from: SocketAddrV4) -> std::io::Result<DiscoverResponse> {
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

#[derive(Debug, Default)]
struct RootDesc {
    services: Vec<ServiceXml>,
}

#[derive(Debug, Default)]
struct ServiceXml {
    service_type: String,
    control_url: String,
}

fn xml_unescape(raw: &str) -> String {
    if !raw.contains('&') {
        return raw.to_string();
    }
    raw.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_local_name(tag: &str) -> &str {
    tag.rsplit_once(':').map_or(tag, |(_, name)| name)
}

fn find_xml_element_text(xml: &str, target: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            break;
        };
        let header = rest[..close].trim();
        rest = &rest[close + 1..];
        if header.starts_with('/') || header.starts_with('!') || header.starts_with('?') {
            continue;
        }
        let self_closing = header.ends_with('/');
        let name = header
            .trim_end_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        if xml_local_name(name) != target {
            continue;
        }
        if self_closing {
            return Some(String::new());
        }
        let mut scan = rest;
        while let Some(end_open) = scan.find("</") {
            let after = &scan[end_open + 2..];
            let Some(end_close) = after.find('>') else {
                break;
            };
            let end_name = after[..end_close].trim();
            if xml_local_name(end_name) == target {
                let len = scan.as_ptr() as usize - rest.as_ptr() as usize + end_open;
                return Some(xml_unescape(rest[..len].trim()));
            }
            scan = &after[end_close + 1..];
        }
    }
    None
}

fn parse_root_desc(xml: &str) -> std::io::Result<RootDesc> {
    if !xml.contains('<') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid UPnP root description XML",
        ));
    }
    let mut services = Vec::new();
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find('>') else {
            break;
        };
        let header = rest[..close].trim();
        rest = &rest[close + 1..];
        if header.starts_with('/') || header.starts_with('!') || header.starts_with('?') {
            continue;
        }
        if header.ends_with('/') {
            continue;
        }
        let name = header.split_whitespace().next().unwrap_or("");
        if xml_local_name(name) != "service" {
            continue;
        }
        let mut scan = rest;
        while let Some(end_open) = scan.find("</") {
            let after = &scan[end_open + 2..];
            let Some(end_close) = after.find('>') else {
                break;
            };
            let end_name = after[..end_close].trim();
            if xml_local_name(end_name) == "service" {
                let len = scan.as_ptr() as usize - rest.as_ptr() as usize + end_open;
                let inner = &rest[..len];
                services.push(ServiceXml {
                    service_type: find_xml_element_text(inner, "serviceType").unwrap_or_default(),
                    control_url: find_xml_element_text(inner, "controlURL").unwrap_or_default(),
                });
                rest = &after[end_close + 1..];
                break;
            }
            scan = &after[end_close + 1..];
        }
    }
    Ok(RootDesc { services })
}

fn upnp_http_client() -> std::io::Result<&'static risuko_http::Client> {
    static CLIENT: std::sync::OnceLock<risuko_http::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let client = risuko_http::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(risuko_http::Policy::limited(0))
        .build()
        .map_err(io_other)?;
    let _ = CLIENT.set(client);
    Ok(CLIENT.get().expect("client just initialized"))
}

async fn fetch_root_desc(location: &Url) -> std::io::Result<RootDesc> {
    let body = upnp_http_client()?
        .get(location.clone())
        .send()
        .await
        .map_err(io_other)?
        .text_limited(1024 * 1024)
        .await
        .map_err(io_other)?;
    parse_root_desc(&body)
}

fn find_wan_service(root: &RootDesc, base: &Url) -> Option<(Url, String)> {
    for target in [ST_WAN_IP, ST_WAN_PPP] {
        for s in &root.services {
            if s.service_type == target {
                if let Ok(url) = base.join(&s.control_url) {
                    if url.scheme() == "http" && url.host() == base.host() {
                        return Some((url, s.service_type.clone()));
                    }
                }
            }
        }
    }
    None
}

fn route_local_ipv4(gateway: Ipv4Addr) -> Option<Ipv4Addr> {
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((gateway, 1900)).ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}

fn pick_local_ipv4(ifaces: &[NetworkInterface], gateway: Ipv4Addr) -> Option<Ipv4Addr> {
    let gw_bits = u32::from_be_bytes(gateway.octets());
    let mut fallback: Option<Ipv4Addr> = None;
    for nic in ifaces {
        for addr in &nic.addr {
            if let std::net::IpAddr::V4(ip) = addr.ip() {
                if ip.is_loopback() {
                    continue;
                }
                let ip_bits = u32::from_be_bytes(ip.octets());
                let mask = match addr.netmask() {
                    Some(std::net::IpAddr::V4(mask)) if !mask.is_unspecified() => {
                        u32::from_be_bytes(mask.octets())
                    }
                    _ => 0xffff_ff00,
                };
                if (ip_bits & mask) == (gw_bits & mask) {
                    return Some(ip);
                }
                fallback.get_or_insert(ip);
            }
        }
    }
    fallback
}

fn soap_fault_code(err: &std::io::Error) -> Option<u32> {
    extract_tag(&err.to_string(), "errorCode")?
        .trim()
        .parse()
        .ok()
}

async fn add_port_mapping_compat(
    control_url: &Url,
    service_type: &str,
    internal_ip: &Ipv4Addr,
    port: u16,
    proto: MapProto,
    lease: Duration,
    description: &str,
) -> std::io::Result<()> {
    let add = |lease| {
        add_port_mapping(
            control_url,
            service_type,
            internal_ip,
            port,
            proto,
            lease,
            description,
        )
    };
    let err = match add(lease).await {
        Ok(()) => return Ok(()),
        Err(e) => e,
    };
    match soap_fault_code(&err) {
        Some(725) if !lease.is_zero() => add(Duration::ZERO).await,
        Some(718) => {
            match get_specific_port_mapping(control_url, service_type, port, proto).await {
                Ok(Some(owner)) if owner == *internal_ip => {
                    let _ = delete_port_mapping(control_url, service_type, port, proto).await;
                    add(lease).await
                }
                Ok(Some(owner)) => {
                    tracing::warn!(
                        "upnp {} {} is already mapped to {owner} on the router, leaving it alone",
                        proto.as_str(),
                        port
                    );
                    Err(std::io::Error::other(format!(
                        "external port {port} is mapped to another host ({owner})"
                    )))
                }
                _ => Err(err),
            }
        }
        _ => Err(err),
    }
}

async fn add_port_mapping(
    control_url: &Url,
    service_type: &str,
    internal_ip: &Ipv4Addr,
    port: u16,
    proto: MapProto,
    lease: Duration,
    description: &str,
) -> std::io::Result<()> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>\
         <u:AddPortMapping xmlns:u=\"{svc}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{port}</NewExternalPort>\
         <NewProtocol>{proto}</NewProtocol>\
         <NewInternalPort>{port}</NewInternalPort>\
         <NewInternalClient>{internal_ip}</NewInternalClient>\
         <NewEnabled>1</NewEnabled>\
         <NewPortMappingDescription>{desc}</NewPortMappingDescription>\
         <NewLeaseDuration>{lease}</NewLeaseDuration>\
         </u:AddPortMapping>\
         </s:Body>\
         </s:Envelope>",
        svc = service_type,
        proto = proto.as_str(),
        lease = lease.as_secs(),
        desc = xml_escape(description),
    );
    soap_call(control_url, service_type, "AddPortMapping", body).await?;
    Ok(())
}

async fn delete_port_mapping(
    control_url: &Url,
    service_type: &str,
    port: u16,
    proto: MapProto,
) -> std::io::Result<()> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>\
         <u:DeletePortMapping xmlns:u=\"{svc}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{port}</NewExternalPort>\
         <NewProtocol>{proto}</NewProtocol>\
         </u:DeletePortMapping>\
         </s:Body>\
         </s:Envelope>",
        svc = service_type,
        proto = proto.as_str(),
    );
    soap_call(control_url, service_type, "DeletePortMapping", body).await?;
    Ok(())
}

async fn get_specific_port_mapping(
    control_url: &Url,
    service_type: &str,
    port: u16,
    proto: MapProto,
) -> std::io::Result<Option<Ipv4Addr>> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>\
         <u:GetSpecificPortMappingEntry xmlns:u=\"{svc}\">\
         <NewRemoteHost></NewRemoteHost>\
         <NewExternalPort>{port}</NewExternalPort>\
         <NewProtocol>{proto}</NewProtocol>\
         </u:GetSpecificPortMappingEntry>\
         </s:Body>\
         </s:Envelope>",
        svc = service_type,
        proto = proto.as_str(),
    );
    let text = match soap_call(
        control_url,
        service_type,
        "GetSpecificPortMappingEntry",
        body,
    )
    .await
    {
        Ok(t) => t,
        Err(e) if soap_fault_code(&e) == Some(714) => return Ok(None),
        Err(e) => return Err(e),
    };
    let ip = extract_tag(&text, "NewInternalClient").ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidData, "missing NewInternalClient")
    })?;
    ip.parse::<Ipv4Addr>().map(Some).map_err(io_other)
}

async fn get_external_ip(control_url: &Url, service_type: &str) -> std::io::Result<Ipv4Addr> {
    let body = format!(
        "<?xml version=\"1.0\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
         s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body>\
         <u:GetExternalIPAddress xmlns:u=\"{svc}\"/>\
         </s:Body>\
         </s:Envelope>",
        svc = service_type,
    );
    let text = soap_call(control_url, service_type, "GetExternalIPAddress", body).await?;
    let ip = extract_tag(&text, "NewExternalIPAddress").ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "missing NewExternalIPAddress",
        )
    })?;
    ip.parse::<Ipv4Addr>().map_err(io_other)
}

async fn soap_call(
    control_url: &Url,
    service_type: &str,
    action: &str,
    body: String,
) -> std::io::Result<String> {
    let resp = upnp_http_client()?
        .post(control_url.clone())
        .header("Content-Type", "text/xml; charset=\"utf-8\"")
        .header("SOAPAction", format!("\"{service_type}#{action}\""))
        .body(body)
        .send()
        .await
        .map_err(io_other)?;
    let status = resp.status();
    let text = resp.text_limited(1024 * 1024).await.map_err(io_other)?;
    if !status.is_success() {
        return Err(std::io::Error::other(format!(
            "SOAP {action} HTTP {status}: {text}"
        )));
    }
    Ok(text)
}

fn extract_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let s = xml.find(&open)? + open.len();
    let e = xml[s..].find(&close)? + s;
    Some(xml[s..e].trim())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn io_other<E: std::fmt::Display>(e: E) -> std::io::Error {
    std::io::Error::other(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_gateway_report_elects_the_external_address() {
        let external = ExternalIp::new();
        let gateway = Ipv4Addr::new(192, 168, 1, 1);
        report_external_address(&external, gateway, Ipv4Addr::new(100, 72, 3, 4));
        report_external_address(&external, gateway, Ipv4Addr::new(10, 0, 0, 2));
        report_external_address(&external, gateway, Ipv4Addr::UNSPECIFIED);
        assert_eq!(external.addresses(), Default::default());
        report_external_address(&external, gateway, Ipv4Addr::new(93, 184, 216, 34));
        assert_eq!(
            external.external_v4(),
            Some(Ipv4Addr::new(93, 184, 216, 34))
        );
        report_external_address(&external, gateway, Ipv4Addr::new(100, 72, 3, 4));
        assert_eq!(
            external.external_v4(),
            Some(Ipv4Addr::new(93, 184, 216, 34))
        );
    }

    #[test]
    fn pass_delay_backs_off_without_a_gateway() {
        let renewal = Duration::from_secs(150);
        assert_eq!(next_pass_delay(0, renewal), renewal);
        assert_eq!(next_pass_delay(1, renewal), DISCOVER_INTERVAL);
        assert_eq!(next_pass_delay(2, renewal), Duration::from_secs(300));
        assert_eq!(next_pass_delay(9, renewal), Duration::from_secs(1800));
    }

    #[test]
    fn soap_fault_code_is_extracted() {
        let e = std::io::Error::other(
            "SOAP AddPortMapping HTTP 500: <UPnPError><errorCode>725</errorCode></UPnPError>",
        );
        assert_eq!(soap_fault_code(&e), Some(725));
        assert_eq!(soap_fault_code(&std::io::Error::other("timeout")), None);
    }

    #[test]
    fn parse_ssdp_ok() {
        let buf = b"HTTP/1.1 200 OK\r\n\
                    CACHE-CONTROL: max-age=1800\r\n\
                    LOCATION: http://192.168.1.1:5000/rootDesc.xml\r\n\
                    SERVER: test/1.0\r\n\
                    ST: urn:schemas-upnp-org:device:InternetGatewayDevice:1\r\n\
                    \r\n";
        let r = parse_ssdp_response(buf, SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 1), 1900))
            .unwrap();
        assert_eq!(r.location.as_str(), "http://192.168.1.1:5000/rootDesc.xml");
    }

    #[test]
    fn parse_rootdesc_finds_service() {
        let xml = r#"<?xml version="1.0"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
    <deviceType>urn:schemas-upnp-org:device:InternetGatewayDevice:1</deviceType>
    <deviceList>
      <device>
        <deviceType>urn:schemas-upnp-org:device:WANDevice:1</deviceType>
        <deviceList>
          <device>
            <deviceType>urn:schemas-upnp-org:device:WANConnectionDevice:1</deviceType>
            <serviceList>
              <service>
                <serviceType>urn:schemas-upnp-org:service:WANIPConnection:1</serviceType>
                <controlURL>/ctl/IPConn</controlURL>
              </service>
            </serviceList>
          </device>
        </deviceList>
      </device>
    </deviceList>
  </device>
</root>"#;
        let root = parse_root_desc(xml).unwrap();
        let base = Url::parse("http://192.168.1.1:5000/rootDesc.xml").unwrap();
        let ctrl = find_wan_service(&root, &base).unwrap();
        assert_eq!(ctrl.0.as_str(), "http://192.168.1.1:5000/ctl/IPConn");
        assert_eq!(ctrl.1, ST_WAN_IP);

        let elsewhere = xml.replace("/ctl/IPConn", "http://10.0.0.5:8080/ctl");
        let root = parse_root_desc(&elsewhere).unwrap();
        assert!(find_wan_service(&root, &base).is_none());
    }

    #[test]
    fn discovery_only_trusts_locations_on_the_lan_responder() {
        let router = Ipv4Addr::new(192, 168, 1, 1);
        let at = |location: &str, responder| {
            location_belongs_to_responder(&Url::parse(location).unwrap(), responder)
        };
        assert!(at("http://192.168.1.1:5000/rootDesc.xml", router));
        assert!(!at("http://127.0.0.1:8080/x", router));
        assert!(!at("http://192.168.1.2:5000/rootDesc.xml", router));
        assert!(!at("https://192.168.1.1/rootDesc.xml", router));
        assert!(!at("http://router.lan/rootDesc.xml", router));
        assert!(!at(
            "http://8.8.8.8/rootDesc.xml",
            Ipv4Addr::new(8, 8, 8, 8)
        ));
    }

    #[test]
    fn the_default_gateway_has_its_own_cap_and_only_it_votes() {
        let router = Ipv4Addr::new(192, 168, 1, 1);
        let other = Ipv4Addr::new(192, 168, 1, 77);
        assert!(keeps_response(0, 8, router, Some(router)));
        assert!(keeps_response(7, 8, router, Some(router)));
        assert!(!keeps_response(8, 0, router, Some(router)));
        assert!(!keeps_response(0, 8, other, Some(router)));
        assert!(keeps_response(8, 7, other, Some(router)));
        assert!(!keeps_response(0, 8, other, None));
        assert!(votes_as_gateway(router, Some(router)));
        assert!(!votes_as_gateway(other, Some(router)));
        assert!(!votes_as_gateway(other, None));
        assert!(!votes_as_gateway(router, None));
    }

    #[test]
    fn extract_tag_works() {
        let xml = "<foo>bar</foo><NewExternalIPAddress>203.0.113.7</NewExternalIPAddress>";
        assert_eq!(
            extract_tag(xml, "NewExternalIPAddress"),
            Some("203.0.113.7")
        );
    }

    #[test]
    fn xml_escape_ok() {
        assert_eq!(xml_escape("a<b&c>d"), "a&lt;b&amp;c&gt;d");
    }

    struct FakeIgd {
        url: Url,
        owner: Arc<Mutex<Option<(Ipv4Addr, u16)>>>,
        calls: Arc<Mutex<Vec<String>>>,
    }

    async fn fake_igd(initial: Option<(Ipv4Addr, u16)>) -> FakeIgd {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/ctl", listener.local_addr().unwrap())).unwrap();
        let owner = Arc::new(Mutex::new(initial));
        let calls = Arc::new(Mutex::new(Vec::<String>::new()));
        let (o, c) = (owner.clone(), calls.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (o, c) = (o.clone(), c.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    loop {
                        let n = sock.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        let Some(h) = text.find("\r\n\r\n") else {
                            continue;
                        };
                        let len = text[..h]
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if buf.len() >= h + 4 + len {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let action = [
                        "AddPortMapping",
                        "DeletePortMapping",
                        "GetSpecificPortMappingEntry",
                    ]
                    .into_iter()
                    .find(|a| text.contains(&format!("<u:{a} ")))
                    .unwrap_or("");
                    c.lock().push(action.to_string());
                    let fault = |code: u32| {
                        (
                            "500 Internal Server Error",
                            format!("<UPnPError><errorCode>{code}</errorCode></UPnPError>"),
                        )
                    };
                    let (status, body) = match action {
                        "AddPortMapping" => {
                            let client = extract_tag(&text, "NewInternalClient")
                                .and_then(|v| v.parse::<Ipv4Addr>().ok());
                            let int_port = extract_tag(&text, "NewInternalPort")
                                .and_then(|v| v.parse::<u16>().ok());
                            let mut g = o.lock();
                            let new = client.zip(int_port);
                            if g.is_some() && *g != new {
                                fault(718)
                            } else {
                                *g = new;
                                ("200 OK", String::new())
                            }
                        }
                        "DeletePortMapping" => {
                            *o.lock() = None;
                            ("200 OK", String::new())
                        }
                        "GetSpecificPortMappingEntry" => match *o.lock() {
                            Some((ip, _)) => (
                                "200 OK",
                                format!("<NewInternalClient>{ip}</NewInternalClient>"),
                            ),
                            None => fault(714),
                        },
                        _ => fault(401),
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                });
            }
        });
        FakeIgd { url, owner, calls }
    }

    async fn map(igd: &FakeIgd, ip: Ipv4Addr) -> std::io::Result<()> {
        add_port_mapping_compat(
            &igd.url,
            ST_WAN_IP,
            &ip,
            6881,
            MapProto::Tcp,
            Duration::from_secs(3600),
            "t",
        )
        .await
    }

    #[tokio::test]
    async fn conflict_with_another_host_is_left_alone() {
        let other = (Ipv4Addr::new(192, 168, 1, 50), 6881);
        let igd = fake_igd(Some(other)).await;
        let err = map(&igd, Ipv4Addr::new(192, 168, 1, 10)).await.unwrap_err();
        assert!(err.to_string().contains("another host"), "{err}");
        assert_eq!(*igd.owner.lock(), Some(other));
        assert!(!igd.calls.lock().iter().any(|c| c == "DeletePortMapping"));
    }

    #[tokio::test]
    async fn conflict_with_our_own_stale_mapping_is_reclaimed() {
        let ours = Ipv4Addr::new(192, 168, 1, 10);
        let igd = fake_igd(Some((ours, 7000))).await;
        map(&igd, ours).await.unwrap();
        assert_eq!(*igd.owner.lock(), Some((ours, 6881)));
        let calls = igd.calls.lock().clone();
        assert_eq!(
            calls,
            [
                "AddPortMapping",
                "GetSpecificPortMappingEntry",
                "DeletePortMapping",
                "AddPortMapping"
            ]
        );
    }

    fn mapping_for(igd: &FakeIgd, internal_ip: Ipv4Addr) -> ActiveMapping {
        ActiveMapping {
            control_url: igd.url.clone(),
            service_type: ST_WAN_IP.to_string(),
            port: 6881,
            proto: MapProto::Tcp,
            internal_ip,
        }
    }

    #[tokio::test]
    async fn release_leaves_a_mapping_another_host_now_owns() {
        let other = (Ipv4Addr::new(192, 168, 1, 50), 6881);
        let igd = fake_igd(Some(other)).await;
        release_mapping(&mapping_for(&igd, Ipv4Addr::new(192, 168, 1, 10))).await;
        assert_eq!(*igd.owner.lock(), Some(other));
        assert_eq!(*igd.calls.lock(), ["GetSpecificPortMappingEntry"]);
    }

    #[tokio::test]
    async fn release_deletes_a_mapping_that_is_still_ours() {
        let ours = Ipv4Addr::new(192, 168, 1, 10);
        let igd = fake_igd(Some((ours, 6881))).await;
        release_mapping(&mapping_for(&igd, ours)).await;
        assert_eq!(*igd.owner.lock(), None);
        assert_eq!(
            *igd.calls.lock(),
            ["GetSpecificPortMappingEntry", "DeletePortMapping"]
        );
    }

    #[tokio::test]
    async fn release_does_nothing_when_the_mapping_is_gone() {
        let igd = fake_igd(None).await;
        release_mapping(&mapping_for(&igd, Ipv4Addr::new(192, 168, 1, 10))).await;
        assert_eq!(*igd.calls.lock(), ["GetSpecificPortMappingEntry"]);
    }

    #[tokio::test]
    async fn get_specific_entry_reports_owner_and_absence() {
        let ip = Ipv4Addr::new(10, 0, 0, 7);
        let igd = fake_igd(Some((ip, 6881))).await;
        let got = get_specific_port_mapping(&igd.url, ST_WAN_IP, 6881, MapProto::Tcp).await;
        assert_eq!(got.unwrap(), Some(ip));
        *igd.owner.lock() = None;
        let got = get_specific_port_mapping(&igd.url, ST_WAN_IP, 6881, MapProto::Tcp).await;
        assert_eq!(got.unwrap(), None);
    }
}
