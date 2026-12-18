#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use common::{noise, read_head, sha256, Engine, Origin};
use risuko_bt::create::{create_torrent, CreateOptions};
use risuko_bt::session::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ListenerOptions, Session, SessionOptions,
};
use serde_json::json;

#[test]
fn a_killed_http_download_resumes_to_the_same_bytes() {
    let payload = Arc::new(noise(48 * 1024 * 1024, 7));
    let wanted = sha256(&payload);
    let origin = Origin::start(
        HashMap::from([("big.bin".to_string(), payload.clone())]),
        Duration::from_millis(12),
    );
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("downloads");
    let target = downloads.join("big.bin");
    let mut engine = Engine::new(root.path(), &downloads);
    let add = |engine: &Engine| {
        let options = json!({ "dir": downloads, "out": "big.bin" });
        let params = json!([[origin.url("big.bin")], options]);
        let gid = engine.call("addUri", params).unwrap();
        gid.as_str().unwrap().to_string()
    };

    engine.start();
    let mut gid = add(&engine);
    for (round, millis) in [40, 350, 150, 500, 250, 90].into_iter().enumerate() {
        std::thread::sleep(Duration::from_millis(millis));
        if round == 3 {
            engine.call("pause", json!([gid])).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while engine.status(&gid).as_deref() != Some("paused") {
                assert!(Instant::now() < deadline, "the pause never took hold");
                std::thread::sleep(Duration::from_millis(10));
            }
            engine.call("unpause", json!([gid])).unwrap();
            std::thread::sleep(Duration::from_millis(60));
        }
        engine.kill();
        if target.exists() {
            let bytes = std::fs::read(&target).unwrap();
            assert_eq!(sha256(&bytes), wanted, "a torn file under the final name");
        }
        engine.start();
        gid = engine.resume(&gid, add);
    }
    engine.wait_until_complete(&gid);

    engine.kill();
    assert!(target.exists());
    // A kill just after the rename, before the session is saved, fetches a second copy
    for entry in std::fs::read_dir(&downloads).unwrap() {
        let path = entry.unwrap().path();
        let kind = path.extension().unwrap();
        if kind == "tmp" {
            continue;
        }
        assert_eq!(kind, "bin", "{path:?} is left behind");
        assert_eq!(sha256(&std::fs::read(&path).unwrap()), wanted, "{path:?}");
    }
}

#[test]
fn a_download_killed_while_paused_fetches_only_the_rest() {
    const MIB: u64 = 1024 * 1024;
    let payload = Arc::new(noise(32 * MIB as usize, 5));
    let origin = Origin::start(
        HashMap::from([("big.bin".to_string(), payload.clone())]),
        Duration::from_millis(12),
    );
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("downloads");
    let mut engine = Engine::new(root.path(), &downloads);
    engine.start();
    let params = json!([[origin.url("big.bin")], { "dir": downloads }]);
    let gid = engine.call("addUri", params).unwrap();
    let gid = gid.as_str().unwrap();
    let served = || origin.served.bytes.load(Ordering::Relaxed);
    while served() < 12 * MIB {
        std::thread::sleep(Duration::from_millis(5));
    }
    engine.call("pause", json!([gid])).unwrap();
    while engine.status(gid).as_deref() != Some("paused") {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(500));
    engine.kill();

    let before = served();
    engine.start();
    engine.call("unpause", json!([gid])).unwrap();
    engine.wait_until_complete(gid);
    assert!(served() - before < 26 * MIB);
    let bytes = std::fs::read(downloads.join("big.bin")).unwrap();
    assert_eq!(sha256(&bytes), sha256(&payload));
}

#[test]
fn a_killed_queue_of_small_files_never_leaves_a_torn_one() {
    let files: HashMap<String, Arc<Vec<u8>>> = (0..120u64)
        .map(|i| {
            let len = 1 + (i as usize * 7919) % (300 * 1024);
            (format!("f{i}"), Arc::new(noise(len, i + 1)))
        })
        .collect();
    let origin = Origin::start(files.clone(), Duration::from_millis(4));
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("downloads");
    let mut engine = Engine::new(root.path(), &downloads);
    let add = |engine: &Engine, name: &str| {
        let options = json!({ "dir": downloads, "out": name });
        let gid = engine
            .call("addUri", json!([[origin.url(name)], options]))
            .unwrap();
        gid.as_str().unwrap().to_string()
    };
    let check = |name: &str| {
        let path = downloads.join(name);
        path.exists().then(|| {
            let bytes = std::fs::read(&path).unwrap();
            assert_eq!(sha256(&bytes), sha256(&files[name]), "{name} is torn");
        })
    };

    engine.start();
    let mut gids: HashMap<&String, String> = files
        .keys()
        .map(|name| (name, add(&engine, name)))
        .collect();
    for millis in [5, 60, 110, 30, 170] {
        std::thread::sleep(Duration::from_millis(millis));
        engine.kill();
        for name in files.keys() {
            check(name);
        }
        engine.start();
        for (name, gid) in &mut gids {
            if check(name).is_none() {
                *gid = engine.resume(gid, |engine| add(engine, name));
            }
        }
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    while files.keys().any(|name| check(name).is_none()) {
        assert!(Instant::now() < deadline, "the queue never finished");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn tracker_for(seed: Arc<AtomicU64>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let seed = seed.load(Ordering::Relaxed) as u16;
            std::thread::spawn(move || {
                if !matches!(read_head(&mut stream), Ok(Some(_))) {
                    return;
                }
                let mut body = b"d8:intervali1800e5:peers6:".to_vec();
                body.extend_from_slice(&[127, 0, 0, 1]);
                body.extend_from_slice(&seed.to_be_bytes());
                body.push(b'e');
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body);
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_killed_torrent_resumes_to_the_same_bytes() {
    let root = tempfile::tempdir().unwrap();
    let shared = root.path().join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let payload = noise(24 * 1024 * 1024 + 12_345, 11);
    let wanted = sha256(&payload);
    std::fs::write(shared.join("torrent.bin"), &payload).unwrap();

    let seed_port = Arc::new(AtomicU64::new(0));
    let tracker = tracker_for(seed_port.clone());
    let created = create_torrent(
        &shared.join("torrent.bin"),
        &CreateOptions {
            piece_length: Some(128 * 1024),
            trackers: vec![vec![format!("http://127.0.0.1:{tracker}/announce")]],
            private: true,
            ..Default::default()
        },
        |_, _| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    let seed = Session::new_with_opts(
        shared.clone(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            listen: Some(ListenerOptions {
                listen_addr: Some("127.0.0.1:0".parse().unwrap()),
                enable_upnp_port_forwarding: false,
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    seed_port.store(u64::from(seed.listen_port()), Ordering::Relaxed);
    let response = seed
        .add_torrent(
            AddTorrent::TorrentFileBytes(created.bytes.clone().into()),
            Some(AddTorrentOptions {
                output_folder: Some(shared.to_string_lossy().into_owned()),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    let AddTorrentResponse::Added(_, handle) = response else {
        panic!("expected Added");
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    while !handle.stats().finished {
        assert!(Instant::now() < deadline, "the seed never got ready");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let torrent = base64::engine::general_purpose::STANDARD.encode(&created.bytes);
    let home = root.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let downloads = home.join("downloads");
        let target = downloads.join("torrent.bin");
        let mut engine = Engine::new(&home, &downloads);
        let add = |engine: &Engine| {
            let options = json!({ "dir": downloads, "max-download-limit": "12M" });
            let gid = engine.call("addTorrent", json!([torrent, [], options]));
            gid.unwrap().as_str().unwrap().to_string()
        };
        engine.start();
        let mut gid = add(&engine);
        for millis in [300, 700, 1300, 450] {
            std::thread::sleep(Duration::from_millis(millis));
            let complete = engine.status(&gid).as_deref() == Some("complete");
            engine.kill();
            if complete {
                assert_eq!(sha256(&std::fs::read(&target).unwrap()), wanted);
            }
            engine.start();
            gid = engine.resume(&gid, add);
        }
        engine.wait_until_complete(&gid);
        engine.kill();
        assert_eq!(sha256(&std::fs::read(&target).unwrap()), wanted);
    })
    .await
    .unwrap();
}
