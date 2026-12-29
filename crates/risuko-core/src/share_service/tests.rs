use super::*;
use risuko_share::{PathKind, ShareEvent};

fn listed(svc: &ShareService, id: &str, status: ShareStatus) {
    let mut transfer = ShareTransfer::new(ShareDirection::Send, status);
    transfer.id = id.into();
    transfer.total = 10_000;
    svc.list(transfer);
}

fn progress(svc: &ShareService, id: &str, transferred: u64, now: u64) {
    svc.update(id, |entry| {
        let total = 10_000;
        entry.apply(ShareEvent::Progress { transferred, total }, now);
    });
}

fn first(svc: &ShareService) -> ShareTransfer {
    svc.list_transfers().into_iter().next().unwrap()
}

fn waiting(ticket: Option<&str>) -> ResolvedShareSession {
    ResolvedShareSession {
        share_id: "sid".into(),
        device_code: "ABC123".into(),
        ticket: ticket.map(str::to_string),
        files: Vec::new(),
        expires_at: 0,
    }
}

// Answers one request
async fn serve_once(
    status: &'static str,
    body: &'static str,
    before_answer: impl FnOnce() + Send + 'static,
) -> (CloudAuthClient, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let _ = stream.read(&mut [0u8; 1024]).await;
        before_answer();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
    });
    (CloudAuthClient::new(url, Some("tok".into())), server)
}

#[test]
fn parses_share_codes_and_generates_qr() {
    assert_eq!(parse_share_input("risuko://share/ab12cd"), "AB12CD");
    assert_eq!(parse_share_input("https://risuko.app/share/xy99"), "XY99");
    assert_eq!(parse_share_input(" 123456 "), "123456");
    let qr = generate_qr_matrix("https://risuko.app/share/AB12CD").unwrap();
    assert!(qr.width >= 21);
    assert_eq!(qr.modules.len(), qr.width * qr.width);
}

#[test]
fn speed_is_measured_over_more_than_one_progress_tick() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
    listed(&svc, "t1", ShareStatus::Connecting);

    for (tick, now) in [1_000u64, 1_100, 1_200, 1_300, 1_400]
        .into_iter()
        .enumerate()
    {
        progress(&svc, "t1", (tick as u64 + 1) * 1_000, now);
    }
    let speed = first(&svc).speed_bps;
    assert!((speed - 10_000.0).abs() < 1e-3, "speed={speed}");
}

#[test]
fn a_cancelled_transfer_ignores_later_events() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
    listed(&svc, "c1", ShareStatus::Cancelled);

    for event in [
        ShareEvent::Connected,
        ShareEvent::Path {
            path: PathKind::Direct,
        },
        ShareEvent::Progress {
            transferred: 5_000,
            total: 10_000,
        },
        ShareEvent::Completed,
        ShareEvent::Terminated,
        ShareEvent::Error {
            message: "boom".into(),
        },
    ] {
        svc.apply_event(ShareEnvelope {
            id: "c1".into(),
            event,
        });
    }
    let transfer = first(&svc);
    assert_eq!(transfer.status, ShareStatus::Cancelled);
    assert_eq!(transfer.path, "unknown");
    assert_eq!(transfer.transferred, 0);
    assert_eq!(transfer.error, None);
}

#[tokio::test]
async fn listed_transfers_summarize_their_files() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().join("cache"));
    let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), None);
    let session = ResolvedShareSession {
        share_id: "sid".into(),
        device_code: "ABC123".into(),
        ticket: Some("not a ticket".into()),
        files: ["a.jpg", "b.jpg", "c.jpg"]
            .map(|name| FileMeta {
                name: name.into(),
                size: 1,
            })
            .to_vec(),
        expires_at: 0,
    };
    svc.start_receive(&auth, session, dir.path().join("dest"))
        .await
        .unwrap();

    let listed = serde_json::to_value(svc.list_transfers()).unwrap();
    assert_eq!(listed[0]["fileCount"], 3);
    assert_eq!(listed[0]["firstFile"], "a.jpg");
    assert!(listed[0].get("files").is_none(), "{listed}");
}

#[tokio::test]
async fn a_send_is_listed_before_its_files_are_prepared() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
    let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), Some("tok".into()));
    let mut listed = Vec::new();
    svc.start_send(&auth, Vec::new(), || listed = svc.list_transfers())
        .await
        .unwrap_err();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].status, ShareStatus::Preparing);
}

#[tokio::test]
async fn cancelling_a_send_while_it_is_prepared_is_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
    let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), Some("tok".into()));
    let cancel = || svc.entries()[0].transfer.status = ShareStatus::Cancelled;
    let remove = || svc.entries().clear();
    for stop in [&cancel as &dyn Fn(), &remove] {
        let sent = svc.start_send(&auth, Vec::new(), stop).await.unwrap();
        assert_eq!(sent.status, ShareStatus::Cancelled);
    }
}

#[tokio::test]
async fn waiting_for_a_ticket_ends_on_a_refusal() {
    let (auth, server) = serve_once("410 Gone", r#"{"error":"Share expired"}"#, || {}).await;
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());

    let err = svc
        .start_receive(&auth, waiting(None), dir.path().to_path_buf())
        .await
        .unwrap_err();
    server.await.unwrap();
    assert_eq!(err, "Share expired");
}

#[tokio::test]
async fn a_receive_cancelled_while_its_ticket_arrives_does_not_start() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().to_path_buf());
    let service = svc.clone();
    let body = r#"{"shareId":"sid","deviceCode":"ABC123","ticket":"t","files":[],"expiresAt":0}"#;
    let (auth, server) = serve_once("200 OK", body, move || {
        service.cancel_pending_receive("sid")
    })
    .await;

    let err = svc
        .start_receive(&auth, waiting(None), dir.path().to_path_buf())
        .await
        .unwrap_err();
    server.await.unwrap();
    assert_eq!(err, CANCELLED);
    assert!(svc.list_transfers().is_empty());
}

#[tokio::test]
async fn cancelling_a_receive_leaves_the_share_on_the_server() {
    let dir = tempfile::tempdir().unwrap();
    let (svc, _rx) = ShareService::new(dir.path().join("cache"));
    // Nothing listens here, so asking the server to delete would fail
    let auth = CloudAuthClient::new("http://127.0.0.1:1".into(), Some("tok".into()));
    let transfer = svc
        .start_receive(
            &auth,
            waiting(Some("not a ticket")),
            dir.path().join("dest"),
        )
        .await
        .unwrap();

    svc.cancel(&auth, &transfer.id).await.unwrap();
    assert_eq!(first(&svc).status, ShareStatus::Cancelled);
}
