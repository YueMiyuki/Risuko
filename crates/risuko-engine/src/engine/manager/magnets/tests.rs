use super::resolver::wait_to_retry;
use super::*;
use crate::engine::manager::test_support::*;

fn torrent_record(
    info_hash: Option<&str>,
    name: Option<&str>,
    tiers: Vec<Vec<String>>,
) -> DownloadTask {
    DownloadTask {
        kind: TaskKind::Torrent,
        info_hash: info_hash.map(str::to_string),
        bt_name: name.map(str::to_string),
        bt_announce_list: tiers,
        ..Default::default()
    }
}

#[test]
fn magnet_for_torrent_encodes_the_name_and_distinct_trackers() {
    let hash = Some("CAB507494D02EBB1178B38F2E9D7BE299C86B862");
    let tiers = vec![
        vec![
            "udp://a.example:80".to_string(),
            " udp://a.example:80 ".into(),
        ],
        vec![String::new(), "http://b.example/announce?k=1&x=y".into()],
    ];

    assert_eq!(
        magnet_for_torrent(&torrent_record(
            hash,
            Some("Ünï code/ä b.txt"),
            tiers.clone()
        ))
        .as_deref(),
        Some(
            "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862\
             &dn=%C3%9Cn%C3%AF%20code%2F%C3%A4%20b.txt\
             &tr=udp%3A%2F%2Fa.example%3A80\
             &tr=http%3A%2F%2Fb.example%2Fannounce%3Fk%3D1%26x%3Dy"
        )
    );
    assert_eq!(
        magnet_for_torrent(&torrent_record(hash, Some(""), Vec::new())).as_deref(),
        Some("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862")
    );

    let magnet = magnet_for_torrent(&torrent_record(hash, Some("A & B"), tiers)).unwrap();
    let parsed = risuko_bt::Magnet::parse(&magnet).unwrap();
    assert_eq!(parsed.display_name.as_deref(), Some("A & B"));
    assert_eq!(
        parsed.trackers,
        vec![
            "udp://a.example:80".to_string(),
            "http://b.example/announce?k=1&x=y".to_string()
        ]
    );
}

#[test]
fn magnet_for_torrent_caps_trackers_and_rejects_other_hashes() {
    let tiers: Vec<Vec<String>> = (0..30)
        .map(|i| vec![format!("udp://t{i}.example:80")])
        .collect();
    let hash = "ab".repeat(20);
    let magnet = magnet_for_torrent(&torrent_record(Some(&hash), None, tiers)).unwrap();
    assert_eq!(magnet.matches("&tr=").count(), 20);
    assert!(magnet.ends_with("&tr=udp%3A%2F%2Ft19.example%3A80"));
    assert!(!magnet.contains("&dn="));

    for bad in [
        Some("ab".repeat(32)),
        Some("zz".repeat(20)),
        Some(String::new()),
        None,
    ] {
        let record = torrent_record(bad.as_deref(), None, Vec::new());
        assert!(magnet_for_torrent(&record).is_none(), "{bad:?}");
    }
}

#[test]
fn magnet_for_torrent_uses_btmh_only_for_v2_only_torrents() {
    let v1 = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let v2 = "0123456789abcdef".repeat(4);
    let tiers = vec![vec!["udp://a.example:80".to_string()]];

    let mut v2_only = torrent_record(Some(&v2[..40]), Some("Name"), tiers.clone());
    v2_only.meta_version = Some("v2".into());
    v2_only.info_hash_v2 = Some(v2.to_ascii_uppercase());
    let magnet = magnet_for_torrent(&v2_only).unwrap();
    assert_eq!(
        magnet,
        format!("magnet:?xt=urn:btmh:1220{v2}&dn=Name&tr=udp%3A%2F%2Fa.example%3A80")
    );
    let parsed = risuko_bt::Magnet::parse(&magnet).unwrap();
    assert_eq!(parsed.info_hash_v2().map(|h| h.to_hex()), Some(v2.clone()));
    assert!(parsed.info_hash_v1().is_none());

    let mut hybrid = torrent_record(Some(v1), Some("Name"), tiers);
    hybrid.meta_version = Some("hybrid".into());
    hybrid.info_hash_v2 = Some(v2.clone());
    let magnet = magnet_for_torrent(&hybrid).unwrap();
    assert!(
        magnet.starts_with(&format!("magnet:?xt=urn:btih:{v1}&")),
        "{magnet}"
    );
    assert!(!magnet.contains("btmh"), "{magnet}");

    v2_only.info_hash_v2 = None;
    assert!(magnet_for_torrent(&v2_only).is_none());
    v2_only.info_hash_v2 = Some(v2[..40].to_string());
    assert!(magnet_for_torrent(&v2_only).is_none());
}

#[tokio::test]
async fn resuming_flags_a_magnet_that_is_still_backing_off() {
    let mgr = make_test_manager(vec![
        make_torrent_task("one", TaskStatus::Paused),
        make_torrent_task("all", TaskStatus::Paused),
    ]);
    mgr.pending_magnets
        .write()
        .await
        .extend(["one", "all"].map(|gid| (gid.to_string(), Resolver::default())));
    let retries = |gid: &'static str| async {
        let notify = mgr.pending_magnets.read().await[gid].retry.clone();
        tokio::time::timeout(Duration::from_millis(10), notify.notified())
            .await
            .is_ok()
    };
    mgr.unpause("one").await.unwrap();
    assert!(retries("one").await);
    assert!(!retries("all").await);
    mgr.unpause_all().await;
    assert!(retries("all").await);
}

#[tokio::test]
async fn removing_a_magnet_stops_its_resolver() {
    let mgr = make_test_manager(vec![make_torrent_task("m", TaskStatus::Active)]);
    let resolver = Resolver::default();
    mgr.pending_magnets
        .write()
        .await
        .insert("m".into(), resolver.clone());
    mgr.remove("m").await.unwrap();
    assert!(resolver.cancel.is_cancelled());
    assert!(mgr.pending_magnets.read().await.is_empty());
}

#[tokio::test]
async fn removing_a_magnet_ends_its_running_lookup() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tracker = format!("http://{}/announce", silent.local_addr().unwrap());
    let options = task_options(&[("bt-tracker", Value::from(tracker))]);
    let magnet = format!("magnet:?xt=urn:btih:{}", "ab".repeat(20));
    let gid = mgr.add_magnet_task(&magnet, options).await.unwrap();
    let asked = tokio::time::timeout(Duration::from_secs(20), silent.accept()).await;
    let _connection = asked.unwrap().unwrap();
    mgr.remove(&gid).await.unwrap();
    let ended = wait_for("the lookup to end", async || {
        Arc::strong_count(&mgr.pending_magnets) == 1
    });
    tokio::time::timeout(Duration::from_secs(5), ended)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_replaced_magnet_resolver_leaves_the_new_one_alone() {
    let mut task = make_torrent_task("m", TaskStatus::Active);
    task.uris = vec!["magnet:?x".into()];
    let mgr = make_test_manager(vec![task]);
    mgr.spawn_magnet_metadata_resolver("m".into(), "magnet:?x".into())
        .await;
    {
        let mut pending = mgr.pending_magnets.write().await;
        pending.remove("m").unwrap().cancel();
        pending.insert("m".into(), Resolver::default());
    }
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    assert_eq!(Arc::strong_count(&mgr.pending_magnets), 1);
    assert!(mgr.pending_magnets.read().await.contains_key("m"));
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Active);
}

#[test]
fn a_path_conflict_is_not_retried_like_a_lookup() {
    assert!(is_retryable_magnet_resolution_error("Request timed out"));
    let conflict = format!("{PATH_CONFLICT}: /downloads/timed out, no peers.bin");
    assert!(!is_retryable_magnet_resolution_error(&conflict));
}

#[tokio::test(start_paused = true)]
async fn magnet_backoff_ends_early_on_a_resume_or_a_new_route() {
    let resolver = Resolver::default();
    let route = CancellationToken::new();
    let wait = || async {
        let start = tokio::time::Instant::now();
        let delay = Duration::from_secs(600);
        let is_reset = wait_to_retry(&resolver, Some(&route), delay).await;
        (is_reset, start.elapsed().as_secs())
    };
    assert_eq!(wait().await, (false, 600));
    resolver.retry.notify_one();
    assert_eq!(wait().await, (true, 0));
    route.cancel();
    assert_eq!(wait().await, (false, 0));
}

#[tokio::test]
async fn add_magnet_task_returns_before_metadata_is_resolved() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let uri = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Metadata+Later";
    let started = std::time::Instant::now();

    let gid = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        mgr.add_magnet_task(uri, Map::new()),
    )
    .await
    .expect("add_magnet_task should not wait for metadata")
    .expect("valid magnet should create a task");

    assert!(started.elapsed() < std::time::Duration::from_secs(2));
    assert!(!mgr.torrent_ids.read().await.contains_key(&gid));
    assert!(mgr.pending_magnets.read().await.contains_key(&gid));

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|task| task.gid == gid).unwrap();
    assert_eq!(task.status, TaskStatus::Active);
    assert_eq!(
        task.info_hash.as_deref(),
        Some("cab507494d02ebb1178b38f2e9d7be299c86b862")
    );
    assert_eq!(task.bt_name.as_deref(), Some("Metadata Later"));
    assert_eq!(task.uris, vec![uri.to_string()]);
}

#[tokio::test]
async fn a_magnet_of_a_paused_torrent_is_refused() {
    let hash = "aa".repeat(20);
    let mut owner = saved_torrent_task("owner", TaskStatus::Paused, &hash);
    owner.files = vec![mk_metalink_file(1, 10, 4)];
    let mgr = make_test_manager(vec![owner]);
    let magnet = format!("magnet:?xt=urn:btih:{hash}");
    let refusal = mgr.add_magnet_task(&magnet, Map::new()).await.unwrap_err();
    assert!(refusal.contains(ALREADY_REGISTERED), "{refusal}");
}

#[test]
fn magnet_retry_delay_backs_off_and_caps() {
    assert_eq!(magnet_retry_delay(0), Duration::from_secs(15));
    assert_eq!(magnet_retry_delay(1), Duration::from_secs(30));
    assert_eq!(magnet_retry_delay(3), Duration::from_secs(120));
    assert_eq!(
        magnet_retry_delay(60),
        Duration::from_secs(MAGNET_METADATA_RETRY_MAX_DELAY_SECS)
    );
}

#[tokio::test]
async fn magnet_tracker_replay_leaves_a_private_torrent_with_its_metainfo_trackers() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let gid = paused_torrent_task(&mgr, "private-replay", true).await;
    let tid = mgr.torrent_ids.read().await[&gid];
    let engine = mgr.torrent_engine.read().await.clone().unwrap();
    {
        let mut tasks = mgr.tasks.write().await;
        let task = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
        task.bt_announce_list = vec![vec!["http://b.example/announce".to_string()]];
        task.options.insert(
            "bt-tracker".into(),
            Value::String("http://b.example/announce".into()),
        );
    }

    replay_magnet_trackers(&engine, &mgr.tasks, &gid, tid).await;

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(
        task.bt_announce_list,
        vec![vec!["http://own.example/announce".to_string()]]
    );
    assert_eq!(
        task.options.get("bt-tracker").and_then(Value::as_str),
        Some("http://own.example/announce")
    );
}

#[tokio::test]
async fn magnet_tracker_replay_adds_the_listed_trackers_to_a_public_torrent() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let gid = paused_torrent_task(&mgr, "public-replay", false).await;
    let tid = mgr.torrent_ids.read().await[&gid];
    let engine = mgr.torrent_engine.read().await.clone().unwrap();
    let listed = vec![vec!["http://b.example/announce".to_string()]];
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .bt_announce_list = listed.clone();

    replay_magnet_trackers(&engine, &mgr.tasks, &gid, tid).await;

    assert_eq!(
        engine
            .add_trackers(tid, vec!["http://b.example/announce".to_string()])
            .await,
        Ok(0),
        "the replay already handed the tracker to the torrent"
    );
    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.bt_announce_list, listed);
}

#[tokio::test]
async fn resolved_magnet_persists_metadata_for_conflict_checks_after_unload() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, false).await;
    let data = vec![1u8; STAMPED_PIECE];
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("setup.bin"), &data).unwrap();
    let first = torrent_of(&[("setup.bin", &data)], "first");
    let gid = add_saved_magnet(&mgr, dir.path(), &first).await;
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;

    let hash = task_of(&mgr, &gid).await.info_hash.unwrap();
    let saved = mgr.saved_torrent_path(&hash).unwrap();
    wait_for("the saved details", async || saved.exists()).await;

    forget_torrent_like_a_restart(&mgr, &gid).await;
    let same_copy = torrent_of(&[("setup.bin", &data)], "same-copy");
    let second_gid = mgr
        .add_torrent_task(same_copy, Map::new())
        .await
        .expect("persisted magnet metadata lets cross-seeding succeed");
    assert_ne!(second_gid, gid);
}
