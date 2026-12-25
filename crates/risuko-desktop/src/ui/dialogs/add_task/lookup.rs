use std::future::Future;

use gpui_kit::component::select::SelectState;
use gpui_kit::component::IndexPath;
use gpui_kit::{AppContext as _, Context, Window};
use risuko_core::facade::{read_torrent_file, TorrentContent};
use risuko_core::utils::format::bytes_to_size;
use risuko_engine::engine::media::{MediaFormat, MediaInfo};

use super::item::{Item, Lookup, Running, Source};
use super::plan::overlay;
use super::AddTask;
use crate::ui::files::{FilePicker, PickFile};
use crate::ui::kit::Choice;
use crate::ui::shared::{core, tr};

// Each magnet being resolved joins a swarm of its own
const MAGNETS_AT_ONCE: usize = 4;

fn describe(format: &MediaFormat) -> String {
    let mut parts = Vec::new();
    let positive = |value: Option<f64>| value.filter(|value| *value > 0.);
    if format.audio_only {
        parts.push("Audio".to_string());
        parts.extend(positive(format.abr).map(|rate| format!("{}kbps", rate.round())));
    } else {
        let resolution = Some(format.resolution.as_str()).filter(|r| !r.is_empty());
        parts.push(resolution.unwrap_or("video").to_string());
        parts.extend(positive(format.fps).map(|fps| format!("{}fps", fps.round())));
        parts.extend(format.video_only.then(|| "video-only".to_string()));
    }
    parts.extend(Some(format.ext.clone()).filter(|ext| !ext.is_empty()));
    let size = format.filesize.or(format.filesize_approx);
    parts.extend(size.filter(|size| *size > 0).map(bytes_to_size));
    parts.join(" · ")
}

// Audio alone is offered only where there is nothing else
fn choices(info: &MediaInfo, automatic: String) -> Vec<Choice<String>> {
    let is_all_audio = info.formats.iter().all(|format| format.audio_only);
    let offered = info
        .formats
        .iter()
        .filter(|format| is_all_audio || !format.audio_only)
        .filter(|format| !format.format_id.is_empty())
        .map(|format| Choice(describe(format), format.format_id.clone()));
    std::iter::once(Choice(automatic, String::new()))
        .chain(offered)
        .collect()
}

pub fn magnet_problem(error: &str) -> &'static str {
    if error.contains("Timed out") {
        "task.resolve-magnet-timeout"
    } else if error.contains("piece layers unavailable") {
        "task.resolve-magnet-no-piece-layers"
    } else {
        "task.resolve-magnet-error"
    }
}

impl AddTask {
    fn item_mut(&mut self, id: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|item| item.id == id)
    }

    fn look_up<T: Send + 'static>(
        &mut self,
        id: u64,
        work: impl Future<Output = Result<T, String>> + Send + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, u64, Result<T, String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let task = core(cx).runtime_handle().spawn(work);
        let running = Running::new(task.abort_handle());
        let Some(item) = self.item_mut(id) else {
            return;
        };
        item.lookup = Lookup::Running { _stop: running };
        cx.spawn_in(window, async move |dialog, cx| {
            let Ok(answer) = task.await else {
                return;
            };
            let _ = dialog.update_in(cx, |dialog, window, cx| {
                then(dialog, id, answer, window, cx);
                dialog.start_lookups(window, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    // Reads the torrents and resolves the magnets that wait for it
    pub(super) fn start_lookups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let resolving =
            |item: &&Item| item.is_magnet() && matches!(item.lookup, Lookup::Running { .. });
        let mut free = MAGNETS_AT_ONCE.saturating_sub(self.items.iter().filter(resolving).count());
        let pending: Vec<u64> = self
            .items
            .iter()
            .filter(|item| matches!(item.lookup, Lookup::Pending))
            .filter(|item| {
                if !item.is_magnet() {
                    return true;
                }
                let is_free = free > 0;
                free = free.saturating_sub(1);
                is_free
            })
            .map(|item| item.id)
            .collect();
        for id in pending {
            self.read_files(id, window, cx);
        }
    }

    fn read_files(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let options = self.shared(cx).options;
        let core = core(cx);
        let Some(item) = self.item_mut(id) else {
            return;
        };
        match &item.source {
            Source::Link { uri, own } => {
                let uri = uri.clone();
                let mut options = options;
                overlay(&mut options, own);
                let work = async move { core.resolve_magnet(&uri, options).await };
                self.look_up(id, work, window, cx, Self::show_files);
            }
            Source::File { path, .. } => {
                let path = path.clone();
                let work = async move { read_torrent_file(&path).await };
                self.look_up(id, work, window, cx, Self::show_files);
            }
        }
    }

    fn show_files(
        &mut self,
        id: u64,
        answer: Result<TorrentContent, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let has_choice = answer.as_ref().is_ok_and(|content| content.files.len() > 1);
        let lookup = match answer {
            Ok(content) => {
                let chosen = content.files.iter().map(|file| file.index).collect();
                let rows = content.files.into_iter().map(|file| PickFile {
                    index: file.index,
                    path: file.path,
                    length: file.length,
                    note: None,
                });
                let rows = rows.collect();
                let picker = cx.new(|_| FilePicker::new(rows, chosen));
                cx.observe(&picker, |_, _, cx| cx.notify()).detach();
                if let Some(item) = self.item_mut(id) {
                    item.title = Some(content.name).filter(|name| !name.trim().is_empty());
                }
                Lookup::Files(picker)
            }
            Err(error) => Lookup::Failed(error),
        };
        if let Some(item) = self.item_mut(id) {
            item.lookup = lookup;
        }
        if has_choice && self.items.len() == 1 && self.open_item.is_none() {
            self.show_item(id, window, cx);
        }
    }

    pub(super) fn cancel_lookup(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.item_mut(id) {
            item.lookup = Lookup::Off;
        }
        self.start_lookups(window, cx);
        cx.notify();
    }

    pub(super) fn resolve_again(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.item_mut(id) {
            item.lookup = Lookup::Pending;
        }
        self.start_lookups(window, cx);
    }

    pub(super) fn fetch_formats(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let mut options = self.shared(cx).options;
        let core = core(cx);
        let Some(item) = self.item_mut(id) else {
            return;
        };
        let Source::Link { uri, own } = &item.source else {
            return;
        };
        let uri = uri.clone();
        overlay(&mut options, own);
        if item.force_ytdlp {
            options.insert("force-ytdlp".into(), "true".into());
        }
        let work = async move { core.media_info(&uri, options).await };
        self.look_up(id, work, window, cx, Self::show_formats);
    }

    fn show_formats(
        &mut self,
        id: u64,
        answer: Result<MediaInfo, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let lookup = match answer {
            Ok(info) => {
                let choices = choices(&info, tr("task.media-format-auto", cx));
                let first = Some(IndexPath::default());
                let formats = cx.new(|cx| SelectState::new(choices, first, window, cx));
                if let Some(item) = self.item_mut(id) {
                    item.title = Some(info.title).filter(|title| !title.trim().is_empty());
                }
                Lookup::Formats(formats)
            }
            Err(error) => Lookup::Failed(error),
        };
        if let Some(item) = self.item_mut(id) {
            item.lookup = lookup;
        }
    }
}
