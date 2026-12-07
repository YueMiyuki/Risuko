use crate::ui::toast::Tone;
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
    div, px, App, AppContext as _, Context, Entity, ExternalPaths, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::mirrors::{is_mirror_url, parse_mirror_list};
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::torrent_ops::resolve_torrent_path;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::ui::motion::{
    inline_presence, mo_enter, segmented_pill_overlay, spinning_icon, EnterPreset,
};
use crate::ui::theme::RisukoPalette;
use crate::ui::{
    control_input, control_textarea, header_value, input_is_composing, prompt_directory,
    prompt_files, run_on_core, BoxUiAction, BoxUiActionArg,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTaskTab {
    Links,
    Mirrors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileBatchKind {
    Torrent,
    Nzb,
    Metalink,
}

struct QueuedBatchItem {
    id: u64,
    expanded: bool,
    error: Option<String>,
    kind: QueuedItemKind,
}

const MAX_PREVIEW_FILES_SHOWN: usize = 200;

enum QueuedItemKind {
    Uri {
        uri: String,
        label: String,
        out: Option<String>,
        mirrors: Vec<String>,
        mirror_input: Entity<InputState>,
        force_ytdlp: bool,
    },
    Magnet {
        uri: String,
        label: String,
        resolving: bool,
        files: Vec<(usize, String, u64)>,
        total_file_count: usize,
        selected_indices: BTreeSet<usize>,
    },
    File {
        path: String,
        label: String,
        file_kind: FileBatchKind,
        files: Vec<(usize, String, u64)>,
        total_file_count: usize,
        selected_indices: BTreeSet<usize>,
        preview_disabled: bool,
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
    .any(|prefix| lower.starts_with(prefix))
}

fn truncate_uri_label(uri: &str) -> String {
    let trimmed = uri.trim();
    if trimmed.chars().count() > 80 {
        let head: String = trimmed.chars().take(77).collect();
        format!("{head}…")
    } else {
        trimmed.to_string()
    }
}

fn file_display_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

fn classify_file_kind(path: &str) -> Option<FileBatchKind> {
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

fn format_select_file(selected: &BTreeSet<usize>, total: usize) -> Option<String> {
    if total == 0 || selected.len() == total {
        return None;
    }
    let joined = selected
        .iter()
        .map(usize::to_string)
        .collect::<Vec<_>>()
        .join(",");
    Some(joined)
}

pub struct AddTaskView {
    core: Arc<RisukoCore>,
    tab: AddTaskTab,
    urls_input: Entity<TextareaState>,
    mirrors_input: Entity<TextareaState>,
    dir_input: Entity<InputState>,
    out_input: Entity<InputState>,
    split_input: Entity<InputState>,
    ua_input: Entity<TextareaState>,
    auth_input: Entity<TextareaState>,
    referer_input: Entity<TextareaState>,
    cookie_input: Entity<TextareaState>,
    proxy_input: Entity<InputState>,
    next_item_id: u64,
    queued_items: Vec<QueuedBatchItem>,
    jump_to_downloading: bool,
    show_advanced: bool,
    dir_history: Vec<String>,
    busy: bool,

    on_done: BoxUiActionArg<bool>,
    on_cancel: BoxUiAction,
    on_create_torrent: BoxUiAction,
}

impl AddTaskView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        core: Arc<RisukoCore>,
        initial_tab: AddTaskTab,
        initial_uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl Fn(bool, &mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
        on_create_torrent: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let cfg = core.get_config().unwrap_or(Value::Null);
        let default_dir = cfg
            .get("dir")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let default_split = cfg
            .get("split")
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                _ => "16".to_string(),
            })
            .unwrap_or_else(|| "16".to_string());
        let jump_to_downloading = cfg
            .get("new-task-show-downloading")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let dir_history: Vec<String> = cfg
            .get("history-directories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let uri_ph = t.t("task.uri-task-tips");
        let urls_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .submit_on_enter(true)
                .placeholder(uri_ph)
        });
        let mir_ph = t.t("task.mirror-list-placeholder");
        let mirrors_input = cx.new(|cx| TextareaState::new(window, cx).rows(6).placeholder(mir_ph));
        for input in [&urls_input, &mirrors_input] {
            cx.subscribe(input, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            })
            .detach();
        }
        let dir_ph = t.t("task.task-dir");
        let dir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(dir_ph);
            if !default_dir.is_empty() {
                s.set_value(default_dir, window, cx);
            }
            s
        });
        let out_ph = t.t("task.task-out-tips");
        let out_input = cx.new(|cx| InputState::new(window, cx).placeholder(out_ph));
        let split_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("16");
            s.set_value(default_split, window, cx);
            s
        });
        let ua_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(t.t("task.task-user-agent"))
        });
        let auth_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(t.t("task.task-authorization"))
        });
        let referer_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(t.t("task.task-referer"))
        });
        let cookie_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(2)
                .placeholder(t.t("task.task-cookie"))
        });
        let proxy_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-proxy-placeholder")));

        let mut view = Self {
            core,
            tab: initial_tab,
            urls_input,
            mirrors_input,
            dir_input,
            out_input,
            split_input,
            ua_input,
            auth_input,
            referer_input,
            cookie_input,
            proxy_input,
            next_item_id: 1,
            queued_items: Vec::new(),
            jump_to_downloading,
            show_advanced: false,
            dir_history,
            busy: false,

            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
            on_create_torrent: Box::new(on_create_torrent),
        };

        if let Some(seeded) = initial_uri.filter(|u| !u.trim().is_empty()) {
            view.enqueue_raw_uris(&seeded, window, cx);
        } else if let Some(clip) = cx.read_from_clipboard().and_then(|c| c.text()) {
            if clip.len() <= 4096 {
                let first_line = clip.lines().next().unwrap_or("");
                if is_likely_task_link(first_line) {
                    let trimmed = clip.trim().to_string();
                    view.urls_input.update(cx, |s, cx| {
                        let end = trimmed.len();
                        s.set_value(trimmed, window, cx);
                        s.set_selected_range(end..end, cx);
                    });
                }
            }
        }

        match initial_tab {
            AddTaskTab::Links => view.urls_input.focus_handle(cx).focus(window, cx),
            AddTaskTab::Mirrors => view.mirrors_input.focus_handle(cx).focus(window, cx),
        }

        view
    }

    fn alloc_item_id(&mut self) -> u64 {
        let id = self.next_item_id;
        self.next_item_id = self.next_item_id.saturating_add(1);
        id
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    pub fn open_file_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let rx = prompt_files(true, cx);
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    let list: Vec<String> = paths
                        .into_iter()
                        .filter(|p| {
                            p.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
                                matches!(
                                    ext.to_ascii_lowercase().as_str(),
                                    "torrent" | "nzb" | "meta4" | "metalink"
                                )
                            })
                        })
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    if !list.is_empty() {
                        v.set_local_files(list, cx);
                    }
                });
            }
        })
        .detach();
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let mut added = false;
        let mut pending_torrents: Vec<(u64, String)> = Vec::new();
        for path in paths {
            let Some(file_kind) = classify_file_kind(&path) else {
                continue;
            };
            let exists = self.queued_items.iter().any(|it| {
                matches!(
                    &it.kind,
                    QueuedItemKind::File { path: existing, .. } if existing == &path
                )
            });
            if exists {
                continue;
            }
            let label = file_display_label(&path);
            let id = self.alloc_item_id();
            if file_kind == FileBatchKind::Torrent {
                pending_torrents.push((id, path.clone()));
            }
            self.queued_items.push(QueuedBatchItem {
                id,
                expanded: true,
                error: None,
                kind: QueuedItemKind::File {
                    path,
                    label,
                    file_kind,
                    files: Vec::new(),
                    total_file_count: 0,
                    selected_indices: BTreeSet::new(),
                    preview_disabled: false,
                },
            });
            added = true;
        }
        if added {
            self.tab = AddTaskTab::Links;

            cx.notify();
        }
        for (item_id, path) in pending_torrents {
            let rx = run_on_core(&self.core, |_| async move {
                tokio::task::spawn_blocking(move || {
                    resolve_torrent_path(&path, false, None, 0, Some(200))
                })
                .await
                .ok()
                .and_then(Result::ok)
            });
            cx.spawn(async move |this, cx| {
                if let Ok(Some(payload)) = rx.await {
                    let _ = this.update(cx, |v, cx| {
                        let Some(item) = v.queued_items.iter_mut().find(|it| it.id == item_id)
                        else {
                            return;
                        };
                        let QueuedItemKind::File {
                            label,
                            files,
                            total_file_count,
                            selected_indices,
                            preview_disabled,
                            ..
                        } = &mut item.kind
                        else {
                            return;
                        };
                        *preview_disabled = payload.preview_disabled;
                        *total_file_count = payload.file_count;
                        if !payload.preview_disabled {
                            files.clear();
                            selected_indices.clear();
                            for (i, f) in payload.files.into_iter().enumerate() {
                                let idx = i + 1;
                                let name = if f.path.is_empty() { f.name } else { f.path };
                                files.push((idx, name, f.length.max(0) as u64));
                                selected_indices.insert(idx);
                            }
                            if *total_file_count < files.len() {
                                *total_file_count = files.len();
                            }
                            if files.len() == 1 {
                                *label = files[0].1.clone();
                            }
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
    }

    fn force_preview_torrent(&mut self, item_id: u64, cx: &mut Context<Self>) {
        let Some(path) = self.queued_items.iter().find_map(|it| {
            if it.id != item_id {
                return None;
            }
            match &it.kind {
                QueuedItemKind::File { path, .. } => Some(path.clone()),
                _ => None,
            }
        }) else {
            return;
        };
        let rx = run_on_core(&self.core, |_| async move {
            tokio::task::spawn_blocking(move || {
                resolve_torrent_path(&path, true, None, 0, Some(200))
            })
            .await
            .ok()
            .and_then(Result::ok)
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Some(payload)) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    let Some(item) = v.queued_items.iter_mut().find(|it| it.id == item_id) else {
                        return;
                    };
                    let QueuedItemKind::File {
                        files,
                        total_file_count,
                        selected_indices,
                        preview_disabled,
                        ..
                    } = &mut item.kind
                    else {
                        return;
                    };
                    files.clear();
                    selected_indices.clear();
                    *total_file_count = payload.file_count;
                    for (i, f) in payload.files.into_iter().enumerate() {
                        let idx = i + 1;
                        let name = if f.path.is_empty() { f.name } else { f.path };
                        files.push((idx, name, f.length.max(0) as u64));
                        selected_indices.insert(idx);
                    }
                    if *total_file_count < files.len() {
                        *total_file_count = files.len();
                    }
                    *preview_disabled = false;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn enqueue_raw_uris(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let parsed = split_task_links_with_renames(trimmed);
        if parsed.is_empty() {
            return false;
        }
        let mirror_ph = self.core.i18n().t("task.mirror-placeholder");
        let mut applied_adv = false;
        for entry in parsed {
            if let Some(curl) = entry.curl {
                if let Some(ua) = curl.headers.user_agent {
                    self.ua_input
                        .update(cx, |s, cx| s.set_value(ua, window, cx));
                    applied_adv = true;
                }
                if let Some(rf) = curl.headers.referer {
                    self.referer_input
                        .update(cx, |s, cx| s.set_value(rf, window, cx));
                    applied_adv = true;
                }
                if let Some(ck) = curl.headers.cookie {
                    self.cookie_input
                        .update(cx, |s, cx| s.set_value(ck, window, cx));
                    applied_adv = true;
                }
                if let Some(auth) = curl.headers.authorization {
                    self.auth_input
                        .update(cx, |s, cx| s.set_value(auth, window, cx));
                    applied_adv = true;
                }
                if let Some(proxy) = curl.proxy {
                    self.proxy_input
                        .update(cx, |s, cx| s.set_value(proxy, window, cx));
                    applied_adv = true;
                }
            }

            let uri = entry.uri.trim().to_string();
            if uri.is_empty() {
                continue;
            }
            let id = self.alloc_item_id();
            let label = entry
                .out
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| truncate_uri_label(&uri));
            if uri.to_ascii_lowercase().starts_with("magnet:") {
                self.queued_items.push(QueuedBatchItem {
                    id,
                    expanded: true,
                    error: None,
                    kind: QueuedItemKind::Magnet {
                        uri,
                        label,
                        resolving: false,
                        files: Vec::new(),
                        total_file_count: 0,
                        selected_indices: BTreeSet::new(),
                    },
                });
            } else {
                let ph = mirror_ph.clone();
                let mirror_input = cx.new(|cx| InputState::new(window, cx).placeholder(ph));
                cx.subscribe(&mirror_input, |_, _, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        cx.notify();
                    }
                })
                .detach();
                self.queued_items.push(QueuedBatchItem {
                    id,
                    expanded: true,
                    error: None,
                    kind: QueuedItemKind::Uri {
                        uri,
                        label,
                        out: entry.out,
                        mirrors: Vec::new(),
                        mirror_input,
                        force_ytdlp: false,
                    },
                });
            }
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

        cx.notify();
        true
    }

    fn add_mirror_for_item(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(item) = self.queued_items.iter_mut().find(|it| it.id == item_id) else {
            return;
        };
        let QueuedItemKind::Uri {
            uri,
            mirrors,
            mirror_input,
            ..
        } = &mut item.kind
        else {
            return;
        };
        let candidate = mirror_input.read(cx).value().trim().to_string();
        if !is_mirror_url(&candidate) {
            return;
        }
        let dup = uri.eq_ignore_ascii_case(&candidate)
            || mirrors.iter().any(|m| m.eq_ignore_ascii_case(&candidate));
        if !dup {
            mirrors.push(candidate);
        }
        mirror_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    fn remove_mirror_for_item(&mut self, item_id: u64, mirror_idx: usize, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(item) = self.queued_items.iter_mut().find(|it| it.id == item_id) {
            if let QueuedItemKind::Uri { mirrors, .. } = &mut item.kind {
                if mirror_idx < mirrors.len() {
                    mirrors.remove(mirror_idx);
                    cx.notify();
                }
            }
        }
    }

    fn resolve_magnet_item(&mut self, item_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = self.queued_items.iter_mut().find(|it| it.id == item_id) else {
            return;
        };
        let QueuedItemKind::Magnet { uri, resolving, .. } = &mut item.kind else {
            return;
        };
        if *resolving {
            return;
        }
        *resolving = true;
        item.error = None;
        let magnet = uri.clone();
        let resolve_opts = self.build_shared_options(cx);
        let opts_val = (!resolve_opts.is_empty()).then_some(Value::Object(resolve_opts));
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.resolve_magnet(&magnet, opts_val).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                if let Some(it) = v.queued_items.iter_mut().find(|it| it.id == item_id) {
                    if let QueuedItemKind::Magnet {
                        resolving,
                        files,
                        total_file_count,
                        selected_indices,
                        label,
                        ..
                    } = &mut it.kind
                    {
                        *resolving = false;
                        match res {
                            Ok(Ok(val)) => {
                                if let Some(name) = val
                                    .get("name")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.trim().is_empty())
                                {
                                    *label = name.to_string();
                                }
                                files.clear();
                                selected_indices.clear();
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
                                            files.push((idx as usize, name.to_string(), len));
                                            selected_indices.insert(idx as usize);
                                        }
                                    }
                                }
                                *total_file_count = val
                                    .get("fileCount")
                                    .and_then(Value::as_u64)
                                    .map(|n| n as usize)
                                    .unwrap_or(files.len())
                                    .max(files.len());
                            }
                            Ok(Err(e)) => it.error = Some(e),
                            Err(_) => {}
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn build_shared_options(&self, cx: &App) -> Map<String, Value> {
        let mut opts = Map::new();
        for (key, value) in [
            ("dir", self.dir_input.read(cx).value()),
            ("split", self.split_input.read(cx).value()),
            ("all-proxy", self.proxy_input.read(cx).value()),
        ] {
            if !value.trim().is_empty() {
                opts.insert(key.into(), Value::String(value.trim().into()));
            }
        }
        for (key, field) in [
            ("user-agent", &self.ua_input),
            ("referer", &self.referer_input),
        ] {
            let value = header_value(&field.read(cx).value());
            if !value.is_empty() {
                opts.insert(key.into(), Value::String(value));
            }
        }
        let mut headers = Vec::new();
        for (key, field) in [
            ("Cookie", &self.cookie_input),
            ("Authorization", &self.auth_input),
        ] {
            let value = header_value(&field.read(cx).value());
            if !value.is_empty() {
                headers.push(Value::String(format!("{key}: {value}")));
            }
        }
        if !headers.is_empty() {
            opts.insert("header".into(), Value::Array(headers));
        }
        opts
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let dir = self.dir_input.read(cx).value().trim().to_string();
        let form_out = self.out_input.read(cx).value().trim().to_string();

        match self.tab {
            AddTaskTab::Mirrors => {
                let raw = self.mirrors_input.read(cx).value().to_string();
                let parsed = parse_mirror_list(&raw);
                if parsed.uris.is_empty() || !parsed.rejected.is_empty() {
                    Tone::Error.show(self.core.i18n().t("task.new-task-uris-required"), cx);
                    cx.notify();
                    return;
                }
                let opts = self.build_shared_options(cx);
                let out = (!form_out.is_empty()).then_some(form_out);
                self.busy = true;

                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
                    core.add_mirror_uri(parsed.uris, out, Some(Value::Object(opts)))
                        .await
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = rx.await;
                    let _ = this.update_in(cx, |v, window, cx| {
                        v.busy = false;
                        match res {
                            Ok(Ok(_)) => {
                                Tone::Success.show(
                                    v.core
                                        .i18n()
                                        .t_args("task.batch-all-success", &[("count", "1")]),
                                    cx,
                                );
                                v.mirrors_input
                                    .update(cx, |s, cx| s.set_value("", window, cx));
                                let has_links = !v.queued_items.is_empty()
                                    || !v.urls_input.read(cx).value().trim().is_empty();
                                if has_links {
                                    v.tab = AddTaskTab::Links;
                                    cx.notify();
                                } else {
                                    (v.on_done)(v.jump_to_downloading, window, cx);
                                }
                            }
                            Ok(Err(e)) => {
                                Tone::Error.show(e, cx);
                                cx.notify();
                            }
                            Err(_) => {}
                        }
                    });
                })
                .detach();
            }
            AddTaskTab::Links => {
                let _ = self.commit_uri_draft(window, cx);
                if self.queued_items.is_empty() {
                    Tone::Error.show(self.core.i18n().t("task.new-task-uris-required"), cx);
                    cx.notify();
                    return;
                }

                let uri_count = self
                    .queued_items
                    .iter()
                    .filter(|it| {
                        matches!(
                            it.kind,
                            QueuedItemKind::Uri { .. } | QueuedItemKind::Magnet { .. }
                        )
                    })
                    .count();
                let torrent_count = self
                    .queued_items
                    .iter()
                    .filter(|it| {
                        matches!(
                            it.kind,
                            QueuedItemKind::File {
                                file_kind: FileBatchKind::Torrent,
                                ..
                            }
                        )
                    })
                    .count();
                let form_outs = build_outs(uri_count, &form_out);
                let empty_selection_msg = self.core.i18n().t("task.select-at-least-one");

                let mut jobs = Vec::new();
                let mut pre_failed: Vec<(u64, String)> = Vec::new();
                let mut uri_idx = 0usize;

                for item in &mut self.queued_items {
                    item.error = None;
                    match &item.kind {
                        QueuedItemKind::Uri {
                            uri,
                            out,
                            mirrors,
                            force_ytdlp,
                            ..
                        } => {
                            let mut uris = Vec::with_capacity(1 + mirrors.len());
                            uris.push(uri.clone());
                            uris.extend(mirrors.iter().cloned());
                            let resolved_out = out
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
                                out: resolved_out,
                                select_file: None,
                                force_ytdlp: *force_ytdlp,
                            });
                        }
                        QueuedItemKind::Magnet {
                            uri,
                            files,
                            selected_indices,
                            ..
                        } => {
                            let resolved_out = form_outs
                                .get(uri_idx)
                                .filter(|s| !s.trim().is_empty())
                                .cloned();
                            uri_idx += 1;
                            if !files.is_empty() && selected_indices.is_empty() {
                                pre_failed.push((item.id, empty_selection_msg.clone()));
                                continue;
                            }
                            jobs.push(SubmitJob::Uri {
                                id: item.id,
                                uris: vec![uri.clone()],
                                out: resolved_out,
                                select_file: format_select_file(selected_indices, files.len()),
                                force_ytdlp: false,
                            });
                        }
                        QueuedItemKind::File {
                            path,
                            file_kind,
                            files,
                            selected_indices,
                            ..
                        } => {
                            if *file_kind == FileBatchKind::Torrent
                                && !files.is_empty()
                                && selected_indices.is_empty()
                            {
                                pre_failed.push((item.id, empty_selection_msg.clone()));
                                continue;
                            }
                            let out = (*file_kind == FileBatchKind::Torrent
                                && torrent_count == 1
                                && !form_out.is_empty())
                            .then(|| form_out.clone());
                            jobs.push(SubmitJob::File {
                                id: item.id,
                                path: path.clone(),
                                file_kind: *file_kind,
                                out,
                                select_file: format_select_file(selected_indices, files.len()),
                            });
                        }
                    }
                }

                let shared_opts = self.build_shared_options(cx);
                let total = self.queued_items.len();
                self.busy = true;

                cx.notify();

                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() && !jobs.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
                    let mut succeeded_ids = Vec::new();
                    let mut failed: Vec<(u64, String)> = pre_failed;
                    for job in jobs {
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
                                if uris.len() > 1 && !force_ytdlp {
                                    match core
                                        .add_mirror_uri(uris, out, Some(Value::Object(opts)))
                                        .await
                                    {
                                        Ok(_) => succeeded_ids.push(id),
                                        Err(e) => failed.push((id, e)),
                                    }
                                } else {
                                    let outs = out.map(|o| vec![o]);
                                    match core.add_uri(uris, outs, Some(Value::Object(opts))).await
                                    {
                                        Ok(_) => succeeded_ids.push(id),
                                        Err(e) => failed.push((id, e)),
                                    }
                                }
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
                                let res = match file_kind {
                                    FileBatchKind::Torrent => {
                                        core.add_torrent_files(
                                            vec![path],
                                            Some(Value::Object(opts)),
                                        )
                                        .await
                                    }
                                    FileBatchKind::Nzb => {
                                        core.add_nzb_files(vec![path], Some(Value::Object(opts)))
                                            .await
                                    }
                                    FileBatchKind::Metalink => {
                                        core.add_metalink_files(
                                            vec![path],
                                            Some(Value::Object(opts)),
                                        )
                                        .await
                                    }
                                };
                                match res {
                                    Ok(results) => {
                                        if let Some(first) = results.first() {
                                            if first.gid.is_some() {
                                                succeeded_ids.push(id);
                                            } else {
                                                failed.push((
                                                    id,
                                                    first.error.clone().unwrap_or_default(),
                                                ));
                                            }
                                        } else {
                                            succeeded_ids.push(id);
                                        }
                                    }
                                    Err(e) => failed.push((id, e)),
                                }
                            }
                        }
                    }
                    (succeeded_ids, failed)
                });

                cx.spawn_in(window, async move |this, cx| {
                    let res = rx.await;
                    let _ = this.update_in(cx, |v, window, cx| {
                        v.busy = false;
                        if let Ok((succeeded_ids, failed)) = res {
                            if failed.is_empty() {
                                Tone::Success.show(
                                    v.core.i18n().t_args(
                                        "task.batch-all-success",
                                        &[("count", &succeeded_ids.len().to_string())],
                                    ),
                                    cx,
                                );
                                let has_mirrors =
                                    !v.mirrors_input.read(cx).value().trim().is_empty();
                                if has_mirrors {
                                    v.queued_items.clear();
                                    v.tab = AddTaskTab::Mirrors;
                                    cx.notify();
                                } else {
                                    (v.on_done)(v.jump_to_downloading, window, cx);
                                }
                            } else {
                                let ok_count = succeeded_ids.len();
                                let ok_set: BTreeSet<u64> = succeeded_ids.into_iter().collect();
                                v.queued_items.retain(|it| !ok_set.contains(&it.id));
                                for (id, err) in &failed {
                                    if let Some(it) =
                                        v.queued_items.iter_mut().find(|it| it.id == *id)
                                    {
                                        it.error = Some(if err.is_empty() {
                                            v.core.i18n().t("task.batch-all-failed")
                                        } else {
                                            err.clone()
                                        });
                                        it.expanded = true;
                                    }
                                }
                                let t = v.core.i18n();
                                if ok_count == 0 {
                                    Tone::Error.show(t.t("task.batch-all-failed"), cx);
                                } else {
                                    Tone::Warning.show(
                                        t.t_args(
                                            "task.batch-partial-success",
                                            &[
                                                ("ok", &ok_count.to_string()),
                                                ("total", &total.to_string()),
                                            ],
                                        ),
                                        cx,
                                    );
                                }
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
    }
}

impl Render for AddTaskView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();

        let raw_urls = self.urls_input.read(cx).value().to_string();
        let draft_links = split_task_links_with_renames(&raw_urls);
        let draft_count = draft_links.len();
        let show_torrent_warning = self.queued_items.iter().any(|it| {
            matches!(
                it.kind,
                QueuedItemKind::Magnet { .. }
                    | QueuedItemKind::File {
                        file_kind: FileBatchKind::Torrent,
                        ..
                    }
            )
        }) || draft_links
            .iter()
            .any(|l| l.uri.to_ascii_lowercase().starts_with("magnet:"));

        let raw_mirrors = self.mirrors_input.read(cx).value().to_string();
        let mirror_list = parse_mirror_list(&raw_mirrors);

        let (can_submit, submit_count) = match self.tab {
            AddTaskTab::Links => {
                let count = self.queued_items.len() + draft_count;
                (count > 0, count)
            }
            AddTaskTab::Mirrors => {
                let valid = !mirror_list.uris.is_empty() && mirror_list.rejected.is_empty();
                let count = usize::from(!mirror_list.uris.is_empty());
                (valid, count)
            }
        };

        let active_tab_idx = if self.tab == AddTaskTab::Links { 0 } else { 1 };
        let tab_bar = h_flex()
            .h(px(34.))
            .p(px(3.))
            .rounded(px(8.))
            .bg(palette.surface_2)
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .h_full()
                    .child(
                        segmented_pill_overlay(
                            "add-tab-pill",
                            active_tab_idx,
                            2,
                            rtl,
                            palette.bg,
                            px(6.),
                            window,
                            cx,
                        )
                        .shadow_xs(),
                    )
                    .child(
                        h_flex()
                            .id("add-tab-links")
                            .relative()
                            .flex_1()
                            .h_full()
                            .rounded(px(6.))
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_medium()
                            .when(self.tab == AddTaskTab::Links, |el| {
                                el.text_color(palette.text_1)
                            })
                            .when(self.tab != AddTaskTab::Links, |el| {
                                el.text_color(palette.text_2)
                                    .hover(|s| s.text_color(palette.text_1))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if !this.busy {
                                    this.tab = AddTaskTab::Links;
                                    this.urls_input.focus_handle(cx).focus(window, cx);
                                    cx.notify();
                                }
                            }))
                            .child(t.t("task.add-tab-links"))
                            .test_support(),
                    )
                    .child(
                        h_flex()
                            .id("add-tab-mirrors")
                            .relative()
                            .flex_1()
                            .h_full()
                            .rounded(px(6.))
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_medium()
                            .when(self.tab == AddTaskTab::Mirrors, |el| {
                                el.text_color(palette.text_1)
                            })
                            .when(self.tab != AddTaskTab::Mirrors, |el| {
                                el.text_color(palette.text_2)
                                    .hover(|s| s.text_color(palette.text_1))
                            })
                            .on_click(cx.listener(|this, _, window, cx| {
                                if !this.busy {
                                    this.tab = AddTaskTab::Mirrors;
                                    this.mirrors_input.focus_handle(cx).focus(window, cx);
                                    cx.notify();
                                }
                            }))
                            .child(t.t("task.add-tab-mirrors"))
                            .test_support(),
                    ),
            );
        let adv_sample = inline_presence("add-task-adv", self.show_advanced, 150, 110, window, cx);

        let mut dir_chips = h_flex().gap(px(4.)).flex_wrap();
        for d in self.dir_history.iter().take(4) {
            let d_str = d.clone();
            dir_chips = dir_chips.child(
                div()
                    .id(SharedString::from(format!("dir-hist-{d}")))
                    .px(px(7.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .bg(palette.surface_2)
                    .hover(|s| s.text_color(palette.text_1))
                    .text_size(px(11.))
                    .text_color(palette.text_2)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dir_input
                            .update(cx, |s, cx| s.set_value(d_str.clone(), window, cx));
                    }))
                    .child(d.clone()),
            );
        }

        let mut queued_list = v_flex().id("add-queued-list").gap(px(6.));
        for (idx, item) in self.queued_items.iter().enumerate() {
            let item_id = item.id;
            let expanded = item.expanded;
            let error_msg = item.error.clone();
            let (icon, label, mirror_count) = match &item.kind {
                QueuedItemKind::Uri {
                    label,
                    mirrors,
                    force_ytdlp,
                    ..
                } => (
                    if *force_ytdlp {
                        IconName::Video
                    } else {
                        IconName::Link
                    },
                    label.clone(),
                    mirrors.len(),
                ),
                QueuedItemKind::Magnet { label, .. } => (IconName::Magnet, label.clone(), 0),
                QueuedItemKind::File { label, .. } => (IconName::FileText, label.clone(), 0),
            };

            let expanded_body = if expanded {
                match &item.kind {
                    QueuedItemKind::Uri {
                        uri,
                        mirrors,
                        mirror_input,
                        force_ytdlp,
                        ..
                    } => {
                        let is_http = {
                            let low = uri.to_ascii_lowercase();
                            low.starts_with("http://") || low.starts_with("https://")
                        };
                        let can_add_mirror = is_mirror_url(mirror_input.read(cx).value().as_str());
                        let mut mirror_rows = v_flex().gap(px(4.));
                        for (m_idx, m_url) in mirrors.iter().enumerate() {
                            mirror_rows = mirror_rows.child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(11.))
                                            .text_color(palette.text_1)
                                            .truncate()
                                            .child(m_url.clone()),
                                    )
                                    .child(
                                        h_flex()
                                            .id(SharedString::from(format!(
                                                "add-rm-mirror-{item_id}-{m_idx}"
                                            )))
                                            .w(px(20.))
                                            .h(px(20.))
                                            .rounded(px(4.))
                                            .items_center()
                                            .justify_center()
                                            .flex_shrink_0()
                                            .cursor_pointer()
                                            .text_color(palette.text_3)
                                            .hover(|s| {
                                                s.bg(palette.surface_2).text_color(palette.danger)
                                            })
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.remove_mirror_for_item(item_id, m_idx, cx);
                                            }))
                                            .child(Icon::new(IconName::X).size(px(11.))),
                                    ),
                            );
                        }
                        let mut body = v_flex()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .bg(palette.bg)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_2)
                                    .truncate()
                                    .child(uri.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_3)
                                    .child(t.t("task.batch-uri-body")),
                            )
                            .child(
                                v_flex()
                                    .p(px(8.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border)
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .text_color(palette.text_3)
                                            .child(t.t("task.mirror-hint")),
                                    )
                                    .when(!mirrors.is_empty(), |col| col.child(mirror_rows))
                                    .child(
                                        h_flex()
                                            .gap(px(6.))
                                            .items_center()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .on_action(cx.listener(
                                                        move |this, ev: &InputEnter, window, cx| {
                                                            if !ev.secondary && !ev.shift && !input_is_composing(window, cx) {
                                                                cx.stop_propagation();
                                                                this.add_mirror_for_item(
                                                                    item_id, window, cx,
                                                                );
                                                            }
                                                        },
                                                    ))
                                                    .child(control_input(mirror_input, palette).font_family(crate::ui::theme::font_family_for_pref("mono")).text_size(px(12.)).disabled(self.busy)),
                                            )
                                            .child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "add-mirror-btn-{item_id}"
                                                    )))
                                                    .h(px(28.))
                                                    .px(px(9.))
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(palette.border_strong)
                                                    .items_center()
                                                    .gap(px(4.))
                                                    .flex_shrink_0()
                                                    .text_size(px(11.))
                                                    .text_color(palette.text_1)
                                                    .when(!can_add_mirror || self.busy, |el| {
                                                        el.opacity(0.45)
                                                    })
                                                    .when(can_add_mirror && !self.busy, |el| {
                                                        el.cursor_pointer()
                                                            .hover(|s| s.bg(palette.surface_2))
                                                    })
                                                    .on_click(cx.listener(
                                                        move |this, _, window, cx| {
                                                            this.add_mirror_for_item(
                                                                item_id, window, cx,
                                                            );
                                                        },
                                                    ))
                                                    .child(Icon::new(IconName::Plus).size(px(11.)))
                                                    .child(t.t("task.mirror-add")),
                                            ),
                                    ),
                            );
                        if is_http {
                            body =
                                body.child(
                                    h_flex()
                                        .p(px(8.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(palette.border)
                                        .justify_between()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .gap(px(2.))
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .font_medium()
                                                        .text_color(palette.text_1)
                                                        .child(t.t("task.media-force-ytdlp")),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(10.5))
                                                        .text_color(palette.text_3)
                                                        .child(t.t("task.media-force-ytdlp-tips")),
                                                ),
                                        )
                                        .child(
                                            Switch::new(SharedString::from(format!(
                                                "add-ytdlp-{item_id}"
                                            )))
                                            .checked(*force_ytdlp)
                                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                                if let Some(it) = this
                                                    .queued_items
                                                    .iter_mut()
                                                    .find(|it| it.id == item_id)
                                                {
                                                    if let QueuedItemKind::Uri {
                                                        force_ytdlp, ..
                                                    } = &mut it.kind
                                                    {
                                                        *force_ytdlp = *v;
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                        ),
                                );
                        }
                        Some(body)
                    }
                    QueuedItemKind::Magnet {
                        uri,
                        resolving,
                        files,
                        total_file_count,
                        selected_indices,
                        ..
                    } => {
                        let mut body = v_flex()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .bg(palette.bg)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_2)
                                    .truncate()
                                    .child(uri.clone()),
                            );
                        if files.is_empty() {
                            body = body.child(
                                h_flex()
                                    .id(SharedString::from(format!("add-resolve-magnet-{item_id}")))
                                    .h(px(26.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .bg(palette.primary_soft)
                                    .items_center()
                                    .justify_center()
                                    .w(px(180.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(palette.primary)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.resolve_magnet_item(item_id, window, cx);
                                    }))
                                    .child(if *resolving {
                                        t.t("task.loading-resolve-magnet")
                                    } else {
                                        t.t("task.torrent-preview-anyway")
                                    }),
                            );
                        } else {
                            let total_files = (*total_file_count).max(files.len());
                            let sel_count = selected_indices.len();
                            let shown_count = files.len().min(MAX_PREVIEW_FILES_SHOWN);
                            let mut list = v_flex()
                                .id(SharedString::from(format!("add-magnet-files-{item_id}")))
                                .gap(px(4.))
                                .max_h(px(130.))
                                .overflow_y_scroll();
                            for (f_idx, name, len) in files.iter().take(MAX_PREVIEW_FILES_SHOWN) {
                                let file_idx = *f_idx;
                                let checked = selected_indices.contains(&file_idx);
                                list = list.child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .gap(px(8.))
                                        .text_size(px(11.))
                                        .text_color(palette.text_2)
                                        .child(
                                            Checkbox::new(SharedString::from(format!(
                                                "add-mfile-{item_id}-{file_idx}"
                                            )))
                                            .checked(checked)
                                            .label(name.clone())
                                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                                if let Some(it) = this
                                                    .queued_items
                                                    .iter_mut()
                                                    .find(|it| it.id == item_id)
                                                {
                                                    if let QueuedItemKind::Magnet {
                                                        selected_indices,
                                                        ..
                                                    } = &mut it.kind
                                                    {
                                                        if *v {
                                                            selected_indices.insert(file_idx);
                                                        } else {
                                                            selected_indices.remove(&file_idx);
                                                        }
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(palette.text_3)
                                                .child(bytes_to_size(*len)),
                                        ),
                                );
                            }
                            if total_files > shown_count {
                                list = list.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(palette.text_3)
                                        .child(format!("{shown_count} / {total_files}")),
                                );
                            }
                            body = body
                                .child(div().text_size(px(11.)).text_color(palette.text_3).child(
                                    t.t_args(
                                        "task.torrent-preview-selected-count",
                                        &[
                                            ("count", &sel_count.to_string()),
                                            ("total", &total_files.to_string()),
                                        ],
                                    ),
                                ))
                                .child(list);
                        }
                        Some(body)
                    }
                    QueuedItemKind::File {
                        path,
                        file_kind,
                        files,
                        total_file_count,
                        selected_indices,
                        preview_disabled,
                        ..
                    } => {
                        let mut body = v_flex()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .bg(palette.bg)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_2)
                                    .truncate()
                                    .child(path.clone()),
                            );
                        if *file_kind == FileBatchKind::Torrent && *preview_disabled {
                            body = body.child(
                                h_flex()
                                    .id(SharedString::from(format!(
                                        "add-preview-torrent-{item_id}"
                                    )))
                                    .h(px(26.))
                                    .px(px(10.))
                                    .rounded(px(6.))
                                    .bg(palette.primary_soft)
                                    .items_center()
                                    .justify_center()
                                    .w(px(160.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .font_medium()
                                    .text_color(palette.primary)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.force_preview_torrent(item_id, cx);
                                    }))
                                    .child(t.t("task.torrent-preview-anyway")),
                            );
                        } else if !files.is_empty() {
                            let total_files = (*total_file_count).max(files.len());
                            let sel_count = selected_indices.len();
                            let shown_count = files.len().min(MAX_PREVIEW_FILES_SHOWN);
                            let mut list = v_flex()
                                .id(SharedString::from(format!("add-torrent-files-{item_id}")))
                                .gap(px(4.))
                                .max_h(px(130.))
                                .overflow_y_scroll();
                            for (f_idx, name, len) in files.iter().take(MAX_PREVIEW_FILES_SHOWN) {
                                let file_idx = *f_idx;
                                let checked = selected_indices.contains(&file_idx);
                                list = list.child(
                                    h_flex()
                                        .justify_between()
                                        .items_center()
                                        .gap(px(8.))
                                        .text_size(px(11.))
                                        .text_color(palette.text_2)
                                        .child(
                                            Checkbox::new(SharedString::from(format!(
                                                "add-tfile-{item_id}-{file_idx}"
                                            )))
                                            .checked(checked)
                                            .label(name.clone())
                                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                                if let Some(it) = this
                                                    .queued_items
                                                    .iter_mut()
                                                    .find(|it| it.id == item_id)
                                                {
                                                    if let QueuedItemKind::File {
                                                        selected_indices,
                                                        ..
                                                    } = &mut it.kind
                                                    {
                                                        if *v {
                                                            selected_indices.insert(file_idx);
                                                        } else {
                                                            selected_indices.remove(&file_idx);
                                                        }
                                                        cx.notify();
                                                    }
                                                }
                                            })),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_color(palette.text_3)
                                                .child(bytes_to_size(*len)),
                                        ),
                                );
                            }
                            if total_files > shown_count {
                                list = list.child(
                                    div()
                                        .text_size(px(10.5))
                                        .text_color(palette.text_3)
                                        .child(format!("{shown_count} / {total_files}")),
                                );
                            }
                            body = body
                                .child(div().text_size(px(11.)).text_color(palette.text_3).child(
                                    t.t_args(
                                        "task.torrent-preview-selected-count",
                                        &[
                                            ("count", &sel_count.to_string()),
                                            ("total", &total_files.to_string()),
                                        ],
                                    ),
                                ))
                                .child(list);
                        }
                        Some(body)
                    }
                }
            } else {
                None
            };

            queued_list = queued_list.child(
                v_flex()
                    .id(SharedString::from(format!("add-queued-item-{idx}")))
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(if error_msg.is_some() {
                        palette.danger
                    } else {
                        palette.border
                    })
                    .child(
                        h_flex()
                            .px(px(10.))
                            .py(px(7.))
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("add-toggle-item-{idx}")))
                                    .flex_1()
                                    .min_w_0()
                                    .items_center()
                                    .gap(px(7.))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(it) =
                                            this.queued_items.iter_mut().find(|it| it.id == item_id)
                                        {
                                            it.expanded = !it.expanded;
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        Icon::new(if expanded {
                                            IconName::ChevronDown
                                        } else {
                                            IconName::ChevronRight
                                        })
                                        .size(px(12.))
                                        .text_color(palette.text_3)
                                        .flex_shrink_0(),
                                    )
                                    .child(
                                        Icon::new(icon)
                                            .size(px(13.))
                                            .text_color(palette.primary)
                                            .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.text_1)
                                            .truncate()
                                            .child(label),
                                    )
                                    .when(mirror_count > 0, |row| {
                                        row.child(
                                            div()
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded_full()
                                                .bg(palette.surface_2)
                                                .text_size(px(10.))
                                                .text_color(palette.text_2)
                                                .flex_shrink_0()
                                                .child(t.t_args(
                                                    "task.mirror-sources",
                                                    &[("count", &(mirror_count + 1).to_string())],
                                                )),
                                        )
                                    })
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id(SharedString::from(format!("add-rm-item-{idx}")))
                                    .w(px(22.))
                                    .h(px(22.))
                                    .rounded(px(4.))
                                    .items_center()
                                    .justify_center()
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .text_color(palette.text_3)
                                    .hover(|s| s.bg(palette.surface_2).text_color(palette.danger))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if !this.busy {
                                            this.queued_items.retain(|it| it.id != item_id);
                                            this.urls_input.focus_handle(cx).focus(window, cx);
                                            cx.notify();
                                        }
                                    }))
                                    .child(Icon::new(IconName::X).size(px(12.)))
                                    .test_support(),
                            ),
                    )
                    .when_some(expanded_body, |card, body| {
                        card.child(div().px(px(10.)).pb(px(10.)).child(body))
                    })
                    .when_some(error_msg, |card, err| {
                        card.child(
                            div()
                                .px(px(10.))
                                .pb(px(8.))
                                .text_size(px(11.))
                                .text_color(palette.danger)
                                .child(err),
                        )
                    })
                    .test_support(),
            );
        }

        let weak_for_paste = cx.weak_entity();
        let tab_body = match self.tab {
            AddTaskTab::Links => v_flex()
                .gap(px(10.))
                .child(
                    div()
                        .id("add-task-urls")
                        .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                            if !ev.shift && !this.urls_input.read(cx).is_composing() {
                                if ev.secondary {
                                    this.submit(window, cx);
                                } else {
                                    this.commit_uri_draft(window, cx);
                                }
                            }
                        }))
                        .child(
                            control_textarea(&self.urls_input, palette)
                                .disabled(self.busy)
                                .on_paste(move |clipboard, window, cx| {
                                    if clipboard.text().is_some_and(|text| !text.trim().is_empty())
                                    {
                                        let view = weak_for_paste.clone();
                                        window.defer(cx, move |window, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.commit_uri_draft(window, cx)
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
                        .h(px(38.))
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
                            h_flex()
                                .id("add-pick-files")
                                .h(px(22.))
                                .px(px(8.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(palette.border_strong)
                                .bg(palette.bg)
                                .hover(|s| s.bg(palette.surface_2))
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(11.))
                                .text_color(palette.text_1)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_file_picker(window, cx);
                                }))
                                .child(t.t("app.browse"))
                                .test_support(),
                        ),
                )
                .when(show_torrent_warning, |col| {
                    col.child(
                        h_flex()
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.warning.opacity(0.35))
                            .bg(palette.warning.opacity(0.1))
                            .items_start()
                            .gap(px(8.))
                            .child(
                                Icon::new(IconName::CircleAlert)
                                    .size(px(14.))
                                    .text_color(palette.warning)
                                    .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_size(px(11.))
                                    .text_color(palette.warning)
                                    .child(t.t("task.torrent-network-interference-warning")),
                            ),
                    )
                })
                .child(if self.queued_items.is_empty() {
                    h_flex()
                        .id("add-queue-empty")
                        .min_h(px(96.))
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
                    queued_list.test_support().into_any_element()
                }),
            AddTaskTab::Mirrors => {
                v_flex()
                    .gap(px(8.))
                    .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                        if ev.secondary && !ev.shift && !this.mirrors_input.read(cx).is_composing()
                        {
                            this.submit(window, cx);
                        }
                    }))
                    .child(
                        control_textarea(&self.mirrors_input, palette)
                            .font_family(crate::ui::theme::font_family_for_pref("mono"))
                            .disabled(self.busy),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.text_3)
                            .child(t.t("task.mirror-list-hint")),
                    )
                    .when(!mirror_list.rejected.is_empty(), |col| {
                        col.child(div().text_size(px(11.5)).text_color(palette.danger).child(
                            format!(
                                "{} {}",
                                t.t("task.mirror-list-rejected"),
                                mirror_list.rejected[0]
                            ),
                        ))
                    })
                    .when(
                        mirror_list.rejected.is_empty() && mirror_list.uris.len() > 1,
                        |col| {
                            col.child(div().text_size(px(11.5)).text_color(palette.text_2).child(
                                t.t_args(
                                    "task.mirror-sources",
                                    &[("count", &mirror_list.uris.len().to_string())],
                                ),
                            ))
                        },
                    )
            }
        };

        let submit_label = if self.busy {
            t.t("task.loading-add-task")
        } else {
            t.t_args("task.batch-submit", &[("count", &submit_count.to_string())])
        };

        v_flex()
            .id("add-task-dialog")
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                let list: Vec<String> = paths
                    .paths()
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                this.set_local_files(list, cx);
            }))
            .w(px(640.))
            .max_h(px(680.))
            .rounded(px(8.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(18.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .w(px(26.))
                                    .h(px(26.))
                                    .rounded(px(6.))
                                    .bg(palette.surface_2)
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
                                    .text_size(px(14.))
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("task.batch-add-title")),
                            ),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                h_flex()
                                    .id("add-open-create-torrent")
                                    .h(px(26.))
                                    .px(px(9.))
                                    .rounded(px(6.))
                                    .bg(palette.surface_2)
                                    .hover(|s| s.text_color(palette.text_1))
                                    .items_center()
                                    .gap(px(5.))
                                    .cursor_pointer()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_2)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !this.busy {
                                            (this.on_create_torrent)(window, cx);
                                        }
                                    }))
                                    .child(Icon::new(IconName::FilePlus).size(px(13.)))
                                    .child(t.t("task.create-torrent"))
                                    .test_support(),
                            )
                            .child(
                                h_flex()
                                    .id("add-close")
                                    .w(px(26.))
                                    .h(px(26.))
                                    .rounded(px(6.))
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(palette.text_3)
                                    .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !this.busy {
                                            (this.on_cancel)(window, cx);
                                        }
                                    }))
                                    .child(Icon::new(IconName::X).size(px(14.))),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .id("add-task-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .px(px(18.))
                    .py(px(14.))
                    .gap(px(12.))
                    .child(tab_bar)
                    .child(mo_enter(
                        v_flex().child(tab_body),
                        SharedString::from(format!("add-tab-body-{:?}", self.tab)),
                        EnterPreset::TabEnter,
                        cx,
                    ))
                    .child(
                        v_flex()
                            .pt(px(12.))
                            .border_t_1()
                            .border_color(palette.border)
                            .gap(px(10.))
                            .child(
                                v_flex()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_2)
                                            .child(t.t("task.task-out")),
                                    )
                                    .child(control_input(&self.out_input, palette).disabled(self.busy)),
                            )
                            .child(
                                h_flex()
                                    .gap(px(10.))
                                    .items_end()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_2)
                                                    .child(t.t("task.task-dir")),
                                            )
                                            .child(
                                                h_flex()
                                                    .items_center()
                                                    .gap(px(8.))
                                                    .child(
                                                        div()
                                                            .flex_1()
                                                            .child(control_input(&self.dir_input, palette).readonly(true)),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .id("add-browse-dir")
                                                            .h(px(32.))
                                                            .px(px(12.))
                                                            .rounded(px(6.))
                                                            .border_1()
                                                            .border_color(palette.border_strong)
                                                            .items_center()
                                                            .gap(px(5.))
                                                            .cursor_pointer()
                                                            .text_size(px(12.))
                                                            .text_color(palette.text_1)
                                                            .hover(|s| s.bg(palette.surface_2))
                                                            .on_click(cx.listener(
                                                                |_this, _, window, cx| {
                                                                    let rx = prompt_directory(cx);
                                                                    cx.spawn_in(
                                                                        window,
                                                                        async move |this, cx| {
                                                                            if let Ok(Ok(Some(
                                                                                mut paths,
                                                                            ))) = rx.await
                                                                            {
                                                                                if let Some(path) =
                                                                                    paths.pop()
                                                                                {
                                                                                    let s = path
                                                                                        .to_string_lossy()
                                                                                        .into_owned();
                                                                                    let _ = this
                                                                                        .update_in(
                                                                                            cx,
                                                                                            |v, window, cx| {
                                                                                                v.dir_input.update(
                                                                                                    cx,
                                                                                                    |i, cx| {
                                                                                                        i.set_value(
                                                                                                            s,
                                                                                                            window,
                                                                                                            cx,
                                                                                                        )
                                                                                                    },
                                                                                                );
                                                                                            },
                                                                                        );
                                                                                }
                                                                            }
                                                                        },
                                                                    )
                                                                    .detach();
                                                                },
                                                            ))
                                                            .child(
                                                                Icon::new(IconName::FolderOpen)
                                                                    .size(px(13.)),
                                                            )
                                                            .child(t.t("app.browse")),
                                                    ),
                                            ),
                                    )
                                    .child(
                                        v_flex()
                                            .w(px(92.))
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .text_color(palette.text_2)
                                                    .child(t.t("task.task-split")),
                                            )
                                            .child(control_input(&self.split_input, palette)),
                                    ),
                            )
                            .when(!self.dir_history.is_empty(), |col| col.child(dir_chips)),
                    )
                    .when(adv_sample.should_render(), |col| {
                        let p = adv_sample.progress.clamp(0.0, 1.0);
                        col.child(
                            v_flex()
                                .relative()
                                .top(px((1.0 - p) * -3.0))
                                .opacity(p)
                                .p(px(12.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(8.))
                                .child(control_textarea(&self.ua_input, palette))
                                .child(control_textarea(&self.auth_input, palette))
                                .child(control_textarea(&self.referer_input, palette))
                                .child(control_textarea(&self.cookie_input, palette))
                                .child(control_input(&self.proxy_input, palette))
                                .child(
                                    Checkbox::new("add-jump-dl")
                                        .checked(self.jump_to_downloading)
                                        .label(t.t("task.navigate-to-downloading"))
                                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                                            this.jump_to_downloading = *v;
                                            cx.notify();
                                        })),
                                ),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(18.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.surface_1)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .id("add-toggle-adv")
                            .h(px(28.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .items_center()
                            .gap(px(5.))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(if self.show_advanced {
                                palette.primary
                            } else {
                                palette.text_2
                            })
                            .hover(|s| s.bg(palette.surface_2))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.busy {
                                    this.show_advanced = !this.show_advanced;
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(IconName::SlidersHorizontal).size(px(13.)))
                            .child(t.t("task.show-advanced-options"))
                            .child(
                                Icon::new(if self.show_advanced {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .size(px(12.)),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap(px(8.))
                            .child(
                                h_flex()
                                    .id("add-cancel-btn")
                                    .h(px(30.))
                                    .px(px(12.))
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(palette.border_strong)
                                    .bg(palette.bg)
                                    .hover(|s| s.bg(palette.surface_2))
                                    .items_center()
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .text_color(palette.text_1)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if !this.busy {
                                            (this.on_cancel)(window, cx);
                                        }
                                    }))
                                    .child(t.t("app.cancel")),
                            )
                            .child(
                                h_flex()
                                    .id("add-submit-btn")
                                    .h(px(30.))
                                    .px(px(14.))
                                    .rounded(px(6.))
                                    .bg(palette.primary)
                                    .when(!can_submit || self.busy, |el| el.opacity(0.5))
                                    .when(can_submit && !self.busy, |el| {
                                        el.cursor_pointer().hover(|s| s.bg(palette.primary_hover))
                                    })
                                    .items_center()
                                    .gap(px(6.))
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if can_submit && !this.busy {
                                            this.submit(window, cx);
                                        }
                                    }))
                                    .child(if self.busy {
                                        spinning_icon(
                                            IconName::RefreshCw,
                                            px(13.5),
                                            gpui_kit::white(),
                                            "add-submit-spin",
                                            cx,
                                        )
                                    } else {
                                        Icon::new(IconName::Download)
                                            .size(px(13.5))
                                            .into_any_element()
                                    })
                                    .child(submit_label)
                                    .test_support(),
                            ),
                    ),
            )
            .test_support()
    }
}
