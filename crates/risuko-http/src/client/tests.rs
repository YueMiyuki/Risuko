use super::*;
use crate::{NoProxy, Proxy};
use std::collections::HashMap;
use std::net::SocketAddr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct RoutingResolver(HashMap<String, SocketAddr>);

impl crate::resolver::Resolve for RoutingResolver {
    fn resolve(&self, host: &str) -> crate::resolver::Resolving {
        let address = self
            .0
            .get(host)
            .copied()
            .unwrap_or_else(|| "127.0.0.1:1".parse().unwrap());
        Box::pin(async move { Ok(Box::new(std::iter::once(address)) as crate::resolver::Addrs) })
    }
}

#[tokio::test]
async fn direct_address_filter_rejects_resolved_destination() {
    let client = Client::builder()
        .resolver(Arc::new(RoutingResolver(HashMap::from([(
            "blocked.example".to_string(),
            "127.0.0.1:0".parse().unwrap(),
        )]))))
        .direct_address_filter(|ip| !ip.is_loopback())
        .build()
        .unwrap();

    let error = client
        .get("http://blocked.example/")
        .send()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("blocked"),
        "unexpected error: {error}"
    );
}

#[tokio::test]
async fn connect_errors_keep_their_cause() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();

    let error = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap_err();
    let message = error.to_string();
    assert_ne!(message, "request error: client error (Connect)");
    assert!(
        message.to_lowercase().contains("refused"),
        "unexpected error: {message}"
    );
}

#[tokio::test]
async fn proxy_rejection_keeps_its_cause() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n".to_vec(),
    ));
    let client = Client::builder()
        .proxy(Proxy::all(format!("http://{address}")).unwrap())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    let error = client
        .get("https://example.test/")
        .send()
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::ProxyAuthentication(_)),
        "unexpected error: {error}"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn direct_address_filter_applies_to_locally_resolved_socks5_targets() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let client = Client::builder()
        .resolver(Arc::new(RoutingResolver(HashMap::from([(
            "blocked.example".to_string(),
            "127.0.0.1:0".parse().unwrap(),
        )]))))
        .proxy(Proxy::all(format!("socks5://{address}")).unwrap())
        .direct_address_filter(|ip| !ip.is_loopback())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    let error = client
        .get("http://blocked.example/")
        .send()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("blocked"),
        "unexpected error: {error}"
    );
    let contacted = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
    assert!(contacted.is_err(), "proxy was asked to connect");
}

#[tokio::test]
async fn locally_resolved_socks5_target_sends_the_validated_address() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut greeting = [0u8; 2];
        socket.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        socket.read_exact(&mut methods).await.unwrap();
        socket.write_all(&[5, 0]).await.unwrap();
        let mut request = [0u8; 10];
        socket.read_exact(&mut request).await.unwrap();
        request
    });
    let client = Client::builder()
        .resolver(Arc::new(RoutingResolver(HashMap::from([(
            "mirror.example".to_string(),
            "192.0.2.7:0".parse().unwrap(),
        )]))))
        .proxy(Proxy::all(format!("socks5://{address}")).unwrap())
        .direct_address_filter(|ip| !ip.is_loopback())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    let _ = client.get("http://mirror.example:8080/").send().await;
    let request = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("proxy was never contacted")
        .unwrap();
    assert_eq!(&request[..4], &[5, 1, 0, 1]);
    assert_eq!(&request[4..8], &[192, 0, 2, 7]);
    assert_eq!(u16::from_be_bytes([request[8], request[9]]), 8080);
}

#[tokio::test]
async fn plain_http_proxy_uses_absolute_form_and_authentication() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0, "proxy client closed before finishing headers");
            request.extend_from_slice(&chunk[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET http://example.test/file?part=1 HTTP/1.1\r\n"));
        assert!(
            request.contains("proxy-authorization: Basic dXNlcjpwYXNz\r\n"),
            "unexpected proxy request: {request:?}"
        );
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let client = Client::builder()
        .proxy(Proxy::all(format!("http://user:pass@{address}")).unwrap())
        .build()
        .unwrap();
    assert_eq!(
        client
            .get("http://name:secret@example.test/file?part=1")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn direct_client_binds_configured_local_address() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, peer) = listener.accept().await.unwrap();
        assert_eq!(
            peer.ip(),
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        );
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&chunk[..read]);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let client = Client::builder()
        .local_socket_address((std::net::Ipv4Addr::LOCALHOST, 0).into())
        .build()
        .unwrap();
    assert_eq!(
        client
            .get(format!("http://{address}/announce"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn proxy_connection_does_not_inherit_direct_source_address() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, peer) = listener.accept().await.unwrap();
        assert!(peer.is_ipv4());
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&chunk[..read]);
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let client = Client::builder()
        .proxy(Proxy::all(format!("http://{address}")).unwrap())
        .local_socket_address((std::net::Ipv6Addr::LOCALHOST, 0).into())
        .build()
        .unwrap();
    assert_eq!(
        client
            .get("http://tracker.example/announce")
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap(),
        "ok"
    );
    server.await.unwrap();
}

#[tokio::test]
async fn redirect_recomputes_no_proxy_for_the_new_host() {
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_address = proxy_listener.local_addr().unwrap();
    let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let direct_address = direct_listener.local_addr().unwrap();
    let direct_port = direct_address.port();

    let proxy = tokio::spawn(async move {
        let (mut socket, _) = proxy_listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&chunk[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET http://start.example/ HTTP/1.1\r\n"));
        socket
            .write_all(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://bypass.example:{direct_port}/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
    });

    let direct = tokio::spawn(async move {
        let (mut socket, _) = direct_listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&chunk[..read]);
        }
        let request = String::from_utf8(request).unwrap();
        assert!(request.starts_with("GET /end HTTP/1.1\r\n"));
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect")
            .await
            .unwrap();
    });

    let resolver = RoutingResolver(HashMap::from([
        ("proxy.example".to_string(), proxy_address),
        ("bypass.example".to_string(), direct_address),
    ]));
    let client = Client::builder()
        .proxy(Proxy::all(format!("http://proxy.example:{}", proxy_address.port())).unwrap())
        .no_proxy(NoProxy::parse("bypass.example"))
        .resolver(Arc::new(resolver))
        .build()
        .unwrap();
    let response = client.get("http://start.example/").send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "direct");
    proxy.await.unwrap();
    direct.await.unwrap();
}

async fn serve_once(listener: TcpListener, response: Vec<u8>) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut chunk = [0u8; 1024];
    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
        let read = socket.read(&mut chunk).await.unwrap();
        if read == 0 {
            return;
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let _ = socket.write_all(&response).await;
}

#[tokio::test]
async fn ipv6_literal_host_connects_without_brackets() {
    let Ok(listener) = TcpListener::bind("[::1]:0").await else {
        return;
    };
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
    ));
    let client = Client::builder().build().unwrap();
    let body = client
        .get(format!("http://[::1]:{port}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    server.await.unwrap();
}

#[tokio::test]
async fn ipv6_literal_proxy_hosts_reach_the_resolver_unbracketed() {
    let Ok(listener) = TcpListener::bind("[::1]:0").await else {
        return;
    };
    let port = listener.local_addr().unwrap().port();
    let client = Client::builder()
        .resolver(Arc::new(RoutingResolver(HashMap::new())))
        .proxy(Proxy::all(format!("http://[::1]:{port}")).unwrap())
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    tokio::select! {
        accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept()) => {
            assert!(matches!(accepted, Ok(Ok(_))), "proxy was never contacted");
        }
        result = client.get("http://example.test/").send() => {
            panic!("proxy was never contacted: {result:?}");
        }
    }
}

#[tokio::test]
async fn redirect_to_another_scheme_is_refused() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 302 Found\r\nLocation: ftp://127.0.0.1/x.iso\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
    ));
    let client = Client::builder().build().unwrap();
    let err = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("unsupported redirect scheme"));
    server.await.unwrap();
}

#[tokio::test]
async fn content_encoding_is_matched_case_insensitively() {
    let body: [u8; 22] = [
        31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 203, 207, 6, 0, 71, 221, 220, 121, 2, 0, 0, 0,
    ];
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Encoding: GZIP\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(&body);
    let server = tokio::spawn(serve_once(listener, response));
    let client = Client::builder().gzip(true).build().unwrap();
    let text = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(text, "ok");
    server.await.unwrap();
}

#[tokio::test]
async fn redirect_accepts_utf8_location_and_truncated_body() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_port = first.local_addr().unwrap().port();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second_port = second.local_addr().unwrap().port();

    let mut redirect =
        format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{second_port}/").into_bytes();
    redirect.extend_from_slice("文件".as_bytes());
    redirect.extend_from_slice(b"\r\nContent-Length: 100\r\n\r\npartial");
    let a = tokio::spawn(serve_once(first, redirect));
    let b = tokio::spawn(async move {
        let (mut socket, _) = second.accept().await.unwrap();
        let mut request = vec![0u8; 2048];
        let n = socket.read(&mut request).await.unwrap();
        let request = String::from_utf8_lossy(&request[..n]).to_string();
        assert!(
            request.starts_with("GET /%E6%96%87%E4%BB%B6 HTTP/1.1\r\n"),
            "{request}"
        );
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .await
            .unwrap();
    });

    let client = Client::builder().build().unwrap();
    let body = client
        .get(format!("http://127.0.0.1:{first_port}/"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    a.await.unwrap();
    b.await.unwrap();
}

fn not_localhost(url: &Url) -> bool {
    url.host_str() != Some("localhost")
}

#[tokio::test]
async fn redirect_policy_filter_refuses_disallowed_targets_without_connecting() {
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let first_port = first.local_addr().unwrap().port();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second_port = second.local_addr().unwrap().port();
    let redirect = format!(
        "HTTP/1.1 302 Found\r\nLocation: http://localhost:{second_port}/admin?token=SECRET\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let a = tokio::spawn(serve_once(first, redirect.into_bytes()));

    let client = Client::builder()
        .redirect(Policy::limited(3).allow_only(not_localhost))
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();
    let error = client
        .get(format!("http://127.0.0.1:{first_port}/"))
        .send()
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Redirect(_)), "{error}");
    let message = error.to_string();
    assert!(
        message.contains(&format!("http://localhost:{second_port}")),
        "{message}"
    );
    assert!(
        !message.contains("SECRET") && !message.contains("/admin"),
        "{message}"
    );
    a.await.unwrap();
    let connected = tokio::time::timeout(Duration::from_millis(300), second.accept()).await;
    assert!(connected.is_err(), "redirect target was contacted");
}

#[tokio::test]
async fn bytes_limited_rejects_oversized_bodies() {
    for headers in ["Content-Length: 10\r\n", "Connection: close\r\n"] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let response = format!("HTTP/1.1 200 OK\r\n{headers}\r\n0123456789");
        let server = tokio::spawn(serve_once(listener, response.into_bytes()));
        let client = Client::builder().build().unwrap();
        let get = || client.get(format!("http://127.0.0.1:{port}/"));
        let error = get()
            .send()
            .await
            .unwrap()
            .bytes_limited(4)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
        server.await.unwrap();
    }

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd".to_vec(),
    ));
    let client = Client::builder().build().unwrap();
    let bytes = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap()
        .bytes_limited(4)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"abcd");
    server.await.unwrap();
}

async fn serve_stalled_bodies(listener: TcpListener) {
    loop {
        let (mut socket, _) = listener.accept().await.unwrap();
        tokio::spawn(async move {
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                if read == 0 {
                    return;
                }
                request.extend_from_slice(&chunk[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab")
                .await
                .unwrap();
            while socket.read(&mut chunk).await.is_ok_and(|read| read > 0) {}
        });
    }
}

#[tokio::test]
async fn timeout_also_bounds_the_body() {
    use futures_util::StreamExt;

    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_stalled_bodies(listener));
        let client = Client::builder().build().unwrap();
        let get = || {
            client
                .get(format!("http://127.0.0.1:{port}/"))
                .timeout(Duration::from_millis(300))
        };

        let started = tokio::time::Instant::now();
        let error = get()
            .send()
            .await
            .unwrap()
            .bytes_limited(1024)
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Timeout), "unexpected error: {error}");
        assert!(started.elapsed() < Duration::from_secs(2));

        let started = tokio::time::Instant::now();
        assert_eq!(get().send().await.unwrap().snippet(1024).await, "ab");
        assert!(started.elapsed() < Duration::from_secs(2));

        let mut stream = std::pin::pin!(get().send().await.unwrap().bytes_stream());
        tokio::time::sleep(Duration::from_millis(400)).await;
        let first = stream.next().await.unwrap().unwrap();
        assert_eq!(&first[..], b"ab");
        server.abort();
    })
    .await
    .expect("body read outlived the request timeout");
}

#[tokio::test]
async fn snippet_truncates_instead_of_failing() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 500 Oops\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789".to_vec(),
    ));
    let client = Client::builder().build().unwrap();
    let text = client
        .get(format!("http://127.0.0.1:{port}/"))
        .send()
        .await
        .unwrap()
        .snippet(4)
        .await;
    assert_eq!(text, "0123");
    server.await.unwrap();
}

#[tokio::test]
async fn direct_address_filter_resolves_once_per_connection() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counting(Arc<AtomicUsize>, SocketAddr);
    impl crate::resolver::Resolve for Counting {
        fn resolve(&self, _host: &str) -> crate::resolver::Resolving {
            self.0.fetch_add(1, Ordering::SeqCst);
            let address = self.1;
            Box::pin(
                async move { Ok(Box::new(std::iter::once(address)) as crate::resolver::Addrs) },
            )
        }
    }
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_once(
        listener,
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
    ));
    let lookups = Arc::new(AtomicUsize::new(0));
    let client = Client::builder()
        .resolver(Arc::new(Counting(lookups.clone(), address)))
        .direct_address_filter(|_| true)
        .build()
        .unwrap();
    let body = client
        .get(format!("http://filtered.example:{}/", address.port()))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
    server.await.unwrap();
}

#[tokio::test]
async fn a_redirect_whose_body_never_arrives_is_still_followed() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let mut open = Vec::new();
        for response in [
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 10\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok",
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket.write_all(response.as_bytes()).await.unwrap();
            open.push(socket);
        }
        open
    });

    let client = Client::builder().build().unwrap();
    let sending = client.get(format!("http://{address}/")).send();
    let response = tokio::time::timeout(Duration::from_secs(5), sending)
        .await
        .expect("the stalled redirect body held the request up")
        .unwrap();
    assert_eq!(response.text().await.unwrap(), "ok");
    drop(server.await.unwrap());
}
