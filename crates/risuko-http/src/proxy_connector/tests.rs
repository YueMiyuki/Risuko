use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};

use super::ProxyConnector;
use crate::error::Error;
use crate::no_proxy::NoProxy;
use crate::proxy::{Proxy, ProxyScheme};
use crate::resolver::Resolve;
use crate::udp::{datagram_source_matches, ProxyAssociation, ProxyDatagramSource};

fn v4(n: u8) -> SocketAddr {
    (Ipv4Addr::new(10, 0, 0, n), 443).into()
}

#[tokio::test]
async fn http_connect_preserves_bytes_read_after_headers() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut req = [0u8; 256];
        let n = socket.read(&mut req).await.unwrap();
        assert!(req[..n].starts_with(b"CONNECT example.com:443 HTTP/1.1"));
        socket
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nhello")
            .await
            .unwrap();
    });

    let connector = ProxyConnector::from_proxy(Proxy::all(format!("http://{addr}")).unwrap());
    let mut tunneled = connector.connect_tcp("example.com", 443).await.unwrap();
    let mut out = [0u8; 5];
    tunneled.read_exact(&mut out).await.unwrap();

    assert_eq!(&out, b"hello");
    server.await.unwrap();
}

#[tokio::test]
async fn a_silent_proxy_is_reported_as_a_proxy_timeout_and_a_silent_name_is_not() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (_socket, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(60)).await;
    });
    let proxied = ProxyConnector::from_proxy(Proxy::all(format!("http://{addr}")).unwrap())
        .connect_timeout(Duration::from_millis(50));
    assert!(matches!(
        proxied.connect_tcp("target.example", 443).await,
        Err(Error::ProxyTimeout(_))
    ));
    server.abort();

    let unnamed = crate::dial::Dialer {
        proxy: Some(Arc::new(Proxy::all("http://proxy.example:8080").unwrap())),
        resolver: Arc::new(HangingResolver),
        connect_timeout: Some(Duration::from_millis(20)),
        ..Default::default()
    };
    assert!(matches!(
        unnamed.connect("target.example", 443).await,
        Err(Error::ProxyTimeout(_))
    ));

    let direct = ProxyConnector::direct()
        .resolver(HangingResolver)
        .connect_timeout(Duration::from_millis(20));
    assert!(matches!(
        direct.connect_tcp("dns.example", 443).await,
        Err(Error::ConnectTimeout(_))
    ));
}

#[tokio::test]
async fn proxy_connector_http_uses_connect_for_plain_tcp() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..n]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let text = std::str::from_utf8(&request).unwrap();
        assert!(text.starts_with("CONNECT peer.example:6881 HTTP/1.1"));
        socket
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .unwrap();
        let mut payload = [0u8; 4];
        socket.read_exact(&mut payload).await.unwrap();
        assert_eq!(&payload, b"ping");
        socket.write_all(b"pong").await.unwrap();
    });

    let connector = ProxyConnector::from_proxy(Proxy::all(format!("http://{proxy_addr}")).unwrap())
        .connect_timeout(Duration::from_secs(2));
    let mut stream = connector.connect_tcp("peer.example", 6881).await.unwrap();
    stream.write_all(b"ping").await.unwrap();
    let mut response = [0u8; 4];
    stream.read_exact(&mut response).await.unwrap();
    assert_eq!(&response, b"pong");
    server.await.unwrap();
}

#[test]
fn proxy_connector_can_split_tcp_and_udp_routes() {
    let tcp = ProxyConnector::from_proxy(
        Proxy::all("http://tcp-proxy.example:8080")
            .unwrap()
            .with_bypass("tcp.example"),
    );
    let udp = ProxyConnector::from_proxy(
        Proxy::all("socks5h://udp-proxy.example:1080")
            .unwrap()
            .with_bypass("udp.example"),
    );
    let connector = tcp.with_udp_proxy(Some(udp));

    assert_eq!(connector.proxy().unwrap().scheme(), ProxyScheme::Http);
    let remote_names = ProxyScheme::Socks5 {
        resolve_locally: false,
    };
    assert_eq!(connector.udp_proxy().unwrap().scheme(), remote_names);
    assert!(connector
        .no_proxy()
        .unwrap()
        .matches_host_port("tcp.example", Some(80)));
    assert!(connector
        .udp_no_proxy()
        .unwrap()
        .matches_host_port("udp.example", Some(80)));
    assert!(connector.supports_udp());
}

#[test]
fn proxy_connector_with_no_proxy_updates_both_routes() {
    let tcp = ProxyConnector::from_proxy(Proxy::all("http://tcp-proxy.example:8080").unwrap());
    let udp = ProxyConnector::from_proxy(Proxy::all("socks5://udp-proxy.example:1080").unwrap());
    let connector = tcp
        .with_udp_proxy(Some(udp))
        .with_no_proxy(NoProxy::parse("bypass.example"));

    assert!(connector
        .no_proxy()
        .unwrap()
        .matches_host_port("bypass.example", Some(80)));
    assert!(connector
        .udp_no_proxy()
        .unwrap()
        .matches_host_port("bypass.example", Some(80)));
}

#[tokio::test]
async fn proxy_connector_socks5_tcp_supports_password_authentication() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting[0], 5);
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        assert!(methods.contains(&2));
        socket.write_all(&[5, 2]).await.unwrap();

        let mut auth_head = [0u8; 2];
        socket.read_exact(&mut auth_head).await.unwrap();
        assert_eq!(auth_head[0], 1);
        let mut user = vec![0u8; usize::from(auth_head[1])];
        socket.read_exact(&mut user).await.unwrap();
        let mut pass_len = [0u8; 1];
        socket.read_exact(&mut pass_len).await.unwrap();
        let mut pass = vec![0u8; usize::from(pass_len[0])];
        socket.read_exact(&mut pass).await.unwrap();
        assert_eq!(&user, b"user");
        assert_eq!(&pass, b"pass");
        socket.write_all(&[1, 0]).await.unwrap();

        let mut request = [0u8; 4];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(&request[..4], &[5, 1, 0, 3]);
        let mut target_len = [0u8; 1];
        socket.read_exact(&mut target_len).await.unwrap();
        let mut target = vec![0u8; usize::from(target_len[0]) + 2];
        socket.read_exact(&mut target).await.unwrap();
        assert_eq!(&target[..usize::from(target_len[0])], b"peer.invalid");
        socket
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
        let mut payload = [0u8; 4];
        socket.read_exact(&mut payload).await.unwrap();
        socket.write_all(&payload).await.unwrap();
    });

    let connector = ProxyConnector::from_proxy(
        Proxy::all(format!("socks5h://user:pass@{proxy_addr}")).unwrap(),
    )
    .connect_timeout(Duration::from_secs(2));
    let mut stream = connector.connect_tcp("peer.invalid", 6881).await.unwrap();
    stream.write_all(b"data").await.unwrap();
    let mut response = [0u8; 4];
    stream.read_exact(&mut response).await.unwrap();
    assert_eq!(&response, b"data");
    server.await.unwrap();
}

#[tokio::test]
async fn proxy_connector_socks5h_udp_associate_wraps_frames() {
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut control, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        control.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        control.read_exact(&mut methods).await.unwrap();
        control.write_all(&[5, 0]).await.unwrap();
        let mut associate = [0u8; 10];
        control.read_exact(&mut associate).await.unwrap();
        assert_eq!(&associate[..4], &[5, 3, 0, 1]);
        let relay_port = relay_addr.port().to_be_bytes();
        control
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
            .await
            .unwrap();

        let mut frame = [0u8; 512];
        let (n, source) = relay.recv_from(&mut frame).await.unwrap();
        assert_eq!(&frame[..3], &[0, 0, 0]);
        assert_eq!(frame[3], 3);
        let host_len = usize::from(frame[4]);
        assert_eq!(&frame[5..5 + host_len], b"peer.invalid");
        let payload_start = 7 + host_len;
        assert_eq!(&frame[payload_start..n], b"ping");
        let mut response = vec![0, 0, 0, 1, 203, 0, 113, 7, 0x1a, 0x39];
        response.extend_from_slice(b"pong");
        relay.send_to(&response, source).await.unwrap();

        let mut one = [0u8; 1];
        let _ = control.read(&mut one).await;
    });

    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let datagram = connector.bind_udp().await.unwrap();
    datagram
        .send_to_host(b"ping", "peer.invalid", 6969)
        .await
        .unwrap();
    let mut buffer = [0u8; 16];
    let (n, _) = tokio::time::timeout(
        Duration::from_secs(2),
        datagram.recv_from_target(&mut buffer),
    )
    .await
    .expect("SOCKS5 UDP response timed out")
    .unwrap();
    assert_eq!(&buffer[..n], b"pong");
    drop(datagram);
    server.await.unwrap();
}

#[tokio::test]
async fn http_proxy_udp_returns_socks5_required_without_direct_fallback() {
    let connector = ProxyConnector::from_proxy(Proxy::all("http://127.0.0.1:1").unwrap());
    let error = connector.bind_udp().await.unwrap_err();
    assert!(matches!(error, Error::Socks5Required));
    assert!(!connector.supports_udp());
}

#[tokio::test]
async fn udp_bypass_survives_unreachable_socks5_proxy() {
    let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = receiver.local_addr().unwrap();
    let connector = ProxyConnector::from_proxy(
        Proxy::all("socks5://127.0.0.1:1")
            .unwrap()
            .with_bypass("127.0.0.1"),
    );
    let datagram = connector.bind_udp_with_bypass().await.unwrap();
    datagram
        .send_to_host(b"direct", "127.0.0.1", target.port())
        .await
        .unwrap();
    let mut buffer = [0u8; 16];
    let (length, _) = tokio::time::timeout(Duration::from_secs(1), receiver.recv_from(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buffer[..length], b"direct");
    let error = datagram
        .send_to_host(b"proxied", "192.0.2.1", target.port())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Io(_) | Error::Connect(_)));
}

struct HangingResolver;

impl Resolve for HangingResolver {
    fn resolve(&self, _host: &str) -> crate::resolver::Resolving {
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            Ok(Box::new(std::iter::empty()) as crate::resolver::Addrs)
        })
    }
}

struct ProxyOnlyResolver(SocketAddr);

impl Resolve for ProxyOnlyResolver {
    fn resolve(&self, host: &str) -> crate::resolver::Resolving {
        let result = if host == "proxy.invalid" {
            Ok(Box::new(std::iter::once(self.0)) as crate::resolver::Addrs)
        } else {
            Err(Error::Connect(format!("unexpected DNS lookup for {host}")))
        };
        Box::pin(async move { result })
    }
}

struct TargetResolver(SocketAddr);

impl Resolve for TargetResolver {
    fn resolve(&self, host: &str) -> crate::resolver::Resolving {
        let result = if host == "tracker.example" {
            Ok(Box::new(std::iter::once(self.0)) as crate::resolver::Addrs)
        } else {
            Err(Error::Connect(format!("unexpected DNS lookup for {host}")))
        };
        Box::pin(async move { result })
    }
}

#[tokio::test]
async fn socks5_connect_does_not_resolve_domain_form_bound_metadata() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        socket.write_all(&[5, 0]).await.unwrap();

        let mut request = [0u8; 4];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, &[5, 1, 0, 3]);
        let mut host_len = [0u8; 1];
        socket.read_exact(&mut host_len).await.unwrap();
        let mut host_and_port = vec![0u8; usize::from(host_len[0]) + 2];
        socket.read_exact(&mut host_and_port).await.unwrap();
        assert_eq!(
            &host_and_port[..usize::from(host_len[0])],
            b"target.invalid"
        );

        let bound_host = b"bound.invalid";
        let mut response = vec![5, 0, 0, 3, bound_host.len() as u8];
        response.extend_from_slice(bound_host);
        response.extend_from_slice(&443u16.to_be_bytes());
        socket.write_all(&response).await.unwrap();
    });

    let connector = ProxyConnector::from_proxy(
        Proxy::all(format!("socks5h://proxy.invalid:{}", proxy_addr.port())).unwrap(),
    )
    .resolver(ProxyOnlyResolver(proxy_addr))
    .connect_timeout(Duration::from_secs(2));
    let _stream = connector.connect_tcp("target.invalid", 443).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn http_connect_authentication_failure_is_typed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 512];
        loop {
            let n = socket.read(&mut chunk).await.unwrap();
            request.extend_from_slice(&chunk[..n]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        socket
            .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
            .await
            .unwrap();
    });

    let proxy = Proxy::all(format!("http://user:pass@{addr}")).unwrap();
    let connector = ProxyConnector::from_proxy(proxy);
    let error = match connector.connect_tcp("target.example", 443).await {
        Ok(_) => panic!("CONNECT unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::ProxyAuthentication(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn socks5_authentication_failure_is_typed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        socket.write_all(&[5, 2]).await.unwrap();
        let mut auth_head = [0u8; 2];
        socket.read_exact(&mut auth_head).await.unwrap();
        let mut auth = vec![0u8; usize::from(auth_head[1]) + 1];
        socket.read_exact(&mut auth).await.unwrap();
        socket.write_all(&[1, 1]).await.unwrap();
    });

    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5://user:pass@{addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let error = match connector.connect_tcp("target.invalid", 443).await {
        Ok(_) => panic!("SOCKS5 authentication unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(matches!(error, Error::ProxyAuthentication(_)));
    server.await.unwrap();
}

#[tokio::test]
async fn socks5_reply_failure_is_typed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        socket.write_all(&[5, 0]).await.unwrap();
        let mut request = [0u8; 4];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, &[5, 1, 0, 1]);
        let mut target = [0u8; 6];
        socket.read_exact(&mut target).await.unwrap();
        assert_eq!(&target[..4], &[198, 51, 100, 7]);
        socket
            .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();
    });

    let connector = ProxyConnector::from_proxy(Proxy::all(format!("socks5://{addr}")).unwrap())
        .connect_timeout(Duration::from_secs(2));
    let error = match connector.connect_tcp("198.51.100.7", 443).await {
        Ok(_) => panic!("SOCKS5 connection unexpectedly succeeded"),
        Err(error) => error,
    };
    assert!(
        matches!(error, Error::ProxyProtocol(message) if message.contains("connection refused"))
    );
    server.await.unwrap();
}

#[test]
fn domain_datagram_source_never_triggers_local_resolution() {
    let target: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    assert!(!datagram_source_matches(
        &ProxyDatagramSource::Host("localhost".to_string(), 6881),
        target,
    ));
    assert!(datagram_source_matches(
        &ProxyDatagramSource::Host("127.0.0.1".to_string(), 6881),
        target,
    ));
}

#[tokio::test]
async fn socks5h_ip_literals_use_native_socks_address_types() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        socket.write_all(&[5, 0]).await.unwrap();

        let mut request = [0u8; 4];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(&request, &[5, 1, 0, 4]);
        let mut target = [0u8; 18];
        socket.read_exact(&mut target).await.unwrap();
        assert_eq!(
            &target[..16],
            &"2001:db8::7"
                .parse::<std::net::Ipv6Addr>()
                .unwrap()
                .octets()
        );
        assert_eq!(u16::from_be_bytes([target[16], target[17]]), 6881);
        socket
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
            .await
            .unwrap();
    });

    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let _stream = connector.connect_tcp("2001:db8::7", 6881).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn http_proxy_udp_allows_only_explicit_bypass_destinations() {
    let destination = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination_addr = destination.local_addr().unwrap();
    let proxy = Proxy::all("http://127.0.0.1:1")
        .unwrap()
        .with_no_proxy(NoProxy::parse("127.0.0.1"));
    let connector = ProxyConnector::from_proxy(proxy);
    let datagram = connector.bind_udp_with_bypass().await.unwrap();

    datagram.send_to(b"ping", destination_addr).await.unwrap();
    let mut received = [0u8; 8];
    let (n, _) = destination.recv_from(&mut received).await.unwrap();
    assert_eq!(&received[..n], b"ping");

    let error = datagram
        .send_to(b"blocked", "198.51.100.7:6881".parse().unwrap())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Socks5Required));
}

#[tokio::test]
async fn http_proxy_udp_ipv6_bypass_uses_opposite_family_socket() {
    let Ok(destination) = UdpSocket::bind("[::1]:0").await else {
        return;
    };
    let destination_addr = destination.local_addr().unwrap();
    let proxy = Proxy::all("http://127.0.0.1:1")
        .unwrap()
        .with_no_proxy(NoProxy::parse("::1"));
    let connector = ProxyConnector::from_proxy(proxy);
    let datagram = connector.bind_udp_with_bypass().await.unwrap();

    datagram.send_to(b"ping", destination_addr).await.unwrap();
    let mut received = [0u8; 8];
    let (n, _) = destination.recv_from(&mut received).await.unwrap();
    assert_eq!(&received[..n], b"ping");
}

#[tokio::test]
async fn http_proxy_udp_hostname_bypass_accepts_resolved_replies() {
    let destination = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let destination_addr = destination.local_addr().unwrap();
    let proxy = Proxy::all("http://127.0.0.1:1")
        .unwrap()
        .with_no_proxy(NoProxy::parse("tracker.example"));
    let connector = ProxyConnector::from_proxy(proxy).resolver(TargetResolver(destination_addr));
    let datagram = connector.bind_udp_with_bypass().await.unwrap();

    datagram
        .send_to_host(b"ping", "tracker.example", destination_addr.port())
        .await
        .unwrap();
    let mut received = [0u8; 8];
    let (n, source) = destination.recv_from(&mut received).await.unwrap();
    assert_eq!(&received[..n], b"ping");
    destination.send_to(b"pong", source).await.unwrap();

    let mut response = [0u8; 8];
    let (n, _) = tokio::time::timeout(
        Duration::from_secs(2),
        datagram.recv_from_target(&mut response),
    )
    .await
    .expect("hostname bypass response timed out")
    .unwrap();
    assert_eq!(&response[..n], b"pong");
}

async fn mock_udp_proxy() -> (SocketAddr, tokio::task::JoinHandle<(UdpSocket, TcpStream)>) {
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay.local_addr().unwrap().port().to_be_bytes();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let (mut control, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 3];
        control.read_exact(&mut greeting).await.unwrap();
        control.write_all(&[5, 0]).await.unwrap();
        let mut associate = [0u8; 10];
        control.read_exact(&mut associate).await.unwrap();
        control
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
            .await
            .unwrap();
        (relay, control)
    });
    (proxy_addr, task)
}

#[tokio::test]
async fn socks5_udp_sockets_get_larger_buffers() {
    let (proxy_addr, server) = mock_udp_proxy().await;
    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap());
    let datagram = connector.bind_udp().await.unwrap();
    let plain = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let plain = socket2::SockRef::from(&plain);
    for socket in std::iter::once(&datagram.sockets.primary).chain(&datagram.sockets.other) {
        let sock = socket2::SockRef::from(socket);
        assert!(sock.recv_buffer_size().unwrap() > plain.recv_buffer_size().unwrap());
        assert!(sock.send_buffer_size().unwrap() > plain.send_buffer_size().unwrap());
    }
    drop(datagram);
    server.await.unwrap();
}

#[tokio::test]
async fn socks5_udp_drops_bad_relay_datagrams_instead_of_failing() {
    let (proxy_addr, server) = mock_udp_proxy().await;
    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let datagram = connector.bind_udp().await.unwrap();
    datagram.send_to(b"hi", v4(1)).await.unwrap();
    let (relay, _control) = server.await.unwrap();
    let mut scratch = [0u8; 64];
    let (_, client) = relay.recv_from(&mut scratch).await.unwrap();

    relay
        .send_to(&[0, 0, 1, 1, 1, 2, 3, 4, 0, 80, b'x'], client)
        .await
        .unwrap();
    relay.send_to(&[9, 9], client).await.unwrap();
    let mut oversized = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
    oversized.extend_from_slice(&[7u8; 40]);
    relay.send_to(&oversized, client).await.unwrap();
    let mut good = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
    good.extend_from_slice(b"fine");
    relay.send_to(&good, client).await.unwrap();

    let mut buffer = [0u8; 16];
    let (n, _) = tokio::time::timeout(
        Duration::from_secs(2),
        datagram.recv_from_target(&mut buffer),
    )
    .await
    .expect("receive stalled")
    .unwrap();
    assert_eq!(&buffer[..n], b"fine");
}

#[tokio::test]
async fn socks5_udp_reports_closed_association() {
    let (proxy_addr, server) = mock_udp_proxy().await;
    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let datagram = connector.bind_udp().await.unwrap();
    let (_relay, control) = server.await.unwrap();
    drop(control);

    let mut buffer = [0u8; 16];
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        datagram.recv_from_target(&mut buffer),
    )
    .await
    .expect("receive did not observe the closed association")
    .unwrap_err();
    assert!(error.to_string().contains("association closed"), "{error}");
    let error = datagram.send_to(b"x", v4(1)).await.unwrap_err();
    assert!(error.to_string().contains("association closed"), "{error}");
}

#[tokio::test]
async fn association_rebinds_after_the_proxy_closes_it() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let (seen, mut assoc_rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(relaying_proxy(listener, seen));
    let connector =
        ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
    let datagram = connector.bind_udp().await.unwrap();
    let association = Arc::new(ProxyAssociation::new(connector, false, datagram));
    let (_first_relay, first_control) = assoc_rx.recv().await.unwrap();

    let reader = {
        let association = association.clone();
        tokio::spawn(async move {
            let mut buffer = [0u8; 16];
            let (n, _) = association.recv_from_target(&mut buffer).await.unwrap();
            buffer[..n].to_vec()
        })
    };
    drop(first_control);

    let (second_relay, _second_control) =
        tokio::time::timeout(Duration::from_secs(5), assoc_rx.recv())
            .await
            .expect("association was not rebuilt")
            .unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        while association.send_to(b"hi", v4(1)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("send never recovered");
    let mut scratch = [0u8; 64];
    let (_, client) = second_relay.recv_from(&mut scratch).await.unwrap();
    let mut good = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
    good.extend_from_slice(b"back");
    second_relay.send_to(&good, client).await.unwrap();
    let received = tokio::time::timeout(Duration::from_secs(2), reader)
        .await
        .expect("reader stalled")
        .unwrap();
    assert_eq!(received, b"back");
}

// A SOCKS5 proxy that serves every association and hands its relay to the test
async fn relaying_proxy(
    listener: TcpListener,
    seen: tokio::sync::mpsc::UnboundedSender<(UdpSocket, TcpStream)>,
) {
    loop {
        let (mut control, _) = listener.accept().await.unwrap();
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_port = relay.local_addr().unwrap().port().to_be_bytes();
        let mut greeting = [0u8; 3];
        control.read_exact(&mut greeting).await.unwrap();
        control.write_all(&[5, 0]).await.unwrap();
        let mut associate = [0u8; 10];
        control.read_exact(&mut associate).await.unwrap();
        control
            .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
            .await
            .unwrap();
        let _ = seen.send((relay, control));
    }
}

#[tokio::test]
async fn an_association_that_starts_without_the_proxy_recovers_when_it_returns() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let proxy = Proxy::all(format!("socks5h://127.0.0.1:{port}"))
        .unwrap()
        .with_bypass("10.9.9.9");
    let connector = ProxyConnector::from_proxy(proxy).connect_timeout(Duration::from_secs(2));
    let blocked = connector.bind_udp_with_bypass().await.unwrap();
    let association = ProxyAssociation::new(connector, true, blocked);
    assert!(association.send_to(b"x", v4(1)).await.is_err());

    let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
    let (seen, mut relays) = tokio::sync::mpsc::unbounded_channel();
    let server = tokio::spawn(relaying_proxy(listener, seen));
    let _relay = tokio::time::timeout(Duration::from_secs(10), relays.recv())
        .await
        .expect("the blocked route was never bound again");
    tokio::time::timeout(Duration::from_secs(2), async {
        while association.send_to(b"x", v4(1)).await.is_err() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("send never recovered");
    server.abort();
}
