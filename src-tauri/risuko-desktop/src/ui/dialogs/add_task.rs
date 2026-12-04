use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Enter as InputEnter, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::curl::parse_curl_command;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::shell::os_services;
use crate::ui::motion::{inline_presence, mo_enter, segmented_pill_overlay, EnterPreset};
use crate::ui::theme::RisukoPalette;
use crate::ui::{run_on_core, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTaskTab {
    Links,
    Mirrors,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QueuedBatchItem {
    Uri {
        uri: String,
        label: String,
        out: Option<String>,
    },
    File {
        path: String,
        label: String,
    },
}

fn is_likely_task_link(s: &str) -> bool {
    let lower = s.trim().to_ascii_lowercase();
    [
        "http://",
        "https://",
        "ftp://",
        "sftp://",
        "magnet:",
        "ed2k://",
        "thunder://",
        "adc://",
        "adcs://",
        "dchub://",
        "nmdc://",
        "gnutella:",
        "g2:",
        "curl ",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix))
}

fn uri_display_label(uri: &str, out: Option<&str>) -> String {
    if let Some(name) = out.map(str::trim).filter(|s| !s.is_empty()) {
        return name.to_string();
    }
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        if let Ok(parsed) = risuko_http::Url::parse(uri) {
            if let Some((_, dn)) = parsed.query_pairs().find(|(k, _)| k == "dn") {
                if !dn.trim().is_empty() {
                    return dn.into_owned();
                }
            }
        }
    } else if lower.starts_with("ed2k://|file|") {
        if let Some(name) = uri.split('|').nth(2).filter(|s| !s.is_empty()) {
            return name.to_string();
        }
    } else if let Ok(parsed) = risuko_http::Url::parse(uri) {
        if let Some(seg) = parsed
            .path_segments()
            .and_then(|mut segs| segs.rfind(|s| !s.is_empty()))
        {
            return seg.to_string();
        }
    }
    uri.to_string()
}

fn file_display_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
        .to_string()
}

pub struct AddTaskView {
    core: Arc<RisukoCore>,
    tab: AddTaskTab,
    urls_input: Entity<TextareaState>,
    mirrors_input: Entity<TextareaState>,
    dir_input: Entity<InputState>,
    out_input: Entity<InputState>,
    split_input: Entity<InputState>,
    ua_input: Entity<InputState>,
    auth_input: Entity<InputState>,
    referer_input: Entity<InputState>,
    cookie_input: Entity<InputState>,
    proxy_input: Entity<InputState>,
    queued_items: Vec<QueuedBatchItem>,
    jump_to_downloading: bool,
    show_advanced: bool,
    magnet_preview: Vec<(usize, String, u64)>,
    dir_history: Vec<String>,
    busy: bool,
    status_msg: Option<String>,
    on_done: BoxUiAction,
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
        on_done: impl Fn(&mut Window, &mut App) + 'static,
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
        let urls_input = cx.new(|cx| TextareaState::new(window, cx).rows(3).placeholder(uri_ph));
        let mir_ph = t.t("task.mirror-list-placeholder");
        let mirrors_input = cx.new(|cx| TextareaState::new(window, cx).rows(3).placeholder(mir_ph));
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
        let ua_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-user-agent")));
        let auth_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-authorization")));
        let referer_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-referer")));
        let cookie_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-cookie")));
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
            queued_items: Vec::new(),
            jump_to_downloading,
            show_advanced: false,
            magnet_preview: Vec::new(),
            dir_history,
            busy: false,
            status_msg: None,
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
                    view.urls_input
                        .update(cx, |s, cx| s.set_value(trimmed, window, cx));
                }
            }
        }

        match initial_tab {
            AddTaskTab::Links => view.urls_input.focus_handle(cx).focus(window, cx),
            AddTaskTab::Mirrors => view.mirrors_input.focus_handle(cx).focus(window, cx),
        }

        view
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        for path in paths {
            let exists = self
                .queued_items
                .iter()
                .any(|it| matches!(it, QueuedBatchItem::File { path: p, .. } if p == &path));
            if !exists {
                let label = file_display_label(&path);
                self.queued_items
                    .push(QueuedBatchItem::File { path, label });
            }
        }
        self.tab = AddTaskTab::Links;
        cx.notify();
    }

    fn enqueue_raw_uris(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return false;
        }
        let mut added = false;
        if trimmed.starts_with("curl ") {
            if let Some(parsed) = parse_curl_command(trimmed) {
                let mut applied_adv = false;
                if let Some(ua) = parsed.headers.user_agent {
                    self.ua_input
                        .update(cx, |s, cx| s.set_value(ua, window, cx));
                    applied_adv = true;
                }
                if let Some(rf) = parsed.headers.referer {
                    self.referer_input
                        .update(cx, |s, cx| s.set_value(rf, window, cx));
                    applied_adv = true;
                }
                if let Some(ck) = parsed.headers.cookie {
                    self.cookie_input
                        .update(cx, |s, cx| s.set_value(ck, window, cx));
                    applied_adv = true;
                }
                if let Some(auth) = parsed.headers.authorization {
                    self.auth_input
                        .update(cx, |s, cx| s.set_value(auth, window, cx));
                    applied_adv = true;
                }
                if let Some(proxy) = parsed.proxy {
                    self.proxy_input
                        .update(cx, |s, cx| s.set_value(proxy, window, cx));
                    applied_adv = true;
                }
                if applied_adv {
                    self.show_advanced = true;
                }
                let label = uri_display_label(&parsed.uri, parsed.out.as_deref());
                self.queued_items.push(QueuedBatchItem::Uri {
                    uri: parsed.uri,
                    label,
                    out: parsed.out,
                });
                added = true;
            }
        } else {
            for item in split_task_links_with_renames(trimmed) {
                let label = uri_display_label(&item.uri, item.out.as_deref());
                self.queued_items.push(QueuedBatchItem::Uri {
                    uri: item.uri,
                    label,
                    out: item.out,
                });
                added = true;
            }
        }
        added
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

    fn build_options(&self, cx: &App) -> Map<String, Value> {
        let mut opts = Map::new();
        let insert_if = |m: &mut Map<String, Value>, k: &str, ent: &Entity<InputState>| {
            let val = ent.read(cx).value().trim().to_string();
            if !val.is_empty() {
                m.insert(k.to_string(), Value::String(val));
            }
        };
        insert_if(&mut opts, "dir", &self.dir_input);
        insert_if(&mut opts, "out", &self.out_input);
        insert_if(&mut opts, "split", &self.split_input);
        insert_if(&mut opts, "user-agent", &self.ua_input);
        insert_if(&mut opts, "referer", &self.referer_input);
        insert_if(&mut opts, "all-proxy", &self.proxy_input);

        let mut headers = Vec::new();
        let cookie = self.cookie_input.read(cx).value().trim().to_string();
        if !cookie.is_empty() {
            headers.push(Value::String(format!("Cookie: {cookie}")));
        }
        let auth = self.auth_input.read(cx).value().trim().to_string();
        if !auth.is_empty() {
            headers.push(Value::String(format!("Authorization: {auth}")));
        }
        if !headers.is_empty() {
            opts.insert("header".into(), Value::Array(headers));
        }
        opts
    }

    fn resolve_magnet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.urls_input.read(cx).value().to_string();
        let magnet = raw
            .lines()
            .map(str::trim)
            .find(|l| l.to_ascii_lowercase().starts_with("magnet:"))
            .map(str::to_string)
            .or_else(|| {
                self.queued_items.iter().find_map(|it| match it {
                    QueuedBatchItem::Uri { uri, .. }
                        if uri.to_ascii_lowercase().starts_with("magnet:") =>
                    {
                        Some(uri.clone())
                    }
                    _ => None,
                })
            });
        let Some(magnet) = magnet else {
            return;
        };
        self.busy = true;
        self.status_msg = Some(self.core.i18n().t("task.loading-resolve-magnet"));
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.resolve_magnet(&magnet, None).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                v.status_msg = None;
                match res {
                    Ok(Ok(val)) => {
                        v.magnet_preview = val
                            .get("files")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|f| {
                                        let idx = f.get("index")?.as_u64()? as usize;
                                        let name = f.get("path")?.as_str()?.to_string();
                                        let len =
                                            f.get("length").and_then(Value::as_u64).unwrap_or(0);
                                        Some((idx, name, len))
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                    }
                    Ok(Err(e)) => v.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let dir = self.dir_input.read(cx).value().trim().to_string();

        match self.tab {
            AddTaskTab::Mirrors => {
                let opts = self.build_options(cx);
                let raw = self.mirrors_input.read(cx).value().to_string();
                let mirrors: Vec<String> = raw
                    .lines()
                    .map(str::trim)
                    .filter(|l| !l.is_empty())
                    .map(str::to_string)
                    .collect();
                if mirrors.is_empty() {
                    self.status_msg = Some(self.core.i18n().t("task.new-task-uris-required"));
                    cx.notify();
                    return;
                }
                self.busy = true;
                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
                    core.add_uri(mirrors, None, Some(Value::Object(opts))).await
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = rx.await;
                    let _ = this.update_in(cx, |v, window, cx| {
                        v.busy = false;
                        match res {
                            Ok(Ok(_)) => (v.on_done)(window, cx),
                            Ok(Err(e)) => {
                                v.status_msg = Some(e);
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
                let mut opts = self.build_options(cx);
                let mut uris = Vec::new();
                let mut inline_outs = Vec::new();
                let mut files = Vec::new();
                for item in &self.queued_items {
                    match item {
                        QueuedBatchItem::Uri { uri, out, .. } => {
                            uris.push(uri.clone());
                            inline_outs.push(out.clone().unwrap_or_default());
                        }
                        QueuedBatchItem::File { path, .. } => {
                            files.push(path.clone());
                        }
                    }
                }
                if uris.is_empty() && files.is_empty() {
                    self.status_msg = Some(self.core.i18n().t("task.new-task-uris-required"));
                    cx.notify();
                    return;
                }
                if uris.len() > 1 {
                    opts.remove("out");
                }
                let outs = inline_outs
                    .iter()
                    .any(|o| !o.is_empty())
                    .then_some(inline_outs);

                self.busy = true;
                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
                    if !uris.is_empty() {
                        core.add_uri(uris, outs, Some(Value::Object(opts.clone())))
                            .await?;
                    }
                    if !files.is_empty() {
                        let mut torrents = Vec::new();
                        let mut nzbs = Vec::new();
                        let mut metalinks = Vec::new();
                        for p in files {
                            let lower = p.to_ascii_lowercase();
                            if lower.ends_with(".nzb") {
                                nzbs.push(p);
                            } else if lower.ends_with(".meta4") || lower.ends_with(".metalink") {
                                metalinks.push(p);
                            } else {
                                torrents.push(p);
                            }
                        }
                        if !torrents.is_empty() {
                            core.add_torrent_files(torrents, Some(Value::Object(opts.clone())))
                                .await?;
                        }
                        if !nzbs.is_empty() {
                            core.add_nzb_files(nzbs, Some(Value::Object(opts.clone())))
                                .await?;
                        }
                        if !metalinks.is_empty() {
                            core.add_metalink_files(metalinks, Some(Value::Object(opts)))
                                .await?;
                        }
                    }
                    Ok::<(), String>(())
                });
                cx.spawn_in(window, async move |this, cx| {
                    let res = rx.await;
                    let _ = this.update_in(cx, |v, window, cx| {
                        v.busy = false;
                        match res {
                            Ok(Ok(())) => (v.on_done)(window, cx),
                            Ok(Err(e)) => {
                                v.status_msg = Some(e);
                                cx.notify();
                            }
                            Err(_) => {}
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
        let draft_count = if raw_urls.trim_start().starts_with("curl ") {
            usize::from(parse_curl_command(&raw_urls).is_some())
        } else {
            split_task_links_with_renames(&raw_urls).len()
        };
        let has_magnet = raw_urls.to_ascii_lowercase().contains("magnet:")
            || self.queued_items.iter().any(|it| {
                matches!(
                    it,
                    QueuedBatchItem::Uri { uri, .. } if uri.to_ascii_lowercase().starts_with("magnet:")
                )
            });
        let mirror_has_any = self
            .mirrors_input
            .read(cx)
            .value()
            .lines()
            .any(|l| !l.trim().is_empty());
        let submit_count = match self.tab {
            AddTaskTab::Links => self.queued_items.len() + draft_count,
            AddTaskTab::Mirrors => usize::from(mirror_has_any),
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab = AddTaskTab::Links;
                                cx.notify();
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
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.tab = AddTaskTab::Mirrors;
                                cx.notify();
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

        let mut queued_list = v_flex().id("add-queued-list").gap(px(4.));
        for (idx, item) in self.queued_items.iter().enumerate() {
            let (icon, label, subtitle) = match item {
                QueuedBatchItem::Uri { uri, label, out } => {
                    let ic = if uri.to_ascii_lowercase().starts_with("magnet:") {
                        IconName::Magnet
                    } else {
                        IconName::Link
                    };
                    let sub = if out.is_some() || label != uri {
                        Some(uri.clone())
                    } else {
                        None
                    };
                    (ic, label.clone(), sub)
                }
                QueuedBatchItem::File { label, .. } => (IconName::FileText, label.clone(), None),
            };
            queued_list = queued_list.child(
                h_flex()
                    .id(SharedString::from(format!("add-queued-item-{idx}")))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Icon::new(icon)
                                    .size(px(13.))
                                    .text_color(palette.primary)
                                    .flex_shrink_0(),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_medium()
                                            .text_color(palette.text_1)
                                            .truncate()
                                            .child(label),
                                    )
                                    .when_some(subtitle, |col, uri_text| {
                                        col.child(
                                            div()
                                                .text_size(px(10.5))
                                                .text_color(palette.text_3)
                                                .truncate()
                                                .child(uri_text),
                                        )
                                    }),
                            ),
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.queued_items.len() {
                                    this.queued_items.remove(idx);
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(IconName::X).size(px(12.)))
                            .test_support(),
                    )
                    .test_support(),
            );
        }

        let tab_body = match self.tab {
            AddTaskTab::Links => v_flex()
                .gap(px(10.))
                .child(
                    div()
                        .id("add-task-urls")
                        .capture_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                            if ev.secondary && !ev.shift {
                                cx.stop_propagation();
                                this.submit(window, cx);
                            } else if !ev.secondary && !ev.shift {
                                cx.stop_propagation();
                                this.commit_uri_draft(window, cx);
                            }
                        }))
                        .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                            if ev.keystroke.key.eq_ignore_ascii_case("enter") {
                                let m = &ev.keystroke.modifiers;
                                if (m.platform || m.control) && !m.alt && !m.shift {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.submit(window, cx);
                                } else if !m.shift && !m.platform && !m.control && !m.alt {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    this.commit_uri_draft(window, cx);
                                }
                            }
                        }))
                        .child(Textarea::new(&self.urls_input))
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("add-pick-files")
                        .h(px(46.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border_strong)
                        .bg(palette.surface_1)
                        .hover(|s| s.bg(palette.surface_2))
                        .items_center()
                        .justify_center()
                        .gap(px(8.))
                        .cursor_pointer()
                        .text_size(px(12.))
                        .text_color(palette.text_2)
                        .on_click(cx.listener(|this, _, window, cx| {
                            let rx = run_on_core(&this.core, |_| async move {
                                os_services::pick_files(
                                    "Select Download Files",
                                    "Download Metadata",
                                    &["torrent", "nzb", "meta4", "metalink"],
                                )
                                .await
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                if let Ok(paths) = rx.await {
                                    let _ = this.update(cx, |v, cx| {
                                        let list: Vec<String> = paths
                                            .into_iter()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .collect();
                                        v.set_local_files(list, cx);
                                    });
                                }
                            })
                            .detach();
                        }))
                        .child(
                            Icon::new(IconName::FileUp)
                                .size(px(15.))
                                .text_color(palette.text_3),
                        )
                        .child(t.t("task.batch-drop-hint")),
                )
                .when(has_magnet, |col| {
                    col.child(
                        h_flex()
                            .id("add-resolve-magnet")
                            .h(px(26.))
                            .px(px(10.))
                            .rounded(px(6.))
                            .bg(palette.primary_soft)
                            .items_center()
                            .w(px(180.))
                            .justify_center()
                            .cursor_pointer()
                            .text_size(px(11.5))
                            .font_medium()
                            .text_color(palette.primary)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.resolve_magnet(window, cx);
                            }))
                            .child(t.t("task.torrent-preview-anyway")),
                    )
                })
                .when(!self.queued_items.is_empty(), |col| {
                    col.child(queued_list.test_support())
                })
                .when(!self.magnet_preview.is_empty(), |col| {
                    let mut list = v_flex()
                        .id("magnet-preview-list")
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(4.))
                        .max_h(px(120.))
                        .overflow_y_scroll();
                    for (idx, name, len) in self.magnet_preview.iter().take(24) {
                        list = list.child(
                            h_flex()
                                .justify_between()
                                .text_size(px(11.5))
                                .text_color(palette.text_2)
                                .child(div().truncate().child(format!("#{idx} {name}")))
                                .child(bytes_to_size(*len)),
                        );
                    }
                    col.child(list)
                }),
            AddTaskTab::Mirrors => v_flex()
                .gap(px(8.))
                .child(Textarea::new(&self.mirrors_input))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("task.mirror-list-hint")),
                ),
        };

        let submit_label = if self.busy {
            t.t("task.loading-add-task")
        } else {
            t.t_args("task.batch-submit", &[("count", &submit_count.to_string())])
        };

        v_flex()
            .id("add-task-dialog")
            .capture_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                if ev.secondary && !ev.shift {
                    cx.stop_propagation();
                    this.submit(window, cx);
                }
            }))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("enter")
                    && (ev.keystroke.modifiers.platform || ev.keystroke.modifiers.control)
                    && !ev.keystroke.modifiers.alt
                    && !ev.keystroke.modifiers.shift
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    this.submit(window, cx);
                }
            }))
            .w(px(580.))
            .max_h(px(660.))
            .rounded(px(8.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                Icon::new(IconName::Download)
                                    .size(px(16.))
                                    .text_color(palette.primary),
                            )
                            .child(
                                div()
                                    .text_size(px(14.5))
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
                                        (this.on_create_torrent)(window, cx);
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
                                    .rounded_full()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .text_color(palette.text_3)
                                    .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        (this.on_cancel)(window, cx);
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
                    .px(px(20.))
                    .py(px(16.))
                    .gap(px(12.))
                    .child(tab_bar)
                    .child(mo_enter(
                        v_flex().child(tab_body),
                        SharedString::from(format!("add-tab-body-{:?}", self.tab)),
                        EnterPreset::TabEnter,
                        cx,
                    ))
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_2)
                                            .child(t.t("task.task-out")),
                                    )
                                    .child(Input::new(&self.out_input)),
                            )
                            .child(
                                v_flex()
                                    .w(px(96.))
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.text_2)
                                            .child(t.t("task.task-split")),
                                    )
                                    .child(Input::new(&self.split_input)),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_2)
                                    .child(t.t("task.task-dir")),
                            )
                            .child(
                                h_flex()
                                    .gap(px(8.))
                                    .child(div().flex_1().child(Input::new(&self.dir_input)))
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
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                let cur = PathBuf::from(
                                                    this.dir_input.read(cx).value().to_string(),
                                                );
                                                let rx = run_on_core(&this.core, |_| async move {
                                                    os_services::pick_directory(Some(cur.as_path()))
                                                        .await
                                                });
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if let Ok(Some(path)) = rx.await {
                                                        let s = path.to_string_lossy().into_owned();
                                                        let _ =
                                                            this.update_in(cx, |v, window, cx| {
                                                                v.dir_input.update(cx, |i, cx| {
                                                                    i.set_value(s, window, cx)
                                                                });
                                                            });
                                                    }
                                                })
                                                .detach();
                                            }))
                                            .child(Icon::new(IconName::FolderOpen).size(px(13.)))
                                            .child(t.t("app.browse")),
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
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(div().flex_1().child(Input::new(&self.ua_input)))
                                        .child(div().flex_1().child(Input::new(&self.auth_input))),
                                )
                                .child(
                                    h_flex()
                                        .gap(px(8.))
                                        .child(
                                            div().flex_1().child(Input::new(&self.referer_input)),
                                        )
                                        .child(div().flex_1().child(Input::new(&self.proxy_input))),
                                )
                                .child(Input::new(&self.cookie_input))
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
                    })
                    .when_some(self.status_msg.clone(), |col, msg| {
                        col.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.primary)
                                .child(msg),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(20.))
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
                                this.show_advanced = !this.show_advanced;
                                cx.notify();
                            }))
                            .child(Icon::new(IconName::SlidersHorizontal).size(px(13.)))
                            .child(t.t("task.show-advanced-options")),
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
                                        (this.on_cancel)(window, cx);
                                    }))
                                    .child(t.t("app.cancel")),
                            )
                            .child(
                                h_flex()
                                    .id("add-submit-btn")
                                    .h(px(30.))
                                    .px(px(16.))
                                    .rounded(px(6.))
                                    .bg(palette.primary)
                                    .when(submit_count == 0 || self.busy, |el| el.opacity(0.5))
                                    .when(submit_count > 0 && !self.busy, |el| {
                                        el.hover(|s| s.bg(palette.primary_hover))
                                    })
                                    .items_center()
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit(window, cx);
                                    }))
                                    .child(submit_label)
                                    .test_support(),
                            ),
                    ),
            )
            .test_support()
    }
}
