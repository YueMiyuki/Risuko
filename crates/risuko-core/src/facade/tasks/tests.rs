use std::collections::BTreeMap;

use risuko_engine::engine::task::TaskKind;
use serde_json::json;

use super::*;
use crate::facade::test_support::TestCore;
use crate::policies::{CoreEvent, Sample};

#[test]
fn a_batch_handles_running_tasks_after_the_queued_ones() {
    let gids = ["run1", "wait1", "run2", "wait2"].map(String::from);
    let active = HashSet::from(["run1", "run2", "other"].map(String::from));
    assert_eq!(
        running_last(&gids, &active),
        ["wait1", "wait2", "run1", "run2"]
    );
}

#[tokio::test]
async fn a_check_of_the_files_reports_what_it_found() {
    let test = TestCore::start().await;
    let core = &test.core;
    let movie = test.dir.path().join("movie.bin");
    let content = vec![7u8; 300_000];
    let mut damaged = content.clone();
    damaged[40_000] = 0;
    std::fs::write(&movie, &content).unwrap();
    let request = json!({
        "path": movie,
        "outputDir": test.dir.path(),
        "version": "v1",
        "pieceLength": 16_384,
    });
    let request = serde_json::from_value(request).unwrap();
    let created = core
        .torrent_create
        .create("made".into(), request, |_| {})
        .await;
    let options = test.options(json!({ "pause": "true", "keep-seeding": "false" }));
    let added = core.add_files(vec![created.unwrap().output], options).await;
    let gid = added.unwrap().remove(0).gid.unwrap();
    let mut events = core.subscribe();
    let mut check = async || {
        core.check_task_files(&gid).await.unwrap();
        loop {
            match events.recv().await.unwrap() {
                CoreEvent::FilesChecked {
                    missing, paused, ..
                } => break Some((missing, paused)),
                CoreEvent::DownloadComplete { .. } => break None,
                _ => {}
            }
        }
    };
    let received = async || {
        core.policies.recorder.flush().await;
        let months = core.stats.with_store(|store| store.monthly.clone()).await;
        let days = months.into_values().flat_map(BTreeMap::into_values);
        days.sum::<u64>()
    };

    std::fs::write(&movie, &damaged).unwrap();
    assert_eq!(check().await, Some((16_384, true)));
    assert_eq!(received().await, 0);
    let known = core
        .stats
        .with_store(|store| store.baselines[&gid].completed_length);
    assert_eq!(known.await, 300_000 - 16_384);
    let whole = Sample {
        gid: gid.clone(),
        kind: TaskKind::Torrent,
        is_seeding: false,
        is_checking: false,
        total: 300_000,
        completed: 300_000,
        download_speed: 0,
        upload_speed: 0,
    };
    core.policies.recorder.record(&[whole]).await;
    assert_eq!(received().await, 16_384);

    std::fs::write(&movie, &content).unwrap();
    assert_eq!(check().await, None);
    assert_eq!(check().await, Some((0, false)));
    std::fs::write(&movie, &damaged).unwrap();
    assert_eq!(check().await, Some((16_384, false)));
    assert!(core.check_task_files("missing").await.is_err());
    test.stop().await;
}
