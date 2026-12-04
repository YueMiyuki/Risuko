use std::collections::BTreeSet;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{RisukoCore, TaskDetailSnapshot};
use serde_json::{Map, Value};

use super::theme::RisukoPalette;
use super::{
    piece_heat_color, run_on_core, status_accent, task_gid, task_name, task_primary_path,
    task_progress, task_protocol_label, task_status, task_u64, BoxUiAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    Overview,
    Files,
    Peers,
    Trackers,
    Options,
}

pub struct TaskDetailPanel {
    core: Arc<RisukoCore>,
    gid: String,
    tab: DetailTab,
    snapshot: Option<TaskDetailSnapshot>,
    file_filter_input: Entity<InputState>,
    tracker_input: Entity<InputState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    split_input: Entity<InputState>,
    seed_ratio_input: Entity<InputState>,
    seed_time_input: Entity<InputState>,
    selected_file_indices: BTreeSet<usize>,
    status_notice: Option<String>,
    on_close: BoxUiAction,
}

impl TaskDetailPanel {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> Self {
        let file_filter_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter files..."));
        let tracker_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("udp://tracker.example:6969/announce")
        });
        let dl_limit_input = cx.new(|cx| InputState::new(window, cx).placeholder("0 (unlimited)"));
        let ul_limit_input = cx.new(|cx| InputState::new(window, cx).placeholder("0 (unlimited)"));
        let split_input = cx.new(|cx| InputState::new(window, cx).placeholder("16"));
        let seed_ratio_input = cx.new(|cx| InputState::new(window, cx).placeholder("1.0"));
        let seed_time_input = cx.new(|cx| InputState::new(window, cx).placeholder("0"));

        let mut panel = Self {
            core,
            gid,
            tab: DetailTab::Overview,
            snapshot: None,
            file_filter_input,
            tracker_input,
            dl_limit_input,
            ul_limit_input,
            split_input,
            seed_ratio_input,
            seed_time_input,
            selected_file_indices: BTreeSet::new(),
            status_notice: None,
            on_close: Box::new(on_close),
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gid = self.gid.clone();
        let rx = run_on_core(
            &self.core,
            |core| async move { core.task_detail(&gid).await },
        );
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = this.update_in(cx, |panel, window, cx| {
                    let first_load = panel.snapshot.is_none();
                    if first_load {
                        if let Some(files) = snap.task.get("files").and_then(Value::as_array) {
                            panel.selected_file_indices.clear();
                            for (i, f) in files.iter().enumerate() {
                                let sel = f
                                    .get("selected")
                                    .and_then(Value::as_str)
                                    .map(|s| s == "true")
                                    .or_else(|| f.get("selected").and_then(Value::as_bool))
                                    .unwrap_or(true);
                                if sel {
                                    panel.selected_file_indices.insert(i + 1);
                                }
                            }
                        }
                        let opts = &snap.options;
                        let set_opt =
                            |ent: &Entity<InputState>,
                             key: &str,
                             window: &mut Window,
                             cx: &mut Context<Self>| {
                                if let Some(val) = opts.get(key) {
                                    let text = match val {
                                        Value::String(s) => s.clone(),
                                        Value::Number(n) => n.to_string(),
                                        _ => String::new(),
                                    };
                                    ent.update(cx, |s, cx| s.set_value(text, window, cx));
                                }
                            };
                        set_opt(&panel.dl_limit_input, "max-download-limit", window, cx);
                        set_opt(&panel.ul_limit_input, "max-upload-limit", window, cx);
                        set_opt(&panel.split_input, "split", window, cx);
                        set_opt(&panel.seed_ratio_input, "seed-ratio", window, cx);
                        set_opt(&panel.seed_time_input, "seed-time", window, cx);
                    }
                    panel.snapshot = Some(snap);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn apply_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_file_indices.is_empty() {
            self.status_notice = Some("Select at least one file".to_string());
            cx.notify();
            return;
        }
        let spec: String = self
            .selected_file_indices
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut map = Map::new();
        map.insert("select-file".into(), Value::String(spec));
        self.apply_options(map, window, cx);
    }

    fn apply_options(
        &mut self,
        options: Map<String, Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gid = self.gid.clone();
        let rx = run_on_core(&self.core, |core| async move {
            core.change_task_option(&gid, options).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                match res {
                    Ok(Ok(())) => {
                        panel.status_notice = Some("Saved".to_string());
                        panel.refresh(window, cx);
                    }
                    Ok(Err(e)) => panel.status_notice = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn add_tracker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.tracker_input.read(cx).value().to_string();
        let url = raw.trim().to_string();
        if url.is_empty() {
            return;
        }
        let mut current: Vec<String> = self
            .snapshot
            .as_ref()
            .and_then(|s| s.options.get("bt-tracker").and_then(Value::as_str))
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        if !current.contains(&url) {
            current.push(url);
        }
        let mut map = Map::new();
        map.insert("bt-tracker".into(), Value::String(current.join(",")));
        self.tracker_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.apply_options(map, window, cx);
    }

    fn save_options_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut map = Map::new();
        let fields = [
            (
                "max-download-limit",
                self.dl_limit_input.read(cx).value().to_string(),
            ),
            (
                "max-upload-limit",
                self.ul_limit_input.read(cx).value().to_string(),
            ),
            ("split", self.split_input.read(cx).value().to_string()),
            (
                "seed-ratio",
                self.seed_ratio_input.read(cx).value().to_string(),
            ),
            (
                "seed-time",
                self.seed_time_input.read(cx).value().to_string(),
            ),
        ];
        for (k, v) in fields {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                map.insert(k.to_string(), Value::String(trimmed.to_string()));
            }
        }
        self.apply_options(map, window, cx);
    }
}

impl Render for TaskDetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let tabs = [
            (DetailTab::Overview, t.t("task.general")),
            (DetailTab::Files, t.t("task.files")),
            (DetailTab::Peers, t.t("task.peers")),
            (DetailTab::Trackers, t.t("task.trackers")),
            (DetailTab::Options, t.t("task.options")),
        ];

        let mut tab_bar = h_flex()
            .gap_1()
            .border_b_1()
            .border_color(palette.border)
            .px_4()
            .pb_2();
        for (tb, label) in tabs {
            let active = self.tab == tb;
            tab_bar = tab_bar.child(
                div()
                    .id(SharedString::from(format!("detail-tab-{tb:?}")))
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
                    .child(label),
            );
        }

        let header_title = self
            .snapshot
            .as_ref()
            .map(|s| task_name(&s.task))
            .unwrap_or_else(|| self.gid.clone());

        let mut body = v_flex().flex_1().overflow_hidden().p_4().gap_3();

        if let Some(snap) = &self.snapshot {
            match self.tab {
                DetailTab::Overview => {
                    let task = &snap.task;
                    let status = task_status(task);
                    let accent = status_accent(status, palette.is_dark);
                    let total = task_u64(task, "totalLength");
                    let done = task_u64(task, "completedLength");
                    let dl = task_u64(task, "downloadSpeed");
                    let ul = task_u64(task, "uploadSpeed");
                    let conns = task_u64(task, "connections");
                    let prog = task_progress(task);
                    let dir = task.get("dir").and_then(Value::as_str).unwrap_or("");
                    let info_hash = task.get("infoHash").and_then(Value::as_str).unwrap_or("");
                    let primary_path = task_primary_path(task);

                    let max_speed = snap
                        .download_history
                        .iter()
                        .chain(snap.upload_history.iter())
                        .copied()
                        .max()
                        .unwrap_or(1)
                        .max(1);

                    let mut chart_bars = h_flex()
                        .w_full()
                        .h(px(72.))
                        .items_end()
                        .gap(px(2.))
                        .p_2()
                        .rounded_md()
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border);
                    let sample_count = snap.download_history.len().max(1);
                    for i in 0..sample_count {
                        let v = snap.download_history.get(i).copied().unwrap_or(0);
                        let frac = (v as f32 / max_speed as f32).clamp(0.04, 1.0);
                        chart_bars = chart_bars.child(
                            div()
                                .flex_1()
                                .h(gpui_kit::relative(frac))
                                .rounded_t_sm()
                                .bg(palette.primary),
                        );
                    }

                    body = body
                        .child(
                            v_flex()
                                .p_3()
                                .rounded_lg()
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap_2()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_semibold()
                                                .text_color(accent)
                                                .child(format!(
                                                    "{} • {} • {:.1}%",
                                                    task_protocol_label(task),
                                                    status,
                                                    prog * 100.0
                                                )),
                                        )
                                        .child(div().text_xs().text_color(palette.text_2).child(
                                            format!(
                                                "{} / {}",
                                                bytes_to_size(done),
                                                bytes_to_size(total)
                                            ),
                                        )),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(6.))
                                        .rounded_full()
                                        .bg(palette.surface_2)
                                        .overflow_hidden()
                                        .child(
                                            div().h_full().w(gpui_kit::relative(prog)).bg(accent),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_xs()
                                        .text_color(palette.text_2)
                                        .child(format!(
                                            "↓ {}/s   ↑ {}/s",
                                            bytes_to_size(dl),
                                            bytes_to_size(ul)
                                        ))
                                        .child(format!("Connections: {conns}")),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(palette.text_2)
                                        .child("60s Speed History"),
                                )
                                .child(chart_bars),
                        );

                    if !snap.piece_grid.is_empty() {
                        let mut grid = h_flex()
                            .flex_wrap()
                            .gap(px(2.))
                            .p_2()
                            .rounded_md()
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border);
                        for &level in &snap.piece_grid {
                            grid = grid.child(
                                div()
                                    .w(px(10.))
                                    .h(px(10.))
                                    .rounded(px(2.))
                                    .bg(piece_heat_color(level, palette.is_dark)),
                            );
                        }
                        body = body.child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_medium()
                                        .text_color(palette.text_2)
                                        .child("Piece Heat-Grid"),
                                )
                                .child(grid),
                        );
                    }

                    let mut meta = v_flex()
                        .p_3()
                        .rounded_lg()
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap_1p5()
                        .text_xs()
                        .child(meta_row("GID", task_gid(task), palette))
                        .child(meta_row("Directory", dir, palette));
                    if !info_hash.is_empty() {
                        meta = meta.child(meta_row("InfoHash", info_hash, palette));
                    }

                    body = body.child(meta).child(
                        h_flex()
                            .gap_2()
                            .when_some(primary_path, |row, path| {
                                let p1 = path.clone();
                                let p2 = path;
                                row.child(
                                    Button::new("detail-open-file")
                                        .small()
                                        .icon(IconName::ExternalLink)
                                        .label(t.t("task.open-file"))
                                        .on_click(move |_, _, _| {
                                            let _ = crate::shell::os_services::open_path(
                                                std::path::Path::new(&p1),
                                            );
                                        }),
                                )
                                .child(
                                    Button::new("detail-reveal")
                                        .small()
                                        .icon(IconName::FolderOpen)
                                        .label(t.t("task.show-in-folder"))
                                        .on_click(move |_, _, _| {
                                            let _ = crate::shell::os_services::reveal_in_folder(
                                                std::path::Path::new(&p2),
                                            );
                                        }),
                                )
                            })
                            .child(
                                Button::new("detail-refresh")
                                    .small()
                                    .icon(IconName::RefreshCw)
                                    .label(t.t("task.refresh-list"))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.refresh(window, cx);
                                    })),
                            ),
                    );
                }
                DetailTab::Files => {
                    let query = self.file_filter_input.read(cx).value().to_ascii_lowercase();
                    let files = snap
                        .task
                        .get("files")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut list = v_flex().gap_1().flex_1().overflow_hidden();
                    for (idx, f) in files.iter().enumerate() {
                        let one_based = idx + 1;
                        let path = f.get("path").and_then(Value::as_str).unwrap_or("");
                        if !query.is_empty() && !path.to_ascii_lowercase().contains(&query) {
                            continue;
                        }
                        let len = task_u64(f, "length");
                        let done = task_u64(f, "completedLength");
                        let checked = self.selected_file_indices.contains(&one_based);
                        list = list.child(
                            h_flex()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(palette.surface_1)
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    Checkbox::new(SharedString::from(format!(
                                        "file-cb-{one_based}"
                                    )))
                                    .checked(checked)
                                    .label(
                                        std::path::Path::new(path)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or(path)
                                            .to_string(),
                                    )
                                    .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                        if *val {
                                            this.selected_file_indices.insert(one_based);
                                        } else {
                                            this.selected_file_indices.remove(&one_based);
                                        }
                                        cx.notify();
                                    })),
                                )
                                .child(div().text_xs().text_color(palette.text_2).child(format!(
                                    "{} / {}",
                                    bytes_to_size(done),
                                    bytes_to_size(len)
                                ))),
                        );
                    }
                    body = body
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.file_filter_input)))
                                .child(
                                    Button::new("apply-file-selection")
                                        .primary()
                                        .small()
                                        .label(t.t("preferences.save"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_file_selection(window, cx);
                                        })),
                                ),
                        )
                        .child(list);
                }
                DetailTab::Peers => {
                    let mut list = v_flex().gap_1();
                    if snap.peers.is_empty() {
                        list = list.child(
                            div()
                                .text_xs()
                                .text_color(palette.text_2)
                                .child("No active peers"),
                        );
                    } else {
                        for peer in snap.peers.iter().take(40) {
                            let ip = peer.get("ip").and_then(Value::as_str).unwrap_or("?");
                            let port = peer.get("port").and_then(Value::as_str).unwrap_or("");
                            let dl = task_u64(peer, "downloadSpeed");
                            let ul = task_u64(peer, "uploadSpeed");
                            let client = peer.get("client").and_then(Value::as_str).unwrap_or("");
                            list = list.child(
                                h_flex()
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded_md()
                                    .bg(palette.surface_1)
                                    .justify_between()
                                    .text_xs()
                                    .child(format!("{ip}:{port}  {client}"))
                                    .child(format!(
                                        "↓ {}/s  ↑ {}/s",
                                        bytes_to_size(dl),
                                        bytes_to_size(ul)
                                    )),
                            );
                        }
                    }
                    body = body.child(list);
                }
                DetailTab::Trackers => {
                    let trackers: Vec<String> = snap
                        .task
                        .get("bittorrent")
                        .and_then(|b| b.get("announceList"))
                        .and_then(Value::as_array)
                        .map(|tiers| {
                            tiers
                                .iter()
                                .flat_map(|t| t.as_array().into_iter().flatten())
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut list = v_flex().gap_1();
                    for tr in trackers.iter().take(40) {
                        list = list.child(
                            div()
                                .px_2p5()
                                .py_1()
                                .rounded_md()
                                .bg(palette.surface_1)
                                .text_xs()
                                .text_color(palette.text_1)
                                .child(tr.clone()),
                        );
                    }
                    if trackers.is_empty() {
                        list = list.child(
                            div()
                                .text_xs()
                                .text_color(palette.text_2)
                                .child("No trackers"),
                        );
                    }
                    body = body
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(Input::new(&self.tracker_input)))
                                .child(
                                    Button::new("add-tracker-btn")
                                        .primary()
                                        .small()
                                        .label(t.t("task.add"))
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_tracker(window, cx);
                                        })),
                                ),
                        )
                        .child(list);
                }
                DetailTab::Options => {
                    body = body
                        .child(option_field(
                            "Max Download Speed (bytes/s)",
                            &self.dl_limit_input,
                            palette,
                        ))
                        .child(option_field(
                            "Max Upload Speed (bytes/s)",
                            &self.ul_limit_input,
                            palette,
                        ))
                        .child(option_field(
                            "Split Connections",
                            &self.split_input,
                            palette,
                        ))
                        .child(option_field("Seed Ratio", &self.seed_ratio_input, palette))
                        .child(option_field(
                            "Seed Time (min)",
                            &self.seed_time_input,
                            palette,
                        ))
                        .child(
                            Button::new("save-task-opts")
                                .primary()
                                .small()
                                .label(t.t("preferences.save"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_options_tab(window, cx);
                                })),
                        );
                }
            }
        } else {
            body = body.child(
                div()
                    .text_sm()
                    .text_color(palette.text_2)
                    .child("Loading..."),
            );
        }

        if let Some(notice) = &self.status_notice {
            body = body.child(
                div()
                    .text_xs()
                    .text_color(palette.primary)
                    .child(notice.clone()),
            );
        }

        let _ = window;

        v_flex()
            .w(px(460.))
            .h_full()
            .flex_shrink_0()
            .bg(palette.bg)
            .border_l_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .text_sm()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(header_title),
                    )
                    .child(
                        Button::new("detail-close-btn")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_close)(window, cx);
                            })),
                    ),
            )
            .child(tab_bar)
            .child(body)
    }
}

fn meta_row(label: &str, value: &str, palette: RisukoPalette) -> impl IntoElement {
    h_flex()
        .justify_between()
        .gap_3()
        .child(div().text_color(palette.text_2).child(label.to_string()))
        .child(
            div()
                .flex_1()
                .overflow_hidden()
                .text_color(palette.text_1)
                .child(value.to_string()),
        )
}

fn option_field(
    label: &str,
    state: &Entity<InputState>,
    palette: RisukoPalette,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(palette.text_2)
                .child(label.to_string()),
        )
        .child(Input::new(state))
}
