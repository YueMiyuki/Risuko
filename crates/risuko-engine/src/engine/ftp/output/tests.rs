use serde_json::Map;

use super::*;

#[test]
fn the_file_name_is_a_single_safe_component() {
    let name = filename("/x/..\\..\\evil:name.exe", "");
    assert!(!name.contains(['\\', '/', ':']), "{name}");
    assert_eq!(filename("/a/b/file.bin", ""), "file.bin");
    assert_eq!(filename("/a/b/file.bin", "../x/y.bin"), "_x_y.bin");
    assert_eq!(filename("/a/CON", ""), "download");
    assert_eq!(filename("/", ""), "download");
    assert_eq!(filename("", ""), "download");
}

#[tokio::test(start_paused = true)]
async fn another_downloads_partial_is_left_alone() {
    let dir = tempfile::tempdir().unwrap();
    let theirs = dir.path().join("file.bin.part");
    fs::write(&theirs, b"paused elsewhere").unwrap();
    let job_with = |options| Job {
        reserved_parts: vec![theirs.to_string_lossy().into_owned()],
        ..Job::new(Vec::new(), dir.path().to_str().unwrap(), options)
    };

    let job = job_with(Map::new());
    let output = claim(&job, "/pub/file.bin").await.unwrap();
    assert_eq!(output.filename, "file.1.bin");
    assert_eq!(output.part_path, dir.path().join("file.1.bin.part"));
    assert_eq!(job.taken_name.lock().as_deref(), Some("file.1.bin"));
    assert_eq!(fs::read(&theirs).unwrap(), b"paused elsewhere");

    let keeps_name = Map::from_iter([("auto-file-renaming".to_string(), false.into())]);
    assert!(claim(&job_with(keeps_name), "/pub/file.bin").await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_downloads_own_partial_is_resumed_and_a_second_writer_is_renamed() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("file.bin.part"), b"mine").unwrap();
    let new_job = || Job::new(Vec::new(), dir.path().to_str().unwrap(), Map::new());

    let first_job = new_job();
    let first = claim(&first_job, "/pub/file.bin").await.unwrap();
    assert_eq!(first.filename, "file.bin");
    assert_eq!(*first_job.taken_name.lock(), None);

    let second = claim(&new_job(), "/pub/file.bin").await.unwrap();
    assert_eq!(second.filename, "file.1.bin");
    drop(first);
    let named = Job {
        out: "kept.iso".into(),
        ..new_job()
    };
    let named = claim(&named, "/pub/file.bin").await.unwrap();
    assert_eq!(named.part_path, dir.path().join("kept.iso.part"));
}

#[tokio::test]
async fn finishing_never_overwrites_an_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("a.bin"), b"old").unwrap();
    let job = Job::new(Vec::new(), dir.path().to_str().unwrap(), Map::new());
    let output = claim(&job, "/a.bin").await.unwrap();
    fs::write(&output.part_path, b"new").unwrap();
    let path = output.finalize(dir.path()).unwrap();
    assert_eq!(path, dir.path().join("a.1.bin"));
    assert_eq!(fs::read(dir.path().join("a.bin")).unwrap(), b"old");
    assert_eq!(fs::read(&path).unwrap(), b"new");
}
