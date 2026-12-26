use super::*;

fn inner(hashes: Vec<Id20>) -> (Arc<Inner>, mpsc::Receiver<Found>, mpsc::Receiver<()>) {
    let (found, found_rx) = mpsc::channel(8);
    let (wake, wake_rx) = mpsc::channel(1);
    (Inner::new(51413, hashes, found, wake), found_rx, wake_rx)
}

fn announce_of(hash: Id20) -> Vec<u8> {
    let group = SocketAddr::from((LSD_V4, LSD_PORT));
    message::build(group, 51413, &[hash], "peer").into_bytes()
}

#[test]
fn announces_from_off_link_sources_are_ignored() {
    let hash = Id20([0x23; 20]);
    let (inner, mut found, _wake) = inner(vec![hash]);
    let datagram = announce_of(hash);
    inner.handle_datagram(&datagram, "8.8.8.8:6771".parse().unwrap());
    assert!(found.try_recv().is_err());
    inner.handle_datagram(&datagram, "127.0.0.1:6771".parse().unwrap());
    assert_eq!(
        found.try_recv().unwrap(),
        (hash, "127.0.0.1:51413".parse().unwrap())
    );
}

#[tokio::test]
async fn a_link_local_peer_keeps_its_interface() {
    let hash = Id20([0x22; 20]);
    let (inner, mut found, _wake) = inner(vec![hash]);
    inner.sources.set(Vec::new());
    let from = SocketAddrV6::new("fe80::1".parse().unwrap(), LSD_PORT, 0, 7);
    inner.handle_datagram(&announce_of(hash), from.into());
    let SocketAddr::V6(peer) = found.try_recv().unwrap().1 else {
        panic!("not IPv6");
    };
    assert_eq!((peer.port(), peer.scope_id()), (51413, 7));
}

#[test]
fn repeated_receive_errors_slow_down_to_a_limit() {
    assert_eq!(recv_pause(1), RECV_ERROR_BACKOFF);
    assert_eq!(recv_pause(2), RECV_ERROR_BACKOFF * 2);
    assert_eq!(recv_pause(9), MAX_RECV_ERROR_BACKOFF);
    assert_eq!(recv_pause(u32::MAX), MAX_RECV_ERROR_BACKOFF);
}

#[tokio::test(start_paused = true)]
async fn adds_within_a_minute_share_one_announce_round() {
    let (wake_tx, mut wake_rx) = mpsc::channel(1);
    let mut tick = tokio::time::interval(ANNOUNCE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await;
    let last = Instant::now();
    wake_tx.try_send(()).unwrap();
    let round = tokio::spawn(async move {
        let full = next_round(&mut wake_rx, &mut tick, last).await;
        (full, wake_rx, tick)
    });
    tokio::time::sleep(Duration::from_secs(10)).await;
    let _ = wake_tx.try_send(());
    tokio::time::sleep(Duration::from_secs(40)).await;
    assert!(!round.is_finished());
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert!(round.is_finished());
    let (full, mut wake_rx, mut tick) = round.await.unwrap();
    assert!(!full);
    let next = tokio::spawn(async move { next_round(&mut wake_rx, &mut tick, last).await });
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(!next.is_finished());
    next.abort();
}

#[tokio::test(start_paused = true)]
async fn torrents_added_after_an_empty_first_round_are_announced_promptly() {
    let (inner, _found, wake_rx) = inner(Vec::new());
    let round = tokio::spawn(announce_loop(None, None, inner.clone(), wake_rx));
    tokio::time::sleep(Duration::from_secs(1)).await;
    inner.add(Id20([0x24; 20]));
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(
        inner.hashes.lock().unannounced.is_empty(),
        "the new torrent waited out the wake interval of an empty round"
    );
    round.abort();
}
