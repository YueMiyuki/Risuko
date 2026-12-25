use super::*;
use crate::facade::test_support::core_open_to_websites;
use crate::ENGINE_TESTS;
use serde_json::{json, Map};
use sha2::{Digest, Sha256};
use std::time::Duration;

#[test]
fn deleting_keeps_a_torrent_folder_that_holds_another_tasks_file() {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("Pack");
    std::fs::create_dir(&pack).unwrap();
    let file = |name: &str| {
        let path = pack.join(name);
        std::fs::write(&path, b"data").unwrap();
        path.to_string_lossy().into_owned()
    };
    let (mine, more, theirs) = (file("a.bin"), file("c.bin"), file("b.bin"));
    let task = json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "torrent",
        "status": "active",
        "bittorrent": { "info": { "name": "Pack" } },
        "files": [{ "path": mine }, { "path": more }],
    });

    let mut handed_over = Vec::new();
    let others = || engine::UsedPaths {
        unfinished: vec![theirs.clone()],
        ..Default::default()
    };
    let error = trash_deleted_files(others, &[plan_file_cleanup(task)], |paths| {
        handed_over.push(paths.to_vec());
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
        Ok(())
    });

    assert_eq!(error, None);
    assert_eq!(
        handed_over,
        vec![vec![PathBuf::from(&mine), PathBuf::from(&more)]]
    );
    assert!(Path::new(&theirs).exists());
}

#[test]
fn an_unfinished_download_does_not_delete_the_file_whose_name_it_wants() {
    let dir = tempfile::tempdir().unwrap();
    let [file, part] = ["film.mkv", "film.mkv.part"].map(|name| dir.path().join(name));
    for path in [&file, &part] {
        std::fs::write(path, b"0123456789").unwrap();
    }
    let deleted = |kind: &str, status: &str, bytes: u64| {
        let plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": kind,
            "status": status,
            "completedLength": bytes.to_string(),
            "files": [{
                "path": file.to_string_lossy(),
                "length": "10",
                "completedLength": bytes.to_string(),
            }],
        }));
        let mut handed_over = Vec::new();
        trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
            handed_over.extend_from_slice(paths);
            Ok(())
        });
        handed_over
    };
    let only_part = vec![part.clone()];
    let both = vec![file.clone(), part.clone()];
    let single = ["http", "ftp", "ed2k", "m3u8", "adc", "gnutella", "g2"];
    for kind in single.into_iter().chain(["metalink", "usenet", "media"]) {
        let has_own_file = |bytes| match kind {
            "media" => bytes > 0,
            "metalink" | "usenet" => bytes == 10,
            _ => false,
        };
        for bytes in [0, 5, 10] {
            let expected = if has_own_file(bytes) {
                &both
            } else {
                &only_part
            };
            assert_eq!(&deleted(kind, "error", bytes), expected, "{kind} {bytes}");
        }
        assert_eq!(deleted(kind, "complete", 10), both, "{kind}");
    }

    std::fs::write(&file, b"another file").unwrap();
    assert_eq!(deleted("metalink", "error", 10), only_part);
    assert_eq!(deleted("metalink", "complete", 10), both);
}

fn own_final_names(plan: &FileCleanup) -> Vec<PathBuf> {
    let own = plan
        .targets
        .iter()
        .filter(|target| target.owns_final_name());
    own.map(|target| PathBuf::from(&target.path)).collect()
}

#[tokio::test]
async fn deleting_includes_a_file_that_finished_just_before_the_stop() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    core.start_engine().await.unwrap();
    let mgr = engine::get_manager().await.unwrap();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = server.accept().await {
            tokio::spawn(async move {
                let mut head = [0u8; 2048];
                let read = stream.read(&mut head).await.unwrap_or(0);
                let is_done = head[..read].starts_with(b"GET /done.bin");
                let length = if is_done { 4 } else { 1000 };
                let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\ndata");
                let _ = stream.write_all(answer.as_bytes()).await;
                std::future::pending::<()>().await;
            });
        }
    });
    let file =
        |name: &str| format!("<file name=\"{name}\"><url>http://{address}/{name}</url></file>");
    let metalink = format!(
        "<metalink xmlns=\"urn:ietf:params:xml:ns:metalink\">{}{}</metalink>",
        file("done.bin"),
        file("slow.bin"),
    );
    let folder = json!(tmp.path().to_string_lossy());
    let options = [("dir", folder), ("split", json!("1"))];
    let options = options.map(|(key, value)| (key.to_string(), value));
    let gid = mgr
        .add_metalink_task(metalink.into_bytes(), Map::from_iter(options))
        .await
        .unwrap();
    let done = tmp.path().join("done.bin");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while !done.exists() {
        assert!(tokio::time::Instant::now() < deadline, "never finished");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let plan = core.remove_task_internal(&gid, true).await.unwrap();

    assert_eq!(own_final_names(&plan.unwrap()), [done]);
    assert!(mgr.tell_status_detail(&gid).await.is_err());
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn deleting_an_nzb_that_was_added_again_keeps_the_files_of_the_first_one() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    core.start_engine().await.unwrap();
    let mgr = engine::get_manager().await.unwrap();
    let nzb = r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p" date="1" subject="&quot;done.bin&quot; yEnc (1/1)"><groups><group>a.b</group></groups><segments><segment bytes="9" number="1">done@t</segment></segments></file></nzb>"#;
    let options = [
        ("pause", "true".into()),
        ("dir", tmp.path().to_string_lossy()),
    ];
    let options = options.map(|(key, value)| (key.to_string(), json!(value)));
    let gid = mgr
        .add_nzb_task(nzb.into(), Map::from_iter(options))
        .await
        .unwrap();
    let done = tmp.path().join("done.bin");
    std::fs::write(&done, b"data").unwrap();
    let listed = [&1u32.to_be_bytes()[..], &9u64.to_be_bytes(), b"done@t\0"].concat();
    let hash = Sha256::digest(listed);
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let record = json!({
        "version": 2,
        "manifestSha256": hash,
        "completedBytes": 4,
        "expectedSize": 4,
    });
    std::fs::write(engine::usenet_resume_path(&done), record.to_string()).unwrap();

    let plan = core.remove_task_internal(&gid, true).await.unwrap();

    assert_eq!(own_final_names(&plan.unwrap()), [] as [PathBuf; 0]);
    let _ = core.stop_engine().await;
}

#[test]
fn deleting_a_usenet_download_leaves_no_partial_files_or_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
    for name in [
        "README.download.part",
        "README.part.resume.json",
        "film.mkv",
        "film.mkv.resume.json",
    ] {
        std::fs::write(path(name), b"data").unwrap();
    }
    let delete = |used: &[String]| {
        let plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "usenet",
            "status": "error",
            "files": [
                { "path": path("README"), "length": "10", "completedLength": "0" },
                { "path": path("film.mkv"), "length": "10", "completedLength": "10" },
            ],
        }));
        let others = || engine::UsedPaths {
            finished: used.to_vec(),
            ..Default::default()
        };
        let error = trash_deleted_files(others, &[plan], |paths| {
            for path in paths {
                std::fs::remove_file(path).unwrap();
            }
            Ok(())
        });
        assert_eq!(error, None);
        let left = std::fs::read_dir(dir.path()).unwrap();
        let mut left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        left.sort();
        left
    };
    assert_eq!(
        delete(&[path("film.mkv")]),
        ["film.mkv", "film.mkv.resume.json"]
    );
    assert!(delete(&[]).is_empty());
}

#[test]
fn a_cleanup_plan_knows_how_old_its_task_is() {
    let plan = plan_file_cleanup(json!({
        "kind": "torrent", "status": "active", "seeder": "true",
        "infoHash": "ab", "createdAt": "1700000000000",
    }));
    assert!(plan.replaces_files);
    assert_eq!(plan.created_at, 1_700_000_000_000);
    assert_eq!(plan.info_hash.as_deref(), Some("ab"));
    for (kind, status, replaces_files) in [
        ("http", "complete", true),
        ("http", "error", false),
        ("media", "complete", false),
        ("usenet", "complete", false),
    ] {
        let plan = plan_file_cleanup(json!({ "kind": kind, "status": status }));
        assert_eq!(plan.replaces_files, replaces_files, "{kind} {status}");
    }
}

#[test]
fn deleting_many_tasks_keeps_the_files_of_one_added_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let files_of = |name: &str| -> [String; 2] {
        let folder = dir.path().join(name);
        std::fs::create_dir(&folder).unwrap();
        ["a.bin", "b.bin"].map(|file| {
            std::fs::write(folder.join(file), b"data").unwrap();
            folder.join(file).to_string_lossy().into_owned()
        })
    };
    let plan = |name: &str, files: &[String]| {
        plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "active",
            "bittorrent": { "info": { "name": name } },
            "files": files.iter().map(|path| json!({ "path": path })).collect::<Vec<_>>(),
        }))
    };
    let packs: Vec<(String, [String; 2])> = (0..=200)
        .map(|i| format!("Pack{i}"))
        .map(|name| (name.clone(), files_of(&name)))
        .collect();
    let [single, _] = files_of("Single");
    let mut cleanups: Vec<_> = packs.iter().map(|(name, f)| plan(name, f)).collect();
    cleanups.push(plan("Single", std::slice::from_ref(&single)));

    let (_, last_pack) = packs.last().unwrap();
    let added = RefCell::new(Vec::new());
    let error = trash_deleted_files(
        || engine::UsedPaths {
            unfinished: added.borrow().clone(),
            ..Default::default()
        },
        &cleanups,
        |paths| {
            added.replace(vec![last_pack[0].clone(), single.clone()]);
            for path in paths {
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                } else {
                    std::fs::remove_file(path).unwrap();
                }
            }
            Ok(())
        },
    );

    assert_eq!(error, None);
    let left = |path: &String| Path::new(path).exists();
    assert!(packs[..200].iter().all(|(_, files)| !left(&files[0])));
    assert!(left(&last_pack[0]) && left(&single));
    assert!(!left(&last_pack[1]));
}

#[test]
fn uninitialized_torrent_cleanup_keeps_preexisting_files_and_folders() {
    let dir = tempfile::tempdir().unwrap();
    let single = dir.path().join("existing.iso");
    std::fs::write(&single, b"keep single").unwrap();
    let pack = dir.path().join("Pack");
    let empty = pack.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let a = pack.join("a.bin");
    let b = pack.join("b.bin");
    std::fs::write(&a, b"keep a").unwrap();
    std::fs::write(&b, b"keep b").unwrap();

    let single_plan = plan_file_cleanup(json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "torrent",
        "status": "error",
        "btFilesInitialized": false,
        "bittorrent": { "info": { "name": "existing.iso" } },
        "files": [{ "path": single.to_string_lossy() }],
    }));
    let multi_plan = plan_file_cleanup(json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "torrent",
        "status": "error",
        "btFilesInitialized": false,
        "bittorrent": { "info": { "name": "Pack" } },
        "files": [
            { "path": a.to_string_lossy() },
            { "path": b.to_string_lossy() },
        ],
    }));

    assert!(own_final_names(&single_plan).is_empty());
    assert!(!single_plan.replaces_files);
    assert!(own_final_names(&multi_plan).is_empty());
    assert!(multi_plan.root_folder.is_none());
    assert!(multi_plan.empty_subdirs.is_empty());
    assert!(!multi_plan.replaces_files);

    let mut removed = Vec::new();
    let err = trash_deleted_files(
        engine::UsedPaths::default,
        &[single_plan, multi_plan],
        |paths| {
            removed.extend_from_slice(paths);
            Ok(())
        },
    );
    assert_eq!(err, None);
    assert!(removed.is_empty());
    assert!(single.exists());
    assert!(a.exists() && b.exists() && empty.exists() && pack.exists());
}

#[tokio::test]
async fn seed_in_place_torrent_protects_earlier_completed_download() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let seed_plan = plan_file_cleanup(json!({
        "kind": "torrent",
        "status": "active",
        "seeder": "true",
        "seedInPlace": true,
        "btFilesInitialized": true,
        "infoHash": "abcd",
        "createdAt": "2000",
    }));
    assert!(!seed_plan.replaces_files);

    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let content = vec![5u8; 32_768];
    let payload = content.clone();
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = server.accept().await {
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req).await;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(head.as_bytes()).await;
            let _ = stream.write_all(&payload).await;
            let _ = stream.shutdown().await;
        }
    });

    let dl_dir = tmp.path().join("dl");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let http_opts = json!({
        "dir": dl_dir.to_string_lossy(),
        "out": "movie.bin",
        "split": "1",
    });
    let http_gid = core
        .add_uri(
            vec![format!("http://{addr}/movie.bin")],
            None,
            Some(http_opts),
        )
        .await
        .unwrap()
        .remove(0);
    let mgr = engine::get_manager().await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let st = mgr.tell_status_detail(&http_gid).await.unwrap();
        if st["status"] == "complete" {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "http never finished"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let movie = dl_dir.join("movie.bin");
    assert!(movie.exists());

    let torrent_out = tmp.path().join("torrents");
    std::fs::create_dir_all(&torrent_out).unwrap();
    let request = serde_json::from_value(json!({
        "path": movie,
        "outputDir": torrent_out,
        "version": "v1",
        "pieceLength": 16_384,
    }))
    .unwrap();
    let torrent = core
        .create_torrent("seed-in-place".into(), request, |_| {})
        .await
        .unwrap()
        .output;
    tokio::time::sleep(Duration::from_millis(5)).await;
    let bt_opts = json!({
        "dir": dl_dir.to_string_lossy(),
        "risuko-seed-in-place": true,
        "keep-seeding": "true",
    });
    let bt_gid = core
        .add_torrent_files(vec![torrent], Some(bt_opts))
        .await
        .unwrap()
        .remove(0)
        .gid
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let st = mgr.tell_status_detail(&bt_gid).await.unwrap();
        if st["btFilesInitialized"] == json!(true)
            && (st["seeder"] == "true" || st["status"] == "complete")
        {
            assert_eq!(st["seedInPlace"], json!(true));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "bt never seeded: {st}"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    core.remove_task(&bt_gid, true).await.unwrap();
    assert!(movie.exists());
    assert_eq!(std::fs::read(&movie).unwrap(), content);
    let _ = core.stop_engine().await;
}

#[test]
fn deleting_torrent_named_with_part_suffix_keeps_unrelated_stem() {
    let dir = tempfile::tempdir().unwrap();
    let unrelated = dir.path().join("Release");
    std::fs::create_dir(&unrelated).unwrap();
    std::fs::write(unrelated.join("keep.txt"), b"user").unwrap();
    let folder = dir.path().join("Release.part");
    std::fs::create_dir(&folder).unwrap();
    let a = folder.join("a.bin");
    let b = folder.join("b.bin");
    std::fs::write(&a, b"1").unwrap();
    std::fs::write(&b, b"2").unwrap();

    let plan = plan_file_cleanup(json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "torrent",
        "status": "complete",
        "bittorrent": { "info": { "name": "Release.part" } },
        "files": [
            { "path": a.to_string_lossy() },
            { "path": b.to_string_lossy() },
        ],
    }));

    let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
        for path in paths {
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        Ok(())
    });

    assert_eq!(err, None);
    assert!(!folder.exists());
    assert!(unrelated.exists());
    assert!(unrelated.join("keep.txt").exists());
}

#[test]
fn busy_torrent_folder_keeps_unrelated_part_sibling_and_deletes_own_files() {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("Pack");
    std::fs::create_dir(&pack).unwrap();
    let pack_part = dir.path().join("Pack.part");
    std::fs::write(&pack_part, b"unrelated sibling").unwrap();
    let mine1 = pack.join("mine1.bin");
    let mine2 = pack.join("mine2.bin");
    let theirs = pack.join("theirs.bin");
    for path in [&mine1, &mine2, &theirs] {
        std::fs::write(path, b"data").unwrap();
    }

    let plan = plan_file_cleanup(json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "torrent",
        "status": "complete",
        "bittorrent": { "info": { "name": "Pack" } },
        "files": [
            { "path": mine1.to_string_lossy() },
            { "path": mine2.to_string_lossy() },
        ],
    }));
    let others = || engine::UsedPaths {
        unfinished: vec![theirs.to_string_lossy().into_owned()],
        ..Default::default()
    };
    let err = trash_deleted_files(others, &[plan], |paths| {
        for path in paths {
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        Ok(())
    });

    assert_eq!(err, None);
    assert!(pack.exists());
    assert!(pack_part.exists());
    assert!(theirs.exists());
    assert!(!mine1.exists());
    assert!(!mine2.exists());
}

#[tokio::test]
async fn active_part_claim_inside_torrent_folder_protects_folder_from_whole_trash() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let pack = tmp.path().join("Pack");
    std::fs::create_dir_all(&pack).unwrap();
    let mine1 = pack.join("mine1.bin");
    let mine2 = pack.join("mine2.bin");
    std::fs::write(&mine1, b"1").unwrap();
    std::fs::write(&mine2, b"2").unwrap();

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = server.accept().await {
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req).await;
            let answer = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\ndata";
            let _ = stream.write_all(answer.as_bytes()).await;
            std::future::pending::<()>().await;
        }
    });

    let opts = json!({
        "dir": pack.to_string_lossy(),
        "out": "other.bin",
        "split": "1",
    });
    let http_gid = core
        .add_uri(vec![format!("http://{addr}/other.bin")], None, Some(opts))
        .await
        .unwrap()
        .remove(0);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !engine::is_part_claimed_within(&pack) {
        assert!(tokio::time::Instant::now() < deadline, "part never claimed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let plan = plan_file_cleanup(json!({
        "dir": tmp.path().to_string_lossy(),
        "kind": "torrent",
        "status": "complete",
        "bittorrent": { "info": { "name": "Pack" } },
        "files": [
            { "path": mine1.to_string_lossy() },
            { "path": mine2.to_string_lossy() },
        ],
    }));
    let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
        for path in paths {
            if path.is_dir() {
                std::fs::remove_dir_all(path).unwrap();
            } else {
                std::fs::remove_file(path).unwrap();
            }
        }
        Ok(())
    });

    assert_eq!(err, None);
    assert!(pack.exists());
    assert!(pack.join("other.bin.part").exists());
    assert!(!mine1.exists());
    assert!(!mine2.exists());

    let _ = core.remove_task(&http_gid, false).await;
    server_task.abort();
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn single_file_task_finishing_before_remove_deletes_final_file() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let synthetic = dir.path().join("raced.bin");
    std::fs::write(&synthetic, b"0123456789").unwrap();
    let mut active_task = json!({
        "dir": dir.path().to_string_lossy(),
        "kind": "http",
        "status": "active",
        "completedLength": "0",
        "files": [{
            "path": format!("{}.part", synthetic.to_string_lossy()),
            "length": "10",
            "completedLength": "0",
        }],
    });
    let stopped_task = json!({
        "status": "removed",
        "completedBeforeRemove": true,
        "completedLength": "10",
        "files": [{
            "path": synthetic.to_string_lossy(),
            "length": "10",
            "completedLength": "10",
        }],
    });
    merge_stopped_task_detail(&mut active_task, stopped_task);
    let plan = plan_file_cleanup(active_task);
    assert_eq!(own_final_names(&plan), std::slice::from_ref(&synthetic));
    assert!(plan.replaces_files);
    let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
        Ok(())
    });
    assert_eq!(err, None);
    assert!(!synthetic.exists());

    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = server.accept().await {
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req).await;
            let answer = "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone";
            let _ = stream.write_all(answer.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    let opts = json!({
        "dir": tmp.path().to_string_lossy(),
        "out": "done.bin",
        "split": "1",
    });
    let gid = core
        .add_uri(vec![format!("http://{addr}/done.bin")], None, Some(opts))
        .await
        .unwrap()
        .remove(0);
    let mgr = engine::get_manager().await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let st = mgr.tell_status_detail(&gid).await.unwrap();
        if st["status"] == "complete" {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "never completed");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let done = tmp.path().join("done.bin");
    assert!(done.exists());

    mgr.remove(&gid).await.unwrap();
    assert_eq!(
        mgr.tell_status_detail(&gid).await.unwrap()["completedBeforeRemove"],
        json!(true)
    );
    core.remove_task(&gid, true).await.unwrap();
    assert!(!done.exists());
    let _ = core.stop_engine().await;
}
