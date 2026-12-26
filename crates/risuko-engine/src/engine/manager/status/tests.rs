use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test]
async fn tell_active_returns_only_active() {
    let mgr = make_test_manager(vec![
        make_task("a1", TaskStatus::Active),
        make_task("w1", TaskStatus::Waiting),
        make_task("a2", TaskStatus::Active),
    ]);

    let result = mgr.tell_active(&[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0].get("gid").unwrap(), "a1");
    assert_eq!(arr[1].get("gid").unwrap(), "a2");
}

#[tokio::test]
async fn tell_waiting_pagination() {
    let mgr = make_test_manager(vec![
        make_task("w1", TaskStatus::Waiting),
        make_task("w2", TaskStatus::Paused),
        make_task("w3", TaskStatus::Waiting),
        make_task("a1", TaskStatus::Active),
    ]);

    let result = mgr.tell_waiting(0, 2, &[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0].get("gid").unwrap(), "w2");
    assert_eq!(arr[1].get("gid").unwrap(), "w3");

    let result = mgr.tell_waiting(1, 10, &[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0].get("gid").unwrap(), "w1");
    assert_eq!(arr[1].get("gid").unwrap(), "w2");
}

#[tokio::test]
async fn tell_waiting_newest_visible_past_cap() {
    let mut tasks = Vec::new();
    for i in 0..1005 {
        tasks.push(make_task(&format!("w{i}"), TaskStatus::Waiting));
    }
    let mgr = make_test_manager(tasks);

    let result = mgr.tell_waiting(0, 1000, &[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 1000);
    assert_eq!(arr.last().unwrap().get("gid").unwrap(), "w1004");
    assert_eq!(arr.first().unwrap().get("gid").unwrap(), "w5");
}

#[tokio::test]
async fn tell_waiting_negative_offset() {
    let mgr = make_test_manager(vec![
        make_task("w1", TaskStatus::Waiting),
        make_task("w2", TaskStatus::Waiting),
        make_task("w3", TaskStatus::Waiting),
    ]);

    let result = mgr.tell_waiting(-1, 10, &[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0].get("gid").unwrap(), "w3");
}

#[tokio::test]
async fn tell_stopped_filters_correctly() {
    let mgr = make_test_manager(vec![
        make_task("c1", TaskStatus::Complete),
        make_task("e1", TaskStatus::Error),
        make_task("w1", TaskStatus::Waiting),
        make_task("r1", TaskStatus::Removed),
    ]);

    let result = mgr.tell_stopped(0, 10, &[]).await;
    let arr = result.as_array().unwrap();
    assert_eq!(arr.len(), 3);
}

#[tokio::test]
async fn get_global_stat_counts() {
    let mut active = make_task("a1", TaskStatus::Active);
    active.download_speed = 1000;
    active.upload_speed = 200;

    let mgr = make_test_manager(vec![
        active,
        make_task("w1", TaskStatus::Waiting),
        make_task("w2", TaskStatus::Paused),
        make_task("c1", TaskStatus::Complete),
    ]);

    let stat = mgr.get_global_stat().await;
    assert_eq!(stat.get("numActive").unwrap(), "1");
    assert_eq!(stat.get("numWaiting").unwrap(), "2");
    assert_eq!(stat.get("numStopped").unwrap(), "1");
    assert_eq!(stat.get("numCompleted").unwrap(), "1");
    assert_eq!(stat.get("numStoppedError").unwrap(), "0");
    assert_eq!(stat.get("numScheduled").unwrap(), "0");
    assert_eq!(stat.get("numPaused").unwrap(), "1");
    assert_eq!(stat.get("downloadSpeed").unwrap(), "1000");
    assert_eq!(stat.get("uploadSpeed").unwrap(), "200");
}

#[tokio::test]
async fn get_global_stat_split_counts() {
    let mut missed = make_task("s2", TaskStatus::Scheduled);
    missed.schedule_missed = true;
    let mut overdue = make_task("s3", TaskStatus::Scheduled);
    overdue.start_at = Some(crate::engine::util::now_secs() - SCHEDULE_GRACE_SECS - 60);
    let mgr = make_test_manager(vec![
        make_task("s1", TaskStatus::Scheduled),
        missed,
        overdue,
        make_task("w1", TaskStatus::Waiting),
        make_task("c1", TaskStatus::Complete),
        make_task("e1", TaskStatus::Error),
        make_task("r1", TaskStatus::Removed),
    ]);

    let stat = mgr.get_global_stat().await;
    assert_eq!(stat.get("numWaiting").unwrap(), "4");
    assert_eq!(stat.get("numScheduled").unwrap(), "3");
    assert_eq!(stat.get("numScheduleMissed").unwrap(), "2");
    assert_eq!(stat.get("numStopped").unwrap(), "3");
    assert_eq!(stat.get("numCompleted").unwrap(), "1");
    assert_eq!(stat.get("numStoppedError").unwrap(), "2");
}

#[tokio::test]
async fn tell_status_found_and_not_found() {
    let mgr = make_test_manager(vec![make_task("gid1", TaskStatus::Active)]);

    let result = mgr.tell_status("gid1", &[]).await;
    assert!(result.is_ok());
    assert_eq!(result.unwrap().get("gid").unwrap(), "gid1");

    let result = mgr.tell_status("nonexistent", &[]).await;
    assert!(result.is_err());
}
