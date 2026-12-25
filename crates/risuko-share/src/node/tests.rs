use super::*;
use crate::{test_support::direct_addr, util::AbortOnDrop};
use iroh::endpoint::QuicTransportConfig;
use std::time::Duration;

#[test]
fn sweep_removes_only_transfer_dirs() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["send-a", "recv-b", "keep"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
        std::fs::write(dir.path().join(name).join("f"), b"x").unwrap();
    }
    let mut stale = stale_dirs(dir.path());
    stale.sort();
    assert_eq!(
        stale,
        [dir.path().join("recv-b"), dir.path().join("send-a")]
    );
}

#[tokio::test]
async fn the_warmup_task_ends_when_its_guard_is_dropped() {
    let endpoint = endpoint_builder().bind().await.unwrap();
    let task = spawn_online_warmup(endpoint.clone());
    let handle = task.abort_handle();
    tokio::task::yield_now().await;
    assert!(!handle.is_finished());

    drop(AbortOnDrop(task));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !handle.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("warm-up task outlived its guard");
}

#[tokio::test]
async fn test_endpoints_connect_over_loopback_without_relays() {
    const ALPN: &[u8] = b"risuko-share-test";
    let server = endpoint_builder()
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let client = endpoint_builder().bind().await.unwrap();

    let addr = direct_addr(&server).await;
    assert_eq!(addr.relay_urls().count(), 0);
    assert!(addr.ip_addrs().all(|a| a.ip().is_loopback()));

    let accept = tokio::spawn({
        let server = server.clone();
        async move {
            let conn = server.accept().await.unwrap().await.unwrap();
            conn.remote_id()
        }
    });
    let conn = tokio::time::timeout(Duration::from_secs(10), client.connect(addr, ALPN))
        .await
        .expect("connect timed out")
        .unwrap();
    assert_eq!(conn.remote_id(), server.id());
    assert_eq!(accept.await.unwrap(), client.id());
}

// a stalled client sends no ACKs or new credit, so only the initial windows carry data
#[tokio::test]
async fn the_receive_window_holds_a_fast_long_path() {
    const ALPN: &[u8] = b"risuko-share-window-test";
    const PAYLOAD: usize = 3 << 20;
    let server = bind_endpoint().await.unwrap();
    server.set_alpns(vec![ALPN.to_vec()]);
    let addr = direct_addr(&server).await;

    let (asked_tx, asked_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let client = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let endpoint = receive_endpoint_builder().bind().await.unwrap();
            let conn = endpoint.connect(addr, ALPN).await.unwrap();
            let (mut send, _recv) = conn.open_bi().await.unwrap();
            send.write_all(b"?").await.unwrap();
            asked_rx.await.unwrap();
            let _ = release_rx.recv();
        });
    });

    let conn = server.accept().await.unwrap().await.unwrap();
    let (mut send, mut recv) = conn.accept_bi().await.unwrap();
    recv.read_exact(&mut [0u8; 1]).await.unwrap();
    asked_tx.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let written =
        tokio::time::timeout(Duration::from_secs(10), send.write_all(&vec![0u8; PAYLOAD])).await;
    release_tx.send(()).unwrap();
    client.join().unwrap();
    written.expect("the window is too small").unwrap();
}

#[tokio::test]
async fn receive_transport_disallows_peer_streams_and_caps_connection_window() {
    const ALPN: &[u8] = b"risuko-share-cap-test";
    const STREAM_PAYLOAD: usize = 3 << 20;
    let server_transport = QuicTransportConfig::builder().send_window(64 << 20).build();
    let server = endpoint_builder()
        .transport_config(server_transport)
        .bind()
        .await
        .unwrap();
    server.set_alpns(vec![ALPN.to_vec()]);
    let addr = direct_addr(&server).await;

    let (stall_tx, stall_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let client = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let endpoint = receive_endpoint_builder().bind().await.unwrap();
            let conn = endpoint.connect(addr, ALPN).await.unwrap();
            let mut streams = Vec::new();
            for _ in 0..3 {
                let (mut send, recv) = conn.open_bi().await.unwrap();
                send.write_all(b"?").await.unwrap();
                streams.push((send, recv));
            }
            stall_rx.await.unwrap();
            let _ = release_rx.recv();
            drop(streams);
        });
    });

    let conn = server.accept().await.unwrap().await.unwrap();
    let mut sends = Vec::new();
    for _ in 0..3 {
        let (send, mut recv) = conn.accept_bi().await.unwrap();
        recv.read_exact(&mut [0u8; 1]).await.unwrap();
        sends.push(send);
    }

    assert!(
        tokio::time::timeout(Duration::from_millis(200), conn.open_bi())
            .await
            .is_err()
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(200), conn.open_uni())
            .await
            .is_err()
    );

    stall_tx.send(()).unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let chunk = vec![0u8; STREAM_PAYLOAD];
    tokio::time::timeout(Duration::from_secs(10), sends[0].write_all(&chunk))
        .await
        .expect("first stream within connection window")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), sends[1].write_all(&chunk))
        .await
        .expect("second stream within connection window")
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(400), sends[2].write_all(&chunk))
            .await
            .is_err()
    );

    release_tx.send(()).unwrap();
    client.join().unwrap();
    server.close().await;
}
