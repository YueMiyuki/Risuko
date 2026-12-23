mod item_card;
mod options;
mod torrent_tree;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, radians, AnyElement, App, AppContext as _, Context, Div, Entity, ExternalPaths,
    Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::parsers::batch_links::{
    detect_uri_protocol_opt, is_media_uri, split_task_links_with_renames,
};
use risuko_core::parsers::mirrors::{is_mirror_url, parse_mirror_list};
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::torrent_ops::resolve_torrent_path;
use risuko_core::utils::saved_login::{saved_logins_for, SavedLogin};
use risuko_core::RisukoCore;
use risuko_engine::engine::upload::sink::UploadSinkRecord;
use serde_json::{json, Map, Value};

use crate::ui::dialogs::modals::{render_script_approval_body, script_approval_copy};
use crate::ui::model::DesktopConfig;
use crate::ui::motion::{mo_enter, EnterPreset, SmoothHeight};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{
    loading_overlay, segmented_tabs, status_banner, BtnSize, IconBtn, ModalFrame, SegTabItem, UiBtn,
};
use crate::ui::{control_textarea, prompt_files, BoxUiActionArg, VIRTUAL_ROWS_ABOVE};

use self::item_card::{
    render_queued_item, ItemStatus, MediaInfoState, MediaPicker, QueuedItem, QueuedKind,
};
use self::options::{render_saved_login_bar, render_shared_options, SharedInputs};
use self::torrent_tree::{FilePreview, FlatFileRow, PREVIEW_PAGE_SIZE, SHORT_LIST_ROWS};

// Building every file row of more torrents than this takes longer than a frame
const ROOMY_QUEUE: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTaskTab {
    Links,
    Mirrors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTaskEvent {
    Done { jump_to_downloading: bool },
    Cancel,
    OpenCreateTorrent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileBatchKind {
    Torrent,
    Nzb,
    Metalink,
}

type SubmitOutcome = Result<(Vec<u64>, Vec<(u64, String)>), String>;

enum SubmitJob {
    Uri {
        id: u64,
        uris: Vec<String>,
        out: Option<String>,
        select_file: Option<String>,
        force_ytdlp: bool,
        media_format: Option<String>,
        saved_login: Option<String>,
    },
    File {
        id: u64,
        path: String,
        file_kind: FileBatchKind,
        out: Option<String>,
        select_file: Option<String>,
    },
}

fn split_task_links(raw: &str) -> Vec<String> {
    split_task_links_with_renames(raw)
        .into_iter()
        .map(|e| e.uri)
        .filter(|u| !u.trim().is_empty())
        .collect()
}

fn is_likely_task_link(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    [
        "http://",
        "https://",
        "ftp://",
        "ftps://",
        "sftp://",
        "magnet:",
        "thunder://",
        "ed2k://",
        "adc://",
        "adcs://",
        "dchub://",
        "nmdc://",
        "gnutella://",
        "gnutella:",
        "gnet://",
        "gnet:",
        "g2://",
        "g2:",
        "curl ",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
}

fn truncate_label(uri: &str) -> String {
    let s = uri.trim();
    if s.chars().count() > 80 {
        format!("{}…", s.chars().take(77).collect::<String>())
    } else {
        s.to_string()
    }
}

fn classify_file(path: &str) -> Option<FileBatchKind> {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".torrent") {
        Some(FileBatchKind::Torrent)
    } else if lower.ends_with(".nzb") {
        Some(FileBatchKind::Nzb)
    } else if lower.ends_with(".meta4") || lower.ends_with(".metalink") {
        Some(FileBatchKind::Metalink)
    } else {
        None
    }
}

struct PendingScriptApproval {
    command: String,
    args: String,
    tab: AddTaskTab,
}

pub struct AddTaskView {
    pub(super) core: Arc<RisukoCore>,
    tab: AddTaskTab,
    urls_input: Entity<TextareaState>,
    mirrors_input: Entity<TextareaState>,
    pub(super) shared: SharedInputs,
    next_id: u64,
    pub(super) items: Vec<QueuedItem>,
    upload_sinks: Vec<UploadSinkRecord>,
    pub(super) saved_login: String,
    pub(super) jump_to_downloading: bool,
    pub(super) show_advanced: bool,
    pub(super) busy: bool,
    status_msg: Option<String>,
    pending_script_approval: Option<PendingScriptApproval>,
    on_event: BoxUiActionArg<AddTaskEvent>,
}

impl AddTaskView {
    pub fn new(
        core: Arc<RisukoCore>,
        initial_tab: AddTaskTab,
        initial_uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_event: impl Fn(AddTaskEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let cfg = DesktopConfig::load(&core);
        let urls_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .submit_on_enter(true)
                .placeholder(t.t("task.uri-task-tips"))
        });
        let mirrors_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .placeholder(t.t("task.mirror-list-placeholder"))
        });
        for input in [&urls_input, &mirrors_input] {
            cx.subscribe(input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        let shared = SharedInputs::new(&core, &cfg, &t, window, cx);
        let mut view = Self {
            core,
            tab: initial_tab,
            urls_input,
            mirrors_input,
            shared,
            next_id: 1,
            items: Vec::new(),
            upload_sinks: Vec::new(),
            saved_login: String::new(),
            jump_to_downloading: cfg.new_task_show_downloading,
            show_advanced: false,
            busy: false,
            status_msg: None,
            pending_script_approval: None,
            on_event: Box::new(on_event),
        };
        view.load_upload_sinks(window, cx);
        if let Some(seeded) = initial_uri.filter(|u| !u.trim().is_empty()) {
            view.enqueue_raw_uris(&seeded, window, cx);
        } else if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()) {
            if clip.len() <= 4096 && clip.lines().next().is_some_and(is_likely_task_link) {
                let trimmed = clip.trim().to_string();
                view.urls_input.update(cx, |s, cx| {
                    let end = trimmed.len();
                    s.set_value(trimmed, window, cx);
                    s.set_selected_range(end..end, cx);
                });
            }
        }
        match initial_tab {
            AddTaskTab::Links => view.urls_input.focus_handle(cx).focus(window, cx),
            AddTaskTab::Mirrors => view.mirrors_input.focus_handle(cx).focus(window, cx),
        }
        view
    }

    pub fn is_busy(&self) -> bool {
        self.busy || self.pending_script_approval.is_some()
    }

    pub fn append_uris(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if self.enqueue_raw_uris(raw, window, cx) {
            self.tab = AddTaskTab::Links;
            self.status_msg = None;
            cx.notify();
        }
    }

    pub fn append_files(
        &mut self,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let added = self.set_local_files(paths, cx);
        if added > 0 {
            let t = self.core.i18n();
            let msg = if added == 1 {
                t.t("task.download-file-detected")
            } else {
                t.t_args(
                    "task.download-file-detected-multi",
                    &[("count", &added.to_string())],
                )
            };
            toast::info(msg, window, cx);
        }
    }

    fn load_upload_sinks(&self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core(
            &self.core,
            |c| async move { c.list_upload_sinks().await },
            window,
            cx,
            |v, res, _, cx| {
                if let Ok(sinks) = res {
                    v.upload_sinks = sinks;
                    cx.notify();
                }
            },
        );
    }

    pub fn apply_initial_options(
        &mut self,
        options: &Value,
        out_name: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let get = |k: &str| {
            options
                .get(k)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        };
        if let Some(dir) = get("dir") {
            self.shared
                .dir
                .update(cx, |s, cx| s.set_value(dir, window, cx));
        }
        let split_opt = options.get("split").and_then(|v| match v {
            Value::String(s) => s.trim().parse::<u64>().ok(),
            Value::Number(n) => n.as_u64(),
            Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        });
        if let Some(split) = split_opt {
            let clamped = split.clamp(1, 128).to_string();
            self.shared
                .split
                .update(cx, |s, cx| s.set_value(clamped, window, cx));
        }
        if let Some(out) = out_name.or_else(|| get("out")) {
            self.shared
                .out
                .update(cx, |s, cx| s.set_value(out, window, cx));
        }
        if let Some(proxy) = get("all-proxy") {
            self.shared
                .proxy
                .update(cx, |s, cx| s.set_value(proxy, window, cx));
        }
        let mut ua = get("user-agent");
        let mut referer = get("referer");
        let mut cookie = None;
        let mut auth = None;
        if let Some(hdrs) = options.get("header") {
            let lines: Vec<&str> = match hdrs {
                Value::String(s) => s.lines().collect(),
                Value::Array(arr) => arr.iter().filter_map(Value::as_str).collect(),
                Value::Null | Value::Bool(_) | Value::Number(_) | Value::Object(_) => Vec::new(),
            };
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    let val = v.trim().to_string();
                    if val.is_empty() {
                        continue;
                    }
                    match k.trim().to_ascii_lowercase().as_str() {
                        "user-agent" => ua.get_or_insert(val),
                        "referer" => referer.get_or_insert(val),
                        "cookie" => cookie.get_or_insert(val),
                        "authorization" => auth.get_or_insert(val),
                        _ => continue,
                    };
                }
            }
        }
        for (opt, ent) in [
            (ua, &self.shared.ua),
            (referer, &self.shared.referer),
            (cookie, &self.shared.cookie),
            (auth, &self.shared.auth),
        ] {
            if let Some(val) = opt {
                ent.update(cx, |s, cx| s.set_value(val, window, cx));
            }
        }
        cx.notify();
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    pub(super) fn with_preview_mut(&mut self, item_id: u64, f: impl FnOnce(&mut FilePreview)) {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
            match &mut item.kind {
                QueuedKind::Magnet { preview, .. } | QueuedKind::File { preview, .. } => f(preview),
                QueuedKind::Uri { .. } => {}
            }
        }
    }

    pub(super) fn remove_queued_item(
        &mut self,
        item_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.busy {
            self.items.retain(|it| it.id != item_id);
            self.urls_input.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    pub(super) fn remove_item_mirror(
        &mut self,
        item_id: u64,
        mirror_idx: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some(it) = self.items.iter_mut().find(|it| it.id == item_id) {
            if let QueuedKind::Uri { mirrors, .. } = &mut it.kind {
                if mirror_idx < mirrors.len() {
                    mirrors.remove(mirror_idx);
                    cx.notify();
                }
            }
        }
    }

    pub(super) fn toggle_force_ytdlp(&mut self, item_id: u64, value: bool, cx: &mut Context<Self>) {
        if let Some(it) = self.items.iter_mut().find(|it| it.id == item_id) {
            if let QueuedKind::Uri { media, mirrors, .. } = &mut it.kind {
                media.force_ytdlp = value;
                if value {
                    mirrors.clear();
                } else {
                    media.reset_formats();
                }
                cx.notify();
            }
        }
    }

    pub(super) fn fetch_media_formats(
        &mut self,
        item_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((uri, force)) = self.items.iter_mut().find_map(|it| {
            if it.id != item_id {
                return None;
            }
            if let QueuedKind::Uri { uri, media, .. } = &mut it.kind {
                if !media.active() {
                    return None;
                }
                media.state = MediaInfoState::Loading;
                return Some((uri.clone(), media.force_ytdlp));
            }
            None
        }) else {
            return;
        };
        cx.notify();
        let opts = force.then(|| json!({ "force-ytdlp": true }));
        spawn_core_result(
            &self.core,
            move |c| async move { c.get_media_info(&uri, opts).await },
            window,
            cx,
            move |v, res, w, cx| {
                let t = v.core.i18n();
                if let Some(it) = v.items.iter_mut().find(|it| it.id == item_id) {
                    if let QueuedKind::Uri { media, .. } = &mut it.kind {
                        match res {
                            Ok(info) => media.apply_media_info(&info, &t, w, cx),
                            Err(e) => {
                                let msg = if e.starts_with("task.") {
                                    t.t(&e)
                                } else if e.trim().is_empty() {
                                    t.t("task.media-format-error")
                                } else {
                                    e
                                };
                                media.state = MediaInfoState::Error(msg);
                            }
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    pub fn open_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let rx = prompt_files(true, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let list: Vec<String> = paths
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                let _ = this.update_in(cx, |v, w, cx| {
                    let added = v.set_local_files(list, cx);
                    if added == 0 {
                        toast::warning(v.core.i18n().t("task.new-task-file-required"), w, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) -> usize {
        let mut pending = Vec::new();
        let mut added = 0usize;
        for path in paths {
            let Some(file_kind) = classify_file(&path) else {
                continue;
            };
            let dup = self
                .items
                .iter()
                .any(|it| matches!(&it.kind, QueuedKind::File { path: p, .. } if p == &path));
            if dup {
                continue;
            }
            let id = self.alloc_id();
            let label = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&path)
                .to_string();
            let mut preview = FilePreview::default();
            if file_kind == FileBatchKind::Torrent {
                preview.loading = true;
                pending.push((id, path.clone()));
            }
            self.items.push(QueuedItem {
                id,
                label,
                expanded: true,
                status: ItemStatus::Pending,
                error: None,
                kind: QueuedKind::File {
                    path,
                    file_kind,
                    preview,
                },
            });
            added += 1;
        }
        if added > 0 {
            self.tab = AddTaskTab::Links;
            self.status_msg = None;
            cx.notify();
        }
        for (id, path) in pending {
            self.load_initial_torrent(id, path, cx);
        }
        added
    }

    fn load_initial_torrent(&self, item_id: u64, path: String, cx: &mut Context<Self>) {
        let rx = crate::ui::run_on_core(&self.core, move |_| async move {
            tokio::task::spawn_blocking(move || {
                resolve_torrent_path(&path, false, None, 0, Some(PREVIEW_PAGE_SIZE))
            })
            .await
            .map_err(|e| e.to_string())?
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else { return };
            let _ = this.update(cx, |v, cx| {
                if let Some(item) = v.items.iter_mut().find(|it| it.id == item_id) {
                    match res {
                        Ok(payload) => {
                            if let QueuedKind::File { preview, .. } = &mut item.kind {
                                if let Some(single) = preview.apply_initial_torrent(payload) {
                                    item.label = single;
                                }
                            }
                        }
                        Err(e) => {
                            if let QueuedKind::File { preview, .. } = &mut item.kind {
                                preview.loading = false;
                            }
                            item.error = Some(e);
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn load_torrent_page(
        &mut self,
        item_id: u64,
        path: String,
        parent_path: String,
        append: bool,
        cx: &mut Context<Self>,
    ) {
        let offset = {
            let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) else {
                return;
            };
            let QueuedKind::File { preview, .. } = &mut item.kind else {
                return;
            };
            if preview.loading_folders.contains(&parent_path) {
                return;
            }
            preview.loading_folders.insert(parent_path.clone());
            if parent_path.is_empty() && !append {
                preview.loading = true;
            }
            if append {
                preview
                    .page_state_by_folder
                    .get(&parent_path)
                    .map(|s| s.next_offset)
                    .unwrap_or(0)
            } else {
                0
            }
        };
        cx.notify();
        let parent_req = (!parent_path.is_empty()).then(|| parent_path.clone());
        let rx = crate::ui::run_on_core(&self.core, move |_| async move {
            tokio::task::spawn_blocking(move || {
                resolve_torrent_path(
                    &path,
                    true,
                    parent_req.as_deref(),
                    offset,
                    Some(PREVIEW_PAGE_SIZE),
                )
            })
            .await
            .map_err(|e| e.to_string())?
        });
        cx.spawn(async move |this, cx| {
            let Ok(res) = rx.await else { return };
            let _ = this.update(cx, |v, cx| {
                if let Some(item) = v.items.iter_mut().find(|it| it.id == item_id) {
                    if let QueuedKind::File { preview, .. } = &mut item.kind {
                        match res {
                            Ok(payload) => {
                                preview.apply_paged_response(&parent_path, append, payload)
                            }
                            Err(e) => {
                                preview.loading = false;
                                preview.loading_folders.remove(&parent_path);
                                item.error = Some(e);
                            }
                        }
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn toggle_torrent_folder(
        &mut self,
        item_id: u64,
        torrent_path: String,
        folder_path: String,
        cx: &mut Context<Self>,
    ) {
        let should_load = {
            let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) else {
                return;
            };
            let QueuedKind::File { preview, .. } = &mut item.kind else {
                return;
            };
            if preview.expanded_folders.contains(&folder_path) {
                preview.collapse_folder(&folder_path);
                false
            } else {
                preview.expanded_folders.insert(folder_path.clone());
                true
            }
        };
        cx.notify();
        if should_load {
            self.load_torrent_page(item_id, torrent_path, folder_path, false, cx);
        }
    }

    fn notify_detected_protocols(&self, links: &[String], window: &mut Window, cx: &mut App) {
        if links.is_empty() {
            return;
        }
        let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
        let mut unknown = 0usize;
        for uri in links {
            if let Some(proto) = detect_uri_protocol_opt(uri) {
                *counts.entry(proto).or_insert(0) += 1;
            } else {
                unknown += 1;
            }
        }
        if counts.is_empty() && unknown == 0 {
            return;
        }
        let t = self.core.i18n();
        let mut parts: Vec<String> = counts
            .iter()
            .map(|(name, &n)| {
                if n > 1 {
                    format!("{name} ×{n}")
                } else {
                    (*name).to_string()
                }
            })
            .collect();
        if unknown > 0 {
            parts.push(if unknown > 1 {
                t.t_args(
                    "task.unknown-protocol-multi",
                    &[("count", &unknown.to_string())],
                )
            } else {
                t.t("task.unknown-protocol")
            });
        }
        let summary = parts.join(", ");
        let title = if counts.len() == 1 && unknown == 0 && links.len() == 1 {
            t.t_args("task.link-detected-single", &[("name", &parts[0])])
        } else {
            t.t("task.links-detected")
        };
        toast::info(format!("{title} — {summary}"), window, cx);
    }

    fn enqueue_raw_uris(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let parsed = split_task_links_with_renames(raw.trim());
        if parsed.is_empty() {
            return false;
        }
        let mirror_ph = self.core.i18n().t("task.mirror-placeholder");
        if let Some(first_curl) = parsed.iter().find_map(|e| e.curl.as_ref()) {
            let mut applied = false;
            for (val, ent) in [
                (&first_curl.headers.user_agent, &self.shared.ua),
                (&first_curl.headers.referer, &self.shared.referer),
                (&first_curl.headers.cookie, &self.shared.cookie),
                (&first_curl.headers.authorization, &self.shared.auth),
            ] {
                if let Some(v) = val {
                    ent.update(cx, |s, cx| s.set_value(v.clone(), window, cx));
                    applied = true;
                }
            }
            if let Some(v) = &first_curl.proxy {
                self.shared
                    .proxy
                    .update(cx, |s, cx| s.set_value(v.clone(), window, cx));
                applied = true;
            }
            if applied {
                self.show_advanced = true;
            }
        }

        let mut added_links = Vec::new();
        let mut magnets_to_resolve = Vec::new();
        for entry in parsed {
            let uri = entry.uri.trim().to_string();
            if uri.is_empty() {
                continue;
            }
            added_links.push(uri.clone());
            let id = self.alloc_id();
            let label = entry
                .out
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| truncate_label(&uri));
            let kind = if uri.to_ascii_lowercase().starts_with("magnet:") {
                magnets_to_resolve.push(id);
                QueuedKind::Magnet {
                    uri,
                    out: entry.out,
                    resolving: false,
                    resolve_error: None,
                    preview: FilePreview::default(),
                }
            } else {
                let ph = mirror_ph.clone();
                let mirror_input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
                cx.subscribe(&mirror_input, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
                .detach();
                let media = MediaPicker::new(is_media_uri(&uri));
                QueuedKind::Uri {
                    uri,
                    out: entry.out,
                    mirrors: Vec::new(),
                    mirror_input,
                    media,
                }
            };
            self.items.push(QueuedItem {
                id,
                label,
                expanded: true,
                status: ItemStatus::Pending,
                error: None,
                kind,
            });
        }
        self.notify_detected_protocols(&added_links, window, cx);
        for mid in magnets_to_resolve {
            self.resolve_magnet(mid, window, cx);
        }
        !added_links.is_empty()
    }

    fn commit_uri_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.busy {
            return false;
        }
        let raw = self.urls_input.read(cx).value().to_string();
        if !self.enqueue_raw_uris(&raw, window, cx) {
            return false;
        }
        self.urls_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.urls_input.focus_handle(cx).focus(window, cx);
        self.status_msg = None;
        cx.notify();
        true
    }

    pub(super) fn add_mirror(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) else {
            return;
        };
        let QueuedKind::Uri {
            uri,
            mirrors,
            mirror_input,
            ..
        } = &mut item.kind
        else {
            return;
        };
        let cand = mirror_input.read(cx).value().trim().to_string();
        if !is_mirror_url(&cand) {
            return;
        }
        if !uri.eq_ignore_ascii_case(&cand)
            && !mirrors.iter().any(|m| m.eq_ignore_ascii_case(&cand))
        {
            mirrors.push(cand);
        }
        mirror_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub(super) fn resolve_magnet(
        &mut self,
        item_id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) else {
            return;
        };
        let QueuedKind::Magnet {
            uri,
            resolving,
            resolve_error,
            ..
        } = &mut item.kind
        else {
            return;
        };
        if *resolving {
            return;
        }
        *resolving = true;
        *resolve_error = None;
        let magnet = uri.clone();
        let opts = self.shared.build_options(false, cx);
        let opts_val = (!opts.is_empty()).then_some(Value::Object(opts));
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.resolve_magnet(&magnet, opts_val).await },
            window,
            cx,
            move |v, res, _, cx| {
                if let Some(it) = v.items.iter_mut().find(|it| it.id == item_id) {
                    if let QueuedKind::Magnet {
                        resolving,
                        resolve_error,
                        preview,
                        ..
                    } = &mut it.kind
                    {
                        *resolving = false;
                        match res {
                            Ok(val) => {
                                if let Some(n) = val
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    it.label = n.to_string();
                                }
                                preview.files.clear();
                                preview.selected.clear();
                                if let Some(arr) = val.get("files").and_then(Value::as_array) {
                                    for f in arr {
                                        if let Some(idx) = f.get("index").and_then(Value::as_u64) {
                                            let path = f
                                                .get("path")
                                                .and_then(Value::as_str)
                                                .unwrap_or("")
                                                .to_string();
                                            let name = f
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or(&path)
                                                .to_string();
                                            let len = f
                                                .get("length")
                                                .and_then(Value::as_u64)
                                                .unwrap_or(0);
                                            preview.files.push(FlatFileRow::from_parts(
                                                idx as usize,
                                                path,
                                                name,
                                                len,
                                            ));
                                            preview.selected.insert(idx as usize);
                                        }
                                    }
                                }
                                preview.total_count = val
                                    .get("fileCount")
                                    .and_then(Value::as_u64)
                                    .map(|n| n as usize)
                                    .unwrap_or(preview.files.len())
                                    .max(preview.files.len());
                            }
                            Err(e) => *resolve_error = Some(e),
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    pub(super) fn cookie_picker_url(&self, cx: &App) -> Option<String> {
        if self.tab == AddTaskTab::Mirrors {
            let parsed = parse_mirror_list(&self.mirrors_input.read(cx).value());
            return parsed.uris.into_iter().next();
        }
        let draft_http = split_task_links(&self.urls_input.read(cx).value())
            .into_iter()
            .find(|u| {
                let l = u.to_ascii_lowercase();
                l.starts_with("http://") || l.starts_with("https://")
            });
        if draft_http.is_some() {
            return draft_http;
        }
        self.items.iter().find_map(|it| match &it.kind {
            QueuedKind::Uri { uri, .. } => {
                let l = uri.to_ascii_lowercase();
                (l.starts_with("http://") || l.starts_with("https://")).then(|| uri.clone())
            }
            QueuedKind::Magnet { .. } | QueuedKind::File { .. } => None,
        })
    }

    pub(super) fn has_torrent_queue_item(&self) -> bool {
        self.items.iter().any(|it| {
            matches!(
                it.kind,
                QueuedKind::File {
                    file_kind: FileBatchKind::Torrent,
                    ..
                }
            )
        })
    }

    pub(super) fn show_schedule_field(&self, cx: &App) -> bool {
        let has_schedulable = self.items.iter().any(|it| {
            !matches!(
                it.kind,
                QueuedKind::File {
                    file_kind: FileBatchKind::Torrent,
                    ..
                }
            )
        });
        let draft_count = split_task_links(&self.urls_input.read(cx).value()).len();
        has_schedulable || draft_count > 0 || self.items.is_empty()
    }

    fn saved_login_offers(&self, cx: &App) -> Vec<SavedLogin> {
        if self.tab == AddTaskTab::Mirrors || self.upload_sinks.is_empty() {
            return Vec::new();
        }
        let mut links = split_task_links(&self.urls_input.read(cx).value());
        for it in &self.items {
            if let QueuedKind::Uri { uri, .. } = &it.kind {
                links.push(uri.clone());
            }
        }
        saved_logins_for(&self.upload_sinks, &links)
    }

    fn active_saved_login(&self, offers: &[SavedLogin]) -> Option<String> {
        offers
            .iter()
            .any(|o| o.id == self.saved_login)
            .then(|| self.saved_login.clone())
    }

    fn draft_link_count(&self, cx: &App) -> usize {
        split_task_links(&self.urls_input.read(cx).value()).len()
    }

    fn can_submit(&self, cx: &App) -> bool {
        if self.busy {
            return false;
        }
        match self.tab {
            AddTaskTab::Mirrors => {
                let parsed = parse_mirror_list(&self.mirrors_input.read(cx).value());
                !parsed.uris.is_empty() && parsed.rejected.is_empty()
            }
            AddTaskTab::Links => !self.items.is_empty() || self.draft_link_count(cx) > 0,
        }
    }

    pub(super) fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let tab = self.tab;
        if let Some((cmd, args)) = self.shared.completion_script_pair(cx) {
            self.busy = true;
            cx.notify();
            let cmd_q = cmd.clone();
            let args_q = args.clone();
            spawn_core(
                &self.core,
                move |c| async move { c.is_completion_script_approved(&cmd_q, &args_q).await },
                window,
                cx,
                move |v, approved, w, cx| {
                    v.busy = false;
                    if approved.unwrap_or(false) {
                        v.submit_approved(tab, w, cx);
                    } else {
                        v.pending_script_approval = Some(PendingScriptApproval {
                            command: cmd,
                            args,
                            tab,
                        });
                        cx.notify();
                    }
                },
            );
            return;
        }
        self.submit_approved(tab, window, cx);
    }

    fn submit_approved(&mut self, tab: AddTaskTab, window: &mut Window, cx: &mut Context<Self>) {
        match tab {
            AddTaskTab::Mirrors => self.submit_mirrors(window, cx),
            AddTaskTab::Links => self.submit_links(window, cx),
        }
    }

    fn confirm_pending_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = self.pending_script_approval.take() else {
            return;
        };
        if let Err(e) = self
            .core
            .approve_completion_script(&pending.command, &pending.args)
        {
            toast::error(e, window, cx);
            cx.notify();
            return;
        }
        self.submit_approved(pending.tab, window, cx);
    }

    fn decline_pending_script(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_script_approval.take() {
            self.core
                .decline_completion_script(&pending.command, &pending.args);
            let msg = self.core.i18n().t("task.completion-script-not-approved");
            toast::error(msg.clone(), window, cx);
            self.status_msg = Some(msg);
            cx.notify();
        }
    }

    fn submit_mirrors(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let submitted_raw = self.mirrors_input.read(cx).value().to_string();
        let parsed = parse_mirror_list(&submitted_raw);
        if parsed.uris.is_empty() || !parsed.rejected.is_empty() {
            let msg = self.core.i18n().t("task.new-task-uris-required");
            toast::warning(msg.clone(), window, cx);
            self.status_msg = Some(msg);
            cx.notify();
            return;
        }
        let dir = self.shared.dir.read(cx).value().trim().to_string();
        let form_out = self.shared.out.read(cx).value().trim().to_string();
        let opts = self.shared.build_options(true, cx);
        let out = (!form_out.is_empty()).then_some(form_out);
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                if !dir.is_empty() {
                    let _ = c.record_history_directory(&dir).await;
                }
                c.add_mirror_uri(parsed.uris, out, Some(Value::Object(opts)))
                    .await
            },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = false;
                let t = v.core.i18n();
                match res {
                    Ok(_) => {
                        toast::success(
                            t.t_args("task.batch-all-success", &[("count", "1")]),
                            w,
                            cx,
                        );
                        if v.mirrors_input.read(cx).value().as_ref() == submitted_raw {
                            v.mirrors_input.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                        if !v.mirrors_input.read(cx).value().trim().is_empty() {
                            cx.notify();
                        } else if !v.items.is_empty()
                            || !v.urls_input.read(cx).value().trim().is_empty()
                        {
                            v.tab = AddTaskTab::Links;
                            cx.notify();
                        } else {
                            (v.on_event)(
                                AddTaskEvent::Done {
                                    jump_to_downloading: v.jump_to_downloading,
                                },
                                w,
                                cx,
                            );
                        }
                    }
                    Err(e) => {
                        let msg = if e.starts_with("task.") { t.t(&e) } else { e };
                        toast::error(msg.clone(), w, cx);
                        v.status_msg = Some(msg);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn resolve_uri_out(item_out: Option<&str>, form_outs: &[String], idx: usize) -> Option<String> {
        item_out
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| form_outs.get(idx).filter(|s| !s.trim().is_empty()).cloned())
    }

    fn collect_link_jobs(
        &mut self,
        form_out: &str,
        cx: &App,
    ) -> (Vec<SubmitJob>, Vec<(u64, String)>) {
        let uri_count = self
            .items
            .iter()
            .filter(|it| matches!(it.kind, QueuedKind::Uri { .. } | QueuedKind::Magnet { .. }))
            .count();
        let torrent_count = self
            .items
            .iter()
            .filter(|it| {
                matches!(
                    it.kind,
                    QueuedKind::File {
                        file_kind: FileBatchKind::Torrent,
                        ..
                    }
                )
            })
            .count();
        let form_outs = build_outs(uri_count, form_out);
        let empty_msg = self.core.i18n().t("task.select-at-least-one");
        let offers = self.saved_login_offers(cx);
        let active_login = self.active_saved_login(&offers);
        let mut jobs = Vec::new();
        let mut pre_failed = Vec::new();
        let mut uri_idx = 0usize;

        for item in &mut self.items {
            item.error = None;
            item.status = ItemStatus::Submitting;
            match &item.kind {
                QueuedKind::Uri {
                    uri,
                    out,
                    mirrors,
                    media,
                    ..
                } => {
                    let mut uris = Vec::with_capacity(1 + mirrors.len());
                    uris.push(uri.clone());
                    if !media.active() {
                        uris.extend(mirrors.iter().cloned());
                    }
                    let resolved = Self::resolve_uri_out(out.as_deref(), &form_outs, uri_idx);
                    uri_idx += 1;
                    let login = active_login.as_ref().and_then(|id| {
                        let fits = saved_logins_for(&self.upload_sinks, std::slice::from_ref(uri));
                        fits.iter().any(|o| &o.id == id).then(|| id.clone())
                    });
                    let media_format = media
                        .active()
                        .then(|| media.selected_format_id(cx))
                        .flatten();
                    jobs.push(SubmitJob::Uri {
                        id: item.id,
                        uris,
                        out: resolved,
                        select_file: None,
                        force_ytdlp: media.force_ytdlp,
                        media_format,
                        saved_login: login,
                    });
                }
                QueuedKind::Magnet {
                    uri, out, preview, ..
                } => {
                    let resolved = Self::resolve_uri_out(out.as_deref(), &form_outs, uri_idx);
                    uri_idx += 1;
                    if preview.is_empty_selection() {
                        item.status = ItemStatus::Failed;
                        pre_failed.push((item.id, empty_msg.clone()));
                    } else {
                        jobs.push(SubmitJob::Uri {
                            id: item.id,
                            uris: vec![uri.clone()],
                            out: resolved,
                            select_file: preview.select_spec(),
                            force_ytdlp: false,
                            media_format: None,
                            saved_login: None,
                        });
                    }
                }
                QueuedKind::File {
                    path,
                    file_kind,
                    preview,
                } => {
                    if *file_kind == FileBatchKind::Torrent && preview.is_empty_selection() {
                        item.status = ItemStatus::Failed;
                        pre_failed.push((item.id, empty_msg.clone()));
                    } else {
                        let out = (*file_kind == FileBatchKind::Torrent
                            && torrent_count == 1
                            && !form_out.is_empty())
                        .then(|| form_out.to_string());
                        jobs.push(SubmitJob::File {
                            id: item.id,
                            path: path.clone(),
                            file_kind: *file_kind,
                            out,
                            select_file: preview.select_spec(),
                        });
                    }
                }
            }
        }
        (jobs, pre_failed)
    }

    fn submit_links(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let _ = self.commit_uri_draft(window, cx);
        if self.items.is_empty() {
            let msg = self.core.i18n().t("task.new-task-uris-required");
            toast::warning(msg.clone(), window, cx);
            self.status_msg = Some(msg);
            cx.notify();
            return;
        }
        let dir = self.shared.dir.read(cx).value().trim().to_string();
        let form_out = self.shared.out.read(cx).value().trim().to_string();
        let (jobs, pre_failed) = self.collect_link_jobs(&form_out, cx);
        let shared_opts = self.shared.build_options(true, cx);
        let total = self.items.len();
        self.busy = true;
        self.status_msg = None;
        cx.notify();

        spawn_core_result(
            &self.core,
            move |c| async move { Ok(execute_submit_jobs(c, dir, jobs, pre_failed, shared_opts).await) },
            window,
            cx,
            move |v, res, w, cx| v.finish_submit_links(res, total, w, cx),
        );
    }

    fn finish_submit_links(
        &mut self,
        res: SubmitOutcome,
        total: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        let t = self.core.i18n();
        let (ok_ids, failed) = match res {
            Ok(pair) => pair,
            Err(e) => {
                for it in &mut self.items {
                    it.status = ItemStatus::Pending;
                }
                let msg = if e.starts_with("task.") { t.t(&e) } else { e };
                toast::error(msg.clone(), window, cx);
                self.status_msg = Some(msg);
                cx.notify();
                return;
            }
        };
        let ok_set: BTreeSet<u64> = ok_ids.into_iter().collect();
        self.items.retain(|it| !ok_set.contains(&it.id));
        if failed.is_empty() {
            toast::success(
                t.t_args(
                    "task.batch-all-success",
                    &[("count", &ok_set.len().to_string())],
                ),
                window,
                cx,
            );
            if !self.items.is_empty() || !self.urls_input.read(cx).value().trim().is_empty() {
                cx.notify();
            } else if !self.mirrors_input.read(cx).value().trim().is_empty() {
                self.tab = AddTaskTab::Mirrors;
                cx.notify();
            } else {
                (self.on_event)(
                    AddTaskEvent::Done {
                        jump_to_downloading: self.jump_to_downloading,
                    },
                    window,
                    cx,
                );
            }
            return;
        }
        for (id, err) in &failed {
            if let Some(it) = self.items.iter_mut().find(|it| it.id == *id) {
                it.status = ItemStatus::Failed;
                it.error = Some(if err.is_empty() {
                    t.t("task.batch-all-failed")
                } else {
                    err.clone()
                });
                it.expanded = true;
            }
        }
        let msg = if ok_set.is_empty() {
            failed
                .first()
                .map(|(_, e)| e.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| t.t("task.batch-all-failed"))
        } else {
            t.t_args(
                "task.batch-partial-success",
                &[
                    ("ok", &ok_set.len().to_string()),
                    ("total", &total.to_string()),
                ],
            )
        };
        if ok_set.is_empty() {
            toast::error(msg.clone(), window, cx);
        } else {
            toast::warning(msg.clone(), window, cx);
        }
        self.status_msg = Some(msg);
        cx.notify();
    }

    fn render_drop_zone(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .h(px(36.))
            .px(inset::WELL)
            .rounded(px(6.))
            .border_1()
            .border_dashed()
            .border_color(palette.border_strong)
            .bg(palette.surface_1)
            .drag_over::<ExternalPaths>(move |style, _, _, _| {
                style.border_color(palette.primary).bg(palette.primary_soft)
            })
            .items_center()
            .justify_center()
            .gap(gap::PEER)
            .text_size(sp(11.5))
            .text_color(palette.text_2)
            .child(
                Icon::new(IconName::Archive)
                    .size(px(13.))
                    .text_color(palette.text_3),
            )
            .child(t.t("task.batch-drop-hint"))
            .child(
                UiBtn::new("add-pick-files", t.t("app.browse"))
                    .size(BtnSize::Xs)
                    .disabled(self.busy)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.open_file_picker(w, cx)))
                    .render(palette, cx),
            )
    }

    fn render_links_tab(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let weak_paste = cx.weak_entity();
        let has_torrent = self.items.iter().any(|it| {
            matches!(
                it.kind,
                QueuedKind::Magnet { .. }
                    | QueuedKind::File {
                        file_kind: FileBatchKind::Torrent,
                        ..
                    }
            )
        }) || split_task_links(&self.urls_input.read(cx).value())
            .iter()
            .any(|u| u.to_ascii_lowercase().starts_with("magnet:"));
        let offers = self.saved_login_offers(cx);
        let active_login = self.active_saved_login(&offers).unwrap_or_default();

        let queue_area = if self.items.is_empty() {
            h_flex()
                .id("add-queue-empty")
                .w_full()
                .min_h(px(88.))
                .px(inset::DIALOG)
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .items_center()
                .justify_center()
                .text_size(sp(12.))
                .text_color(palette.text_3)
                .child(t.t("task.batch-queue-empty"))
                .test_support()
                .into_any_element()
        } else {
            let mut list = v_flex()
                .id("add-queued-list")
                .w_full()
                .max_h(px(230.))
                .gap(gap::PEER);
            let full_rows = if self.items.len() > ROOMY_QUEUE {
                SHORT_LIST_ROWS
            } else {
                VIRTUAL_ROWS_ABOVE
            };
            for (i, item) in self.items.iter_mut().enumerate() {
                if let QueuedKind::Magnet { preview, .. } | QueuedKind::File { preview, .. } =
                    &mut item.kind
                {
                    preview.full_rows = full_rows;
                }
                list = list.child(render_queued_item(i, item, self.busy, t, palette, cx));
            }
            list.test_support()
                .overflow_y_scrollbar()
                .into_any_element()
        };

        v_flex()
            .w_full()
            .gap(gap::GROUP)
            .child(
                div()
                    .id("add-task-urls")
                    .w_full()
                    .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                        if !ev.shift && !this.urls_input.read(cx).is_composing() {
                            if ev.secondary {
                                this.submit(w, cx);
                            } else {
                                this.commit_uri_draft(w, cx);
                            }
                        }
                    }))
                    .child(
                        control_textarea(&self.urls_input, palette)
                            .disabled(self.busy)
                            .on_paste(move |clip, w, cx| {
                                if clip.text().is_some_and(|s| !s.trim().is_empty()) {
                                    let view = weak_paste.clone();
                                    w.defer(cx, move |w, cx| {
                                        let _ = view.update(cx, |this, cx| {
                                            this.commit_uri_draft(w, cx);
                                        });
                                    });
                                }
                                false
                            }),
                    )
                    .test_support(),
            )
            .child(self.render_drop_zone(t, palette, cx))
            .when(has_torrent, |col| {
                col.child(status_banner(
                    t.t("task.torrent-network-interference-warning"),
                    false,
                    palette,
                ))
            })
            .when(!offers.is_empty(), |col| {
                col.child(render_saved_login_bar(
                    &offers,
                    &active_login,
                    self.busy,
                    t,
                    palette,
                    cx,
                ))
            })
            .child(queue_area)
    }

    fn render_mirrors_tab(
        &self,
        mirror_list: &risuko_core::parsers::mirrors::MirrorList,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                if ev.secondary && !ev.shift && !this.mirrors_input.read(cx).is_composing() {
                    this.submit(w, cx);
                }
            }))
            .child(
                div()
                    .id("add-task-mirrors")
                    .w_full()
                    .child(
                        control_textarea(&self.mirrors_input, palette)
                            .font_family(mono_font_family())
                            .disabled(self.busy),
                    )
                    .test_support(),
            )
            .child(
                div()
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(t.t("task.mirror-list-hint")),
            )
            .when(!mirror_list.rejected.is_empty(), |col| {
                col.child(status_banner(
                    format!(
                        "{} {}",
                        t.t("task.mirror-list-rejected"),
                        mirror_list.rejected[0]
                    ),
                    true,
                    palette,
                ))
            })
            .when(
                mirror_list.rejected.is_empty() && mirror_list.uris.len() > 1,
                |col| {
                    col.child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_2)
                            .child(t.t_args(
                                "task.mirror-sources",
                                &[("count", &mirror_list.uris.len().to_string())],
                            )),
                    )
                },
            )
    }

    fn render_dialog_header(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .px(inset::DIALOG)
            .py(inset::WELL)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .size(px(28.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                Icon::new(IconName::Download)
                                    .size(px(14.))
                                    .text_color(palette.text_2),
                            ),
                    )
                    .child(
                        div()
                            .text_size(sp(14.))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(t.t("task.batch-add-title")),
                    ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .child(
                        IconBtn::new("add-open-create-torrent", IconName::FilePlus)
                            .tooltip(t.t("task.create-torrent"))
                            .disabled(self.busy)
                            .test_support()
                            .on_click(cx.listener(|this, _, w, cx| {
                                if !this.busy {
                                    (this.on_event)(AddTaskEvent::OpenCreateTorrent, w, cx);
                                }
                            }))
                            .render(palette),
                    )
                    .child(
                        IconBtn::new("add-close", IconName::X)
                            .tooltip(t.t("window.close"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, w, cx| {
                                if !this.busy {
                                    (this.on_event)(AddTaskEvent::Cancel, w, cx);
                                }
                            }))
                            .render(palette),
                    ),
            )
    }

    fn render_dialog_footer(
        &self,
        submit_label: String,
        can_submit: bool,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .flex_row_dir(cx)
            .px(inset::DIALOG)
            .py(inset::WELL)
            .border_t_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .id("add-toggle-adv")
                    .flex_row_dir(cx)
                    .h(px(24.))
                    .px(inset::CONTROL)
                    .rounded(px(6.))
                    .items_center()
                    .gap(gap::BOUND)
                    .text_size(sp(11.))
                    .font_medium()
                    .text_color(palette.text_2)
                    .when(self.busy, |el| el.opacity(0.55))
                    .when(!self.busy, |el| {
                        el.focusable()
                            .tab_stop(true)
                            .focus_visible(move |s| s.border_2().border_color(palette.primary))
                            .cursor_pointer()
                            .hover(move |s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .active(move |s| s.bg(palette.border))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.busy {
                                    this.show_advanced = !this.show_advanced;
                                    cx.notify();
                                }
                            }))
                    })
                    .child(Icon::new(IconName::SlidersHorizontal).size(px(12.)))
                    .child(t.t("task.show-advanced-options"))
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(px(12.))
                            .when(self.show_advanced, |ic| {
                                ic.rotate(radians(std::f32::consts::PI))
                            }),
                    ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .child(
                        UiBtn::new("add-cancel-btn", t.t("app.cancel"))
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, w, cx| {
                                if !this.busy {
                                    (this.on_event)(AddTaskEvent::Cancel, w, cx);
                                }
                            }))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("add-submit-btn", submit_label)
                            .primary()
                            .icon(IconName::Download)
                            .loading(self.busy)
                            .disabled(!can_submit)
                            .test_support()
                            .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                            .render(palette, cx),
                    ),
            )
    }
}

async fn execute_single_job(
    core: &RisukoCore,
    job: SubmitJob,
    shared_opts: &Map<String, Value>,
) -> Result<u64, (u64, String)> {
    match job {
        SubmitJob::Uri {
            id,
            uris,
            out,
            select_file,
            force_ytdlp,
            media_format,
            saved_login,
        } => {
            let mut opts = shared_opts.clone();
            if let Some(sel) = select_file {
                opts.insert("select-file".into(), Value::String(sel));
            }
            if force_ytdlp {
                opts.insert("force-ytdlp".into(), Value::String("true".into()));
            }
            if let Some(fmt) = media_format {
                opts.insert("media-format".into(), Value::String(fmt));
            }
            if let Some(login) = saved_login {
                opts.insert("saved-login".into(), Value::String(login));
            }
            let res = if uris.len() > 1 && !force_ytdlp {
                core.add_mirror_uri(uris, out, Some(Value::Object(opts)))
                    .await
                    .map(|_| ())
            } else {
                core.add_uri(uris, out.map(|o| vec![o]), Some(Value::Object(opts)))
                    .await
                    .map(|_| ())
            };
            res.map(|()| id).map_err(|e| (id, e))
        }
        SubmitJob::File {
            id,
            path,
            file_kind,
            out,
            select_file,
        } => {
            let mut opts = shared_opts.clone();
            if file_kind == FileBatchKind::Torrent {
                opts.remove("risuko-start-at");
            }
            if let Some(o) = out {
                opts.insert("out".into(), Value::String(o));
            }
            if let Some(sel) = select_file {
                opts.insert("select-file".into(), Value::String(sel));
            }
            let val = Some(Value::Object(opts));
            let res = match file_kind {
                FileBatchKind::Torrent => core.add_torrent_files(vec![path], val).await,
                FileBatchKind::Nzb => core.add_nzb_files(vec![path], val).await,
                FileBatchKind::Metalink => core.add_metalink_files(vec![path], val).await,
            };
            let results = res.map_err(|e| (id, e))?;
            if let Some(first) = results.first().filter(|f| f.gid.is_none()) {
                return Err((id, first.error.clone().unwrap_or_default()));
            }
            Ok(id)
        }
    }
}

async fn execute_submit_jobs(
    core: Arc<RisukoCore>,
    dir: String,
    jobs: Vec<SubmitJob>,
    mut failed: Vec<(u64, String)>,
    shared_opts: Map<String, Value>,
) -> (Vec<u64>, Vec<(u64, String)>) {
    if !dir.is_empty() && !jobs.is_empty() {
        let _ = core.record_history_directory(&dir).await;
    }
    core.add_batch(async {
        let mut ok_ids = Vec::new();
        for job in jobs {
            match execute_single_job(&core, job, &shared_opts).await {
                Ok(id) => ok_ids.push(id),
                Err(fail) => failed.push(fail),
            }
        }
        (ok_ids, failed)
    })
    .await
}

impl AddTaskView {
    fn handle_drop_paths(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list: Vec<String> = paths
            .paths()
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let added = self.set_local_files(list, cx);
        if added == 0 {
            toast::error(
                self.core.i18n().t("task.new-task-file-required"),
                window,
                cx,
            );
        } else {
            let t = self.core.i18n();
            let msg = if added == 1 {
                t.t("task.download-file-detected")
            } else {
                t.t_args(
                    "task.download-file-detected-multi",
                    &[("count", &added.to_string())],
                )
            };
            toast::info(msg, window, cx);
        }
    }
    fn render_script_approval_overlay(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let pending = self.pending_script_approval.as_ref()?;
        let copy = script_approval_copy(t.locale());
        let body = render_script_approval_body(&pending.command, &pending.args, t, palette, cx);
        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("add-script-decline", copy.deny)
                    .on_click(cx.listener(|this, _, w, cx| this.decline_pending_script(w, cx)))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("add-script-approve", copy.allow)
                    .primary()
                    .on_click(cx.listener(|this, _, w, cx| this.confirm_pending_script(w, cx)))
                    .render(palette, cx),
            );
        Some(
            div()
                .id("add-script-approval-overlay")
                .absolute()
                .inset_0()
                .bg(hsla(0., 0., 0., 0.45))
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, w, cx| this.decline_pending_script(w, cx)))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id("add-script-approval-card")
                        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            ModalFrame::new(
                                "add-script-approval-modal",
                                px(440.),
                                t.t("preferences.completion-script"),
                                body,
                            )
                            .warning_badge(palette)
                            .footer(footer)
                            .render(palette),
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Render for AddTaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let mirror_list = parse_mirror_list(&self.mirrors_input.read(cx).value());
        let active_idx = usize::from(self.tab == AddTaskTab::Mirrors);
        let tabs = vec![
            SegTabItem::new(
                "add-tab-links",
                t.t("task.add-tab-links"),
                cx.listener(|this, _, w, cx| {
                    if !this.busy {
                        this.tab = AddTaskTab::Links;
                        this.urls_input.focus_handle(cx).focus(w, cx);
                        cx.notify();
                    }
                }),
            )
            .test_support(),
            SegTabItem::new(
                "add-tab-mirrors",
                t.t("task.add-tab-mirrors"),
                cx.listener(|this, _, w, cx| {
                    if !this.busy {
                        this.tab = AddTaskTab::Mirrors;
                        this.mirrors_input.focus_handle(cx).focus(w, cx);
                        cx.notify();
                    }
                }),
            )
            .test_support(),
        ];

        let tab_body = match self.tab {
            AddTaskTab::Links => self.render_links_tab(&t, palette, cx),
            AddTaskTab::Mirrors => self.render_mirrors_tab(&mirror_list, &t, palette, cx),
        };
        let submit_count = match self.tab {
            AddTaskTab::Mirrors => usize::from(!mirror_list.uris.is_empty()),
            AddTaskTab::Links => self.items.len() + self.draft_link_count(cx),
        };
        let can_submit = self.can_submit(cx);
        let submit_label = if self.busy {
            t.t("task.loading-add-task")
        } else {
            t.t_args("task.batch-submit", &[("count", &submit_count.to_string())])
        };

        let dialog_w = (f32::from(window.viewport_size().width) - 32.0).clamp(360.0, 580.0);

        v_flex()
            .id("add-task-dialog")
            .relative()
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, cx| {
                this.handle_drop_paths(paths, w, cx);
            }))
            .w(px(dialog_w))
            .max_h(window.viewport_size().height * 0.8)
            .rounded(px(10.))
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(self.render_dialog_header(&t, palette, cx))
            .child(
                v_flex()
                    .id("add-task-scroll")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .p(inset::DIALOG)
                    .gap(gap::GROUP)
                    .child(segmented_tabs(
                        "add-tab-pill",
                        active_idx,
                        tabs,
                        t.is_rtl(),
                        palette,
                        window,
                        cx,
                    ))
                    .child(SmoothHeight::new(
                        SharedString::from(format!("add-tab-h-{}", cx.entity_id().as_u64())),
                        200,
                        mo_enter(
                            tab_body,
                            SharedString::from(format!("add-tab-body-{:?}", self.tab)),
                            EnterPreset::Fade,
                            cx,
                        ),
                    ))
                    .child(render_shared_options(self, &t, palette, window, cx))
                    .when_some(self.status_msg.clone(), |col, msg| {
                        col.child(status_banner(msg, true, palette))
                    })
                    .overflow_y_scrollbar(),
            )
            .child(self.render_dialog_footer(submit_label, can_submit, &t, palette, cx))
            .when_some(
                self.render_script_approval_overlay(&t, palette, cx),
                |el, ov| el.child(ov),
            )
            .when_some(
                loading_overlay(
                    self.busy,
                    Some(t.t("task.loading-add-task").into()),
                    "add-task-loading",
                    cx,
                ),
                |el, ov| el.child(ov),
            )
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Entity, Pixels, TestAppContext, VisualTestContext};
    use risuko_core::paths::AppPaths;

    use super::*;

    fn preview_of(files: usize) -> FilePreview {
        let mut preview = FilePreview::default();
        for index in 1..=files {
            let name = format!("file-{index}.bin");
            preview
                .files
                .push(FlatFileRow::from_parts(index, name.clone(), name, 1));
            preview.selected.insert(index);
        }
        preview
    }

    fn torrent_item(id: u64, files: usize) -> QueuedItem {
        QueuedItem {
            id,
            label: format!("{id}.torrent"),
            expanded: true,
            status: ItemStatus::Pending,
            error: None,
            kind: QueuedKind::File {
                path: format!("{id}.torrent"),
                file_kind: FileBatchKind::Torrent,
                preview: preview_of(files),
            },
        }
    }

    fn show_queue(view: &Entity<AddTaskView>, items: Vec<QueuedItem>, cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| {
            v.items = items;
            cx.notify();
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        });
    }

    fn open_view(cx: &mut TestAppContext) -> (Entity<AddTaskView>, &mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(dir.path().to_path_buf()), false)
                .expect("boot core");
        cx.add_window_view(|window, cx| {
            AddTaskView::new(core, AddTaskTab::Links, None, window, cx, |_, _, _| {})
        })
    }

    fn show_files(
        view: &Entity<AddTaskView>,
        files: usize,
        others: usize,
        cx: &mut VisualTestContext,
    ) -> [Pixels; 2] {
        let mut items = vec![torrent_item(7, files)];
        items.extend((0..others).map(|id| torrent_item(100 + id as u64, 1)));
        show_queue(view, items, cx);
        let full_rows = if others < ROOMY_QUEUE {
            VIRTUAL_ROWS_ABOVE
        } else {
            SHORT_LIST_ROWS
        };
        cx.update(|window, _| {
            let row = |index| window.try_find(SharedString::from(format!("add-tfile-7-{index}")));
            assert_eq!(row(files).is_some(), files <= full_rows, "{files} files");
            [1, 2].map(|index| row(index).expect("visible row").bounds().top())
        })
    }

    #[gpui_kit::test]
    fn flat_file_selector_builds_only_the_rows_in_view(cx: &mut TestAppContext) {
        let (view, cx) = open_view(cx);

        let roomy = ROOMY_QUEUE - 1;
        let short = show_files(&view, VIRTUAL_ROWS_ABOVE, roomy, cx);
        assert!(short[0] < short[1]);
        assert_eq!(short, show_files(&view, VIRTUAL_ROWS_ABOVE + 1, roomy, cx));
        assert_eq!(short, show_files(&view, SHORT_LIST_ROWS, ROOMY_QUEUE, cx));
        assert_eq!(
            short,
            show_files(&view, SHORT_LIST_ROWS + 1, ROOMY_QUEUE, cx)
        );

        show_files(&view, 5000, 0, cx);
        cx.update(|window, cx| window.click("add-tfile-7-1", cx));
        view.update(cx, |v, _| {
            v.with_preview_mut(7, |p| assert_eq!(p.selected.len(), 4999));
        });
    }

    #[gpui_kit::test]
    fn a_file_list_does_not_take_over_the_scroll_position_of_a_removed_one(
        cx: &mut TestAppContext,
    ) {
        let (view, cx) = open_view(cx);
        let row_offset = |window: &Window, item: u64| {
            let top = |id: String| window.find(SharedString::from(id)).bounds().top();
            top(format!("add-tfile-{item}-1")) - top(format!("add-queued-item-{item}"))
        };
        show_queue(&view, [1, 2].map(|id| torrent_item(id, 12)).into(), cx);
        let scrolled = cx.update(|window, cx| {
            let unscrolled = row_offset(window, 2);
            for (id, by) in [
                ("add-tfile-1-3", px(-60.)),
                ("add-toggle-item-0", px(-240.)),
                ("add-tfile-2-3", px(-30.)),
            ] {
                let up = gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), by));
                window.scroll(id, up, cx);
                window.render_frame(cx);
            }
            assert!(row_offset(window, 1) < row_offset(window, 2));
            assert!(row_offset(window, 2) < unscrolled);
            row_offset(window, 2)
        });
        view.update(cx, |v, cx| {
            v.items.remove(0);
            cx.notify();
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
            assert_eq!(row_offset(window, 2), scrolled);
        });
    }
}
