use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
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
    selected_files: Vec<String>,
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
        let urls_input = cx.new(|cx| {
            let mut s = TextareaState::new(window, cx).rows(3).placeholder(uri_ph);
            if let Some(u) = initial_uri {
                s.set_value(u, window, cx);
            }
            s
        });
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

        Self {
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
            selected_files: Vec::new(),
            jump_to_downloading,
            show_advanced: false,
            magnet_preview: Vec::new(),
            dir_history,
            busy: false,
            status_msg: None,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
            on_create_torrent: Box::new(on_create_torrent),
        }
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        self.selected_files = paths;
        self.tab = AddTaskTab::Links;
        cx.notify();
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
        let Some(magnet) = raw
            .lines()
            .map(str::trim)
            .find(|l| l.to_ascii_lowercase().starts_with("magnet:"))
            .map(str::to_string)
        else {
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
        let dir = self.dir_input.read(cx).value().trim().to_string();
        let mut opts = self.build_options(cx);

        match self.tab {
            AddTaskTab::Mirrors => {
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
                let raw = self.urls_input.read(cx).value().to_string();
                let mut uris = Vec::new();
                let mut inline_outs = Vec::new();
                if raw.trim_start().starts_with("curl ") {
                    if let Some(parsed) = parse_curl_command(&raw) {
                        uris.push(parsed.uri);
                        if let Some(ua) = parsed.headers.user_agent {
                            opts.insert("user-agent".into(), Value::String(ua));
                        }
                        if let Some(rf) = parsed.headers.referer {
                            opts.insert("referer".into(), Value::String(rf));
                        }
                        if let Some(ck) = parsed.headers.cookie {
                            opts.insert(
                                "header".into(),
                                Value::Array(vec![Value::String(format!("Cookie: {ck}"))]),
                            );
                        }
                        inline_outs.push(parsed.out.unwrap_or_default());
                    }
                } else {
                    for item in split_task_links_with_renames(&raw) {
                        uris.push(item.uri);
                        inline_outs.push(item.out.unwrap_or_default());
                    }
                }

                let files = self.selected_files.clone();
                if uris.is_empty() && files.is_empty() {
                    self.status_msg = Some(self.core.i18n().t("task.new-task-uris-required"));
                    cx.notify();
                    return;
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
        let has_magnet = raw_urls.to_ascii_lowercase().contains("magnet:");
        let uri_count = split_task_links_with_renames(&raw_urls).len();
        let queue_count = uri_count + self.selected_files.len();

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

        let mut queued_files = v_flex().gap(px(4.));
        for (idx, p) in self.selected_files.iter().enumerate() {
            let name = Path::new(p)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(p)
                .to_string();
            queued_files = queued_files.child(
                h_flex()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_1)
                            .truncate()
                            .child(name),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("add-rm-file-{idx}")))
                            .cursor_pointer()
                            .text_color(palette.text_3)
                            .hover(|s| s.text_color(palette.danger))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if idx < this.selected_files.len() {
                                    this.selected_files.remove(idx);
                                    cx.notify();
                                }
                            }))
                            .child(Icon::new(IconName::X).size(px(12.))),
                    ),
            );
        }

        let tab_body = match self.tab {
            AddTaskTab::Links => v_flex()
                .gap(px(10.))
                .child(
                    div()
                        .id("add-task-urls")
                        .child(Textarea::new(&self.urls_input))
                        .test_support(),
                )
                .child(
                    h_flex()
                        .id("add-pick-files")
                        .h(px(46.))
                        .px(px(12.))
                        .rounded(px(8.))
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
                                        for p in paths {
                                            let s = p.to_string_lossy().into_owned();
                                            if !v.selected_files.contains(&s) {
                                                v.selected_files.push(s);
                                            }
                                        }
                                        cx.notify();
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
                .when(!self.selected_files.is_empty(), |col| {
                    col.child(queued_files)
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

        let submit_label = if queue_count > 1 {
            t.t_args("task.batch-submit", &[("count", &queue_count.to_string())])
        } else {
            t.t("task.new-task")
        };

        v_flex()
            .id("add-task-dialog")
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
                                    .hover(|s| s.bg(palette.primary_hover))
                                    .items_center()
                                    .cursor_pointer()
                                    .text_size(px(12.5))
                                    .font_medium()
                                    .text_color(gpui_kit::white())
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit(window, cx);
                                    }))
                                    .child(submit_label),
                            ),
                    ),
            )
            .test_support()
    }
}
