use serde_json::json;

use super::*;
use crate::facade::test_support::TestCore;

#[test]
fn a_link_to_an_nzb_is_known_by_its_file_name() {
    let name = |link| name_in_nzb_link(link).unwrap_or_default();
    assert_eq!(
        name("https://index.example/get/My%20Show.NZB?key=1"),
        "My Show.NZB"
    );
    assert_eq!(name("https://index.example/get/show.zip?file=a.nzb"), "");
    assert_eq!(name("ftp://index.example/show.nzb"), "");
}

#[test]
fn links_without_a_file_name_never_share_one() {
    let name = |link| {
        let mut options = TaskOptions::new();
        keep_name(link, &mut options);
        options.remove("out").unwrap_or_default().to_string()
    };
    assert_eq!(
        name("https://a.example/b/My%20film.mkv?x=1"),
        "\"My film.mkv\""
    );
    let first = name("https://a.example/get?id=1");
    assert!(first.starts_with("\"download-"), "{first}");
    assert_ne!(first, name("https://a.example/get?id=2"));
    assert_eq!(name("magnet:?xt=urn:btih:0"), "null");
}

#[tokio::test]
async fn adding_reports_what_did_not_work_and_keeps_the_rest() {
    let test = TestCore::start().await;
    let paused = test.options(json!({ "pause": "true" }));
    let links = ["  http://127.0.0.1:1/a.bin ", "", "nonsense://b"].map(String::from);
    let names = ["mine.bin".to_string()];
    let added = test
        .core
        .add_links(links.to_vec(), &names, paused.clone())
        .await
        .unwrap();
    let name = |task: &engine::task::DownloadTask| task.name();
    assert_eq!(
        test.mgr.read_task(&added[0], name).await.as_deref(),
        Some("mine.bin")
    );
    assert!(test
        .core
        .add_links(vec![" ".into()], &[], paused.clone())
        .await
        .is_err());

    let mirrors = ["http://127.0.0.1:1/a.iso", "ftp://127.0.0.1/a.iso"].map(String::from);
    let refused = test
        .core
        .add_mirrors(mirrors.to_vec(), paused.clone())
        .await;
    assert!(refused.unwrap_err().ends_with("ftp://127.0.0.1/a.iso"));

    let files = ["none.torrent", "note.txt"].map(|name| test.dir.path().join(name));
    std::fs::write(&files[1], "text").unwrap();
    let files = files.map(|path| path.to_string_lossy().into_owned());
    let added = test.core.add_files(files.to_vec(), paused).await.unwrap();
    assert!(added
        .iter()
        .all(|file| file.gid.is_none() && file.error.is_some()));

    let session = test.core.paths.config_dir.join(engine::SESSION_FILENAME);
    let is_saved = async || {
        let saved = std::fs::read_to_string(&session).unwrap_or_default();
        saved.contains("mine.bin")
    };
    crate::facade::test_support::until("a saved list", is_saved).await;
    test.stop().await;
}
