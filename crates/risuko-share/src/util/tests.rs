use super::*;

#[tokio::test]
async fn abort_on_drop_stops_task() {
    let task = tokio::spawn(std::future::pending::<()>());
    let abort = task.abort_handle();
    drop(AbortOnDrop(task));
    tokio::task::yield_now().await;
    assert!(abort.is_finished());
}
