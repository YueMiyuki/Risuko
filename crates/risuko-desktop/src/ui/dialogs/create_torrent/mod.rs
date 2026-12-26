mod form;
mod result;
#[cfg(test)]
mod tests;
mod view;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui_kit::{
    div, App, AppContext as _, Context, DismissEvent, EventEmitter, ExternalPaths, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, ScrollHandle,
    Styled as _, Task, Window,
};
use risuko_core::torrent_create::{
    inspect_torrent_source, CreateTorrentRequest, CreateTorrentResult, TorrentCreator,
    TorrentSourceInfo,
};
use risuko_core::RisukoCore;
use tokio::sync::watch;

use self::form::Form;
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{scrolling, toast, Btn, Sheet};
use crate::ui::shared::{core, tr, AskCore as _};
use crate::ui::system::{pick, Pick};

const WIDTH: f32 = 480.;
const CANCELLED: &str = "task.create-torrent-cancelled";

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

pub fn open(window: &mut Window, cx: &mut App) {
    if modal::raise::<CreateTorrent>(window, cx).is_some() {
        return;
    }
    let dialog = cx.new(|cx| CreateTorrent {
        form: Form::new(window, cx),
        source: None,
        phase: Phase::Editing,
        focus: cx.focus_handle(),
        scroll: ScrollHandle::new(),
    });
    modal::open(&dialog, window, cx);
}

pub fn is_open(window: &Window, cx: &App) -> bool {
    modal::holds::<CreateTorrent>(window, cx)
}

struct Source {
    path: PathBuf,
    is_folder: bool,
    // None while the folder is being walked
    found: Option<Result<TorrentSourceInfo, String>>,
}

enum Phase {
    Editing,
    Hashing(Hashing),
    Done(CreateTorrentResult),
}

struct Hashing {
    job: Job,
    done: u64,
    total: u64,
    is_cancelling: bool,
    _progress: Task<()>,
}

// Stops the hashing when the dialog goes away
struct Job {
    id: String,
    creator: Arc<TorrentCreator>,
    is_running: bool,
}

impl Drop for Job {
    fn drop(&mut self) {
        if self.is_running {
            self.creator.cancel(&self.id);
        }
    }
}

struct CreateTorrent {
    form: Form,
    source: Option<Source>,
    phase: Phase,
    focus: FocusHandle,
    scroll: ScrollHandle,
}

impl EventEmitter<DismissEvent> for CreateTorrent {}

impl CreateTorrent {
    fn choose(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Editing => {}
            Phase::Hashing(_) => return,
            Phase::Done(_) => self.start_over(window, cx),
        }
        if self.form.output_path(cx).is_empty() {
            if let Some(parent) = path.parent() {
                self.form.set_output(&parent.to_string_lossy(), window, cx);
            }
        }
        self.source = Some(Source {
            path: path.clone(),
            is_folder: path.is_dir(),
            found: None,
        });
        let text = path.to_string_lossy().into_owned();
        let work = move |_: Arc<RisukoCore>| inspect_torrent_source(text);
        cx.ask(window, work, move |this, found, _, cx| {
            if let Some(source) = this.source.as_mut().filter(|source| source.path == path) {
                source.found = Some(found);
                cx.notify();
            }
        });
        cx.notify();
    }

    fn browse(&mut self, what: Pick, window: &mut Window, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        pick(what, window, cx, move |paths, window, cx| {
            if let Some(path) = paths.into_iter().next() {
                let _ = this.update(cx, |this, cx| this.choose(path, window, cx));
            }
        });
    }

    fn dropped(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = paths.paths().first() {
            self.choose(path.clone(), window, cx);
        }
    }

    fn can_create(&self, cx: &App) -> bool {
        matches!(self.phase, Phase::Editing)
            && self.form.output.read(cx).is_usable(cx)
            && self
                .source
                .as_ref()
                .is_some_and(|source| !matches!(source.found, Some(Err(_))))
    }

    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source.as_ref().filter(|_| self.can_create(cx)) else {
            return;
        };
        let request = self.form.request(&source.path, cx);
        let id = format!("desktop-{}", NEXT_JOB.fetch_add(1, Ordering::Relaxed));
        let (tx, mut rx) = watch::channel((0, 0));
        let progress = cx.spawn(async move |this, cx| {
            while rx.changed().await.is_ok() {
                let (done, total) = *rx.borrow_and_update();
                let shown = this.update(cx, |this, cx| {
                    if let Phase::Hashing(hashing) = &mut this.phase {
                        (hashing.done, hashing.total) = (done, total);
                        cx.notify();
                    }
                });
                if shown.is_err() {
                    break;
                }
            }
        });
        self.phase = Phase::Hashing(Hashing {
            job: Job {
                id: id.clone(),
                creator: core(cx).torrent_create.clone(),
                is_running: true,
            },
            done: 0,
            total: 0,
            is_cancelling: false,
            _progress: progress,
        });
        let work = move |core| hash(core, id, request, tx);
        cx.ask(window, work, Self::created);
        cx.notify();
    }

    fn created(
        &mut self,
        outcome: Result<CreateTorrentResult, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Phase::Hashing(hashing) = &mut self.phase {
            hashing.job.is_running = false;
        }
        self.phase = match outcome {
            Ok(result) => Phase::Done(result),
            Err(error) => {
                if error == CANCELLED {
                    toast::info(tr(CANCELLED, cx), window, cx);
                } else {
                    toast::error(error, window, cx);
                }
                Phase::Editing
            }
        };
        cx.notify();
    }

    fn start_over(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = Form::new(window, cx);
        self.source = None;
        self.phase = Phase::Editing;
        cx.notify();
    }

    // Hashing stops at its next step, the answer brings the form back
    fn cancel(&mut self, cx: &mut Context<Self>) {
        match &mut self.phase {
            Phase::Hashing(hashing) => {
                hashing.is_cancelling = true;
                hashing.job.creator.cancel(&hashing.job.id);
                cx.notify();
            }
            Phase::Editing | Phase::Done(_) => cx.emit(DismissEvent),
        }
    }

    fn actions(&self, sheet: Sheet, cx: &mut Context<Self>) -> Sheet {
        let cancel = |label: String, cx: &mut Context<Self>| {
            Btn::new("ctor-cancel", label).on_click(cx.listener(|this, _, _, cx| this.cancel(cx)))
        };
        match &self.phase {
            Phase::Editing => sheet.action(cancel(tr("app.cancel", cx), cx)).action(
                Btn::new("ctor-submit", tr("task.create-torrent-create", cx))
                    .primary()
                    .disabled(!self.can_create(cx))
                    .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
            ),
            Phase::Hashing(hashing) => {
                sheet.action(cancel(tr("app.cancel", cx), cx).busy(hashing.is_cancelling))
            }
            Phase::Done(_) => sheet
                .start(
                    Btn::new("ctor-another", tr("task.create-torrent-another", cx))
                        .quiet()
                        .first()
                        .on_click(cx.listener(|this, _, window, cx| this.start_over(window, cx))),
                )
                .action(
                    Btn::new("ctor-done", tr("task.create-torrent-done", cx))
                        .primary()
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                ),
        }
    }
}

async fn hash(
    core: Arc<RisukoCore>,
    id: String,
    request: CreateTorrentRequest,
    progress: watch::Sender<(u64, u64)>,
) -> Result<CreateTorrentResult, String> {
    let folder = request.output_dir.clone();
    let report = move |p: risuko_core::torrent_create::CreateTorrentProgress| {
        progress.send_replace((p.hashed, p.total));
    };
    let result = core.torrent_create.create(id, request, report).await?;
    if let Err(error) = core.record_history_directory(&folder).await {
        tracing::warn!("could not remember the folder: {error}");
    }
    Ok(result)
}

impl Focusable for CreateTorrent {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for CreateTorrent {
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        let keeps = match self.phase {
            Phase::Hashing(_) => true,
            Phase::Editing => {
                how == Leave::Outside && (self.source.is_some() || self.form.is_filled(cx))
            }
            Phase::Done(_) => false,
        };
        if !keeps {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.phase {
            Phase::Editing => self.create(window, cx),
            Phase::Hashing(_) => {}
            Phase::Done(_) => cx.emit(DismissEvent),
        }
    }
}

impl Render for CreateTorrent {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (step, body) = match &self.phase {
            Phase::Editing => (0, self.editing(cx).into_any_element()),
            Phase::Hashing(hashing) => (1, self.hashing(hashing, cx).into_any_element()),
            Phase::Done(result) => (2, result::view(result, cx).into_any_element()),
        };
        let sheet = Sheet::new("create-torrent-dialog", tr("task.create-torrent", cx))
            .width(WIDTH)
            .step(step)
            .child(scrolling("ctor-body").handle(&self.scroll).child(body));
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .min_h_0()
            .on_drop(cx.listener(Self::dropped))
            .child(self.actions(sheet, cx))
    }
}
