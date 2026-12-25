use std::sync::{Arc, Weak};
use std::time::Duration;

use risuko_engine::engine;
use risuko_engine::engine::events::{AppEvent, EngineEvent};
use risuko_engine::engine::manager::{seeds_in_place, TaskManager};
use risuko_engine::engine::policy::{RetryRules, ScriptRules};
use risuko_engine::engine::task::{DownloadTask, TaskKind, TaskStatus};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::low_speed::{LowSpeed, LowSpeedRules};
use super::sample::Sample;
use super::scripts::ScriptRun;
use super::traffic::Traffic;
use super::{lock, CoreEvent, Policies, StatUpdate};
use crate::tasks::TaskError;

const SAMPLE_EVERY: Duration = Duration::from_secs(1);
const IDLE_RECHECK: Duration = Duration::from_millis(300);
const LIST_CHANGE_DELAY: Duration = Duration::from_millis(50);
const ENDED_GAP: Duration = Duration::from_millis(200);
const PAUSE_NOTICE_DELAY: Duration = Duration::from_millis(400);
const LOW_SPEED_PAUSE: Duration = Duration::from_millis(500);
const CLOUDFLARE_CHALLENGE: &str = "315";

struct Ended {
    notice: CoreEvent,
    script: Option<ScriptRun>,
}

#[derive(Default)]
struct Worker {
    list_change: Option<Instant>,
    ended_notice: Option<Instant>,
    ended_told_at: Option<Instant>,
    ended: Vec<Ended>,
    pause_notice: Option<Instant>,
    paused: Vec<String>,
    sample: Option<Instant>,
    was_idle: bool,
    has_worked: bool,
    is_busy: bool,
    is_awake: bool,
    traffic: Traffic,
    low_speed: LowSpeed,
}

pub(super) async fn run(policies: Weak<Policies>, mut events: mpsc::UnboundedReceiver<AppEvent>) {
    let mut worker = Worker::default();
    loop {
        let Some(due) = policies
            .upgrade()
            .map(|policies| worker.next_due(&policies))
        else {
            return;
        };
        let event = tokio::select! {
            biased;
            event = events.recv() => match event {
                Some(event) => Some(event),
                None => return,
            },
            () = until(due) => None,
        };
        let Some(policies) = policies.upgrade() else {
            return;
        };
        if let Some(event) = event {
            worker.handle(&policies, event).await;
        }
        worker.do_due_work(&policies).await;
        worker.keep_awake(&policies);
    }
}

async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

fn take_due(timer: &mut Option<Instant>) -> bool {
    timer.take_if(|due| *due <= Instant::now()).is_some()
}

async fn read<R>(gid: &str, read: impl FnOnce(&DownloadTask) -> R) -> Option<R> {
    engine::get_manager().await?.read_task(gid, read).await
}

impl Worker {
    fn next_due(&self, policies: &Policies) -> Option<Instant> {
        let timers = [
            self.list_change,
            self.ended_notice,
            self.pause_notice,
            self.sample,
        ];
        let retry = lock(&policies.retries).next_due();
        timers.into_iter().chain([retry]).flatten().min()
    }

    // Each save writes the whole list, so tasks that end close together share one
    fn add_ended(&mut self, ended: Ended) {
        self.ended.push(ended);
        let now = Instant::now();
        let due = self
            .ended_told_at
            .map_or(now, |last| now.max(last + ENDED_GAP));
        self.ended_notice.get_or_insert(due);
    }

    fn notice_list_change(&mut self) {
        let due = Instant::now() + LIST_CHANGE_DELAY;
        self.list_change.get_or_insert(due);
    }

    async fn handle(&mut self, policies: &Arc<Policies>, event: AppEvent) {
        self.sample.get_or_insert_with(Instant::now);
        match event {
            AppEvent::UploadsChanged => policies.tell(CoreEvent::UploadsChanged),
            AppEvent::TaskListChanged => self.notice_list_change(),
            AppEvent::Task(event) => {
                self.notice_list_change();
                self.handle_task(policies, event).await;
            }
        }
    }

    async fn handle_task(&mut self, policies: &Arc<Policies>, event: EngineEvent) {
        match event {
            EngineEvent::DownloadStart { gid } => self.on_start(policies, gid).await,
            EngineEvent::DownloadPause { gid } => {
                if !policies.is_own_pause(&gid) {
                    self.paused.push(gid);
                    let due = Instant::now() + PAUSE_NOTICE_DELAY;
                    self.pause_notice.get_or_insert(due);
                } else if let Some(name) = read(&gid, DownloadTask::name_or_gid).await {
                    policies.tell(CoreEvent::DownloadPaused {
                        gid,
                        name,
                        user_initiated: true,
                        count: 1,
                    });
                }
            }
            EngineEvent::DownloadStop { gid } => {
                policies.forget_retry(&gid);
                policies.forget_seeding(&gid);
                if let Some(name) = read(&gid, DownloadTask::name_or_gid).await {
                    policies.tell(CoreEvent::DownloadStopped { gid, name });
                }
            }
            EngineEvent::DownloadComplete { gid, seeded } => {
                policies.forget_retry(&gid);
                policies.forget_seeding(&gid);
                if !seeded {
                    self.on_complete(policies, gid, false).await;
                }
            }
            EngineEvent::BtDownloadComplete { gid, seeding } => {
                policies.forget_retry(&gid);
                let is_news = seeding && {
                    let mut marks = lock(&policies.marks);
                    marks.announced_seeders.insert(gid.clone())
                };
                if is_news {
                    self.on_complete(policies, gid, true).await;
                }
            }
            EngineEvent::BtFilesChecked {
                gid,
                missing,
                paused,
            } => self.on_checked(policies, gid, missing, paused).await,
            EngineEvent::DownloadError { gid } => self.on_error(policies, gid).await,
        }
    }

    async fn on_start(&mut self, policies: &Policies, gid: String) {
        self.has_worked = true;
        self.was_idle = false;
        policies.cancel_shutdown();
        lock(&policies.retries).started(&gid);
        if lock(&policies.marks).announced_seeders.contains(&gid) {
            return;
        }
        let started = read(&gid, |task| {
            let is_torrent = task.kind == TaskKind::Torrent;
            let only_seeds = task.seeder || is_torrent && seeds_in_place(&task.options);
            (!only_seeds).then(|| (task.name_or_gid(), task.dir.clone()))
        });
        if let Some(Some((name, folder))) = started.await {
            policies.remember_folder(&folder);
            policies.tell(CoreEvent::DownloadStarted { gid, name });
        }
    }

    async fn on_complete(&mut self, policies: &Policies, gid: String, seeding: bool) {
        let rules = policies.user_config(ScriptRules::from_config);
        let ended = read(&gid, |task| Ended {
            notice: CoreEvent::DownloadComplete {
                gid: gid.clone(),
                name: task.name_or_gid(),
                path: task.main_path(),
                seeding,
                missing_parts: task.missing_parts,
            },
            script: ScriptRun::after(task, "complete", rules),
        });
        if let Some(ended) = ended.await {
            self.add_ended(ended);
        }
    }

    async fn on_checked(&mut self, policies: &Policies, gid: String, missing: u64, paused: bool) {
        if missing > 0 {
            policies.forget_seeding(&gid);
            if !paused {
                policies.cancel_shutdown();
                self.has_worked = true;
            }
        }
        let checked = read(&gid, |task| (task.name_or_gid(), Sample::of(task)));
        let Some((name, sample)) = checked.await else {
            return;
        };
        policies.recorder.count_anew(vec![gid.clone()]).await;
        if paused {
            policies.recorder.record(&[sample]).await;
            policies.recorder.flush().await;
        }
        policies.tell(CoreEvent::FilesChecked {
            gid,
            name,
            missing,
            paused,
        });
    }

    async fn on_error(&mut self, policies: &Policies, gid: String) {
        let rules = policies.user_config(ScriptRules::from_config);
        let failed = read(&gid, |task| {
            (
                task.name_or_gid(),
                TaskError::of(task),
                task.link().unwrap_or_default().to_string(),
                ScriptRun::after(task, "error", rules),
            )
        });
        let Some((name, error, url, script)) = failed.await else {
            return;
        };
        let rules = policies.user_config(RetryRules::from_config);
        let will_retry = lock(&policies.retries).plan(&gid, &rules, Some(&error.code));
        let host = challenged_host(&error, &url);
        let marks = lock(&policies.marks);
        let notice = match host.filter(|host| !marks.skipped_hosts.contains(host)) {
            Some(host) => CoreEvent::CloudflareChallenge {
                retried: marks.retried_with_cookies.contains(&gid),
                gid,
                name,
                host,
                url,
            },
            None => CoreEvent::DownloadFailed {
                gid,
                name,
                error,
                will_retry,
            },
        };
        self.add_ended(Ended { notice, script });
    }

    async fn do_due_work(&mut self, policies: &Arc<Policies>) {
        if take_due(&mut self.ended_notice) {
            self.tell_ended(policies).await;
        }
        if take_due(&mut self.pause_notice) {
            self.tell_paused(policies).await;
        }
        self.resume_failed(policies).await;
        if take_due(&mut self.sample) {
            self.sample = self.take_sample(policies).await;
        }
        if take_due(&mut self.list_change) {
            policies.tell(CoreEvent::TaskListChanged);
        }
    }

    async fn tell_ended(&mut self, policies: &Arc<Policies>) {
        // A crash after the script would otherwise run it again
        if let Some(mgr) = engine::get_manager().await {
            let _ = mgr.save_session().await;
        }
        self.ended_told_at = Some(Instant::now());
        for Ended { notice, script } in self.ended.drain(..) {
            policies.tell(notice);
            let Some(script) = script else {
                continue;
            };
            let policies = policies.clone();
            tokio::spawn(async move {
                if let Some(pair) = policies.scripts.start(script).await {
                    let (command, args) = (pair.command, pair.args);
                    policies.tell(CoreEvent::ScriptNeedsApproval { command, args });
                }
            });
        }
    }

    async fn tell_paused(&mut self, policies: &Policies) {
        let mut paused = Vec::new();
        for gid in self.paused.drain(..) {
            let is_paused = |task: &DownloadTask| {
                let is_paused = task.status == TaskStatus::Paused;
                is_paused.then(|| task.name_or_gid())
            };
            if let Some(Some(name)) = read(&gid, is_paused).await {
                paused.push((gid, name));
            }
        }
        let count = paused.len();
        if let Some((gid, name)) = paused.into_iter().next() {
            policies.tell(CoreEvent::DownloadPaused {
                gid,
                name,
                user_initiated: false,
                count,
            });
        }
    }

    async fn resume_failed(&mut self, policies: &Policies) {
        let due = lock(&policies.retries).take_due();
        for gid in due {
            let is_resumed = match engine::get_manager().await {
                Some(mgr) if policies.is_on("auto-retry", false) => mgr.retry(&gid).await,
                _ => false,
            };
            if !is_resumed {
                policies.forget_retry(&gid);
                self.sample.get_or_insert_with(Instant::now);
                self.notice_list_change();
            }
        }
    }

    // Returns when to look again, which is never as long as nothing happens
    async fn take_sample(&mut self, policies: &Arc<Policies>) -> Option<Instant> {
        let Some(mgr) = engine::get_manager().await else {
            self.is_busy = false;
            return None;
        };
        let read = |tasks: &[DownloadTask]| {
            let active = tasks.iter().filter(|t| t.status == TaskStatus::Active);
            (
                mgr.stat_of(tasks),
                active.map(Sample::of).collect::<Vec<_>>(),
            )
        };
        let (stat, active) = mgr.read_tasks(read).await;
        let counts = stat.counts;
        let waiting = counts.pending_waiting();
        let is_uploading = policies.has_uploads().await;
        let is_idle = counts.active == 0 && waiting == 0 && !is_uploading;
        let now = Instant::now();
        // A failed download is there a moment before its retry is planned
        if is_idle && !std::mem::replace(&mut self.was_idle, true) {
            return Some(now + IDLE_RECHECK);
        }
        self.was_idle = is_idle;
        self.has_worked |= is_uploading || counts.active > counts.checking;
        let on_phone = cfg!(target_os = "android");
        let is_moving = self.traffic.is_moving(&active, waiting, now, on_phone);
        self.is_busy = is_moving || is_uploading;

        policies.recorder.record(&active).await;
        let rules = policies.user_config(LowSpeedRules::from_config);
        for gid in self.low_speed.find(rules, &active, now) {
            tokio::spawn(start_again(policies.clone(), mgr.clone(), gid));
        }

        let retrying = policies.pending_retries();
        policies.tell(CoreEvent::StatUpdated(StatUpdate {
            counts,
            retrying,
            download_speed: stat.download_speed,
            upload_speed: stat.upload_speed,
            progress: stat.progress(),
        }));
        if counts.active == 0 && waiting == 0 {
            policies.recorder.flush().await;
        }
        if !is_idle {
            return Some(now + SAMPLE_EVERY);
        }
        if retrying == 0 && std::mem::take(&mut self.has_worked) {
            policies.offer_shutdown().await;
        }
        None
    }

    fn keep_awake(&mut self, policies: &Policies) {
        // The timer of a retry stands still while the device sleeps
        let is_busy = self.is_busy || policies.pending_retries() > 0;
        let awake = is_busy && policies.is_on("prevent-sleep-while-downloading", true);
        if self.is_awake != awake {
            self.is_awake = awake;
            policies.tell(CoreEvent::KeepAwake { awake });
        }
    }
}

async fn start_again(policies: Arc<Policies>, mgr: Arc<TaskManager>, gid: String) {
    policies.expect_pause(&gid);
    if mgr.pause(&gid).await.is_err() {
        return;
    }
    tokio::time::sleep(LOW_SPEED_PAUSE).await;
    let status = mgr.read_task(&gid, |task| task.status).await;
    if status == Some(TaskStatus::Paused) {
        let _ = mgr.unpause(&gid).await;
    }
}

fn challenged_host(error: &TaskError, url: &str) -> Option<String> {
    if error.code != CLOUDFLARE_CHALLENGE {
        return None;
    }
    let named = error.message.split_once("host=").map(|(_, rest)| {
        let end = |c: char| c.is_whitespace() || matches!(c, ',' | ';');
        rest.split(end).next().unwrap_or_default()
    });
    let named = named.filter(|host| !host.is_empty()).map(String::from);
    let in_url = || Some(risuko_http::Url::parse(url).ok()?.host_str()?.to_string());
    let host = named.or_else(in_url).unwrap_or_default();
    Some(host.to_ascii_lowercase())
}
