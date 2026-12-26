use super::*;
use crate::engine::manager::test_support::*;

#[test]
fn stored_tasks_without_a_rule_keep_leftover_limits_as_a_cap() {
    let stale = serde_json::json!({"seed-time": "30", "seed-ratio": "2"});
    let mut task = make_torrent_task("s", TaskStatus::Active);
    task.options = stale.as_object().unwrap().clone();
    task.total_length = 100;
    task.upload_length = 100;
    task.seeded_ms = 60_000;
    assert!(!should_seed(&task, SeedGoal::Off));
    assert!(should_seed(&task, SeedGoal::Forever));
    assert!(!should_seed(&task, SeedGoal::global(true, false, 1.0, 0)));
    assert!(!should_seed(&task, SeedGoal::global(true, false, 0.0, 1)));
    task.seeded_ms = 30 * 60_000;
    assert!(!should_seed(&task, SeedGoal::Forever));

    let limited = |ratio, minutes| SeedGoal::Limited { ratio, minutes };
    assert_eq!(
        resolve_seed_goal(&task.options, SeedGoal::Forever),
        limited(2.0, 30)
    );
    assert_eq!(
        resolve_seed_goal(&task.options, limited(3.0, 10)),
        limited(2.0, 10)
    );
    assert_eq!(
        resolve_seed_goal(&task.options, limited(1.0, 0)),
        limited(1.0, 30)
    );
    task.options.insert("seed-ratio".into(), Value::from(0));
    task.options.insert("seed-time".into(), Value::from(0));
    assert_eq!(
        resolve_seed_goal(&task.options, SeedGoal::Forever),
        SeedGoal::Forever
    );
}

#[test]
fn task_rules_take_precedence_over_global_seeding() {
    let mut task = make_torrent_task("s", TaskStatus::Active);
    task.total_length = 100;
    task.upload_length = 200;
    task.options
        .insert("keep-seeding".into(), Value::from("false"));
    assert!(!should_seed(&task, SeedGoal::Forever));
    task.options
        .insert("keep-seeding".into(), Value::Bool(true));
    assert!(should_seed(&task, SeedGoal::Off));
    task.options.insert("seed-ratio".into(), Value::from("3"));
    assert!(should_seed(&task, SeedGoal::Off));
    task.upload_length = 300;
    assert!(!should_seed(&task, SeedGoal::Forever));
    task.options = TaskManager::seed_in_place_options("/x");
    task.options.insert("seed-ratio".into(), Value::from(1));
    assert!(should_seed(&task, SeedGoal::Off));
    task.options.remove("seed-time");
    task.options.remove("seed-ratio");
    assert!(should_seed(&task, SeedGoal::Off));
}

#[test]
fn inherited_seeding_stops_at_the_first_enabled_limit() {
    let mut task = make_torrent_task("s", TaskStatus::Active);
    task.total_length = 100;
    let mut system = Map::new();
    system.insert("seed-ratio".into(), Value::from("1.5"));
    system.insert("seed-time".into(), Value::from(20));
    let mut user = Map::new();
    user.insert("keep-seeding".into(), Value::Bool(true));
    assert!(!should_seed(
        &task,
        EngineOptions::from_config(&system, &user).seed_goal()
    ));
    user.insert("enable-seeding".into(), Value::from("true"));
    let forever = EngineOptions::from_config(&system, &user).seed_goal();
    user.insert("keep-seeding".into(), Value::from("false"));
    let limited = EngineOptions::from_config(&system, &user).seed_goal();
    assert!(should_seed(&task, limited));
    task.seeded_ms = 20 * 60_000;
    assert!(!should_seed(&task, limited));
    task.seeded_ms = 0;
    task.upload_length = 150;
    assert!(!should_seed(&task, limited));
    task.seeded_ms = 20 * 60_000;
    assert!(should_seed(&task, forever));

    system.insert("seed-ratio".into(), Value::from(0));
    task.seeded_ms = 0;
    assert!(should_seed(
        &task,
        EngineOptions::from_config(&system, &user).seed_goal()
    ));
    for empty in [
        Map::new(),
        [
            ("seed-ratio".into(), Value::from(0)),
            ("seed-time".into(), Value::from(0)),
        ]
        .into_iter()
        .collect(),
    ] {
        let goal = EngineOptions::from_config(&empty, &user).seed_goal();
        task.upload_length = 99;
        assert!(should_seed(&task, goal));
        task.upload_length = 100;
        assert!(!should_seed(&task, goal));
    }
}

fn seeder_with_earlier_seeding(start: u64) -> DownloadTask {
    let mut task = make_torrent_task("s", TaskStatus::Active);
    task.seeder = true;
    task.options
        .insert("keep-seeding".into(), Value::Bool(true));
    task.seeded_ms = 5 * 60_000;
    resume_seed_clock(&mut task, start);
    task
}

#[test]
fn the_seed_clock_counts_each_stretch_and_not_the_time_spent_paused() {
    let start = 1_800_000_000_000;
    let mut task = seeder_with_earlier_seeding(start);
    assert_eq!(task.seeding_total_ms(start + 60_000), 6 * 60_000);

    pause_seed_clock(&mut task, start + 60_000);
    assert_eq!((task.seeded_ms, task.seeding_since), (6 * 60_000, 0));
    assert_eq!(task.seeding_total_ms(start + 3_600_000), 6 * 60_000);

    resume_seed_clock(&mut task, start + 3_600_000);
    assert_eq!(task.seeding_since, start + 3_600_000);
    assert_eq!(
        task.seeding_total_ms(start + 3_630_000),
        6 * 60_000 + 30_000
    );

    clear_seeding(&mut task);
    assert!(!task.seeder);
    assert_eq!(task.seeding_since, 0);
    assert!(task.seeded_ms >= 6 * 60_000);
}

#[test]
fn the_progress_tick_folds_a_running_stretch_only_every_five_minutes() {
    let start = 1_800_000_000_000;
    let mut task = seeder_with_earlier_seeding(start);
    checkpoint_seed_clock(&mut task, start + 4 * 60_000);
    assert_eq!((task.seeded_ms, task.seeding_since), (5 * 60_000, start));

    let at = start + SEED_CLOCK_CHECKPOINT_MS;
    let total = task.seeding_total_ms(at);
    checkpoint_seed_clock(&mut task, at);
    assert_eq!((task.seeded_ms, task.seeding_since), (10 * 60_000, at));
    assert_eq!(task.seeding_total_ms(at), total);
}

#[test]
fn seeders_started_apart_checkpoint_on_the_same_tick() {
    let boundary = 1_800_000_000_000;
    for seeded_for in [60_000, 200_000] {
        let since = boundary - seeded_for;
        let mut task = seeder_with_earlier_seeding(since);
        checkpoint_seed_clock(&mut task, boundary - 1);
        assert_eq!(task.seeding_since, since);
        checkpoint_seed_clock(&mut task, boundary);
        assert_eq!(task.seeding_since, boundary);
    }
}

#[test]
fn the_progress_tick_closes_a_stray_stretch_and_starts_a_missing_one() {
    let start = 1_800_000_000_000;
    let mut paused = seeder_with_earlier_seeding(start);
    paused.status = TaskStatus::Paused;
    checkpoint_seed_clock(&mut paused, start + 60_000);
    assert_eq!((paused.seeded_ms, paused.seeding_since), (6 * 60_000, 0));

    let mut active = make_torrent_task("a", TaskStatus::Active);
    active.seeder = true;
    checkpoint_seed_clock(&mut active, start);
    assert_eq!((active.seeded_ms, active.seeding_since), (0, start));

    let mut downloading = make_torrent_task("d", TaskStatus::Active);
    checkpoint_seed_clock(&mut downloading, start);
    assert_eq!((downloading.seeded_ms, downloading.seeding_since), (0, 0));
}

#[test]
fn the_seed_time_goal_counts_time_seeded_in_earlier_stretches() {
    let start = 1_800_000_000_000;
    let task = seeder_with_earlier_seeding(start);
    assert!(seed_goal_met(&task, 6, 0.0, start + 60_000));
    assert!(!seed_goal_met(&task, 6, 0.0, start + 59_000));
}

async fn seeder_after_a_restart(
    stretch_ms: u64,
    stop: impl AsyncFnOnce(&TaskManager),
) -> DownloadTask {
    let dir = tempfile::TempDir::new().unwrap();
    let task = seeder_with_earlier_seeding(crate::engine::util::now_ms() - stretch_ms);
    let mgr = make_test_manager_in(&dir, vec![task]);
    stop(&mgr).await;
    let loaded = SessionManager::new(dir.path()).load().remove(0);
    assert_eq!(
        (loaded.status, loaded.seeding_since),
        (TaskStatus::Paused, 0)
    );
    loaded
}

#[tokio::test]
async fn time_seeded_before_a_restart_counts_toward_the_seed_time() {
    let an_hour_later = || crate::engine::util::now_ms() + 3_600_000;

    let crashed = seeder_after_a_restart(6 * 60_000, async |mgr| {
        mgr.update_progress().await;
        assert!(mgr.tasks.read().await[0].seeding_since > 0);
        mgr.save_session().await.unwrap();
    })
    .await;
    assert!(seed_goal_met(&crashed, 11, 0.0, an_hour_later()));
    assert!(!seed_goal_met(&crashed, 12, 0.0, an_hour_later()));

    let shut_down = seeder_after_a_restart(60_000, async |mgr| mgr.shutdown().await).await;
    assert!(seed_goal_met(&shut_down, 6, 0.0, an_hour_later()));
    assert!(!seed_goal_met(&shut_down, 7, 0.0, an_hour_later()));
}

#[tokio::test]
async fn pausing_a_seeder_stops_its_seed_clock_until_it_resumes() {
    let task = seeder_with_earlier_seeding(crate::engine::util::now_ms() - 60_000);
    let mgr = make_test_manager(vec![task]);

    mgr.pause("s").await.unwrap();
    let paused = mgr.tasks.read().await[0].clone();
    assert_eq!(paused.seeding_since, 0);
    assert!(paused.seeded_ms >= 6 * 60_000);

    mgr.unpause("s").await.unwrap();
    let resumed = mgr.tasks.read().await[0].clone();
    assert_eq!(resumed.status, TaskStatus::Active);
    assert!(resumed.seeding_since > 0);
    assert_eq!(resumed.seeded_ms, paused.seeded_ms);
}

async fn resume_after_switching_seeding_off(mgr: &TaskManager, gid: &str) -> (TaskStatus, bool) {
    mgr.pause(gid).await.unwrap();
    switch_seeding(mgr, false).await;
    mgr.unpause(gid).await.unwrap();
    mgr.update_progress().await;
    seeding_state(mgr, gid).await
}

#[tokio::test]
async fn a_disabled_inherited_torrent_completes_without_a_seeding_event() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    mgr.change_global_option(
        [
            ("keep-seeding".into(), Value::Bool(true)),
            ("seed-ratio".into(), Value::from(2)),
            ("seed-time".into(), Value::from(20)),
        ]
        .into_iter()
        .collect(),
    )
    .await;
    let mut events = mgr.events.subscribe();
    let (gid, _) = add_complete_torrent_with_rule(&mgr, dir.path(), &[]).await;
    wait_for("the torrent to complete without seeding", async || {
        mgr.update_progress().await;
        seeding_state(&mgr, &gid).await == (TaskStatus::Complete, false)
    })
    .await;
    let mut completions = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            EngineEvent::BtDownloadComplete { seeding, .. } => completions.push(("bt", seeding)),
            EngineEvent::DownloadComplete { seeded, .. } => completions.push(("done", seeded)),
            _ => {}
        }
    }
    assert_eq!(completions, [("bt", false), ("done", false)]);
}

#[tokio::test]
async fn switching_from_forever_to_limited_applies_the_saved_goal_to_a_running_torrent() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    mgr.change_global_option(
        [
            ("enable-seeding".into(), Value::Bool(true)),
            ("keep-seeding".into(), Value::Bool(true)),
            ("seed-time".into(), Value::from(1)),
        ]
        .into_iter()
        .collect(),
    )
    .await;
    let gid = seed_complete_torrent(&mgr, dir.path(), &[]).await;
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .seeded_ms = 60_000;
    mgr.update_progress().await;
    assert_eq!(seeding_state(&mgr, &gid).await, (TaskStatus::Active, true));
    mgr.change_global_option(
        [("keep-seeding".into(), Value::from("false"))]
            .into_iter()
            .collect(),
    )
    .await;
    mgr.update_progress().await;
    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
}

#[tokio::test]
async fn a_submitted_seed_time_overrides_global_off_until_the_task_reverts_to_global() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let gid = seed_complete_torrent(&mgr, dir.path(), &[("seed-time", "45")]).await;
    let reset = ["keep-seeding", "seed-ratio", "seed-time"]
        .into_iter()
        .map(|key| (key.into(), Value::Null))
        .collect();
    mgr.update_task(
        &gid,
        TaskPatch {
            options: Some(reset),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    mgr.update_progress().await;
    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
}

#[tokio::test]
async fn a_torrent_seeder_stops_when_its_rule_turns_seeding_off() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let gid = seed_complete_torrent(&mgr, dir.path(), &[]).await;
    let mut events = mgr.events.subscribe();

    let mut rule = Map::new();
    for (key, value) in [
        ("keep-seeding", "false"),
        ("seed-time", "0"),
        ("seed-ratio", "0"),
    ] {
        rule.insert(key.into(), Value::String(value.into()));
    }
    mgr.update_task(
        &gid,
        TaskPatch {
            options: Some(rule),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    mgr.update_progress().await;

    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
    let mut completed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::DownloadComplete { gid, seeded } = event {
            completed.push((gid, seeded));
        }
    }
    assert_eq!(completed, [(gid, true)]);
}

#[tokio::test]
async fn a_resumed_torrent_seeder_stops_when_seeding_is_switched_off() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let gid = seed_complete_torrent(&mgr, dir.path(), &[]).await;

    assert_eq!(
        resume_after_switching_seeding_off(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
}

#[tokio::test]
async fn a_torrent_with_its_own_rule_keeps_seeding_when_seeding_is_switched_off() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let rule = [
        ("keep-seeding", "true"),
        ("seed-time", "0"),
        ("seed-ratio", "0"),
    ];
    let gid = seed_complete_torrent(&mgr, dir.path(), &rule).await;

    assert_eq!(
        resume_after_switching_seeding_off(&mgr, &gid).await,
        (TaskStatus::Active, true)
    );
}

#[tokio::test]
async fn a_torrent_seeded_in_place_keeps_seeding_when_seeding_is_switched_off() {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let source = dir.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let file = source.join("seeded.bin");
    std::fs::write(&file, "seeded".repeat(5000)).unwrap();
    let created = create_torrent(
        &file,
        &CreateOptions::default(),
        |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let gid = mgr
        .seed_created_torrent(created.bytes, &source.to_string_lossy(), created.stamps)
        .await
        .unwrap();
    tick_until_seeding(&mgr, &gid).await;

    assert_eq!(
        resume_after_switching_seeding_off(&mgr, &gid).await,
        (TaskStatus::Active, true)
    );
}

#[test]
fn a_partial_limit_change_keeps_the_other_leftover_limit() {
    let own = serde_json::json!({"seed-ratio": "2", "seed-time": "30"});
    let own = own.as_object().unwrap();
    let mut change: Map<String, Value> = [("seed-ratio".into(), Value::from("3"))]
        .into_iter()
        .collect();
    normalize_seed_limits(&mut change, Some(own));
    assert_eq!(change.get("keep-seeding"), Some(&Value::Bool(true)));
    assert_eq!(change.get("seed-time"), Some(&Value::from("30")));

    let mut explicit: Map<String, Value> = [("keep-seeding".into(), Value::Bool(false))]
        .into_iter()
        .collect();
    normalize_seed_limits(&mut explicit, Some(own));
    assert_eq!(explicit.get("seed-ratio"), Some(&Value::from(0)));
    assert_eq!(explicit.get("seed-time"), Some(&Value::from(0)));
}

fn seeding_manager(own: &[(&str, Value)]) -> TaskManager {
    let mut task = make_torrent_task("s", TaskStatus::Active);
    task.seeder = true;
    task.seeding_since = 1;
    task.options.extend(
        own.iter()
            .map(|(key, value)| ((*key).to_string(), value.clone())),
    );
    make_test_manager(vec![task])
}

async fn change_seeder(mgr: &TaskManager, change: &[(&str, Value)]) -> DownloadTask {
    let opts = change
        .iter()
        .map(|(key, value)| ((*key).to_string(), value.clone()))
        .collect();
    mgr.change_option("s", opts).await.unwrap();
    mgr.tasks.read().await[0].clone()
}

#[tokio::test]
async fn a_blank_or_null_seed_time_does_not_stop_a_seeder() {
    for seed_time in [Value::Null, serde_json::json!(""), serde_json::json!("abc")] {
        let mgr = seeding_manager(&[]);
        let task = change_seeder(&mgr, &[("seed-time", seed_time.clone())]).await;
        assert_eq!(
            (task.status, task.seeder),
            (TaskStatus::Active, true),
            "{seed_time}"
        );
    }
}

#[tokio::test]
async fn seed_time_zero_with_keep_seeding_on_keeps_a_task_seeding() {
    let mgr = seeding_manager(&[]);
    let rule = [
        ("keep-seeding", serde_json::json!("true")),
        ("seed-time", serde_json::json!("0")),
        ("seed-ratio", serde_json::json!("0")),
    ];
    let task = change_seeder(&mgr, &rule).await;
    assert_eq!((task.status, task.seeder), (TaskStatus::Active, true));
    for (key, value) in rule {
        assert_eq!(task.options.get(key), Some(&value));
    }
}

#[tokio::test]
async fn stop_seeding_ends_a_seeder_that_has_a_ratio_of_its_own() {
    let mgr = seeding_manager(&[("seed-time", Value::from("1"))]);
    let mut task = change_seeder(&mgr, &[("seed-ratio", Value::from("2"))]).await;
    assert_eq!(task.options.get("seed-time"), Some(&Value::from("1")));
    task.total_length = 100;
    task.seeding_since = 0;
    assert!(should_seed(&task, SeedGoal::Off));
    task.upload_length = 200;
    assert!(!should_seed(&task, SeedGoal::Forever));
    let task = change_seeder(&mgr, &[("seed-time", serde_json::json!(0))]).await;
    assert_eq!((task.status, task.seeder), (TaskStatus::Active, true));
    let task = change_seeder(
        &mgr,
        &[
            ("seed-time", serde_json::json!(0)),
            ("seed-ratio", serde_json::json!(0)),
        ],
    )
    .await;
    assert_eq!((task.status, task.seeder), (TaskStatus::Complete, false));
}
