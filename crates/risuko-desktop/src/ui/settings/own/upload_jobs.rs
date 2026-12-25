use std::path::Path;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::{
    Context, IntoElement, ParentElement as _, Render, SharedString, Subscription, Window,
};
use risuko_core::engine::upload::JobStatus;
use risuko_core::i18n::ltr_value;
use risuko_core::policies::CoreEvent;
use risuko_core::settings::Setting;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde::Deserialize;

use crate::ui::kit::{problem, Btn, Group, Meter, Row};
use crate::ui::shared::{ask_core, core_events, i18n, tr, AskCore as _, Turn};
use crate::ui::theme::Palette;

const SHOWN: usize = 20;
const PROGRESS_EVERY: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    id: String,
    created_at: u64,
    local_path: String,
    remote_relative: String,
    size: u64,
    uploaded: u64,
    status: JobStatus,
    error: Option<String>,
}

impl Job {
    fn is_running(&self) -> bool {
        matches!(self.status, JobStatus::Queued | JobStatus::Active)
    }

    // Running ones lead, so that a long queue cannot push them past the end of the list
    fn rank(&self) -> u8 {
        match self.status {
            JobStatus::Active => 0,
            JobStatus::Queued => 1,
            JobStatus::Complete | JobStatus::Failed | JobStatus::Cancelled => 2,
        }
    }

    fn name(&self) -> &str {
        let path = match self.remote_relative.as_str() {
            "" => &self.local_path,
            remote => remote,
        };
        let name = Path::new(path).file_name().and_then(|name| name.to_str());
        name.unwrap_or(path)
    }

    fn fraction(&self) -> f32 {
        if self.size == 0 {
            return 0.;
        }
        (self.uploaded as f64 / self.size as f64) as f32
    }
}

fn status_key(status: JobStatus) -> &'static str {
    match status {
        JobStatus::Queued => "cloudSinks.jobStatusQueued",
        JobStatus::Active => "cloudSinks.jobStatusActive",
        JobStatus::Complete => "cloudSinks.jobStatusComplete",
        JobStatus::Failed => "cloudSinks.jobStatusFailed",
        JobStatus::Cancelled => "cloudSinks.jobStatusCancelled",
    }
}

pub struct UploadJobs {
    jobs: Option<Vec<Job>>,
    asking: Turn,
    is_waiting: bool,
    _events: Subscription,
}

impl UploadJobs {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let events = cx.subscribe_in(&events, window, |view, _, event, window, cx| {
            if matches!(event, CoreEvent::UploadsChanged) {
                view.reload(window, cx);
            }
        });
        let mut view = Self {
            jobs: None,
            asking: Turn::default(),
            is_waiting: false,
            _events: events,
        };
        view.reload(window, cx);
        view
    }

    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.asking.take() {
            return;
        }
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            let mut jobs = Vec::<Job>::deserialize(core.list_upload_jobs().await)?;
            // Jobs of the same second would otherwise trade places
            jobs.sort_by(|a, b| {
                (a.rank(), b.created_at, &a.id).cmp(&(b.rank(), a.created_at, &b.id))
            });
            jobs.truncate(SHOWN);
            Ok::<_, serde_json::Error>(jobs)
        };
        cx.ask(window, work, |view, jobs, window, cx| {
            match jobs {
                Ok(jobs) => view.jobs = Some(jobs),
                Err(error) => tracing::error!("Upload jobs: {error}"),
            }
            if view.asking.end() {
                view.reload(window, cx);
            }
            cx.notify();
        });
    }

    // Progress is not announced. Asking again only from a drawn frame stops it off screen
    fn follow_progress(&mut self, window: &Window, cx: &mut Context<Self>) {
        let is_running = self.jobs.iter().flatten().any(Job::is_running);
        if !is_running || self.is_waiting {
            return;
        }
        self.is_waiting = true;
        cx.spawn_in(window, async move |view, cx| {
            cx.background_executor().timer(PROGRESS_EVERY).await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.is_waiting = false;
                view.reload(window, cx);
            });
        })
        .detach();
    }

    fn row(index: usize, job: &Job, cx: &mut Context<Self>) -> Row {
        let locale = i18n(cx).locale();
        let mut hint = vec![tr(status_key(job.status), cx)];
        if job.size > 0 {
            let size = bytes_to_size(job.size);
            let size = if job.is_running() {
                format!("{} / {size}", bytes_to_size(job.uploaded))
            } else {
                size
            };
            hint.push(ltr_value(locale, &size));
        }
        // The mark at the end keeps trailing brackets with the server's text in Arabic
        let error = job.error.as_deref();
        let error =
            error.map(|error| ltr_value(locale, &format!("{error}{}", ltr_value(locale, ""))));
        let mut row = Row::new(job.name().to_string())
            .one_line()
            .hint(hint.join(" · "));
        if job.is_running() {
            let id = SharedString::from(format!("upload-job-{index}-cancel"));
            let target = job.id.clone();
            let cancel = Btn::icon(id, IconName::X, tr("cloudSinks.cancelJob", cx)).on_click(
                move |_, window, cx| {
                    let target = target.clone();
                    let work = async move |core: std::sync::Arc<RisukoCore>| {
                        core.cancel_upload_job(&target).await
                    };
                    ask_core(work, window, cx, crate::ui::shared::tell_error);
                },
            );
            row = row.control(cancel);
        }
        if job.status == JobStatus::Active {
            let color = Palette::current(cx).primary;
            let id = SharedString::from(format!("upload-job-{}", job.id));
            row = row.below(Meter::new(id, job.fraction(), color, 4.));
        }
        if let Some(error) = error {
            row = row.below(problem(error, cx));
        }
        row
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<RisukoCore>| core.clear_upload_history().await;
        cx.ask(window, work, |view, (), window, cx| view.reload(window, cx));
    }
}

impl Render for UploadJobs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.follow_progress(window, cx);
        let Some(jobs) = &self.jobs else {
            return Group::new();
        };
        if jobs.is_empty() {
            return Group::new().child(Row::new(tr("cloudSinks.noJobs", cx)));
        }
        let has_history = jobs.iter().any(|job| !job.is_running());
        let rows: Vec<Row> = jobs
            .iter()
            .enumerate()
            .map(|(index, job)| Self::row(index, job, cx))
            .collect();
        let clear = Btn::new("upload-clear", tr("cloudSinks.clearHistory", cx))
            .disabled(!has_history)
            .on_click(cx.listener(|view, _, window, cx| view.clear(window, cx)));
        Group::new()
            .children(rows)
            .child(Row::new("").control(clear))
    }
}
