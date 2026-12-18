#![cfg(unix)]

mod common;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{noise, Engine, Origin};
use serde_json::json;

#[test]
fn a_queue_of_small_files_is_not_paced_by_the_scheduler_tick() {
    const FILES: u64 = 60;
    let files: HashMap<String, Arc<Vec<u8>>> = (0..FILES)
        .map(|i| (format!("f{i}"), Arc::new(noise(1024, i + 1))))
        .collect();
    let origin = Origin::start(files.clone(), Duration::ZERO);
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("downloads");
    let mut engine = Engine::new(root.path(), &downloads);
    engine.start();

    let started = Instant::now();
    let gids: Vec<String> = files
        .keys()
        .map(|name| {
            let params = json!([[origin.url(name)], { "dir": downloads, "out": name }]);
            let gid = engine.call("addUri", params).unwrap();
            gid.as_str().unwrap().to_string()
        })
        .collect();
    for gid in &gids {
        engine.wait_until_complete(gid);
    }
    // One tick per five files would take 12 s
    assert!(started.elapsed() < Duration::from_secs(6));
    for (name, wanted) in &files {
        assert_eq!(&std::fs::read(downloads.join(name)).unwrap(), &**wanted);
    }
    assert_eq!(origin.served.requests.load(Ordering::Relaxed), FILES);
    assert!(origin.served.connections.load(Ordering::Relaxed) < FILES);
}

#[test]
fn a_new_task_is_saved_before_a_kill_can_lose_it() {
    let body = Arc::new(noise(8 * 1024 * 1024, 3));
    let files = HashMap::from([("slow.bin".to_string(), body)]);
    let origin = Origin::start(files, Duration::from_millis(50));
    let root = tempfile::tempdir().unwrap();
    let downloads = root.path().join("downloads");
    let mut engine = Engine::new(root.path(), &downloads);
    engine.start();
    std::thread::sleep(Duration::from_millis(1500));

    let params = json!([[origin.url("slow.bin")], { "dir": downloads }]);
    let gid = engine.call("addUri", params).unwrap();
    let gid = gid.as_str().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    engine.kill();
    engine.start();
    assert!(engine.status(gid).is_some());
}
