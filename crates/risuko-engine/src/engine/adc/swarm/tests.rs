use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{timeout, Instant};

use super::{download, Fetch, Tuning};
use crate::engine::adc::download::{content_for_uri, partial_path_for_uri, run_adc_download};
use crate::engine::adc::hub::{Identity, PLAIN, SECURE};
use crate::engine::adc::link::{HubDialect, HubInfo};
use crate::engine::adc::proto;
use crate::engine::adc::session::MAX_HUB_RECONNECTS;
use crate::engine::adc::worker::TREES_ACCEPTED;
use crate::engine::job::Job;
use crate::engine::segmented::{blockcheck, map_path_for, part_path_for, read_map};

#[derive(Clone)]
struct MockUser {
    sid: &'static str,
    port: u16,
    active: bool,
    secure: bool,
    has: bool,
}

#[derive(Clone, Default)]
struct HubBehaviour {
    nick_taken: usize,
    password: bool,
    refuse_secure: bool,
    silent: bool,
    drops: usize,
    stay: Duration,
    farewell: &'static str,
    greeting: &'static str,
    refused: std::ops::Range<usize>,
    refusal: &'static str,
    ends_after_request: bool,
}

struct MockHub {
    port: u16,
    logins: Arc<AtomicUsize>,
    searches: Arc<AtomicUsize>,
    protocols: Arc<Mutex<Vec<String>>>,
    ids: Arc<Mutex<Vec<String>>>,
}

#[derive(Clone, Default)]
struct PeerBehaviour {
    slots_full: usize,
    slots_full_at: Option<usize>,
    not_available: bool,
    cut_after: Option<usize>,
    corrupt: bool,
    corrupt_block: Option<u64>,
    no_leaves: bool,
    delay: Duration,
}

struct MockPeer {
    port: u16,
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<(u64, u64)>>>,
}

impl MockPeer {
    fn requests(&self) -> Vec<(u64, u64)> {
        self.requests.lock().unwrap().clone()
    }
}

async fn read_line(sock: &mut TcpStream) -> Option<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if sock.read(&mut byte).await.ok()? == 0 {
            return None;
        }
        if byte[0] == b'\n' {
            return Some(String::from_utf8_lossy(&line).into_owned());
        }
        line.push(byte[0]);
    }
}

fn sample(len: usize) -> Arc<Vec<u8>> {
    Arc::new((0..len).map(|i| (i * 13 + 5) as u8).collect())
}

fn tth_of(data: &[u8]) -> String {
    proto::base32(&blockcheck::block_hash(data))
}

async fn hub(users: Vec<MockUser>, tth: String, size: u64, behaviour: HubBehaviour) -> MockHub {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = MockHub {
        port: listener.local_addr().unwrap().port(),
        logins: Arc::new(AtomicUsize::new(0)),
        searches: Arc::new(AtomicUsize::new(0)),
        protocols: Arc::new(Mutex::new(Vec::new())),
        ids: Arc::new(Mutex::new(Vec::new())),
    };
    let ids = mock.ids.clone();
    let (logins, searches, protocols) = (
        mock.logins.clone(),
        mock.searches.clone(),
        mock.protocols.clone(),
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let (users, tth, behaviour) = (users.clone(), tth.clone(), behaviour.clone());
            let (logins, searches, protocols) =
                (logins.clone(), searches.clone(), protocols.clone());
            let ids = ids.clone();
            tokio::spawn(async move {
                let Some(hello) = read_line(&mut sock).await else {
                    return;
                };
                assert_eq!(hello, "HSUP ADBASE ADTIGR");
                let _ = sock
                    .write_all(b"ISUP ADBASE ADTIGR\nISID AAAB\nIINF CT32 NIhub\n")
                    .await;
                let Some(info) = read_line(&mut sock).await else {
                    return;
                };
                assert!(info.starts_with("BINF AAAB ID"), "{info}");
                assert!(
                    info.contains(" PD") && info.contains(" NIRisuko-"),
                    "{info}"
                );
                let login = logins.fetch_add(1, Ordering::Relaxed);
                let id = info.split(' ').find_map(|word| word.strip_prefix("ID"));
                ids.lock().unwrap().push(id.unwrap().to_string());
                if login < behaviour.nick_taken {
                    let _ = sock.write_all(b"ISTA 222 Nick\\staken\n").await;
                    return;
                }
                if behaviour.password {
                    let _ = sock.write_all(b"IGPA AAAAAAAAAAAAAAAA\n").await;
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    return;
                }
                if behaviour.refused.contains(&login) {
                    tokio::time::sleep(behaviour.stay).await;
                    let _ = sock.write_all(behaviour.refusal.as_bytes()).await;
                    return;
                }
                let _ = sock.write_all(behaviour.greeting.as_bytes()).await;
                for user in &users {
                    let mut line =
                        format!("BINF {} ID{}CID NIuser\\s{}", user.sid, user.sid, user.sid);
                    if user.active {
                        line.push_str(" I4127.0.0.1");
                    }
                    let features: Vec<&str> = [(user.active, "TCP4"), (user.secure, "ADC0")]
                        .into_iter()
                        .filter(|(on, _)| *on)
                        .map(|(_, name)| name)
                        .collect();
                    line.push_str(&format!(" SU{}\n", features.join(",")));
                    let _ = sock.write_all(line.as_bytes()).await;
                }
                let _ = sock.write_all(format!("{info}\n").as_bytes()).await;
                if login < behaviour.drops {
                    tokio::time::sleep(behaviour.stay).await;
                    let _ = sock.write_all(behaviour.farewell.as_bytes()).await;
                    // Windows drops the farewell when the socket closes with something unread
                    let _ = sock.shutdown().await;
                    while read_line(&mut sock).await.is_some() {}
                    return;
                }
                while let Some(line) = read_line(&mut sock).await {
                    let words: Vec<&str> = line.split(' ').collect();
                    if words[0] == "FSCH" {
                        searches.fetch_add(1, Ordering::Relaxed);
                        assert!(
                            words.contains(&"+TCP4")
                                && words.contains(&format!("TR{tth}").as_str()),
                            "{line}"
                        );
                        let token = words
                            .iter()
                            .find_map(|word| word.strip_prefix("TO"))
                            .unwrap();
                        for user in users.iter().filter(|user| user.has) {
                            let reply = format!(
                                "DRES {} AAAB FN/share/a\\sfile.bin SI{size} SL1 TO{token} TR{tth}\n",
                                user.sid
                            );
                            let _ = sock.write_all(reply.as_bytes()).await;
                        }
                    } else if words[0] == "DRCM" {
                        let (sid, protocol, token) = (words[2], words[3], words[4]);
                        protocols.lock().unwrap().push(protocol.to_string());
                        if behaviour.silent {
                            continue;
                        }
                        let user = users.iter().find(|user| user.sid == sid).unwrap();
                        let reply = if behaviour.refuse_secure && protocol == SECURE {
                            format!("DSTA {sid} AAAB 141 Protocol\\sunsupported PR{protocol} TO{token}\n")
                        } else {
                            format!("DCTM {sid} AAAB {protocol} {} {token}\n", user.port)
                        };
                        let _ = sock.write_all(reply.as_bytes()).await;
                        if behaviour.ends_after_request {
                            break;
                        }
                    }
                }
                let _ = sock.write_all(behaviour.farewell.as_bytes()).await;
            });
        }
    });
    mock
}

async fn peer(data: Arc<Vec<u8>>, behaviour: PeerBehaviour) -> MockPeer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock = MockPeer {
        port: listener.local_addr().unwrap().port(),
        connections: Arc::new(AtomicUsize::new(0)),
        requests: Arc::new(Mutex::new(Vec::new())),
    };
    let (connections, requests) = (mock.connections.clone(), mock.requests.clone());
    let asked = Arc::new(AtomicUsize::new(0));
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            connections.fetch_add(1, Ordering::Relaxed);
            let (data, behaviour) = (data.clone(), behaviour.clone());
            let (requests, asked) = (requests.clone(), asked.clone());
            tokio::spawn(async move {
                if read_line(&mut sock).await.as_deref() != Some("CSUP ADBASE ADTIGR") {
                    return;
                }
                let _ = sock.write_all(b"CSUP ADBASE ADTIGR\n").await;
                let Some(info) = read_line(&mut sock).await else {
                    return;
                };
                assert!(
                    info.starts_with("CINF ID") && info.contains(" TO"),
                    "{info}"
                );
                let _ = sock.write_all(b"CINF IDPEERCID\n").await;
                while let Some(line) = read_line(&mut sock).await {
                    let words: Vec<&str> = line.split(' ').collect();
                    if words[1] == "tthl" {
                        assert_eq!(&words[3..], ["0", "-1"], "{line}");
                        if behaviour.no_leaves {
                            let _ = sock.write_all(b"CSTA 151 File\\snot\\savailable\n").await;
                            continue;
                        }
                        let leaves: Vec<u8> =
                            data.chunks(1024).flat_map(blockcheck::block_hash).collect();
                        let head = format!("CSND tthl {} 0 {}\n", words[2], leaves.len());
                        let _ = sock.write_all(head.as_bytes()).await;
                        let _ = sock.write_all(&leaves).await;
                        continue;
                    }
                    assert_eq!((words[0], words[1]), ("CGET", "file"), "{line}");
                    let start: u64 = words[3].parse().unwrap();
                    let len: u64 = words[4].parse().unwrap();
                    let turn = asked.fetch_add(1, Ordering::Relaxed);
                    if turn < behaviour.slots_full || behaviour.slots_full_at == Some(turn) {
                        let _ = sock.write_all(b"CSTA 153 Slots\\sfull\n").await;
                        continue;
                    }
                    if behaviour.not_available {
                        let _ = sock.write_all(b"CSTA 151 File\\snot\\savailable\n").await;
                        continue;
                    }
                    requests.lock().unwrap().push((start, start + len));
                    tokio::time::sleep(behaviour.delay).await;
                    let mut body = data[start as usize..(start + len) as usize].to_vec();
                    for (offset, byte) in body.iter_mut().enumerate() {
                        let block = (start + offset as u64) / 1024;
                        if behaviour.corrupt || behaviour.corrupt_block == Some(block) {
                            *byte ^= 0xff;
                        }
                    }
                    let head = format!("CSND file {} {start} {len}\n", words[2]);
                    let _ = sock.write_all(head.as_bytes()).await;
                    match behaviour.cut_after {
                        Some(keep) if turn == behaviour.slots_full => {
                            let _ = sock.write_all(&body[..keep.min(body.len())]).await;
                            return;
                        }
                        _ => {
                            let _ = sock.write_all(&body).await;
                        }
                    }
                }
            });
        }
    });
    mock
}

fn user(sid: &'static str, peer: &MockPeer) -> MockUser {
    MockUser {
        sid,
        port: peer.port,
        active: true,
        secure: false,
        has: true,
    }
}

fn fast() -> Tuning {
    Tuning {
        segment: 16,
        result_wait: Duration::from_millis(150),
        request_wait: Duration::from_millis(300),
        slot_retry: Duration::from_millis(30),
        retry_base: Duration::from_millis(10),
        body_timeout: Duration::from_secs(2),
        tick: Duration::from_millis(20),
        steady_session: Duration::from_secs(60),
        kick_wait: Duration::from_millis(10),
    }
}

async fn run(hub: &MockHub, data: &[u8], out: &Path, tuning: Tuning) -> Result<PathBuf, String> {
    let job = Job::new(Vec::new(), "", Default::default());
    let fetch = Fetch {
        hub: HubInfo {
            host: "127.0.0.1".into(),
            port: hub.port,
            tls: false,
            dialect: HubDialect::Adc,
            keyprint: None,
        },
        tth: tth_of(data),
        map_id: format!("urn:tree:tiger:{}", tth_of(data)),
        size: data.len() as u64,
        named_path: out,
        out_path: out,
        auto_rename: true,
        identity: Identity::new([1u8; 24]),
        tuning,
    };
    download(&job, fetch, risuko_http::ProxyConnector::direct()).await
}

fn covered(ranges: &[(u64, u64)]) -> u64 {
    ranges.iter().map(|(a, b)| b - a).sum()
}

#[tokio::test]
async fn downloads_a_file_from_a_user_found_by_its_hash() {
    let data = sample(100);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        100,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let saved = run(&hub, &data, &out, fast()).await.unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), *data);
    assert_eq!(covered(&source.requests()), 100);
    assert_eq!(hub.searches.load(Ordering::Relaxed), 1);
    assert_eq!(*hub.protocols.lock().unwrap(), vec![PLAIN.to_string()]);
    assert!(!part_path_for(&out).exists());
    assert!(!map_path_for(&part_path_for(&out)).exists());
}

#[tokio::test]
async fn two_users_share_the_file() {
    let data = sample(160);
    let slow = PeerBehaviour {
        delay: Duration::from_millis(10),
        ..PeerBehaviour::default()
    };
    let (a, b) = (
        peer(data.clone(), slow.clone()).await,
        peer(data.clone(), slow).await,
    );
    let hub = hub(
        vec![user("AAAC", &a), user("AAAD", &b)],
        tth_of(&data),
        160,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    run(&hub, &data, &out, fast()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert!(!a.requests().is_empty() && !b.requests().is_empty());
    assert_eq!(covered(&a.requests()) + covered(&b.requests()), 160);
}

#[tokio::test]
async fn a_user_with_no_free_slot_is_asked_again() {
    let data = sample(40);
    let source = peer(
        data.clone(),
        PeerBehaviour {
            slots_full: 2,
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        40,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    run(&hub, &data, &out, fast()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(source.connections.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn a_file_nobody_has_is_reported_after_a_few_searches() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let mut absent = user("AAAC", &source);
    absent.has = false;
    let hub = hub(vec![absent], tth_of(&data), 40, HubBehaviour::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
        .await
        .unwrap_err();
    assert_eq!(err, "no source has the requested file");
    assert_eq!(hub.searches.load(Ordering::Relaxed), 3);
}

#[tokio::test]
async fn users_who_cannot_accept_connections_are_reported_as_such() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let mut passive = user("AAAC", &source);
    passive.active = false;
    let hub = hub(vec![passive], tth_of(&data), 40, HubBehaviour::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
        .await
        .unwrap_err();
    assert!(err.contains("cannot accept incoming connections"), "{err}");
    assert!(hub.protocols.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_taken_nickname_is_replaced_and_a_password_hub_is_explained() {
    let data = sample(24);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let crowded = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        24,
        HubBehaviour {
            nick_taken: 2,
            ..HubBehaviour::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    run(&crowded, &data, &dir.path().join("f.bin"), fast())
        .await
        .unwrap();
    assert_eq!(crowded.logins.load(Ordering::Relaxed), 3);

    let private = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        24,
        HubBehaviour {
            password: true,
            ..HubBehaviour::default()
        },
    )
    .await;
    let err = run(&private, &data, &dir.path().join("g.bin"), fast())
        .await
        .unwrap_err();
    assert!(err.contains("registered users"), "{err}");
}

#[tokio::test]
async fn without_a_hash_tree_bad_data_is_caught_at_the_end_and_thrown_away() {
    let data = sample(40);
    let source = peer(
        data.clone(),
        PeerBehaviour {
            corrupt: true,
            no_leaves: true,
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        40,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let err = run(&hub, &data, &out, fast()).await.unwrap_err();
    assert!(err.contains("does not match"), "{err}");
    assert!(!out.exists());
    assert!(!part_path_for(&out).exists());
    assert!(!map_path_for(&part_path_for(&out)).exists());
}

fn blocks_tuning() -> Tuning {
    Tuning {
        segment: 1024,
        ..fast()
    }
}

#[tokio::test]
async fn a_user_sending_bad_data_is_dropped_and_the_file_still_completes() {
    let data = sample(8 * 1024);
    let liar = peer(
        data.clone(),
        PeerBehaviour {
            corrupt: true,
            ..PeerBehaviour::default()
        },
    )
    .await;
    let honest = peer(
        data.clone(),
        PeerBehaviour {
            delay: Duration::from_millis(5),
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &liar), user("AAAD", &honest)],
        tth_of(&data),
        data.len() as u64,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    run(&hub, &data, &out, blocks_tuning()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(liar.requests().len(), 1, "{:?}", liar.requests());
    assert_eq!(covered(&honest.requests()), 8 * 1024);
    assert_eq!(hub.searches.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn one_bad_block_costs_only_that_block_and_the_rest_is_kept_for_the_next_run() {
    let data = sample(4 * 1024);
    let flawed = peer(
        data.clone(),
        PeerBehaviour {
            corrupt_block: Some(2),
            ..PeerBehaviour::default()
        },
    )
    .await;
    let first = hub(
        vec![user("AAAC", &flawed)],
        tth_of(&data),
        data.len() as u64,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let quick = Tuning {
        result_wait: Duration::from_millis(40),
        ..blocks_tuning()
    };
    let err = run(&first, &data, &out, quick).await.unwrap_err();
    assert!(err.contains("does not match"), "{err}");
    let part = part_path_for(&out);
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(map_path_for(&part)).unwrap()).unwrap();
    assert_eq!(saved["done"], serde_json::json!([[0, 2048]]));

    let clean = peer(data.clone(), PeerBehaviour::default()).await;
    let second = hub(
        vec![user("AAAC", &clean)],
        tth_of(&data),
        data.len() as u64,
        HubBehaviour::default(),
    )
    .await;
    run(&second, &data, &out, blocks_tuning()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(clean.requests(), vec![(2048, 3072), (3072, 4096)]);
}

#[tokio::test]
async fn a_block_damaged_on_disk_is_found_and_fetched_again() {
    let data = sample(4 * 1024);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let part = part_path_for(&out);
    let mut on_disk = data.to_vec();
    on_disk[1024..2048].fill(0);
    std::fs::write(&part, &on_disk).unwrap();
    let id = format!("urn:tree:tiger:{}", tth_of(&data));
    std::fs::write(
        map_path_for(&part),
        serde_json::json!({ "size": 4096, "urn": id, "done": [[0, 4096]] }).to_string(),
    )
    .unwrap();
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        4096,
        HubBehaviour::default(),
    )
    .await;
    run(&hub, &data, &out, blocks_tuning()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(source.requests(), vec![(1024, 2048)]);
}

#[tokio::test]
async fn a_finished_file_that_is_already_right_needs_no_hub() {
    let data = sample(3000);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let part = part_path_for(&out);
    std::fs::write(&part, &*data).unwrap();
    let id = format!("urn:tree:tiger:{}", tth_of(&data));
    std::fs::write(
        map_path_for(&part),
        serde_json::json!({ "size": 3000, "urn": id, "done": [[0, 3000]] }).to_string(),
    )
    .unwrap();
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        3000,
        HubBehaviour::default(),
    )
    .await;
    run(&hub, &data, &out, blocks_tuning()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(hub.logins.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_damaged_finished_file_starts_over_when_nobody_has_the_hash_tree() {
    let data = sample(3000);
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let part = part_path_for(&out);
    std::fs::write(&part, vec![0u8; 3000]).unwrap();
    let id = format!("urn:tree:tiger:{}", tth_of(&data));
    std::fs::write(
        map_path_for(&part),
        serde_json::json!({ "size": 3000, "urn": id, "done": [[0, 3000]] }).to_string(),
    )
    .unwrap();
    let source = peer(
        data.clone(),
        PeerBehaviour {
            no_leaves: true,
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        3000,
        HubBehaviour::default(),
    )
    .await;
    run(&hub, &data, &out, blocks_tuning()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(covered(&source.requests()), 3000);
}

#[tokio::test]
async fn a_refused_encrypted_connection_is_retried_in_plain() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let mut secure = user("AAAC", &source);
    secure.secure = true;
    let hub = hub(
        vec![secure],
        tth_of(&data),
        40,
        HubBehaviour {
            refuse_secure: true,
            ..HubBehaviour::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    run(&hub, &data, &out, fast()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    assert_eq!(
        *hub.protocols.lock().unwrap(),
        vec![SECURE.to_string(), PLAIN.to_string()]
    );
}

#[tokio::test]
async fn a_dropped_connection_continues_where_it_stopped() {
    let data = sample(48);
    let source = peer(
        data.clone(),
        PeerBehaviour {
            cut_after: Some(5),
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        48,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    run(&hub, &data, &out, fast()).await.unwrap();
    assert_eq!(std::fs::read(&out).unwrap(), *data);
    let requests = source.requests();
    assert_eq!(requests[0], (0, 16));
    assert_eq!(requests[1].0, 5);
    assert_eq!(covered(&requests), 16 + 43);
}

#[tokio::test]
async fn users_who_never_connect_or_stopped_sharing_end_the_download_with_a_reason() {
    let data = sample(24);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let silent = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        24,
        HubBehaviour {
            silent: true,
            ..HubBehaviour::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let quick = Tuning {
        request_wait: Duration::from_millis(40),
        result_wait: Duration::from_millis(60),
        ..fast()
    };
    let err = run(&silent, &data, &dir.path().join("f.bin"), quick)
        .await
        .unwrap_err();
    assert!(err.contains("did not open a connection"), "{err}");

    let gone = peer(
        data.clone(),
        PeerBehaviour {
            not_available: true,
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &gone)],
        tth_of(&data),
        24,
        HubBehaviour::default(),
    )
    .await;
    let err = run(&hub, &data, &dir.path().join("g.bin"), quick)
        .await
        .unwrap_err();
    assert!(err.contains("no longer shares"), "{err}");
}

async fn start(uri: &str) -> (Result<PathBuf, String>, u64) {
    let dir = tempfile::tempdir().unwrap();
    let job = job_for(uri, dir.path());
    let result = run_adc_download(&job).await;
    (result, job.progress.total.load(Ordering::Relaxed))
}

fn job_for(uri: &str, dir: &Path) -> Job {
    Job::new(
        vec![uri.to_string()],
        dir.to_str().unwrap(),
        serde_json::Map::new(),
    )
}

#[tokio::test]
async fn links_that_cannot_work_are_refused_with_the_reason() {
    let tth = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG";
    assert!(start("magnet:?xt=urn:btih:abcd").await.0.is_err());
    let (hub_only, _) = start("adc://hub.example.com:411").await;
    assert!(hub_only.unwrap_err().contains("names a hub but no file"));
    let (no_hash, _) = start("adc://hub.example.com:411/?dn=a.bin&xl=5").await;
    assert!(no_hash.unwrap_err().contains("missing TTH"));
    let (no_size, _) = start(&format!("adc://hub.example.com:411/?TTH={tth}&dn=a.bin")).await;
    assert!(no_size.unwrap_err().contains("missing xl/size"));
    let (old, total) = start(&format!(
        "dchub://hub.example.com:411/?TTH={tth}&xl=42&dn=a.bin"
    ))
    .await;
    assert!(old.unwrap_err().contains("NMDC"));
    assert_eq!(total, 42);
}

#[tokio::test]
async fn downloads_from_one_hub_log_in_with_their_own_identity() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        40,
        HubBehaviour::default(),
    )
    .await;
    let uri = format!(
        "adc://127.0.0.1:{}/?TTH={}&xl=40&dn=a.bin",
        hub.port,
        tth_of(&data)
    );
    for _ in 0..2 {
        let dir = tempfile::tempdir().unwrap();
        run_adc_download(&job_for(&uri, dir.path())).await.unwrap();
    }
    let ids = hub.ids.lock().unwrap().clone();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn a_hub_session_that_lasted_does_not_use_up_the_reconnects() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let flaky = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        40,
        HubBehaviour {
            drops: 5,
            stay: Duration::from_millis(80),
            ..HubBehaviour::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let tuning = Tuning {
        steady_session: Duration::from_millis(40),
        ..fast()
    };
    run(&flaky, &data, &dir.path().join("f.bin"), tuning)
        .await
        .unwrap();
    assert_eq!(flaky.logins.load(Ordering::Relaxed), 6);
}

#[tokio::test]
async fn a_hub_that_drops_every_login_is_given_up_on() {
    let data = sample(40);
    let hub = hub(
        Vec::new(),
        tth_of(&data),
        40,
        HubBehaviour {
            drops: usize::MAX,
            ..HubBehaviour::default()
        },
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("f.bin");
    let err = timeout(Duration::from_secs(5), run(&hub, &data, &out, fast()))
        .await
        .expect("the reconnects run out")
        .unwrap_err();
    assert!(err.contains("hub"), "{err}");
    assert_eq!(hub.logins.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn a_kicked_session_waits_before_it_comes_back_and_stays_away_when_told() {
    for (farewell, logins) in [
        ("IQUI AAAB MSspam\n", 4),
        ("IQUI AAAB TL0 MSspam\n", 4),
        ("IQUI AAAB TL-1 MSspam\n", 1),
        ("ISTA 231 banned TL86400\n", 1),
    ] {
        let data = sample(40);
        let behaviour = HubBehaviour {
            drops: usize::MAX,
            stay: Duration::from_millis(80),
            farewell,
            ..HubBehaviour::default()
        };
        let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let tuning = Tuning {
            steady_session: Duration::from_millis(40),
            result_wait: Duration::from_secs(5),
            ..fast()
        };
        let err = timeout(Duration::from_secs(5), run(&hub, &data, &out, tuning))
            .await
            .expect("kicks use up the reconnects")
            .unwrap_err();
        assert!(err.contains("spam") || err.contains("banned"), "{err}");
        assert_eq!(hub.logins.load(Ordering::Relaxed), logins, "{farewell}");
    }
}

fn is_a_ban(error: &str) -> bool {
    let code = crate::engine::error_code::classify_error(error, "adc").to_string();
    code == "560" && crate::engine::policy::is_permanent_error(Some(&code))
}

#[tokio::test]
async fn a_refused_login_waits_as_long_as_the_hub_says() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let slow_login = Duration::from_millis(500);
    for drops in [0, 1] {
        let behaviour = HubBehaviour {
            drops,
            refused: drops..drops + 1,
            refusal: "ISTA 232 banned TL1\n",
            stay: slow_login,
            greeting: "IQUI ZZZZ MSbye\n",
            ..HubBehaviour::default()
        };
        let hub = hub(vec![user("AAAC", &source)], tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let tuning = Tuning {
            result_wait: Duration::from_secs(5),
            ..fast()
        };
        let started = Instant::now();
        run(&hub, &data, &dir.path().join("f.bin"), tuning)
            .await
            .unwrap();
        let waits = slow_login * (drops as u32 + 1) + Duration::from_secs(1);
        assert!(started.elapsed() >= waits, "{drops}");
        assert_eq!(hub.logins.load(Ordering::Relaxed), drops + 2);
    }
}

#[tokio::test]
async fn the_download_does_not_end_before_the_hub_may_be_asked_again() {
    let data = sample(40);
    let last = MAX_HUB_RECONNECTS as usize;
    let behaviour = HubBehaviour {
        drops: last,
        refused: last..usize::MAX,
        refusal: "ISTA 232 full TL1\n",
        ..HubBehaviour::default()
    };
    let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
    let dir = tempfile::tempdir().unwrap();
    let started = Instant::now();
    let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
        .await
        .unwrap_err();
    assert!(err.contains("full"), "{err}");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(hub.logins.load(Ordering::Relaxed), last + 1);
}

#[tokio::test]
async fn a_hub_that_wants_to_be_left_alone_is_not_asked_again() {
    for (refused, refusal, farewell, logins) in [
        (0..usize::MAX, "ISTA 231 banned\n", "", 1),
        (0..usize::MAX, "ISTA 232 no\\sproxy TL86400\n", "", 1),
        (0..usize::MAX, "IQUI AAAB TL-1 MSbanned\n", "", 1),
        (
            1..usize::MAX,
            "ISTA 232 banned TL-1\n",
            "IQUI AAAB TL0\n",
            2,
        ),
    ] {
        let data = sample(40);
        let behaviour = HubBehaviour {
            drops: usize::MAX,
            farewell,
            refused,
            refusal,
            ..HubBehaviour::default()
        };
        let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap_err();
        assert!(is_a_ban(&err), "{err}");
        assert_eq!(hub.logins.load(Ordering::Relaxed), logins, "{refusal}");
    }
}

#[tokio::test]
async fn a_ban_during_a_transfer_is_still_the_reason_after_the_transfer_failed() {
    let data = sample(40);
    let source = peer(
        data.clone(),
        PeerBehaviour {
            cut_after: Some(4),
            ..PeerBehaviour::default()
        },
    )
    .await;
    let behaviour = HubBehaviour {
        ends_after_request: true,
        farewell: "IQUI AAAB TL-1 MSspam\n",
        ..HubBehaviour::default()
    };
    let hub = hub(vec![user("AAAC", &source)], tth_of(&data), 40, behaviour).await;
    let dir = tempfile::tempdir().unwrap();
    let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
        .await
        .unwrap_err();
    assert_eq!(source.requests().len(), 1);
    assert!(is_a_ban(&err), "{err}");
}

#[tokio::test]
async fn waiting_for_the_hub_can_be_cancelled() {
    let data = sample(40);
    let behaviour = HubBehaviour {
        refused: 0..usize::MAX,
        refusal: "ISTA 232 banned TL600\n",
        ..HubBehaviour::default()
    };
    let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
    let dir = tempfile::tempdir().unwrap();
    let uri = format!(
        "adc://127.0.0.1:{}/?TTH={}&xl=40&dn=a.bin",
        hub.port,
        tth_of(&data)
    );
    let job = job_for(&uri, dir.path());
    let waiting = run_adc_download(&job);
    tokio::pin!(waiting);
    while hub.logins.load(Ordering::Relaxed) == 0 {
        let step = timeout(Duration::from_millis(20), &mut waiting).await;
        assert!(step.is_err(), "{step:?}");
    }
    assert!(timeout(Duration::from_millis(200), &mut waiting)
        .await
        .is_err());
    assert_eq!(hub.logins.load(Ordering::Relaxed), 1);
    job.cancel.cancel();
    let stopped = timeout(Duration::from_secs(5), waiting).await.unwrap();
    assert_eq!(stopped.unwrap_err(), "cancelled");
}

#[tokio::test]
async fn a_user_starts_with_a_small_piece_and_keeps_its_pace_when_asked_again() {
    const HALF: u64 = 512 * 1024;
    let data = sample(6 * 1024 * 1024);
    let source = peer(
        data.clone(),
        PeerBehaviour {
            slots_full_at: Some(1),
            ..PeerBehaviour::default()
        },
    )
    .await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        data.len() as u64,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let tuning = Tuning {
        segment: 4 * 1024 * 1024,
        body_timeout: Duration::from_secs(30),
        ..fast()
    };
    run(&hub, &data, &dir.path().join("f.bin"), tuning)
        .await
        .unwrap();
    assert_eq!(
        source.requests(),
        vec![(0, HALF), (HALF, 9 * HALF), (9 * HALF, 12 * HALF)]
    );
}

#[tokio::test]
async fn the_name_picked_for_the_task_names_the_finished_file() {
    let data = sample(40);
    let source = peer(data.clone(), PeerBehaviour::default()).await;
    let hub = hub(
        vec![user("AAAC", &source)],
        tth_of(&data),
        40,
        HubBehaviour::default(),
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let uri = format!(
        "adc://127.0.0.1:{}/?TTH={}&xl=40&dn=a.bin",
        hub.port,
        tth_of(&data)
    );
    let mut options = serde_json::Map::new();
    options.insert("out".into(), "mine.bin".into());
    let job = Job::new(vec![uri], dir.path().to_str().unwrap(), options);
    let saved = run_adc_download(&job).await.unwrap();
    assert_eq!(saved, dir.path().join("mine.bin"));
    assert_eq!(std::fs::read(saved).unwrap(), *data);
}

#[tokio::test]
async fn a_partial_names_its_file_before_the_hub_is_reached() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let data = sample(40);
    let dir = tempfile::tempdir().unwrap();
    let uri = format!(
        "adc://127.0.0.1:{port}/?TTH={}&xl=40&dn=a.bin",
        tth_of(&data)
    );
    run_adc_download(&job_for(&uri, dir.path()))
        .await
        .unwrap_err();
    let map = std::fs::read(map_path_for(&dir.path().join("a.bin.part"))).unwrap();
    let (size, urn) = content_for_uri(&uri).unwrap();
    let done = read_map(&map, size, &urn).unwrap();
    assert_eq!(done.total(), 0);
}

#[tokio::test]
#[ignore = "needs a live hub: set ADC_INTEROP_HUB and ADC_INTEROP_FILE"]
async fn interop_download_from_a_live_hub() {
    let hub = std::env::var("ADC_INTEROP_HUB").expect("ADC_INTEROP_HUB");
    let file = std::env::var("ADC_INTEROP_FILE").expect("ADC_INTEROP_FILE");
    let data = std::fs::read(&file).unwrap();
    let separator = if hub.contains('?') { '&' } else { '?' };
    let uri = format!(
        "{hub}{separator}TTH={}&xl={}&dn=copy.bin",
        tth_of(&data),
        data.len()
    );
    let dir = tempfile::tempdir().unwrap();
    let job = job_for(&uri, dir.path());
    let saved = run_adc_download(&job).await.unwrap();
    assert_eq!(std::fs::read(saved).unwrap(), data);
    let completed = job.progress.completed.load(Ordering::Relaxed);
    assert_eq!(completed, data.len() as u64);
    assert_eq!(
        TREES_ACCEPTED.load(Ordering::Relaxed),
        1,
        "the live peer should have supplied a usable hash tree"
    );
}

#[test]
fn the_partial_file_is_named_after_the_link() {
    let tth = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG";
    assert_eq!(
        partial_path_for_uri(&format!("adc://h:411/?TTH={tth}&xl=5&dn=a%2Fb.bin"), "/d"),
        Some(PathBuf::from("/d/a_b.bin.part"))
    );
    assert_eq!(
        partial_path_for_uri(&format!("adc://h:411/?TTH={tth}&xl=5"), "/d"),
        Some(PathBuf::from(format!("/d/{tth}.part")))
    );
    assert_eq!(partial_path_for_uri("adc://h:411/?dn=a.bin", "/d"), None);
    assert_eq!(partial_path_for_uri("adc://h:411", "/d"), None);
}
