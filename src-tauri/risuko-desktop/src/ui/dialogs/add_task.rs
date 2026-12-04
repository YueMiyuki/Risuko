use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_core::parsers::batch_links::split_task_links_with_renames;
use risuko_core::parsers::curl::parse_curl_command;
use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::{run_on_core, BoxUiAction};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddTaskTab {
    Links,
    Files,
    Curl,
    Media,
}

pub struct AddTaskView {
    core: Arc<RisukoCore>,
    tab: AddTaskTab,
    urls_input: Entity<TextareaState>,
    curl_input: Entity<TextareaState>,
    media_url_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    out_input: Entity<InputState>,
    split_input: Entity<InputState>,
    ua_input: Entity<InputState>,
    referer_input: Entity<InputState>,
    cookie_input: Entity<InputState>,
    proxy_input: Entity<InputState>,
    rename_pattern_input: Entity<InputState>,
    selected_files: Vec<String>,
    mirror_mode: bool,
    show_advanced: bool,
    magnet_preview: Vec<(usize, String, u64)>,
    media_formats: Vec<(String, String)>,
    selected_media_format: Option<String>,
    dir_history: Vec<String>,
    busy: bool,
    status_msg: Option<String>,
    on_done: BoxUiAction,
    on_cancel: BoxUiAction,
}

impl AddTaskView {
    pub fn new(
        core: Arc<RisukoCore>,
        initial_tab: AddTaskTab,
        initial_uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl Fn(&mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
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
        let dir_history: Vec<String> = cfg
            .get("history-directories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let urls_input = cx.new(|cx| {
            let mut s = TextareaState::new(window, cx).rows(5).placeholder(
                "HTTP(S), Magnet, eD2K, FTP, HLS, Thunder links (one per line, optional out=name)",
            );
            if let Some(u) = initial_uri {
                s.set_value(u, window, cx);
            }
            s
        });
        let curl_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(5)
                .placeholder("Paste curl 'https://...' -H 'Cookie: ...' command")
        });
        let media_url_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Video / audio URL to inspect formats")
        });
        let dir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Save directory");
            if !default_dir.is_empty() {
                s.set_value(default_dir, window, cx);
            }
            s
        });
        let out_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional filename override"));
        let split_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("16");
            s.set_value(default_split, window, cx);
            s
        });
        let ua_input = cx.new(|cx| InputState::new(window, cx).placeholder("User-Agent"));
        let referer_input = cx.new(|cx| InputState::new(window, cx).placeholder("Referer"));
        let cookie_input = cx.new(|cx| InputState::new(window, cx).placeholder("Cookie header"));
        let proxy_input = cx.new(|cx| InputState::new(window, cx).placeholder("Proxy URL"));
        let rename_pattern_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Batch rename e.g. episode_##"));

        Self {
            core,
            tab: initial_tab,
            urls_input,
            curl_input,
            media_url_input,
            dir_input,
            out_input,
            split_input,
            ua_input,
            referer_input,
            cookie_input,
            proxy_input,
            rename_pattern_input,
            selected_files: Vec::new(),
            mirror_mode: false,
            show_advanced: false,
            magnet_preview: Vec::new(),
            media_formats: Vec::new(),
            selected_media_format: None,
            dir_history,
            busy: false,
            status_msg: None,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        }
    }

    pub fn set_local_files(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        self.selected_files = paths;
        self.tab = AddTaskTab::Files;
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
        let cookie = self.cookie_input.read(cx).value().trim().to_string();
        if !cookie.is_empty() {
            opts.insert(
                "header".into(),
                Value::Array(vec![Value::String(format!("Cookie: {cookie}"))]),
            );
        }
        opts
    }

    fn parse_curl_into_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.curl_input.read(cx).value().to_string();
        match parse_curl_command(&raw) {
            Some(parsed) => {
                self.urls_input
                    .update(cx, |s, cx| s.set_value(parsed.uri.clone(), window, cx));
                if let Some(ua) = parsed.headers.user_agent {
                    self.ua_input
                        .update(cx, |s, cx| s.set_value(ua, window, cx));
                }
                if let Some(ref_val) = parsed.headers.referer {
                    self.referer_input
                        .update(cx, |s, cx| s.set_value(ref_val, window, cx));
                }
                if let Some(ck) = parsed.headers.cookie {
                    self.cookie_input
                        .update(cx, |s, cx| s.set_value(ck, window, cx));
                }
                if let Some(out) = parsed.out {
                    self.out_input
                        .update(cx, |s, cx| s.set_value(out, window, cx));
                }
                self.show_advanced = true;
                self.tab = AddTaskTab::Links;
                self.status_msg = Some("Parsed cURL command".to_string());
                cx.notify();
            }
            None => {
                self.status_msg = Some("Could not parse cURL command".to_string());
                cx.notify();
            }
        }
    }

    fn inspect_media(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.media_url_input.read(cx).value().trim().to_string();
        if url.is_empty() {
            return;
        }
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        let opts = Value::Object(self.build_options(cx));
        let rx = run_on_core(&self.core, |core| async move {
            core.get_media_info(&url, Some(opts)).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(info)) => {
                        v.media_formats = info
                            .get("formats")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|f| {
                                        let id = f.get("format_id").and_then(Value::as_str)?;
                                        let ext =
                                            f.get("ext").and_then(Value::as_str).unwrap_or("");
                                        let res_lbl = f
                                            .get("resolution")
                                            .and_then(Value::as_str)
                                            .unwrap_or("");
                                        Some((id.to_string(), format!("{id} ({ext} {res_lbl})")))
                                    })
                                    .take(20)
                                    .collect()
                            })
                            .unwrap_or_default();
                        if let Some((first_id, _)) = v.media_formats.first() {
                            v.selected_media_format = Some(first_id.clone());
                        }
                    }
                    Ok(Err(e)) => v.status_msg = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn resolve_magnet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.urls_input.read(cx).value().to_string();
        let Some(magnet) = raw
            .lines()
            .map(str::trim)
            .find(|l| l.to_ascii_lowercase().starts_with("magnet:"))
            .map(str::to_string)
        else {
            self.status_msg = Some("Enter a magnet: link first".to_string());
            cx.notify();
            return;
        };
        self.busy = true;
        self.status_msg = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            core.resolve_magnet(&magnet, None).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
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
            AddTaskTab::Links => {
                let raw = self.urls_input.read(cx).value().to_string();
                let parsed = split_task_links_with_renames(&raw);
                if parsed.is_empty() {
                    self.status_msg = Some("Enter at least one URL".to_string());
                    cx.notify();
                    return;
                }
                let uris: Vec<String> = parsed.iter().map(|p| p.uri.clone()).collect();
                let inline_outs: Vec<String> = parsed
                    .iter()
                    .map(|p| p.out.clone().unwrap_or_default())
                    .collect();
                let pat_str = self
                    .rename_pattern_input
                    .read(cx)
                    .value()
                    .trim()
                    .to_string();
                let outs = if !pat_str.is_empty() && !self.mirror_mode {
                    let built = build_outs(uris.len(), &pat_str);
                    (!built.is_empty()).then_some(built)
                } else if inline_outs.iter().any(|o| !o.is_empty()) {
                    Some(inline_outs)
                } else {
                    None
                };
                self.busy = true;
                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
                    core.add_uri(uris, outs, Some(Value::Object(opts))).await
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
            AddTaskTab::Files => {
                if self.selected_files.is_empty() {
                    self.status_msg = Some("Pick a .torrent, .nzb, or .meta4 file".to_string());
                    cx.notify();
                    return;
                }
                let files = self.selected_files.clone();
                self.busy = true;
                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    if !dir.is_empty() {
                        let _ = core.record_history_directory(&dir).await;
                    }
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
            AddTaskTab::Curl => {
                self.parse_curl_into_fields(window, cx);
            }
            AddTaskTab::Media => {
                let url = self.media_url_input.read(cx).value().trim().to_string();
                if url.is_empty() {
                    self.status_msg = Some("Enter a media URL".to_string());
                    cx.notify();
                    return;
                }
                if let Some(fmt) = &self.selected_media_format {
                    opts.insert("media-format".into(), Value::String(fmt.clone()));
                }
                self.busy = true;
                cx.notify();
                let rx = run_on_core(&self.core, |core| async move {
                    core.add_uri(vec![url], None, Some(Value::Object(opts)))
                        .await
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
        }
    }
}

impl Render for AddTaskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let tabs = [
            (AddTaskTab::Links, "add-tab-links", "Links / Magnet"),
            (
                AddTaskTab::Files,
                "add-tab-files",
                "Torrent / NZB / Metalink",
            ),
            (AddTaskTab::Curl, "add-tab-curl", "cURL"),
            (AddTaskTab::Media, "add-tab-media", "Media"),
        ];
        let mut tab_bar = h_flex()
            .gap_1()
            .border_b_1()
            .border_color(palette.border)
            .pb_2();
        for (tb, id, lbl) in tabs {
            let active = self.tab == tb;
            tab_bar = tab_bar.child(
                div()
                    .id(id)
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .font_medium()
                    .bg(if active {
                        palette.surface_2
                    } else {
                        gpui_kit::transparent_black()
                    })
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_2
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }))
                    .child(lbl)
                    .test_support(),
            );
        }

        let tab_body = match self.tab {
            AddTaskTab::Links => v_flex()
                .gap_2()
                .child(
                    div()
                        .id("add-task-urls")
                        .child(Textarea::new(&self.urls_input))
                        .test_support(),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            Checkbox::new("add-mirror-mode")
                                .checked(self.mirror_mode)
                                .label("Treat multiple HTTP links as mirrors of one file")
                                .on_click(cx.listener(|this, v: &bool, _, cx| {
                                    this.mirror_mode = *v;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("add-resolve-magnet")
                                .ghost()
                                .xsmall()
                                .loading(self.busy)
                                .label("Preview Magnet Files")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.resolve_magnet(window, cx);
                                })),
                        ),
                )
                .when(!self.magnet_preview.is_empty(), |col| {
                    let mut list = v_flex()
                        .id("magnet-preview-list")
                        .p_2()
                        .rounded_md()
                        .bg(palette.surface_1)
                        .gap_1()
                        .max_h(px(120.))
                        .overflow_y_scroll();
                    for (idx, name, len) in self.magnet_preview.iter().take(20) {
                        list = list.child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .text_color(palette.text_2)
                                .child(format!("#{idx} {name}"))
                                .child(risuko_core::utils::format::bytes_to_size(*len)),
                        );
                    }
                    col.child(list)
                }),
            AddTaskTab::Files => v_flex()
                .gap_2()
                .child(
                    Button::new("add-pick-files")
                        .small()
                        .icon(IconName::FileUp)
                        .label("Choose .torrent / .nzb / .meta4 files...")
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
                                        v.selected_files = paths
                                            .into_iter()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .collect();
                                        cx.notify();
                                    });
                                }
                            })
                            .detach();
                        })),
                )
                .child(div().text_xs().text_color(palette.text_2).child(
                    if self.selected_files.is_empty() {
                        "No files selected".to_string()
                    } else {
                        self.selected_files.join("\n")
                    },
                )),
            AddTaskTab::Curl => v_flex()
                .gap_2()
                .child(Textarea::new(&self.curl_input))
                .child(
                    Button::new("parse-curl-btn")
                        .small()
                        .label("Parse cURL into Task")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.parse_curl_into_fields(window, cx);
                        })),
                ),
            AddTaskTab::Media => v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_1().child(Input::new(&self.media_url_input)))
                        .child(
                            Button::new("media-inspect-btn")
                                .small()
                                .loading(self.busy)
                                .label("Inspect")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.inspect_media(window, cx);
                                })),
                        ),
                )
                .when(!self.media_formats.is_empty(), |col| {
                    let mut fmts = h_flex().flex_wrap().gap_1();
                    for (id, lbl) in &self.media_formats {
                        let id_c = id.clone();
                        let active = self.selected_media_format.as_deref() == Some(id.as_str());
                        fmts = fmts.child(
                            div()
                                .id(SharedString::from(format!("mfmt-{id}")))
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .cursor_pointer()
                                .text_xs()
                                .bg(if active {
                                    palette.primary
                                } else {
                                    palette.surface_2
                                })
                                .text_color(if active {
                                    gpui_kit::white()
                                } else {
                                    palette.text_1
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.selected_media_format = Some(id_c.clone());
                                    cx.notify();
                                }))
                                .child(lbl.clone()),
                        );
                    }
                    col.child(fmts)
                }),
        };

        let mut dir_chips = h_flex().gap_1().flex_wrap();
        for d in self.dir_history.iter().take(4) {
            let d_str = d.clone();
            dir_chips = dir_chips.child(
                div()
                    .id(SharedString::from(format!("dir-hist-{d}")))
                    .px_2()
                    .py_0p5()
                    .rounded_sm()
                    .cursor_pointer()
                    .bg(palette.surface_2)
                    .text_xs()
                    .text_color(palette.text_2)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.dir_input
                            .update(cx, |s, cx| s.set_value(d_str.clone(), window, cx));
                    }))
                    .child(d.clone()),
            );
        }

        v_flex()
            .id("add-task-dialog")
            .w(px(620.))
            .max_h(px(620.))
            .p_5()
            .gap_3()
            .rounded_xl()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_base()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.new-task")),
                    )
                    .child(
                        Button::new("add-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_cancel)(window, cx);
                            })),
                    ),
            )
            .child(tab_bar)
            .child(tab_body)
            .child(
                v_flex()
                    .gap_1p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.dir_input)))
                            .child(
                                Button::new("add-browse-dir")
                                    .small()
                                    .icon(IconName::FolderOpen)
                                    .label("Browse")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        let cur = PathBuf::from(
                                            this.dir_input.read(cx).value().to_string(),
                                        );
                                        let rx = run_on_core(&this.core, |_| async move {
                                            os_services::pick_directory(Some(cur.as_path())).await
                                        });
                                        cx.spawn_in(window, async move |this, cx| {
                                            if let Ok(Some(path)) = rx.await {
                                                let s = path.to_string_lossy().into_owned();
                                                let _ = this.update_in(cx, |v, window, cx| {
                                                    v.dir_input.update(cx, |i, cx| {
                                                        i.set_value(s, window, cx)
                                                    });
                                                });
                                            }
                                        })
                                        .detach();
                                    })),
                            ),
                    )
                    .when(!self.dir_history.is_empty(), |col| col.child(dir_chips)),
            )
            .child(
                h_flex().justify_between().items_center().child(
                    Button::new("add-toggle-adv")
                        .ghost()
                        .xsmall()
                        .label(if self.show_advanced {
                            "Hide Advanced Options"
                        } else {
                            "Show Advanced Options"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.show_advanced = !this.show_advanced;
                            cx.notify();
                        })),
                ),
            )
            .when(self.show_advanced, |col| {
                col.child(
                    v_flex()
                        .p_3()
                        .rounded_md()
                        .bg(palette.surface_1)
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.out_input)))
                                .child(div().w(px(100.)).child(Input::new(&self.split_input))),
                        )
                        .child(Input::new(&self.rename_pattern_input))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.ua_input)))
                                .child(div().flex_1().child(Input::new(&self.referer_input))),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.cookie_input)))
                                .child(div().flex_1().child(Input::new(&self.proxy_input))),
                        ),
                )
            })
            .when_some(self.status_msg.clone(), |col, msg| {
                col.child(div().text_xs().text_color(palette.primary).child(msg))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .pt_2()
                    .child(
                        Button::new("add-cancel-btn")
                            .small()
                            .label(t.t("app.cancel"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_cancel)(window, cx);
                            })),
                    )
                    .child(
                        Button::new("add-submit-btn")
                            .primary()
                            .small()
                            .loading(self.busy)
                            .label(t.t("app.submit"))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit(window, cx);
                            })),
                    ),
            )
            .test_support()
    }
}
