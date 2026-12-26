use std::cell::RefCell;
use std::fs;

use risuko_engine::engine::{UsedPaths, CHUNK_META_SUFFIX, RESUME_META_SUFFIX};
use serde_json::json;
use sha2::{Digest, Sha256};

use super::*;
use crate::facade::test_support::{serve, until, Served, TestCore};

struct Folder(tempfile::TempDir);

impl Folder {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn with(self, files: &[&str]) -> Self {
        for name in files {
            let path = self.path(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"0123456789").unwrap();
        }
        self
    }

    fn has(&self, name: &str) -> bool {
        self.path(name).exists()
    }

    fn task(&self, kind: TaskKind, status: TaskStatus, files: &[&str]) -> DownloadTask {
        let file = |name: &&str| DownloadFile {
            path: self.path(name).to_string_lossy().into_owned(),
            length: 10,
            completed_length: 10,
            selected: true,
            ..Default::default()
        };
        DownloadTask {
            dir: self.0.path().to_string_lossy().into_owned(),
            kind,
            status,
            completed_length: 10,
            files: files.iter().map(file).collect(),
            bt_name: files[0].split_once('/').map(|(folder, _)| folder.into()),
            bt_files_initialized: true,
            ..Default::default()
        }
    }

    fn torrent(&self, files: &[&str]) -> FileCleanup {
        plan(&self.task(TaskKind::Torrent, TaskStatus::Active, files))
    }

    fn delete(&self, cleanup: FileCleanup, used: &[&str]) -> Option<String> {
        let used = used
            .iter()
            .map(|name| self.path(name).to_string_lossy().into_owned());
        let used: Vec<String> = used.collect();
        let others = || UsedPaths {
            unfinished: used.clone(),
            ..Default::default()
        };
        Trash::new(others, remove_for_good).delete(&[cleanup])
    }
}

fn plan(task: &DownloadTask) -> FileCleanup {
    plan_file_cleanup(task, Reached::default())
}

fn remove_for_good(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }
    Ok(())
}

#[test]
fn a_torrent_loses_only_its_own_files() {
    let files = ["Pack/a.bin", "Pack/c.bin", "Pack/theirs.bin", "Pack.part"];
    let parts = ["Pack/.risuko-parts/ab12/3", "Pack/.risuko-parts/cd34/0"];
    let dir = Folder::new().with(&files).with(&parts);
    let own = &files[..2];
    let mut task = dir.task(TaskKind::Torrent, TaskStatus::Active, own);
    task.info_hash = Some("ab12".into());
    assert_eq!(dir.delete(plan(&task), &["Pack/theirs.bin"]), None);
    assert_eq!(files.map(|name| dir.has(name)), [false, false, true, true]);
    assert_eq!(parts.map(|name| dir.has(name)), [false, true]);

    let dir = Folder::new().with(&["Release/keep.txt", "Release.part/a", "Release.part/b"]);
    let cleanup = dir.torrent(&["Release.part/a", "Release.part/b"]);
    assert_eq!(dir.delete(cleanup, &[]), None);
    assert!(!dir.has("Release.part") && dir.has("Release/keep.txt"));
}

#[test]
fn a_torrent_file_named_part_is_not_taken_for_an_unfinished_one() {
    let names = ["film.mkv", "film.mkv.part", "film.mkv.part.part"];
    let dir = Folder::new().with(&names);
    assert_eq!(dir.delete(dir.torrent(&["film.mkv.part"]), &[]), None);
    assert_eq!(names.map(|name| dir.has(name)), [true, false, true]);
}

#[test]
fn a_torrent_that_never_wrote_keeps_the_files_that_were_there() {
    let dir = Folder::new().with(&["old.iso", "Pack/a.bin", "Pack/b.bin"]);
    for files in [&["old.iso"][..], &["Pack/a.bin", "Pack/b.bin"]] {
        let mut task = dir.task(TaskKind::Torrent, TaskStatus::Error, files);
        task.bt_files_initialized = false;
        task.completed_length = 0;
        let cleanup = plan(&task);
        assert!(!cleanup.replaces_files);
        assert_eq!(dir.delete(cleanup, &[]), None);
        assert!(files.iter().all(|name| dir.has(name)));
    }
}

#[test]
fn an_unfinished_download_keeps_the_file_whose_name_it_wants() {
    let deletes_file = |kind, status, bytes, length| {
        let dir = Folder::new().with(&["film.mkv", "film.mkv.part"]);
        let mut task = dir.task(kind, status, &["film.mkv"]);
        task.completed_length = bytes;
        task.files[0].completed_length = bytes;
        task.files[0].length = length;
        assert_eq!(dir.delete(plan(&task), &[]), None);
        assert!(!dir.has("film.mkv.part"), "{kind:?} {bytes}");
        !dir.has("film.mkv")
    };
    use TaskKind::*;
    for kind in [
        Http, Ftp, Ed2k, M3u8, Adc, Gnutella, G2, Metalink, Usenet, Media,
    ] {
        for bytes in [0, 5, 10] {
            let is_own = match kind {
                Media => bytes > 0,
                Metalink | Usenet => bytes == 10,
                _ => false,
            };
            assert_eq!(
                deletes_file(kind, TaskStatus::Error, bytes, 10),
                is_own,
                "{kind:?} {bytes}"
            );
        }
        assert!(deletes_file(kind, TaskStatus::Complete, 10, 10), "{kind:?}");
    }
    assert!(
        !deletes_file(Metalink, TaskStatus::Error, 12, 12),
        "of another length"
    );
}

#[test]
fn a_renamed_swarm_download_takes_only_the_partial_named_after_its_link() {
    let dir = Folder::new().with(&["song.mp3.part", "chosen.mp3.part"]);
    let mut task = dir.task(TaskKind::Adc, TaskStatus::Paused, &["chosen.mp3"]);
    let hash = "A".repeat(39);
    task.uris = vec![format!("adc://hub:1/?TTH={hash}&xl=10&dn=song.mp3")];
    assert_eq!(dir.delete(plan(&task), &[]), None);
    assert!(!dir.has("song.mp3.part") && dir.has("chosen.mp3.part"));
}

#[test]
fn a_usenet_download_leaves_no_partial_files_or_records() {
    let files = [
        "README.download.part",
        "README.part.resume.json",
        "film.mkv",
        "film.mkv.resume.json",
    ];
    let dir = Folder::new().with(&files);
    let mut task = dir.task(TaskKind::Usenet, TaskStatus::Error, &["README", "film.mkv"]);
    task.files[0].completed_length = 0;
    assert_eq!(dir.delete(plan(&task), &["film.mkv"]), None);
    assert_eq!(files.map(|name| dir.has(name)), [false, false, true, true]);
    assert_eq!(dir.delete(plan(&task), &[]), None);
    assert!(!files.iter().any(|name| dir.has(name)));
}

#[test]
fn only_tasks_that_wrote_their_files_replace_an_older_one() {
    let dir = Folder::new();
    let replaces = |kind, status| plan(&dir.task(kind, status, &["a"])).replaces_files;
    assert!(replaces(TaskKind::Http, TaskStatus::Complete));
    assert!(!replaces(TaskKind::Http, TaskStatus::Error));
    assert!(!replaces(TaskKind::Media, TaskStatus::Complete));
    assert!(!replaces(TaskKind::Usenet, TaskStatus::Complete));
    let mut task = dir.task(TaskKind::Torrent, TaskStatus::Active, &["a"]);
    task.seeder = true;
    assert!(plan(&task).replaces_files);
    let options = TaskManager::seed_in_place_options("/");
    task.options = options;
    assert!(!plan(&task).replaces_files);
}

#[test]
fn many_tasks_keep_the_files_of_one_added_meanwhile() {
    let dir = Folder::new();
    let packs: Vec<[String; 2]> = (0..=200)
        .map(|i| ["a", "b"].map(|file| format!("Pack{i}/{file}")))
        .collect();
    let mut cleanups = Vec::new();
    for [a, b] in &packs {
        let dir = &dir;
        for name in [a, b] {
            fs::create_dir_all(dir.path(name).parent().unwrap()).unwrap();
            fs::write(dir.path(name), b"data").unwrap();
        }
        cleanups.push(dir.torrent(&[a, b]));
    }
    let [kept, removed] = packs.last().unwrap();
    let added = RefCell::new(Vec::new());
    let others = || UsedPaths {
        unfinished: added.borrow().clone(),
        ..Default::default()
    };
    let remove = |paths: &[PathBuf]| {
        added.replace(vec![dir.path(kept).to_string_lossy().into_owned()]);
        remove_for_good(paths)
    };
    assert_eq!(Trash::new(others, remove).delete(&cleanups), None);
    assert!(packs[..200].iter().all(|[a, _]| !dir.has(a)));
    assert!(dir.has(kept) && !dir.has(removed));
}

#[test]
fn a_locked_file_does_not_hold_up_the_others() {
    let names: Vec<String> = (0..450).map(|i| format!("{i}.bin")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let records = [7, 8].map(|i| format!("{i}.bin{RESUME_META_SUFFIX}"));
    let dir = Folder::new()
        .with(&names)
        .with(&records.each_ref().map(String::as_str));
    let locked = dir.path("7.bin");
    let mut batches = Vec::new();
    let cleanup = plan(&dir.task(TaskKind::Metalink, TaskStatus::Complete, &names));
    let remove = |paths: &[PathBuf]| {
        batches.push(paths.len());
        if paths.contains(&locked) {
            return Err("locked".to_string());
        }
        remove_for_good(paths)
    };
    let error = Trash::new(UsedPaths::default, remove).delete(&[cleanup]);
    assert_eq!(error.as_deref(), Some("locked"));
    assert_eq!(batches.len(), 1 + 200 + 2);
    assert_eq!(names.iter().filter(|name| dir.has(name)).count(), 1);
    assert_eq!(records.map(|name| dir.has(&name)), [true, false]);
}

#[test]
fn copies_of_the_torrent_go_and_nothing_that_looks_like_them() {
    let hash = "ab".repeat(20);
    let copies = [
        format!("{hash}.torrent"),
        format!("[metadata]{hash}.torrent"),
    ];
    let others = [
        format!("{hash}.torrent.part"),
        format!("{hash}.torrent{CHUNK_META_SUFFIX}"),
    ];
    let dir = Folder::new().with(&["a.bin"]);
    let dir = dir.with(&copies.each_ref().map(String::as_str));
    let dir = dir.with(&others.each_ref().map(String::as_str));
    let mut task = dir.task(TaskKind::Torrent, TaskStatus::Complete, &["a.bin"]);
    task.info_hash = Some(hash);
    assert_eq!(dir.delete(plan(&task), &[]), None);
    assert_eq!(copies.map(|name| dir.has(&name)), [false; 2]);
    assert_eq!(others.map(|name| dir.has(&name)), [true; 2]);
}

fn served(name: &'static str, length: usize) -> Served {
    let body = b"data".to_vec();
    Served { name, length, body }
}

#[tokio::test]
async fn a_file_that_finished_just_before_the_stop_is_deleted() {
    let test = TestCore::start().await;
    let server = serve(vec![served("done.bin", 4), served("slow.bin", 1000)]).await;
    let file = |name| format!(r#"<file name="{name}"><url>http://{server}/{name}</url></file>"#);
    let metalink = format!(
        r#"<metalink xmlns="urn:ietf:params:xml:ns:metalink">{}{}</metalink>"#,
        file("done.bin"),
        file("slow.bin"),
    );
    let options = test.options(json!({}));
    let gid = test
        .mgr
        .add_metalink_task(metalink.into_bytes(), options)
        .await;
    let gid = gid.unwrap();
    let done = test.dir.path().join("done.bin");
    until("done.bin", async || done.exists()).await;
    let removed = test
        .core
        .remove_tasks(std::slice::from_ref(&gid), true)
        .await;
    assert_eq!(removed, Ok(None));
    assert!(!done.exists());
    assert_eq!(test.status(&gid).await, None);

    let gid = test
        .add(format!("http://{server}/done.bin"), json!({}))
        .await;
    until("a finished task", async || {
        test.status(&gid).await == Some(TaskStatus::Complete)
    })
    .await;
    assert!(done.exists());
    test.mgr.remove(&gid).await.unwrap();
    assert_eq!(test.core.remove_tasks(&[gid], true).await, Ok(None));
    assert!(!done.exists());
    test.stop().await;
}

#[tokio::test]
async fn an_nzb_added_again_keeps_the_files_of_the_first_one() {
    let test = TestCore::start().await;
    let nzb = r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p" date="1" subject="&quot;done.bin&quot; yEnc (1/1)"><groups><group>a.b</group></groups><segments><segment bytes="9" number="1">done@t</segment></segments></file></nzb>"#;
    let options = test.options(json!({ "pause": "true" }));
    let gid = test.mgr.add_nzb_task(nzb.into(), options).await.unwrap();
    let done = test.dir.path().join("done.bin");
    fs::write(&done, b"data").unwrap();
    let listed = [&1u32.to_be_bytes()[..], &9u64.to_be_bytes(), b"done@t\0"].concat();
    let hash = Sha256::digest(listed);
    let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    let record = json!({
        "version": 2,
        "manifestSha256": hash,
        "completedBytes": 4,
        "expectedSize": 4,
    });
    fs::write(engine::usenet_resume_path(&done), record.to_string()).unwrap();
    assert_eq!(test.core.remove_tasks(&[gid], true).await, Ok(None));
    assert!(done.exists());
    test.stop().await;
}

#[tokio::test]
async fn a_torrent_seeded_in_place_leaves_the_earlier_download() {
    let test = TestCore::start().await;
    let movie = Served {
        name: "movie.bin",
        length: 32_768,
        body: vec![5; 32_768],
    };
    let server = serve(vec![movie]).await;
    let gid = test
        .add(format!("http://{server}/movie.bin"), json!({}))
        .await;
    until("the download", async || {
        test.status(&gid).await == Some(TaskStatus::Complete)
    })
    .await;
    let movie = test.dir.path().join("movie.bin");
    let request = json!({
        "path": movie,
        "outputDir": test.dir.path(),
        "version": "v1",
        "seed": true,
    });
    let request = serde_json::from_value(request).unwrap();
    let created = test
        .core
        .torrent_create
        .create("a".into(), request, |_| {})
        .await;
    let gid = created.unwrap().gid.unwrap();
    let seeds = |task: &DownloadTask| task.seeder && task.bt_files_initialized;
    until("a seed", async || {
        test.mgr.read_task(&gid, seeds).await == Some(true)
    })
    .await;
    assert_eq!(test.core.remove_tasks(&[gid], true).await, Ok(None));
    assert!(movie.exists());
    test.stop().await;
}

#[tokio::test]
async fn a_running_download_keeps_the_torrent_folder_it_writes_to() {
    let test = TestCore::start().await;
    let server = serve(vec![served("other.bin", 1000)]).await;
    let pack = test.dir.path().join("Pack");
    let own = ["a.bin", "b.bin"].map(|name| pack.join(name));
    fs::create_dir(&pack).unwrap();
    for path in &own {
        fs::write(path, b"1").unwrap();
    }
    test.add(format!("http://{server}/other.bin"), json!({ "dir": pack }))
        .await;
    until("a partial file", async || {
        engine::is_part_claimed_within(&pack)
    })
    .await;
    let file = |path: &PathBuf| DownloadFile {
        path: path.to_string_lossy().into_owned(),
        selected: true,
        ..Default::default()
    };
    let torrent = DownloadTask {
        dir: test.dir.path().to_string_lossy().into_owned(),
        kind: TaskKind::Torrent,
        status: TaskStatus::Complete,
        bt_name: Some("Pack".into()),
        bt_files_initialized: true,
        files: own.iter().map(file).collect(),
        ..Default::default()
    };
    let mut trash = Trash::new(UsedPaths::default, remove_for_good);
    assert_eq!(trash.delete(&[plan(&torrent)]), None);
    assert_eq!(own.map(|path| path.exists()), [false; 2]);
    assert!(Path::new(&pack.join("other.bin.part")).exists());
    test.stop().await;
}
