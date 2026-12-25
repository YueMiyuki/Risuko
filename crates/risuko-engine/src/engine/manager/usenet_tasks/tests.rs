use super::*;
use crate::engine::manager::test_support::*;

#[test]
fn usenet_failure_records_a_structured_par2_summary() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    let repair_failure = UsenetRepairFailure {
        needed_blocks: 184,
        available_blocks: 62,
        partials_retained: true,
    };

    let error_code = finish_usenet_failure(
        &mut task,
        "PAR2 recovery is insufficient: need 184 blocks, have 62",
        Some(repair_failure.clone()),
    );

    assert_eq!(error_code.to_string(), "554");
    assert_eq!(task.usenet_stage.as_deref(), Some("error"));
    assert_eq!(task.usenet_repair_failure, Some(repair_failure));
}

#[test]
fn usenet_success_assigns_or_clears_the_warning() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    task.usenet_repair_failure = Some(UsenetRepairFailure {
        needed_blocks: 4,
        available_blocks: 1,
        partials_retained: true,
    });

    finish_usenet_success(&mut task, Some("cleanup-incomplete"));
    assert_eq!(task.usenet_warning.as_deref(), Some("cleanup-incomplete"));
    assert!(task.usenet_repair_failure.is_none());

    finish_usenet_success(&mut task, None);
    assert!(task.usenet_warning.is_none());
}

#[test]
fn a_completed_usenet_task_has_no_article_list() {
    let dir = tempfile::tempdir().unwrap();
    let first = dir.path().join("one.bin");
    let second = dir.path().join("two.bin");
    std::fs::write(&first, b"a").unwrap();
    std::fs::write(&second, b"b").unwrap();
    let output_paths = HashMap::from([(0, first.clone()), (1, second.clone())]);
    let mut task = usenet_task_with_segments("ugid", TaskStatus::Active);

    let completed = complete_usenet_task(&mut task, &first, None, &output_paths);

    assert_eq!(completed, 50);
    assert_eq!(task.usenet_stage.as_deref(), Some("complete"));
    let files: Vec<(String, String, String)> = task
        .files
        .iter()
        .map(|file| {
            (
                file.path.clone(),
                file.length.clone(),
                file.completed_length.clone(),
            )
        })
        .collect();
    assert_eq!(
        files,
        vec![
            (
                first.to_string_lossy().to_string(),
                "30".into(),
                "30".into()
            ),
            (
                second.to_string_lossy().to_string(),
                "20".into(),
                "20".into()
            ),
        ]
    );
    let usenet = task.usenet.as_ref().expect("usenet data is kept");
    let names: Vec<&str> = usenet.files.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(names, ["one.bin", "two.bin"]);
    assert!(usenet.files.iter().all(|file| file.segments.is_empty()));
}

#[test]
fn usenet_failure_clears_the_warning() {
    let mut task = DownloadTask::new_usenet(
        "ugid".into(),
        "/dl".into(),
        None,
        None,
        Map::new(),
        Vec::new(),
    );
    task.usenet_warning = Some("archive-cleanup-unsupported".into());

    finish_usenet_failure(&mut task, "connection refused", None);

    assert!(task.usenet_warning.is_none());
}

#[test]
fn usenet_stage_updates_cannot_regress() {
    assert!(should_update_usenet_stage(Some("assembling"), "repairing"));
    assert!(!should_update_usenet_stage(Some("verifying"), "assembling"));
    assert!(!should_update_usenet_stage(Some("complete"), "fetching"));
    assert!(!should_update_usenet_stage(Some("error"), "complete"));
    assert!(should_update_usenet_stage(None, "fetching"));
}

#[test]
fn a_usenet_file_takes_the_name_and_the_state_it_has_on_disk() {
    let mut task = make_task("u", TaskStatus::Active);
    task.kind = TaskKind::Usenet;
    task.files = vec![mk_metalink_file("1", 10, 0), mk_metalink_file("2", 20, 0)];
    let mut told = |is_finished| {
        let output = UsenetEvent::Output {
            index: 1,
            path: "/dl/2 (1).bin".into(),
            is_finished,
        };
        apply_usenet_event(&mut task, output);
        (task.files.iter())
            .map(|file| (file.path.clone(), file.completed_length.clone()))
            .collect::<Vec<_>>()
    };
    let files = |second: &str| {
        [("/dl/1.bin", "0"), ("/dl/2 (1).bin", second)]
            .map(|(path, bytes)| (path.to_string(), bytes.to_string()))
    };
    assert_eq!(told(false), files("0"));
    assert_eq!(told(true), files("20"));
    assert_eq!(told(false), files("0"));
}

#[tokio::test]
async fn usenet_progress_leaves_per_file_entries_alone() {
    let file = |name: &str, id: &str, bytes: u64| {
        format!(
            r#"<file poster="p" date="1" subject="&quot;{name}&quot; yEnc (1/1)"><groups><group>a.b</group></groups><segments><segment bytes="{bytes}" number="1">{id}</segment></segments></file>"#
        )
    };
    let nzb = format!(
        r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">{}{}</nzb>"#,
        file("one.bin", "o@t", 1000),
        file("two.bin", "t@t", 500),
    );
    let mgr = make_test_manager(Vec::new());
    let mut options = Map::new();
    options.insert("pause".into(), Value::String("true".into()));
    let gid = mgr.add_nzb_task(nzb.into_bytes(), options).await.unwrap();
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .status = TaskStatus::Active;
    let worker = fake_worker(next_worker_epoch());
    worker.total.store(1500, Ordering::Relaxed);
    worker.completed.store(700, Ordering::Relaxed);
    mgr.active_downloads
        .write()
        .await
        .insert(gid.clone(), worker);

    mgr.update_progress().await;

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.total_length, 1500);
    assert_eq!(task.completed_length, 700);
    let lengths: Vec<_> = task
        .files
        .iter()
        .map(|f| (f.length.as_str(), f.completed_length.as_str()))
        .collect();
    assert_eq!(lengths, [("1000", "0"), ("500", "0")]);
}
