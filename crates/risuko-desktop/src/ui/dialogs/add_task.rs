use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, InputState, TextareaState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Div, Entity, ExternalPaths, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::mirrors::{is_mirror_url, parse_mirror_list};
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::torrent_ops::{resolve_torrent_path, ResolvedTorrentPayload};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::ui::model::DesktopConfig;
use crate::ui::motion::{inline_presence, mo_enter, EnterPreset};
use crate::ui::theme::{font_family_for_pref, RisukoPalette};
use crate::ui::toast::{self, spawn_core, spawn_core_result};
use crate::ui::widgets::{
    chip_btn, field_box, segmented_tabs, status_banner, BtnSize, IconBtn, SegTabItem, UiBtn,
};
use crate::ui::{
    control_input, control_textarea, header_value, input_is_composing, prompt_directory,
    prompt_files, BoxUiActionArg,
};

const MAX_PREVIEW_FILES_SHOWN: usize = 200;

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
enum FileBatchKind {
    Torrent,
    Nzb,
    Metalink,
}

#[derive(Default)]
struct FilePreview {
    files: Vec<(usize, String, u64)>,
    total_count: usize,
    selected: BTreeSet<usize>,
    disabled: bool,
}

impl FilePreview {
    fn apply_torrent(&mut self, payload: ResolvedTorrentPayload) -> Option<String> {
        self.disabled = payload.preview_disabled;
        self.total_count = payload.file_count;
        if payload.preview_disabled {
            return None;
        }
        self.files.clear();
        self.selected.clear();
        for (i, f) in payload.files.into_iter().enumerate() {
            let idx = i + 1;
            let name = if f.path.is_empty() { f.name } else { f.path };
            self.files.push((idx, name, f.length.max(0) as u64));
            self.selected.insert(idx);
        }
        self.total_count = self.total_count.max(self.files.len());
        (self.files.len() == 1).then(|| self.files[0].1.clone())
    }

    fn select_spec(&self) -> Option<String> {
        if self.files.is_empty() || self.selected.len() == self.files.len() {
            return None;
        }
        Some(
            self.selected
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(","),
        )
    }

    fn toggle(&mut self, idx: usize, checked: bool) {
        if checked {
            self.selected.insert(idx);
        } else {
            self.selected.remove(&idx);
        }
    }
}

struct QueuedItem {
    id: u64,
    label: String,
    expanded: bool,
    error: Option<String>,
    kind: QueuedKind,
}

enum QueuedKind {
    Uri {
        uri: String,
        out: Option<String>,
        mirrors: Vec<String>,
        mirror_input: Entity<InputState>,
        force_ytdlp: bool,
    },
    Magnet {
        uri: String,
        resolving: bool,
        preview: FilePreview,
    },
    File {
        path: String,
        file_kind: FileBatchKind,
        preview: FilePreview,
    },
}

enum SubmitJob {
    Uri {
        id: u64,
        uris: Vec<String>,
        out: Option<String>,
        select_file: Option<String>,
        force_ytdlp: bool,
    },
    File {
        id: u64,
        path: String,
        file_kind: FileBatchKind,
        out: Option<String>,
        select_file: Option<String>,
    },
}

struct SharedInputs {
    dir: Entity<InputState>,
    out: Entity<InputState>,
    split: Entity<InputState>,
    ua: Entity<TextareaState>,
    auth: Entity<TextareaState>,
    referer: Entity<TextareaState>,
    cookie: Entity<TextareaState>,
    proxy: Entity<InputState>,
}

impl SharedInputs {
    fn new(cfg: &DesktopConfig, t: &I18n, window: &mut Window, cx: &mut App) -> Self {
        let mk = |ph: String, init: &str, w: &mut Window, cx: &mut App| {
            let init = init.to_string();
            cx.new(move |cx| {
                let mut s = InputState::new(w, cx).placeholder(ph);
                if !init.is_empty() {
                    s.set_value(init, w, cx);
                }
                s
            })
        };
        let mk_area = |ph: String, w: &mut Window, cx: &mut App| {
            cx.new(move |cx| TextareaState::new(w, cx).rows(2).placeholder(ph))
        };
        Self {
            dir: mk(t.t("task.task-dir"), &cfg.dir, window, cx),
            out: mk(t.t("task.task-out-tips"), "", window, cx),
            split: mk("16".into(), &cfg.split, window, cx),
            ua: mk_area(t.t("task.task-user-agent"), window, cx),
            auth: mk_area(t.t("task.task-authorization"), window, cx),
            referer: mk_area(t.t("task.task-referer"), window, cx),
            cookie: mk_area(t.t("task.task-cookie"), window, cx),
            proxy: mk(t.t("task.task-proxy-placeholder"), "", window, cx),
        }
    }

    fn build_options(&self, cx: &App) -> Map<String, Value> {
        let mut opts = Map::new();
        for (k, ent) in [
            ("dir", &self.dir),
            ("split", &self.split),
            ("all-proxy", &self.proxy),
        ] {
            let val = ent.read(cx).value().trim().to_string();
            if !val.is_empty() {
                opts.insert(k.to_string(), Value::String(val));
            }
        }
        for (k, ent) in [("user-agent", &self.ua), ("referer", &self.referer)] {
            let val = header_value(&ent.read(cx).value());
            if !val.is_empty() {
                opts.insert(k.to_string(), Value::String(val));
            }
        }
        let mut headers = Vec::new();
        for (k, ent) in [("Cookie", &self.cookie), ("Authorization", &self.auth)] {
            let val = header_value(&ent.read(cx).value());
            if !val.is_empty() {
                headers.push(Value::String(format!("{k}: {val}")));
            }
        }
        if !headers.is_empty() {
            opts.insert("header".into(), Value::Array(headers));
        }
        opts
    }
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

pub struct AddTaskView {
    core: Arc<RisukoCore>,
    tab: AddTaskTab,
    urls_input: Entity<TextareaState>,
    mirrors_input: Entity<TextareaState>,
    shared: SharedInputs,
    next_id: u64,
    items: Vec<QueuedItem>,
    jump_to_downloading: bool,
    show_advanced: bool,
    busy: bool,
    dir_history: Vec<String>,
    status_msg: Option<String>,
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
        let shared = SharedInputs::new(&cfg, &t, window, cx);
        let mut view = Self {
            core,
            tab: initial_tab,
            urls_input,
            mirrors_input,
            shared,
            next_id: 1,
            items: Vec::new(),
            jump_to_downloading: cfg.new_task_show_downloading,
            show_advanced: false,
            busy: false,
            dir_history: cfg.history_directories,
            status_msg: None,
            on_event: Box::new(on_event),
        };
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
        self.busy
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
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
                    let before = v.items.len();
                    v.set_local_files(list, cx);
                    if v.items.len() == before {
                        toast::warning(v.core.i18n().t("task.new-task-file-required"), w, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let mut pending = Vec::new();
        let mut added = false;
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
            if file_kind == FileBatchKind::Torrent {
                pending.push((id, path.clone()));
            }
            self.items.push(QueuedItem {
                id,
                label,
                expanded: true,
                error: None,
                kind: QueuedKind::File {
                    path,
                    file_kind,
                    preview: FilePreview::default(),
                },
            });
            added = true;
        }
        if added {
            self.tab = AddTaskTab::Links;
            self.status_msg = None;
            cx.notify();
        }
        for (id, path) in pending {
            self.load_torrent_preview(id, path, false, cx);
        }
    }

    fn load_torrent_preview(
        &self,
        item_id: u64,
        path: String,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let rx = crate::ui::run_on_core(&self.core, move |_| async move {
            tokio::task::spawn_blocking(move || {
                resolve_torrent_path(&path, force, None, 0, Some(MAX_PREVIEW_FILES_SHOWN))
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
                                if let Some(single) = preview.apply_torrent(payload) {
                                    item.label = single;
                                }
                            }
                        }
                        Err(e) => item.error = Some(e),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn enqueue_raw_uris(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let parsed = split_task_links_with_renames(raw.trim());
        if parsed.is_empty() {
            return false;
        }
        let mirror_ph = self.core.i18n().t("task.mirror-placeholder");
        let mut applied_adv = false;
        for entry in parsed {
            if let Some(curl) = entry.curl {
                for (val, ent) in [
                    (curl.headers.user_agent, &self.shared.ua),
                    (curl.headers.referer, &self.shared.referer),
                    (curl.headers.cookie, &self.shared.cookie),
                    (curl.headers.authorization, &self.shared.auth),
                ] {
                    if let Some(v) = val {
                        ent.update(cx, |s, cx| s.set_value(v, window, cx));
                        applied_adv = true;
                    }
                }
                if let Some(v) = curl.proxy {
                    self.shared
                        .proxy
                        .update(cx, |s, cx| s.set_value(v, window, cx));
                    applied_adv = true;
                }
            }
            let uri = entry.uri.trim().to_string();
            if uri.is_empty() {
                continue;
            }
            let id = self.alloc_id();
            let label = entry
                .out
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| truncate_label(&uri));
            let kind = if uri.to_ascii_lowercase().starts_with("magnet:") {
                QueuedKind::Magnet {
                    uri,
                    resolving: false,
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
                QueuedKind::Uri {
                    uri,
                    out: entry.out,
                    mirrors: Vec::new(),
                    mirror_input,
                    force_ytdlp: false,
                }
            };
            self.items.push(QueuedItem {
                id,
                label,
                expanded: true,
                error: None,
                kind,
            });
        }
        if applied_adv {
            self.show_advanced = true;
        }
        true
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

    fn add_mirror(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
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

    fn resolve_magnet(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) else {
            return;
        };
        let QueuedKind::Magnet { uri, resolving, .. } = &mut item.kind else {
            return;
        };
        if *resolving {
            return;
        }
        *resolving = true;
        item.error = None;
        let magnet = uri.clone();
        let opts = self.shared.build_options(cx);
        let opts_val = (!opts.is_empty()).then_some(Value::Object(opts));
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.resolve_magnet(&magnet, opts_val).await },
            window,
            cx,
            move |v, res, w, cx| {
                if let Some(it) = v.items.iter_mut().find(|it| it.id == item_id) {
                    if let QueuedKind::Magnet {
                        resolving, preview, ..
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
                                        if let (Some(idx), Some(name)) = (
                                            f.get("index").and_then(Value::as_u64),
                                            f.get("path").and_then(Value::as_str),
                                        ) {
                                            let len = f
                                                .get("length")
                                                .and_then(Value::as_u64)
                                                .unwrap_or(0);
                                            preview.files.push((
                                                idx as usize,
                                                name.to_string(),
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
                            Err(e) => {
                                toast::error(e.clone(), w, cx);
                                it.error = Some(e);
                            }
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.tab {
            AddTaskTab::Mirrors => self.submit_mirrors(window, cx),
            AddTaskTab::Links => self.submit_links(window, cx),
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
        let opts = self.shared.build_options(cx);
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
                        toast::error(e.clone(), w, cx);
                        v.status_msg = Some(e);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn collect_link_jobs(&mut self, form_out: &str) -> (Vec<SubmitJob>, Vec<(u64, String)>) {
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
        let mut jobs = Vec::new();
        let mut pre_failed = Vec::new();
        let mut uri_idx = 0usize;

        for item in &mut self.items {
            item.error = None;
            match &item.kind {
                QueuedKind::Uri {
                    uri,
                    out,
                    mirrors,
                    force_ytdlp,
                    ..
                } => {
                    let mut uris = Vec::with_capacity(1 + mirrors.len());
                    uris.push(uri.clone());
                    uris.extend(mirrors.iter().cloned());
                    let resolved = out
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            form_outs
                                .get(uri_idx)
                                .filter(|s| !s.trim().is_empty())
                                .cloned()
                        });
                    uri_idx += 1;
                    jobs.push(SubmitJob::Uri {
                        id: item.id,
                        uris,
                        out: resolved,
                        select_file: None,
                        force_ytdlp: *force_ytdlp,
                    });
                }
                QueuedKind::Magnet { uri, preview, .. } => {
                    let resolved = form_outs
                        .get(uri_idx)
                        .filter(|s| !s.trim().is_empty())
                        .cloned();
                    uri_idx += 1;
                    if !preview.files.is_empty() && preview.selected.is_empty() {
                        pre_failed.push((item.id, empty_msg.clone()));
                    } else {
                        jobs.push(SubmitJob::Uri {
                            id: item.id,
                            uris: vec![uri.clone()],
                            out: resolved,
                            select_file: preview.select_spec(),
                            force_ytdlp: false,
                        });
                    }
                }
                QueuedKind::File {
                    path,
                    file_kind,
                    preview,
                } => {
                    if *file_kind == FileBatchKind::Torrent
                        && !preview.files.is_empty()
                        && preview.selected.is_empty()
                    {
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
        let (jobs, pre_failed) = self.collect_link_jobs(&form_out);
        let shared_opts = self.shared.build_options(cx);
        let total = self.items.len();
        self.busy = true;
        self.status_msg = None;
        cx.notify();

        spawn_core(
            &self.core,
            move |c| async move { execute_submit_jobs(c, dir, jobs, pre_failed, shared_opts).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = false;
                let t = v.core.i18n();
                let (ok_ids, failed) = match res {
                    Ok(pair) => pair,
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.status_msg = Some(e);
                        cx.notify();
                        return;
                    }
                };
                if failed.is_empty() {
                    let ok_set: BTreeSet<u64> = ok_ids.into_iter().collect();
                    v.items.retain(|it| !ok_set.contains(&it.id));
                    toast::success(
                        t.t_args(
                            "task.batch-all-success",
                            &[("count", &ok_set.len().to_string())],
                        ),
                        w,
                        cx,
                    );
                    if !v.items.is_empty() || !v.urls_input.read(cx).value().trim().is_empty() {
                        cx.notify();
                    } else if !v.mirrors_input.read(cx).value().trim().is_empty() {
                        v.tab = AddTaskTab::Mirrors;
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
                    return;
                }
                let ok_set: BTreeSet<u64> = ok_ids.into_iter().collect();
                v.items.retain(|it| !ok_set.contains(&it.id));
                for (id, err) in &failed {
                    if let Some(it) = v.items.iter_mut().find(|it| it.id == *id) {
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
                    toast::error(msg.clone(), w, cx);
                } else {
                    toast::warning(msg.clone(), w, cx);
                }
                v.status_msg = Some(msg);
                cx.notify();
            },
        );
    }

    fn render_file_preview(
        &self,
        item_id: u64,
        prefix: &'static str,
        preview: &FilePreview,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut box_el = v_flex().gap(px(4.));
        if preview.files.is_empty() {
            return box_el;
        }
        let sel_bytes: u64 = preview
            .files
            .iter()
            .filter(|(idx, _, _)| preview.selected.contains(idx))
            .map(|(_, _, sz)| *sz)
            .sum();
        box_el = box_el.child(
            div()
                .text_size(px(11.))
                .text_color(palette.text_3)
                .child(t.t_args(
                    "task.selected-files-sum",
                    &[
                        ("selectedFilesCount", &preview.selected.len().to_string()),
                        ("selectedFilesTotalSize", &bytes_to_size(sel_bytes)),
                    ],
                )),
        );
        let mut list = v_flex()
            .id(SharedString::from(format!("{prefix}-list-{item_id}")))
            .max_h(px(130.))
            .overflow_y_scroll()
            .gap(px(2.));
        for (idx, name, sz) in preview.files.iter().take(MAX_PREVIEW_FILES_SHOWN) {
            let idx = *idx;
            let checked = preview.selected.contains(&idx);
            list = list.child(
                h_flex()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        Checkbox::new(SharedString::from(format!("{prefix}-{item_id}-{idx}")))
                            .checked(checked)
                            .label(name.clone())
                            .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                if let Some(it) = this.items.iter_mut().find(|it| it.id == item_id)
                                {
                                    match &mut it.kind {
                                        QueuedKind::Magnet { preview, .. }
                                        | QueuedKind::File { preview, .. } => {
                                            preview.toggle(idx, *val)
                                        }
                                        QueuedKind::Uri { .. } => {}
                                    }
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette.text_3)
                            .flex_shrink_0()
                            .child(bytes_to_size(*sz)),
                    ),
            );
        }
        box_el.child(list)
    }

    fn render_queued_uri_body(
        &self,
        item_id: u64,
        mirrors: &[String],
        mirror_input: &Entity<InputState>,
        force_ytdlp: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let t = self.core.i18n();
        let mut col = v_flex().gap(px(6.)).pt(px(6.));
        for (m_idx, m) in mirrors.iter().enumerate() {
            col = col.child(
                h_flex()
                    .justify_between()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(palette.text_2)
                    .child(div().flex_1().truncate().child(m.clone()))
                    .child(
                        IconBtn::new(
                            SharedString::from(format!("add-rm-mirror-{item_id}-{m_idx}")),
                            IconName::X,
                        )
                        .size_px(18., 10.)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(it) = this.items.iter_mut().find(|it| it.id == item_id) {
                                if let QueuedKind::Uri { mirrors, .. } = &mut it.kind {
                                    if m_idx < mirrors.len() {
                                        mirrors.remove(m_idx);
                                        cx.notify();
                                    }
                                }
                            }
                        }))
                        .render(palette),
                    ),
            );
        }
        col.child(
            h_flex()
                .gap(px(6.))
                .child(
                    div()
                        .flex_1()
                        .on_action(cx.listener(move |this, ev: &InputEnter, w, cx| {
                            if !ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                                cx.stop_propagation();
                                this.add_mirror(item_id, w, cx);
                            }
                        }))
                        .child(
                            control_input(mirror_input, palette)
                                .font_family(font_family_for_pref("mono"))
                                .text_size(px(12.))
                                .disabled(self.busy),
                        ),
                )
                .child(
                    UiBtn::new(
                        SharedString::from(format!("add-mirror-btn-{item_id}")),
                        t.t("task.mirror-add"),
                    )
                    .size(BtnSize::Xs)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.add_mirror(item_id, w, cx);
                    }))
                    .render(palette, cx),
                ),
        )
        .child(
            h_flex().items_center().gap(px(8.)).child(
                Switch::new(SharedString::from(format!("add-ytdlp-{item_id}")))
                    .checked(force_ytdlp)
                    .label(t.t("task.media-force-ytdlp"))
                    .on_click(cx.listener(move |this, val: &bool, _, cx| {
                        if let Some(it) = this.items.iter_mut().find(|it| it.id == item_id) {
                            if let QueuedKind::Uri { force_ytdlp, .. } = &mut it.kind {
                                *force_ytdlp = *val;
                                cx.notify();
                            }
                        }
                    })),
            ),
        )
    }

    fn render_queued_body(
        &self,
        item: &QueuedItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let item_id = item.id;
        match &item.kind {
            QueuedKind::Uri {
                mirrors,
                mirror_input,
                force_ytdlp,
                ..
            } => self.render_queued_uri_body(
                item_id,
                mirrors,
                mirror_input,
                *force_ytdlp,
                palette,
                cx,
            ),
            QueuedKind::Magnet {
                resolving, preview, ..
            } => v_flex()
                .gap(px(6.))
                .pt(px(6.))
                .child(
                    UiBtn::new(
                        SharedString::from(format!("add-resolve-magnet-{item_id}")),
                        t.t(if *resolving {
                            "task.loading-resolve-magnet"
                        } else {
                            "app.mobile.preview-magnet"
                        }),
                    )
                    .size(BtnSize::Xs)
                    .loading(*resolving)
                    .on_click(cx.listener(move |this, _, w, cx| {
                        this.resolve_magnet(item_id, w, cx);
                    }))
                    .render(palette, cx),
                )
                .child(self.render_file_preview(item_id, "add-mfile", preview, t, palette, cx)),
            QueuedKind::File {
                path,
                file_kind,
                preview,
            } => {
                let mut col = v_flex().gap(px(6.)).pt(px(6.));
                if preview.disabled && *file_kind == FileBatchKind::Torrent {
                    let p = path.clone();
                    col =
                        col.child(div().text_size(px(11.)).text_color(palette.text_3).child(
                            t.t_args(
                                "task.torrent-preview-disabled-count",
                                &[("count", &preview.total_count.to_string())],
                            ),
                        ))
                        .child(
                            UiBtn::new(
                                SharedString::from(format!("add-preview-torrent-{item_id}")),
                                t.t("task.torrent-preview-anyway"),
                            )
                            .size(BtnSize::Xs)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.load_torrent_preview(item_id, p.clone(), true, cx);
                            }))
                            .render(palette, cx),
                        );
                } else {
                    col = col.child(self.render_file_preview(
                        item_id,
                        "add-tfile",
                        preview,
                        t,
                        palette,
                        cx,
                    ));
                }
                col
            }
        }
    }

    fn render_queued_item(
        &self,
        idx: usize,
        item: &QueuedItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let item_id = item.id;
        let icon = match &item.kind {
            QueuedKind::Uri {
                force_ytdlp: true, ..
            } => IconName::Video,
            QueuedKind::Uri { .. } => IconName::Link,
            QueuedKind::Magnet { .. } => IconName::Magnet,
            QueuedKind::File { .. } => IconName::FileText,
        };
        let header = h_flex()
            .items_center()
            .justify_between()
            .gap(px(6.))
            .child(
                h_flex()
                    .id(SharedString::from(format!("add-toggle-item-{idx}")))
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .items_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(it) = this.items.iter_mut().find(|it| it.id == item_id) {
                            it.expanded = !it.expanded;
                            cx.notify();
                        }
                    }))
                    .child(Icon::new(icon).size(px(13.)).text_color(palette.primary))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(item.label.clone()),
                    )
                    .test_support(),
            )
            .child(
                IconBtn::new(
                    SharedString::from(format!("add-rm-item-{idx}")),
                    IconName::X,
                )
                .size_px(22., 12.)
                .danger()
                .disabled(self.busy)
                .test_support()
                .on_click(cx.listener(move |this, _, w, cx| {
                    if !this.busy {
                        this.items.retain(|it| it.id != item_id);
                        this.urls_input.focus_handle(cx).focus(w, cx);
                        cx.notify();
                    }
                }))
                .render(palette),
            );

        let body = item
            .expanded
            .then(|| self.render_queued_body(item, t, palette, cx));

        v_flex()
            .id(SharedString::from(format!("add-queued-item-{idx}")))
            .p(px(10.))
            .rounded(px(6.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(if item.error.is_some() {
                palette.danger
            } else {
                palette.border
            })
            .child(header)
            .when_some(body, |c, b| c.child(b))
            .when_some(item.error.clone(), |c, err| {
                c.child(
                    div()
                        .pt(px(4.))
                        .text_size(px(11.))
                        .text_color(palette.danger)
                        .child(err),
                )
            })
            .test_support()
            .into_any_element()
    }

    fn render_links_tab(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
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
        }) || split_task_links_with_renames(&self.urls_input.read(cx).value())
            .iter()
            .any(|e| e.uri.to_ascii_lowercase().starts_with("magnet:"));
        let queue_area = if self.items.is_empty() {
            h_flex()
                .id("add-queue-empty")
                .min_h(px(88.))
                .px(px(16.))
                .rounded(px(6.))
                .border_1()
                .border_color(palette.border)
                .items_center()
                .justify_center()
                .text_size(px(12.))
                .text_color(palette.text_3)
                .child(t.t("task.batch-queue-empty"))
                .test_support()
                .into_any_element()
        } else {
            let mut list = v_flex()
                .id("add-queued-list")
                .max_h(px(210.))
                .overflow_y_scroll()
                .gap(px(6.));
            for (i, item) in self.items.iter().enumerate() {
                list = list.child(self.render_queued_item(i, item, t, palette, cx));
            }
            list.test_support().into_any_element()
        };

        v_flex()
            .gap(px(10.))
            .child(
                div()
                    .id("add-task-urls")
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
            .child(
                h_flex()
                    .h(px(36.))
                    .px(px(12.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .bg(palette.surface_1)
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .text_size(px(11.5))
                    .text_color(palette.text_2)
                    .child(
                        Icon::new(IconName::FileUp)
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
                    ),
            )
            .when(has_torrent, |col| {
                col.child(status_banner(
                    t.t("task.torrent-network-interference-warning"),
                    false,
                    palette,
                ))
            })
            .child(queue_area)
    }

    fn render_advanced_options(
        &self,
        opacity: f32,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .gap(px(6.))
            .opacity(opacity)
            .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                if ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                    cx.stop_propagation();
                    this.submit(w, cx);
                }
            }))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(div().w(px(90.)).child(field_box(
                        t.t("task.task-split"),
                        control_input(&self.shared.split, palette),
                        palette,
                    )))
                    .child(div().flex_1().child(field_box(
                        t.t("task.task-proxy"),
                        control_input(&self.shared.proxy, palette),
                        palette,
                    ))),
            )
            .child(field_box(
                t.t("task.task-user-agent"),
                control_textarea(&self.shared.ua, palette),
                palette,
            ))
            .child(field_box(
                t.t("task.task-authorization"),
                control_textarea(&self.shared.auth, palette),
                palette,
            ))
            .child(field_box(
                t.t("task.task-referer"),
                control_textarea(&self.shared.referer, palette),
                palette,
            ))
            .child(field_box(
                t.t("task.task-cookie"),
                control_textarea(&self.shared.cookie, palette),
                palette,
            ))
    }

    fn render_dir_history_chips(&self, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut hist_chips = h_flex().flex_wrap().gap(px(4.));
        for d in &self.dir_history {
            let owned = d.clone();
            hist_chips = hist_chips.child(chip_btn(
                SharedString::from(format!("dir-hist-{d}")),
                d.clone(),
                false,
                false,
                palette,
                cx.listener(move |this, _, w, cx| {
                    this.shared
                        .dir
                        .update(cx, |s, cx| s.set_value(owned.clone(), w, cx));
                }),
            ));
        }
        hist_chips
    }

    fn render_options(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let adv_sample = inline_presence("add-adv-panel", self.show_advanced, 160, 120, window, cx);
        v_flex()
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        div().flex_1().child(field_box(
                            t.t("task.task-dir"),
                            h_flex()
                                .gap(px(6.))
                                .child(
                                    div().flex_1().min_w_0().child(
                                        control_input(&self.shared.dir, palette).readonly(true),
                                    ),
                                )
                                .child(
                                    UiBtn::new("add-browse-dir", t.t("app.browse"))
                                        .on_click(cx.listener(|_, _, w, cx| {
                                            let rx = prompt_directory(cx);
                                            cx.spawn_in(w, async move |this, cx| {
                                                if let Ok(Ok(Some(paths))) = rx.await {
                                                    if let Some(p) = paths.into_iter().next() {
                                                        let s = p.to_string_lossy().into_owned();
                                                        let _ = this.update_in(cx, |v, w, cx| {
                                                            v.shared.dir.update(cx, |st, cx| {
                                                                st.set_value(s, w, cx)
                                                            });
                                                        });
                                                    }
                                                }
                                            })
                                            .detach();
                                        }))
                                        .render(palette, cx),
                                ),
                            palette,
                        )),
                    )
                    .child(
                        div().w(px(160.)).child(field_box(
                            t.t("task.task-out"),
                            div()
                                .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                                    if ev.secondary && !ev.shift && !input_is_composing(w, cx) {
                                        cx.stop_propagation();
                                        this.submit(w, cx);
                                    }
                                }))
                                .child(
                                    control_input(&self.shared.out, palette).disabled(self.busy),
                                ),
                            palette,
                        )),
                    ),
            )
            .when(!self.dir_history.is_empty(), |col| {
                col.child(self.render_dir_history_chips(palette, cx))
            })
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        Checkbox::new("add-jump-dl")
                            .checked(self.jump_to_downloading)
                            .label(t.t("task.navigate-to-downloading"))
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.jump_to_downloading = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        UiBtn::new("add-toggle-adv", t.t("task.show-advanced-options"))
                            .ghost()
                            .size(BtnSize::Xs)
                            .icon(if self.show_advanced {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.busy {
                                    this.show_advanced = !this.show_advanced;
                                    cx.notify();
                                }
                            }))
                            .render(palette, cx),
                    ),
            )
            .when(adv_sample.should_render(), |col| {
                col.child(self.render_advanced_options(
                    adv_sample.progress.clamp(0.0, 1.0),
                    t,
                    palette,
                    cx,
                ))
            })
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
        } => {
            let mut opts = shared_opts.clone();
            if let Some(sel) = select_file {
                opts.insert("select-file".into(), Value::String(sel));
            }
            if force_ytdlp {
                opts.insert("force-ytdlp".into(), Value::String("true".into()));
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
    let mut ok_ids = Vec::new();
    for job in jobs {
        match execute_single_job(&core, job, &shared_opts).await {
            Ok(id) => ok_ids.push(id),
            Err(fail) => failed.push(fail),
        }
    }
    (ok_ids, failed)
}

impl AddTaskView {
    fn render_dialog_header(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .px(px(18.))
            .py(px(12.))
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(15.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(t.t("task.batch-add-title")),
            )
            .child(
                h_flex()
                    .gap(px(6.))
                    .child(
                        UiBtn::new("add-open-create-torrent", t.t("task.create-torrent"))
                            .size(BtnSize::Xs)
                            .icon(IconName::FilePlus)
                            .disabled(self.busy)
                            .test_support()
                            .on_click(cx.listener(|this, _, w, cx| {
                                if !this.busy {
                                    (this.on_event)(AddTaskEvent::OpenCreateTorrent, w, cx);
                                }
                            }))
                            .render(palette, cx),
                    )
                    .child(
                        IconBtn::new("add-close", IconName::X)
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
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .px(px(18.))
            .py(px(12.))
            .border_t_1()
            .border_color(palette.border)
            .justify_end()
            .gap(px(8.))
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
                    .loading(self.busy)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.submit(w, cx)))
                    .render(palette, cx),
            )
    }
    fn render_mirrors_tab(
        &self,
        mirror_list: &risuko_core::parsers::mirrors::MirrorList,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .gap(px(8.))
            .on_action(cx.listener(|this, ev: &InputEnter, w, cx| {
                if ev.secondary && !ev.shift && !this.mirrors_input.read(cx).is_composing() {
                    this.submit(w, cx);
                }
            }))
            .child(
                control_textarea(&self.mirrors_input, palette)
                    .font_family(font_family_for_pref("mono"))
                    .disabled(self.busy),
            )
            .child(
                div()
                    .text_size(px(11.5))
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
                            .text_size(px(11.5))
                            .text_color(palette.text_2)
                            .child(t.t_args(
                                "task.mirror-sources",
                                &[("count", &mirror_list.uris.len().to_string())],
                            )),
                    )
                },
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
            AddTaskTab::Links => {
                let draft = usize::from(!self.urls_input.read(cx).value().trim().is_empty());
                (self.items.len() + draft).max(1)
            }
        };
        let submit_label = if self.busy {
            t.t("task.loading-add-task")
        } else {
            t.t_args("task.batch-submit", &[("count", &submit_count.to_string())])
        };

        v_flex()
            .id("add-task-dialog")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, cx| {
                let before = this.items.len();
                let list: Vec<String> = paths
                    .paths()
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                this.set_local_files(list, cx);
                if this.items.len() == before {
                    toast::warning(this.core.i18n().t("task.new-task-file-required"), w, cx);
                }
            }))
            .w(px(640.))
            .max_h(px(680.))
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
                    .overflow_y_scroll()
                    .p(px(18.))
                    .gap(px(12.))
                    .child(segmented_tabs(
                        "add-tab-pill",
                        active_idx,
                        tabs,
                        t.is_rtl(),
                        palette,
                        window,
                        cx,
                    ))
                    .child(mo_enter(
                        tab_body,
                        SharedString::from(format!("add-tab-body-{:?}", self.tab)),
                        EnterPreset::TabEnter,
                        cx,
                    ))
                    .child(self.render_options(&t, palette, window, cx))
                    .when_some(self.status_msg.clone(), |col, msg| {
                        col.child(status_banner(msg, true, palette))
                    }),
            )
            .child(self.render_dialog_footer(submit_label, &t, palette, cx))
            .test_support()
    }
}
