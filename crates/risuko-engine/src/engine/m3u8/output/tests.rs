use super::*;

#[test]
fn a_nameless_link_still_gets_a_file_name() {
    for (uri, name) in [
        ("https://example.com/video.m3u8", "video.ts"),
        ("https://example.com/live/stream.m3u?token=abc", "stream.ts"),
        ("https://example.com/path/", "download.ts"),
    ] {
        assert_eq!(default_name(uri), name, "{uri}");
    }
}

#[tokio::test]
async fn joining_keeps_the_order_and_a_pause_leaves_only_the_segments() {
    let dir = tempfile::tempdir().unwrap();
    let staged = Staged {
        folder: dir.path().to_path_buf(),
        name: "v.ts".to_string(),
        video: vec![dir.path().join("a"), dir.path().join("b")],
        audio: Vec::new(),
    };
    std::fs::write(&staged.video[0], b"hello ").unwrap();
    std::fs::write(&staged.video[1], b"world").unwrap();

    let cancel = CancellationToken::new();
    let output = assemble(&staged, dir.path(), false, &cancel).await.unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), b"hello world");

    cancel.cancel();
    let paused = assemble(&staged, dir.path(), false, &cancel).await;
    assert_eq!(paused, Err("cancelled".to_string()));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 3);
}
