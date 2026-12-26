use std::sync::Arc;
use std::time::Duration;

use super::events::AppEvent;
use super::manager::{TaskManager, TICK};
use crate::traits::EventSink;

pub(crate) fn spawn_maintenance_loops(
    manager: &Arc<TaskManager>,
) -> (tokio::task::JoinHandle<()>, tokio::task::JoinHandle<()>) {
    let mgr_for_progress = manager.clone();
    let progress_task = tokio::spawn(async move {
        let mut next_tick = None;
        loop {
            let notified = mgr_for_progress.task_mutation_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let Some(wait) = mgr_for_progress.next_tick().await else {
                next_tick = None;
                notified.await;
                continue;
            };
            let latest = tokio::time::Instant::now() + wait;
            let tick = next_tick.map_or(latest, |tick| latest.min(tick));
            next_tick = Some(tick);
            let full_update = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(tick) => true,
                _ = mgr_for_progress.torrent_finished() => true,
                _ = mgr_for_progress.slot_freed() => false,
                () = notified, if wait > TICK => continue,
            };
            if full_update {
                next_tick = None;
            }
            let mgr = mgr_for_progress.clone();
            let step = tokio::spawn(async move {
                if full_update {
                    mgr.update_progress().await
                } else {
                    mgr.try_start_next().await
                }
            });
            if let Err(e) = step.await {
                tracing::error!("Progress update panicked: {}", e);
            }
        }
    });

    const SAVE_DELAY: Duration = Duration::from_millis(250);
    const SAVE_GAP: Duration = Duration::from_secs(1);
    const PROGRESS_SAVE_GAP: Duration = Duration::from_secs(30);
    let mgr_for_save = manager.clone();
    let mut events = mgr_for_save.subscribe_events();
    let auto_save_task = tokio::spawn(async move {
        let mut next_save = tokio::time::Instant::now();
        loop {
            let notified = mgr_for_save.task_mutation_notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let has_work =
                mgr_for_save.has_unsaved_session() || mgr_for_save.next_tick().await.is_some();
            tokio::select! {
                () = mgr_for_save.wait_for_save_request() => {}
                _ = events.recv() => {}
                () = tokio::time::sleep(PROGRESS_SAVE_GAP), if has_work => {}
                () = notified, if !has_work => continue,
            }
            tokio::time::sleep(SAVE_DELAY).await;
            tokio::time::sleep_until(next_save).await;
            while events.try_recv().is_ok() {}
            if !mgr_for_save.has_unsaved_session() {
                continue;
            }
            next_save = tokio::time::Instant::now() + SAVE_GAP;
            let mgr = mgr_for_save.clone();
            match tokio::spawn(async move { mgr.save_session().await }).await {
                Ok(Err(e)) => tracing::warn!("Auto-save session failed: {}", e),
                Err(e) => tracing::error!("Auto-save session panicked: {}", e),
                Ok(Ok(_)) => {}
            }
        }
    });

    (progress_task, auto_save_task)
}

pub(crate) fn spawn_task_list_notifier(
    manager: &Arc<TaskManager>,
    sink: Arc<dyn EventSink>,
) -> tokio::task::JoinHandle<()> {
    const TASK_LIST_EVENT_GAP: Duration = Duration::from_secs(1);
    let manager = manager.clone();
    tokio::spawn(async move {
        loop {
            manager.wait_for_task_list_change().await;
            sink.emit(AppEvent::TaskListChanged);
            tokio::time::sleep(TASK_LIST_EVENT_GAP).await;
        }
    })
}
