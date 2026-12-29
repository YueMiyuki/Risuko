use super::*;
use crate::engine::manager::test_support::*;

fn part_in_dl(name: &str) -> Value {
    Value::String(Path::new("/dl").join(name).to_string_lossy().into_owned())
}

#[tokio::test]
async fn only_other_unfinished_downloads_of_another_file_reserve_their_part() {
    let with_progress = |gid: &str, status, uri: &str| {
        let mut task = make_task(gid, status);
        task.uris = vec![uri.into()];
        task.completed_length = 10;
        task
    };
    let mine = "http://example.com/f.bin?id=2";
    let mgr = make_test_manager(vec![
        with_progress(
            "other-host",
            TaskStatus::Paused,
            "http://elsewhere.example/f.bin",
        ),
        with_progress(
            "other-query",
            TaskStatus::Paused,
            "http://example.com/f.bin?id=1",
        ),
        with_progress(
            "restarted-from",
            TaskStatus::Error,
            "http://example.com/f.bin?id=2#x",
        ),
        with_progress("done", TaskStatus::Complete, "http://third.example/f.bin"),
        make_task("never-started", TaskStatus::Paused),
        with_progress("me", TaskStatus::Active, mine),
    ]);

    let reserved = reserved_part_paths(&mgr.tasks, "me").await;
    assert_eq!(reserved, vec![part_in_dl("f.bin.part"); 2]);
    mgr.tasks
        .write()
        .await
        .retain(|task| !task.gid.starts_with("other-"));
    assert!(reserved_part_paths(&mgr.tasks, "me").await.is_empty());
}

#[tokio::test]
async fn partials_of_other_protocols_are_reserved_too() {
    let ed2k = |gid: &str, name: &str, status| {
        let mut task = DownloadTask::new_simple_protocol(
            gid.into(),
            TaskKind::Ed2k,
            format!("ed2k://|file|{name}|1000|{ED2K_HASH}|/"),
            String::new(),
            1000,
            "/dl".into(),
            None,
            Map::new(),
        );
        task.status = status;
        task
    };
    let gnutella = "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=bar.bin&xl=10";
    let g2 = "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin";
    let gone = "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=gone.bin&xl=10";
    let mine = "http://example.com/x.iso";
    let mut me = make_task("me", TaskStatus::Active);
    me.uris = vec![mine.into()];
    let mgr = make_test_manager(vec![
        ed2k("ed2k", "x.iso", TaskStatus::Paused),
        legacy_task(
            "gnutella",
            TaskKind::Gnutella,
            gnutella,
            "/dl",
            TaskStatus::Paused,
        ),
        legacy_task("g2", TaskKind::G2, g2, "/dl", TaskStatus::Waiting),
        ed2k("ed2k-done", "done.iso", TaskStatus::Complete),
        legacy_task("gone", TaskKind::Gnutella, gone, "/dl", TaskStatus::Removed),
        me,
    ]);

    let partial = |uri: &str| {
        let path = crate::engine::gnutella::download::partial_path_for_uri(uri, "/dl").unwrap();
        Value::String(path.to_string_lossy().into_owned())
    };
    let reserved = reserved_part_paths(&mgr.tasks, "me").await;
    assert_eq!(
        reserved,
        vec![part_in_dl("x.iso.part"), partial(gnutella), partial(g2)]
    );
}

#[tokio::test]
async fn a_legacy_download_refuses_a_partial_that_another_task_owns() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl = dir.path().to_string_lossy().into_owned();
    let part = dir.path().join("bar.bin.part");
    let uri = "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=bar.bin&xl=10";
    let mut owner = make_task("owner", TaskStatus::Paused);
    owner.uris = vec!["http://example.com/bar.bin".into()];
    owner.dir = dl.clone();
    owner.completed_length = 10;
    let mgr = make_test_manager(vec![
        owner,
        legacy_task("gn", TaskKind::Gnutella, uri, &dl, TaskStatus::Active),
    ]);

    assert_eq!(foreign_partial(&mgr.tasks, "gn", uri, &dl).await, None);
    std::fs::write(&part, b"theirs").unwrap();
    assert_eq!(
        foreign_partial(&mgr.tasks, "gn", uri, &dl).await,
        Some(part.clone())
    );
    mgr.tasks.write().await[0].status = TaskStatus::Complete;
    assert_eq!(foreign_partial(&mgr.tasks, "gn", uri, &dl).await, None);
}

#[tokio::test]
async fn a_partial_belongs_to_the_file_its_map_names() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl = dir.path().to_string_lossy().into_owned();
    let part = dir.path().join("a.bin.part");
    let link = |hub: &str, letter: &str| {
        let tth = letter.repeat(39);
        format!("adc://{hub}:411/?TTH={tth}&xl=10&dn=a.bin")
    };
    let (mine, mirror, theirs) = (link("h", "A"), link("other", "A"), link("h", "B"));
    let task = |gid: &str, uri: &str| legacy_task(gid, TaskKind::Adc, uri, &dl, TaskStatus::Paused);
    let mgr = make_test_manager(vec![task("mine", &mine), task("theirs", &theirs)]);
    let refused = |gid: &'static str, uri: &str| {
        let (tasks, uri, dl) = (mgr.tasks.clone(), uri.to_string(), dl.clone());
        async move { foreign_partial(&tasks, gid, &uri, &dl).await.is_some() }
    };
    let map = |letter: &str, done: &str| {
        let urn = format!("urn:tree:tiger:{}", letter.repeat(39));
        let body = format!(r#"{{"size":10,"urn":"{urn}","done":{done}}}"#);
        std::fs::write(dir.path().join("a.bin.part.map"), body).unwrap();
    };
    std::fs::write(&part, b"0123456789").unwrap();

    assert!(!refused("mine", &mine).await);
    mgr.tasks.write().await[1].completed_length = 5;
    assert!(refused("mine", &mine).await);

    map("A", "[[0,5]]");
    assert!(!refused("mine", &mine).await);
    assert!(refused("theirs", &theirs).await);
    mgr.tasks.write().await[1] = task("mirror", &mirror);
    assert!(!refused("mine", &mine).await);
    assert!(!refused("mirror", &mirror).await);

    mgr.tasks.write().await[1] = task("theirs", &theirs);
    map("A", "[]");
    assert!(!refused("theirs", &theirs).await);

    let ed2k = |status: TaskStatus| {
        let mut task = ed2k_task_in(dir.path(), "ed2k", status);
        task.out = "a.bin".into();
        task
    };
    mgr.tasks.write().await[1] = ed2k(TaskStatus::Paused);
    assert!(!refused("mine", &mine).await);
    assert!(refused("theirs", &theirs).await);
    mgr.tasks.write().await[1] = ed2k(TaskStatus::Active);
    assert!(refused("mine", &mine).await);
    mgr.tasks.write().await[1].seeder = true;
    assert!(!refused("theirs", &theirs).await);

    let mut http = make_task("http", TaskStatus::Paused);
    http.uris = vec!["http://example.com/a.bin".into()];
    http.dir = dl.clone();
    mgr.tasks.write().await[1] = http;
    assert!(!refused("mine", &mine).await);
    mgr.tasks.write().await[1].completed_length = 5;
    assert!(refused("mine", &mine).await);
}

#[tokio::test(start_paused = true)]
async fn a_legacy_download_waits_for_the_writer_of_its_partial_and_then_refuses() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl = dir.path().to_string_lossy().into_owned();
    let part = dir.path().join("a.bin.part");
    let tth = "A".repeat(39);
    let uri = format!("adc://127.0.0.1:1/?TTH={tth}&xl=10&dn=a.bin");
    let mgr = make_test_manager(vec![legacy_task(
        "adc",
        TaskKind::Adc,
        &uri,
        &dl,
        TaskStatus::Waiting,
    )]);
    let _writer = PartClaim::acquire(&part).unwrap();

    mgr.try_start_next().await;
    for _ in 0..1000 {
        if mgr.tasks.read().await[0].status == TaskStatus::Error {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let message = mgr.tasks.read().await[0].error_message.clone().unwrap();
    assert!(message.contains("is already writing"), "{message}");
    assert!(!part.exists());

    let stopped = CancellationToken::new();
    stopped.cancel();
    let claimed = claim_swarm_part(&mgr.tasks, "adc", &uri, &dl, &stopped).await;
    assert_eq!(claimed.err().as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn a_legacy_download_checks_the_owner_of_the_partial_once_it_holds_it() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl = dir.path().to_string_lossy().into_owned();
    let link = |letter: &str| format!("adc://h:411/?TTH={}&xl=10&dn=a.bin", letter.repeat(39));
    let mut owner = legacy_task("owner", TaskKind::Adc, &link("A"), &dl, TaskStatus::Paused);
    owner.completed_length = 5;
    let mgr = make_test_manager(vec![owner]);
    std::fs::write(dir.path().join("a.bin.part"), b"theirs").unwrap();
    let go = CancellationToken::new();

    let error = claim_swarm_part(&mgr.tasks, "me", &link("B"), &dl, &go).await;
    assert!(error
        .err()
        .unwrap()
        .contains("belongs to another unfinished download"));
    let claim = claim_swarm_part(&mgr.tasks, "owner", &link("A"), &dl, &go).await;
    assert!(claim.unwrap().is_some());
}

#[test]
fn a_metalink_file_with_only_file_transfer_mirrors_uses_the_first_one() {
    let ftp_only = vec!["sftp://a/f.iso".to_string(), "ftp://b/f.iso".to_string()];
    assert_eq!(file_transfer_mirror(&ftp_only), Some("sftp://a/f.iso"));
    let web = vec!["https://a/f.iso".to_string()];
    assert_eq!(file_transfer_mirror(&web), None);
    assert_eq!(file_transfer_mirror(&[]), None);
}

#[tokio::test]
async fn an_ftp_download_reserves_the_part_its_own_worker_would_write() {
    let mut paused = make_task("ftp", TaskStatus::Paused);
    paused.kind = TaskKind::Ftp;
    paused.uris = vec!["sftp://host/pub/My%20File.iso".into()];
    paused.completed_length = 10;
    let mut renamed = paused.clone();
    renamed.gid = "ftp-renamed".into();
    renamed.out = "My File.1.iso".into();
    let mgr = make_test_manager(vec![paused, renamed]);

    let reserved = reserved_part_paths(&mgr.tasks, "me").await;
    assert_eq!(
        reserved,
        vec![
            part_in_dl("My File.iso.part"),
            part_in_dl("My File.1.iso.part"),
        ]
    );
    assert!(reserved_part_paths(&mgr.tasks, "ftp").await.is_empty());
}

#[tokio::test]
async fn is_path_claimed_normalizes_separators_part_suffix_and_case() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let mut task = make_task("owner", TaskStatus::Active);
    task.kind = TaskKind::Torrent;
    task.files = vec![DownloadFile {
        index: 1,
        path: format!("{}/./Report.bin.part", sub.display()),
        length: 10,
        completed_length: 0,
        selected: true,
        uris: Vec::new(),
    }];
    let mgr = make_test_manager(vec![task]);

    assert!(
        mgr.is_path_claimed_by_other_task("other", &sub.join("Report.bin"))
            .await
    );
    assert!(
        mgr.is_path_claimed_by_other_task(
            "other",
            &sub.join("..").join("sub").join("Report.bin.part")
        )
        .await
    );
    assert!(
        !mgr.is_path_claimed_by_other_task("owner", &sub.join("Report.bin"))
            .await
    );
    assert_eq!(
        mgr.is_path_claimed_by_other_task("other", &sub.join("report.bin"))
            .await,
        cfg!(any(target_os = "macos", target_os = "android", windows))
    );
}

#[tokio::test]
async fn files_a_torrent_names_like_partials_are_reserved() {
    let mut torrent = make_torrent_task("t", TaskStatus::Complete);
    torrent.files = ["/dl/x.bin.part", "/dl/y.bin"]
        .map(|path| DownloadFile {
            index: 1,
            path: path.into(),
            length: 10,
            completed_length: 0,
            selected: true,
            uris: Vec::new(),
        })
        .into();
    let mgr = make_test_manager(vec![torrent]);

    let reserved = reserved_part_paths(&mgr.tasks, "me").await;
    assert_eq!(reserved, ["/dl/x.bin.part"]);
}

#[tokio::test]
async fn the_begun_files_of_a_metalink_are_reserved_except_for_their_own_link() {
    let mut metalink = make_task("m", TaskStatus::Paused);
    metalink.kind = TaskKind::Metalink;
    metalink.uris.clear();
    metalink.files = vec![
        mk_metalink_file(1, 10, 4),
        mk_metalink_file(2, 10, 10),
        mk_metalink_file(3, 10, 0),
    ];
    let mut again = make_task("again", TaskStatus::Active);
    again.uris = vec!["http://mirror/".into()];
    let mgr = make_test_manager(vec![metalink, again]);

    assert_eq!(
        reserved_part_paths(&mgr.tasks, "me").await,
        ["/dl/1.bin.part"]
    );
    assert!(reserved_part_paths(&mgr.tasks, "again").await.is_empty());
}
