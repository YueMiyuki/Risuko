use std::time::Instant;

use tokio::net::TcpListener;

use super::*;
use crate::engine::usenet::testing::*;

async fn connect(port: u16) -> NntpConnection {
    NntpConnection::connect_with_proxy(&profile("plain", port, 0), None, None)
        .await
        .unwrap()
}

async fn article(connection: &mut NntpConnection) -> Result<Vec<u8>, NntpError> {
    connection
        .request_articles(std::iter::once("<id@example>"))
        .await?;
    connection.read_article().await
}

// A server that greets and answers the first command with the given bytes
async fn answering(response: Vec<u8>) -> u16 {
    let (listener, port) = listen().await;
    tokio::spawn(async move {
        let mut stream = greet(&listener, "200 ready").await;
        read_command(&mut stream).await;
        let _ = stream.get_mut().write_all(&response).await;
    });
    port
}

fn long_article() -> String {
    format!("{}\r\n", "x".repeat(1022)).repeat(96)
}

async fn over_pipe(sent: &[u8], size: usize) -> (NntpConnection, tokio::io::DuplexStream) {
    let (mut peer, stream) = tokio::io::duplex(sent.len() + 128);
    peer.write_all(sent).await.unwrap();
    let mut connection = NntpConnection::over(BoxedIo::new(stream));
    connection.reader = BufReader::with_capacity(size, connection.reader.into_inner());
    (connection, peer)
}

#[test]
fn a_fault_that_passes_is_told_from_one_that_does_not() {
    for code in [400, 401, 403, 502, 503] {
        assert!(response_error(code, "x").is_worth_a_retry(), "{code}");
    }
    assert!(response_error(500, "x").is_permanent());
    assert!(matches!(
        response_error(481, "x"),
        NntpError::AuthenticationFailed { code: 481, .. }
    ));
    for code in [412, 420, 423, 430, 451] {
        assert!(matches!(
            article_error(code),
            NntpError::ArticleUnavailable { .. }
        ));
    }
}

#[test]
fn message_ids_are_bracketed_once_and_cannot_carry_commands() {
    assert_eq!(canonical_message_id("a@b").unwrap(), "<a@b>");
    assert_eq!(canonical_message_id("<a@b>").unwrap(), "<a@b>");
    for id in ["", "<>", "<a@b", "a@b>", "a b", "a@b\r\nQUIT", "<a<b>"] {
        assert!(canonical_message_id(id).is_err(), "{id:?}");
    }
}

#[tokio::test]
async fn logs_in_over_plain_tcp_and_reads_an_article() {
    let (listener, port) = listen().await;
    let server = tokio::spawn(async move {
        let mut stream = login(&listener, "plain").await;
        assert_eq!(read_command(&mut stream).await, "CAPABILITIES");
        say(&mut stream, "101 list\r\nVERSION 2\r\n.\r\n").await;
        assert_eq!(read_command(&mut stream).await, "ARTICLE <id@example>");
        send_article(&mut stream, b"hello\r\n..dot\r\n").await;
    });
    let credentials = UsenetCredentials {
        username: Some("user-plain".into()),
        password: Some("secret".into()),
    };
    let mut connection =
        NntpConnection::connect_with_proxy(&profile("plain", port, 0), Some(credentials), None)
            .await
            .unwrap();

    connection.capabilities().await.unwrap();
    assert_eq!(article(&mut connection).await.unwrap(), b"hello\n.dot\n");
    server.await.unwrap();
}

#[tokio::test]
async fn article_bytes_are_counted_and_charged_to_the_throttle() {
    let body = long_article();
    let wire_bytes = (body.len() + b".\r\n".len()) as u64;
    let port = answering(format!("220 follows\r\n{body}.\r\n").into_bytes()).await;
    let mut connection = connect(port).await;
    let received = Arc::new(AtomicU64::new(0));
    let throttle = Throttle::new(
        Arc::new(risuko_util::limiter::RateLimiter::unlimited()),
        Arc::new(risuko_util::limiter::RateLimiter::new(64 * 1024)),
    );
    connection.meter(throttle, received.clone());
    let start = Instant::now();

    assert_eq!(article(&mut connection).await.unwrap().len(), 96 * 1023);

    assert_eq!(received.load(Ordering::Relaxed), wire_bytes);
    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(400), "{elapsed:?}");
}

#[tokio::test]
async fn a_broken_or_cancelled_read_still_counts_what_it_received() {
    for (sent, keeps_open) in [
        ("first line\r\nsecond li".to_string(), false),
        ("short line\r\n".to_string(), true),
        ("x".repeat(MAX_LINE + 1), true),
    ] {
        let response = format!("220 follows\r\n{sent}");
        let (mut connection, mut peer) = over_pipe(response.as_bytes(), 4096).await;
        let received = Arc::new(AtomicU64::new(0));
        connection.meter(Throttle::unlimited(), received.clone());
        if !keeps_open {
            peer.shutdown().await.unwrap();
        }

        let read = timeout(Duration::from_millis(100), connection.read_article()).await;

        assert!(!matches!(read, Ok(Ok(_))));
        assert_eq!(received.load(Ordering::Relaxed), sent.len() as u64);
    }
}

#[tokio::test]
async fn an_endless_response_line_is_refused_at_the_cap() {
    let mut response = b"220 follows\r\n".to_vec();
    response.resize(response.len() + MAX_LINE + 1, b'x');
    let mut connection = connect(answering(response).await).await;

    let answer = article(&mut connection).await;

    assert!(matches!(answer, Err(NntpError::ResponseTooLong)));
}

#[tokio::test]
async fn a_capability_list_that_never_ends_is_refused() {
    let mut response = b"101 capabilities\r\n".to_vec();
    response.extend(std::iter::repeat_n(b'\n', MAX_CAPABILITY_LINES + 1));
    let mut connection = connect(answering(response).await).await;

    let answer = connection.capabilities().await;

    assert!(matches!(answer, Err(NntpError::ArticleTooLarge)));
}

#[tokio::test]
async fn starttls_is_refused_when_plaintext_followed_the_answer() {
    let (mut connection, _peer) = over_pipe(b"pending plaintext", 64).await;
    connection.reader.fill_buf().await.unwrap();

    let upgraded = connection.upgrade_tls("localhost").await;

    assert!(matches!(upgraded, Err(NntpError::Protocol { code: 0, .. })));
}

#[tokio::test]
async fn dots_are_unstuffed_across_buffer_boundaries() {
    let long = "x".repeat(200);
    let response = format!("220 0 <a@b>\r\n..dot\r\nplain\r\n{long}\r\n.\r\n");
    let (mut connection, _peer) = over_pipe(response.as_bytes(), 16).await;

    let bytes = connection.read_article().await.unwrap();

    assert_eq!(bytes, format!(".dot\nplain\n{long}\n").into_bytes());
}

#[tokio::test]
async fn a_provider_with_no_connections_is_refused() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut zero = profile("zero", listener.local_addr().unwrap().port(), 0);
    zero.max_connections = 0;

    let connected = NntpConnection::connect_with_proxy(&zero, None, None).await;

    assert!(matches!(connected, Err(NntpError::InvalidProfile(_))));
}
