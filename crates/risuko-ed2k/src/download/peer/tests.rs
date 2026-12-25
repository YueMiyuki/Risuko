use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::AtomicU64;

use bytes::BytesMut;
use risuko_util::limiter::RateLimiter;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

use super::*;
use crate::md4::md4;
use crate::partial;
use crate::share::{PartMap, ShareRegistry, SharedFile};
use crate::types::{ED2K_BLOCK_SIZE, ED2K_CHUNK_SIZE};
use crate::upload::{Ed2kUploader, UploadConfig};

struct Fixture {
    data: Vec<u8>,
    hashes: Vec<[u8; 16]>,
    file_hash: [u8; 16],
    context: PeerContext,
    _dir: tempfile::TempDir,
}

// a download of two parts with nothing in it yet
fn fixture() -> Fixture {
    let size = ED2K_CHUNK_SIZE as usize + 1000;
    let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
    let hashes: Vec<[u8; 16]> = data.chunks(ED2K_CHUNK_SIZE as usize).map(md4).collect();
    let file_hash = md4(&hashes.concat());
    let dir = tempfile::tempdir().unwrap();
    let context = context(dir.path(), size as u64, file_hash);
    Fixture {
        data,
        hashes,
        file_hash,
        context,
        _dir: dir,
    }
}

fn context(dir: &std::path::Path, size: u64, file_hash: [u8; 16]) -> PeerContext {
    let target = dir.join("f.bin");
    let parts = PartMap::new(size);
    let mut chunks = ChunkManager::new(partial::part_path(&target), size, file_hash, parts);
    chunks.init_file().unwrap();
    let cancel = CancellationToken::new();
    let store = Store::new(
        chunks,
        partial::met_path(&target),
        Arc::new(AtomicU64::new(0)),
        cancel.clone(),
    );
    PeerContext {
        file_hash,
        client_hash: [1; 16],
        client_port: 4662,
        store: Arc::new(store),
        scheduler: Scheduler::new(cancel.clone(), false),
        proxy: risuko_http::ProxyConnector::direct(),
        throttle: Throttle::unlimited(),
        cancel,
        timeouts: PeerTimeouts::default(),
    }
}

async fn session(context: PeerContext, addr: SocketAddrV4) -> Result<PeerOutcome, PeerError> {
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let candidate = Candidate::new(addr, Origin::Link);
    timeout(
        Duration::from_secs(10),
        run(Arc::new(context), candidate, permit),
    )
    .await
    .expect("the session ends")
}

async fn listen() -> (TcpListener, SocketAddrV4) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(addr) = listener.local_addr().unwrap() else {
        unreachable!("bound to an IPv4 address")
    };
    (listener, addr)
}

async fn request(stream: &mut (impl AsyncRead + Unpin), buf: &mut BytesMut) -> Option<Ed2kPacket> {
    read_frame(stream, buf).await.ok()
}

fn hello_answer() -> Ed2kPacket {
    Ed2kPacket::edonkey(OP_HELLO_ANSWER, vec![0; 26])
}

fn file_status(file_hash: [u8; 16], parts: u8) -> Ed2kPacket {
    let mut status = file_hash.to_vec();
    status.extend_from_slice(&2u16.to_le_bytes());
    status.push(parts);
    Ed2kPacket::edonkey(OP_FILE_STATUS, status)
}

async fn send(stream: &mut TcpStream, packets: impl IntoIterator<Item = Ed2kPacket>) {
    for packet in packets {
        if stream.write_all(&packet.encode()).await.is_err() {
            return;
        }
    }
}

async fn drain(stream: &mut TcpStream) {
    let mut scratch = [0u8; 256];
    while stream.read(&mut scratch).await.is_ok_and(|n| n > 0) {}
}

// a peer that says all of this right after our hello and then only listens
async fn scripted_peer(packets: Vec<Ed2kPacket>) -> SocketAddrV4 {
    let (listener, addr) = listen().await;
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut buf = BytesMut::new();
        request(&mut stream, &mut buf).await;
        send(&mut stream, packets).await;
        drain(&mut stream).await;
    });
    addr
}

fn offering(file_hash: [u8; 16], parts: u8, then: Vec<Ed2kPacket>) -> Vec<Ed2kPacket> {
    let mut packets = vec![hello_answer(), file_status(file_hash, parts)];
    packets.extend(then);
    packets
}

// puts us in its queue at `rank`, then hangs up or keeps quiet
async fn queueing_peer(rank: u16, hang_up: bool, file_hash: [u8; 16]) -> SocketAddrV4 {
    let (listener, addr) = listen().await;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = BytesMut::new();
                while let Some(packet) = request(&mut stream, &mut buf).await {
                    let reply = match packet.opcode {
                        OP_HELLO => hello_answer(),
                        OP_FILE_STATUS_REQUEST => file_status(file_hash, 0b11),
                        OP_SLOT_REQUEST => build_queue_ranking(rank),
                        _ => continue,
                    };
                    send(&mut stream, [reply]).await;
                    if hang_up && packet.opcode == OP_SLOT_REQUEST {
                        return;
                    }
                }
            });
        }
    });
    addr
}

#[tokio::test]
async fn a_queued_session_reports_its_rank_when_it_ends() {
    for (hang_up, rank) in [(true, 42), (false, 3)] {
        let mut fixture = fixture();
        fixture.context.timeouts.queue = Duration::from_millis(300);
        let addr = queueing_peer(rank, hang_up, fixture.file_hash).await;
        let outcome = session(fixture.context, addr).await;
        assert_eq!(outcome, Ok(PeerOutcome::Queued(rank)));
    }
}

#[tokio::test]
async fn a_peer_that_never_answers_is_a_failure() {
    let mut fixture = fixture();
    fixture.context.timeouts.handshake = Duration::from_millis(300);
    let addr = scripted_peer(Vec::new()).await;
    let outcome = session(fixture.context, addr).await;
    assert!(matches!(outcome, Err(PeerError::Failed(_))));
}

#[tokio::test]
async fn a_peer_that_takes_its_slot_back_is_only_asked_again_when_it_forgot_us() {
    let taken = || vec![build_slot_given(), build_slot_taken()];
    let ranked = [taken(), vec![build_queue_ranking(5)]].concat();
    for (then, expected) in [
        (ranked, PeerOutcome::Queued(5)),
        (taken(), PeerOutcome::RateLimited),
    ] {
        let mut fixture = fixture();
        fixture.context.timeouts.request = Duration::from_millis(300);
        fixture.context.timeouts.queue = Duration::from_millis(300);
        let addr = scripted_peer(offering(fixture.file_hash, 0b11, then)).await;
        // one request is left before the next one would count as too soon
        for _ in 0..2 {
            fixture.context.scheduler.may_ask(addr);
        }
        assert_eq!(session(fixture.context, addr).await, Ok(expected));
    }
}

#[tokio::test]
async fn a_peer_with_no_needed_part_is_asked_again_later() {
    let fixture = fixture();
    fixture.context.store.lock().restore_verified(0);
    let addr = scripted_peer(offering(fixture.file_hash, 0b01, Vec::new())).await;
    let outcome = session(fixture.context, addr).await;
    assert_eq!(outcome, Ok(PeerOutcome::NothingNeeded));
}

#[tokio::test]
async fn a_slot_with_nothing_left_to_ask_for_is_given_up_at_once() {
    let mut fixture = fixture();
    let part = build_sending_part(
        &fixture.file_hash,
        ED2K_CHUNK_SIZE,
        &fixture.data[ED2K_CHUNK_SIZE as usize..],
    );
    let then = vec![build_slot_given(), part];
    let addr = scripted_peer(offering(fixture.file_hash, 0b10, then)).await;
    assert!(fixture.context.store.lock().set_hashset(&fixture.hashes));
    fixture.context.timeouts.transfer = Duration::from_millis(500);
    let outcome = session(fixture.context, addr).await;
    assert_eq!(outcome, Ok(PeerOutcome::NothingNeeded));
}

#[tokio::test]
async fn unrequested_data_skips_the_limiter_and_requested_data_waits_for_it() {
    let mut fixture = fixture();
    let rate = 32 * 1024;
    let requested = 8 * 1024;
    let unrequested = vec![0; ED2K_BLOCK_SIZE as usize];
    let then = vec![
        build_slot_given(),
        build_sending_part(&fixture.file_hash, 4 * ED2K_BLOCK_SIZE, &unrequested),
        build_sending_part(&fixture.file_hash, 0, &fixture.data[..requested]),
        build_no_file(&fixture.file_hash),
    ];
    let addr = scripted_peer(offering(fixture.file_hash, 0b11, then)).await;
    fixture.context.throttle = Throttle::new(
        Arc::new(RateLimiter::new(rate)),
        Arc::new(RateLimiter::unlimited()),
    );
    fixture.context.throttle.acquire(rate as usize).await;
    let store = fixture.context.store.clone();
    let started = Instant::now();

    let outcome = session(fixture.context, addr).await;
    assert_eq!(outcome, Ok(PeerOutcome::Finished));
    assert_eq!(store.lock().completed_length(), requested as u64);
    assert!(started.elapsed() >= Duration::from_millis(240));
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn a_queued_source_gives_its_dial_permit_to_the_next_one() {
    let fixture = fixture();
    let addr = queueing_peer(7, false, fixture.file_hash).await;
    let dials = Arc::new(Semaphore::new(1));
    let cancel = fixture.context.cancel.clone();
    let peer = tokio::spawn(run(
        Arc::new(fixture.context),
        Candidate::new(addr, Origin::Link),
        dials.clone().try_acquire_owned().unwrap(),
    ));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(dials.available_permits(), 1);
    assert!(!peer.is_finished(), "the session stays open");
    cancel.cancel();
    assert_eq!(peer.await.unwrap(), Err(cancelled()));
}

#[tokio::test]
async fn a_slot_offered_to_our_listener_is_taken_up_at_once() {
    async fn ask(to: SocketAddrV4, user: [u8; 16], port: u16, hash: [u8; 16]) -> TcpStream {
        let mut stream = TcpStream::connect(to).await.unwrap();
        let hello = Hello {
            user_hash: &user,
            client_id: 0x0100_0007,
            port,
            server: None,
        };
        send(&mut stream, [hello.build(false), build_slot_request(&hash)]).await;
        let mut buf = BytesMut::new();
        for _ in 0..2 {
            request(&mut stream, &mut buf).await.expect("an answer");
        }
        stream
    }

    async fn uploader(user_hash: [u8; 16]) -> (Arc<Ed2kUploader>, Arc<ShareRegistry>) {
        let mut config = UploadConfig::new(user_hash, 0);
        config.bind_addr = Ipv4Addr::LOCALHOST;
        config.max_slots = 1;
        let registry = config.registry.clone();
        (Ed2kUploader::bind(config).await.unwrap(), registry)
    }

    let dir = tempfile::tempdir().unwrap();
    let data = vec![9u8; 5000];
    let hash = md4(&data);
    let shared = dir.path().join("shared.bin");
    std::fs::write(&shared, &data).unwrap();
    let (seeder, _) = uploader(new_user_hash()).await;
    let _share = seeder.share(SharedFile::complete(
        hash,
        "shared.bin",
        data.len() as u64,
        shared,
        Vec::new(),
    ));
    let user = new_user_hash();
    let (listener, registry) = uploader(user).await;
    let seeder_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, seeder.port());

    let holder = ask(seeder_addr, new_user_hash(), 1, hash).await;
    drop(ask(seeder_addr, user, listener.port(), hash).await);

    let mut context = context(dir.path(), data.len() as u64, hash);
    context.client_hash = user;
    context.client_port = listener.port();
    context.timeouts.queue = Duration::from_millis(300);
    let context = Arc::new(context);
    let scheduler = context.scheduler.clone();
    registry.watch_offers(&scheduler);
    let (finished, mut outcomes) = tokio::sync::mpsc::unbounded_channel();
    let shared_context = context.clone();
    let peers = tokio::spawn(scheduler.clone().run(move |candidate, permit| {
        let session = run(shared_context.clone(), candidate, permit);
        let finished = finished.clone();
        async move {
            let outcome = session.await;
            let _ = finished.send(outcome.clone());
            outcome
        }
    }));
    // a high ID in the hello lets the seeder dial us back
    let origin = Origin::Server {
        client_id: 0x0100_0007,
        addr: seeder_addr,
    };
    assert!(scheduler.submit(Candidate::new(seeder_addr, origin)));
    let first = timeout(Duration::from_secs(20), outcomes.recv()).await;
    assert!(
        matches!(first, Ok(Some(Ok(PeerOutcome::Queued(_))))),
        "{first:?}"
    );
    drop(holder);

    timeout(Duration::from_secs(10), context.store.completed())
        .await
        .expect("the offered slot delivers the file long before the next re-ask");
    context.cancel.cancel();
    peers.await.unwrap();
    assert_eq!(context.store.lock().completed_length(), data.len() as u64);
    seeder.shutdown().await;
    listener.shutdown().await;
}
