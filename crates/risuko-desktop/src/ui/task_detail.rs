use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, rgb, Context, Div, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use super::model::{TaskDetailModel, TaskItem, TaskToggleOp};
use super::motion::{mo_enter, EnterPreset};
use super::theme::RisukoPalette;
use super::toast::{self, spawn_core_outcome, spawn_core_result, CoreOutcome};
use super::widgets::{
    card_box, pill_badge, progress_bar, segmented_tabs, speed_line_chart, status_banner, IconBtn,
    SegTabItem, UiBtn,
};
use super::{piece_heat_color, BoxUiAction};

const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts",
];
const AUDIO_EXTS: &[&str] = &["mp3", "flac", "wav", "aac", "ogg", "m4a", "opus", "wma"];
const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "gif", "webp", "bmp", "svg", "avif"];
const DOC_EXTS: &[&str] = &[
    "pdf", "doc", "docx", "txt", "md", "epub", "xls", "xlsx", "ppt", "pptx",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    General,
    Activity,
    Trackers,
    Peers,
    Files,
}

impl DetailTab {
    fn meta(self) -> (&'static str, IconName) {
        match self {
            Self::General => ("task.detail-tab-general", IconName::Info),
            Self::Activity => ("task.detail-tab-activity", IconName::Activity),
            Self::Trackers => ("task.detail-tab-trackers", IconName::Radio),
            Self::Peers => ("task.detail-tab-peers", IconName::Users),
            Self::Files => ("task.detail-tab-files", IconName::Files),
        }
    }
}

pub struct TaskDetailPanel {
    core: Arc<RisukoCore>,
    gid: String,
    tab: DetailTab,
    model: Option<TaskDetailModel>,
    initial_files: BTreeSet<usize>,
    selected_files: BTreeSet<usize>,
    refresh_seq: u64,
    pending_refresh: Option<u64>,
    save_seq: u64,
    saving_files: Option<u64>,
    inline_mode: bool,
    poll_running: bool,
    on_close: BoxUiAction,
    on_mutated: BoxUiAction,
}

impl TaskDetailPanel {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
        on_mutated: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> Self {
        let mut panel = Self {
            core,
            gid,
            tab: DetailTab::General,
            model: None,
            initial_files: BTreeSet::new(),
            selected_files: BTreeSet::new(),
            refresh_seq: 0,
            pending_refresh: None,
            save_seq: 0,
            saving_files: None,
            inline_mode: false,
            poll_running: false,
            on_close: Box::new(on_close),
            on_mutated: Box::new(on_mutated),
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn set_inline_mode(&mut self, inline: bool) {
        self.inline_mode = inline;
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .model
            .as_ref()
            .is_some_and(|m| m.task.status.is_active_or_waiting());
        if self.poll_running || !active {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let keep = this
                .update_in(cx, |p, w, cx| {
                    let active = p
                        .model
                        .as_ref()
                        .is_some_and(|m| m.task.status.is_active_or_waiting());
                    if active {
                        if p.pending_refresh.is_none() {
                            p.refresh(w, cx);
                        }
                        true
                    } else {
                        p.poll_running = false;
                        false
                    }
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        self.pending_refresh = Some(seq);
        let gid = self.gid.clone();
        spawn_core_outcome(
            &self.core,
            move |c| async move { c.task_detail(&gid).await },
            window,
            cx,
            move |p, res, w, cx| {
                if p.refresh_seq != seq {
                    return;
                }
                p.pending_refresh = None;
                match res {
                    CoreOutcome::Ok(snap) => {
                        let model = TaskDetailModel::from(snap);
                        if p.model.is_none() {
                            p.selected_files = model
                                .task
                                .files
                                .iter()
                                .filter(|f| f.selected)
                                .map(|f| f.index)
                                .collect();
                            p.initial_files = p.selected_files.clone();
                        }
                        p.model = Some(model);
                        p.ensure_active_poll(w, cx);
                        cx.notify();
                    }
                    CoreOutcome::Cancelled => {
                        cx.notify();
                    }
                    CoreOutcome::Err(e) => {
                        toast::error(e, w, cx);
                        p.model = None;
                        (p.on_close)(w, cx);
                        cx.notify();
                    }
                }
            },
        );
    }

    fn toggle_category(&mut self, exts: &[&str], cx: &mut Context<Self>) {
        let Some(model) = &self.model else { return };
        let matching: Vec<usize> = model
            .task
            .files
            .iter()
            .filter_map(|f| {
                let ext = Path::new(&f.path)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                exts.contains(&ext.as_str()).then_some(f.index)
            })
            .collect();
        if matching.is_empty() {
            return;
        }
        let all_sel = matching.iter().all(|i| self.selected_files.contains(i));
        for idx in matching {
            if all_sel {
                self.selected_files.remove(&idx);
            } else {
                self.selected_files.insert(idx);
            }
        }
        cx.notify();
    }

    fn apply_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_files.is_some() {
            return;
        }
        if self.selected_files.is_empty() {
            toast::warning(self.core.i18n().t("task.select-at-least-one"), window, cx);
            return;
        }
        let submitted = self.selected_files.clone();
        let spec: String = submitted
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut map = Map::new();
        map.insert("select-file".into(), Value::String(spec));
        self.save_seq = self.save_seq.wrapping_add(1);
        let req_id = self.save_seq;
        self.saving_files = Some(req_id);
        cx.notify();
        let gid = self.gid.clone();
        spawn_core_result(
            &self.core,
            move |c| async move { c.change_task_option(&gid, map).await },
            window,
            cx,
            move |p, res, w, cx| {
                if p.saving_files != Some(req_id) {
                    return;
                }
                p.saving_files = None;
                match res {
                    Ok(()) => {
                        p.initial_files = submitted;
                        toast::success(p.core.i18n().t("task.edit-success"), w, cx);
                        p.refresh(w, cx);
                        (p.on_mutated)(w, cx);
                    }
                    Err(e) => toast::error(e, w, cx),
                }
                cx.notify();
            },
        );
    }

    fn toggle_task(
        &mut self,
        op: TaskToggleOp,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let gid = self.gid.clone();
        spawn_core_result(
            &self.core,
            move |c| async move {
                match op {
                    TaskToggleOp::StopSeeding | TaskToggleOp::Pause => {
                        c.pause_task(&gid).await.map(|_| ())
                    }
                    TaskToggleOp::StartNow => c.start_task_now(&gid).await,
                    TaskToggleOp::Resume => c.unpause_task(&gid).await.map(|_| ()),
                    TaskToggleOp::Restart => c.restart_task(&gid).await.map(|_| ()),
                }
            },
            window,
            cx,
            move |p, res, w, cx| {
                let t = p.core.i18n();
                match res {
                    Ok(_) => {
                        let msg = match op {
                            TaskToggleOp::StopSeeding => t.t("task.bt-stopping-seeding-tip"),
                            TaskToggleOp::Pause => {
                                t.t_args("task.download-pause-message", &[("taskName", &name)])
                            }
                            TaskToggleOp::StartNow
                            | TaskToggleOp::Resume
                            | TaskToggleOp::Restart => {
                                t.t_args("task.download-start-message", &[("taskName", &name)])
                            }
                        };
                        toast::info(msg, w, cx);
                    }
                    Err(_) => {
                        let key = match op {
                            TaskToggleOp::StopSeeding | TaskToggleOp::Pause => {
                                "task.pause-task-fail"
                            }
                            TaskToggleOp::StartNow => "task.start-now-fail",
                            TaskToggleOp::Resume | TaskToggleOp::Restart => "task.resume-task-fail",
                        };
                        toast::error(t.t_args(key, &[("taskName", &name)]), w, cx);
                    }
                }
                p.refresh(w, cx);
                (p.on_mutated)(w, cx);
            },
        );
    }

    fn render_general(
        &self,
        task: &TaskItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut col = v_flex().gap(px(10.));
        col = col.child(
            card_box(palette)
                .gap(px(8.))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_1)
                                .child(task.name.clone()),
                        )
                        .child(pill_badge(
                            task.status.badge_text(),
                            task.status.dot_color(&palette),
                            palette.surface_2,
                        )),
                )
                .child(progress_bar(
                    task.progress(),
                    task.status.bar_color(&palette),
                    5.,
                    palette,
                ))
                .child(
                    h_flex()
                        .justify_between()
                        .text_size(px(11.5))
                        .text_color(palette.text_2)
                        .child(format!(
                            "{} / {}",
                            bytes_to_size(task.completed_length),
                            bytes_to_size(task.total_length)
                        ))
                        .child(format!("{:.1}%", task.progress() * 100.0)),
                ),
        );
        if let Some(err) = task.status.error_message() {
            col = col.child(status_banner(err.to_string(), true, palette));
        }

        let dir = task.dir.clone();
        let mut rows = card_box(palette)
            .gap(px(8.))
            .child(kv_row(
                t.t("task.task-gid"),
                task.gid.clone(),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-dir"),
                dir.clone(),
                (!dir.is_empty()).then(|| {
                    IconBtn::new("detail-reveal-dir", IconName::FolderOpen)
                        .size_px(24., 12.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            toast::reveal_folder(&dir, &this.core.i18n(), w, cx);
                        }))
                        .render(palette)
                }),
                palette,
            ));
        if let Some(hash) = task.info_hash.clone() {
            let h_copy = hash.clone();
            rows = rows.child(kv_row(
                t.t("task.task-info-hash"),
                hash,
                Some(
                    IconBtn::new("detail-copy-hash", IconName::Copy)
                        .size_px(24., 12.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let ok = this.core.i18n().t("share.copied");
                            toast::copy_text(&this.core, h_copy.clone(), ok, w, cx);
                        }))
                        .render(palette),
                ),
                palette,
            ));
        }
        if let Some(comment) = task.comment.clone() {
            rows = rows.child(kv_row(
                t.t("task.task-bittorrent-comment"),
                comment,
                None,
                palette,
            ));
        }
        col.child(rows)
    }

    fn render_activity(&self, model: &TaskDetailModel, t: &I18n, palette: RisukoPalette) -> Div {
        let task = &model.task;
        let dl_col: gpui_kit::Hsla = rgb(0x39d353).into();
        let stats = card_box(palette)
            .gap(px(6.))
            .child(kv_row(
                t.t("task.task-download-speed"),
                format!("{}/s", bytes_to_size(task.download_speed)),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-upload-speed"),
                format!("{}/s", bytes_to_size(task.upload_speed)),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-connections"),
                task.connections.to_string(),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-num-seeders"),
                task.num_seeders.to_string(),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-upload-length"),
                bytes_to_size(task.upload_length),
                None,
                palette,
            ))
            .child(kv_row(
                t.t("task.task-ratio"),
                if task.completed_length > 0 {
                    format!(
                        "{:.2}",
                        task.upload_length as f64 / task.completed_length as f64
                    )
                } else {
                    "0.00".to_string()
                },
                None,
                palette,
            ));

        let chart = card_box(palette)
            .gap(px(6.))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_medium()
                    .text_color(palette.text_2)
                    .child(t.t("task.task-speed-trend-aria-label")),
            )
            .child(speed_line_chart(
                &model.download_history,
                &model.upload_history,
                dl_col,
                palette.primary,
                palette.border,
                px(100.),
            ));

        let mut col = v_flex().gap(px(10.)).child(stats).child(chart);
        if !model.piece_grid.is_empty() {
            let mut grid = h_flex().flex_wrap().gap(px(2.));
            for &lvl in model.piece_grid.iter().take(240) {
                grid = grid.child(
                    div()
                        .w(px(7.))
                        .h(px(7.))
                        .rounded(px(2.))
                        .bg(piece_heat_color(lvl, palette.is_dark)),
                );
            }
            col = col.child(card_box(palette).gap(px(6.)).child(grid));
        }
        col
    }

    fn render_trackers(
        &self,
        task: &TaskItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let all = task.trackers.join("\n");
        let mut col = v_flex().gap(px(8.)).child(
            h_flex().justify_end().child(
                UiBtn::new("copy-all-trackers", t.t("task.copy-link"))
                    .icon(IconName::Copy)
                    .disabled(task.trackers.is_empty())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        let ok = this.core.i18n().t("share.copied");
                        toast::copy_text(&this.core, all.clone(), ok, w, cx);
                    }))
                    .render(palette, cx),
            ),
        );
        for tr in &task.trackers {
            col = col.child(
                div()
                    .px(px(10.))
                    .py(px(6.))
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .text_size(px(11.5))
                    .text_color(palette.text_2)
                    .truncate()
                    .child(tr.clone()),
            );
        }
        col
    }

    fn render_peers(&self, model: &TaskDetailModel, t: &I18n, palette: RisukoPalette) -> Div {
        if model.peers.is_empty() {
            return v_flex().py(px(24.)).items_center().child(
                div()
                    .text_size(px(12.5))
                    .text_color(palette.text_3)
                    .child(t.t("task.no-peers")),
            );
        }
        let mut col = v_flex().gap(px(6.));
        for p in &model.peers {
            col = col.child(
                card_box(palette)
                    .p(px(10.))
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .justify_between()
                            .text_size(px(12.))
                            .child(
                                div()
                                    .font_medium()
                                    .text_color(palette.text_1)
                                    .child(format!("{}:{}", p.ip, p.port)),
                            )
                            .child(div().text_color(palette.text_3).child(p.client.clone())),
                    )
                    .child(
                        h_flex()
                            .gap(px(10.))
                            .text_size(px(11.))
                            .text_color(palette.text_2)
                            .child(format!("↓ {}/s", bytes_to_size(p.download_speed)))
                            .child(format!("↑ {}/s", bytes_to_size(p.upload_speed))),
                    ),
            );
        }
        col
    }

    fn render_files(&self, task: &TaskItem, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut filters = h_flex().gap(px(4.));
        for (id, icon, exts) in [
            ("filter-video-files", IconName::Video, VIDEO_EXTS),
            ("filter-audio-files", IconName::Headphones, AUDIO_EXTS),
            ("filter-image-files", IconName::Image, IMAGE_EXTS),
            ("filter-doc-files", IconName::FileText, DOC_EXTS),
        ] {
            filters = filters.child(
                IconBtn::new(id, icon)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_category(exts, cx)))
                    .render(palette),
            );
        }
        let mut list = v_flex().gap(px(4.)).child(filters);
        for f in &task.files {
            let idx = f.index;
            let checked = self.selected_files.contains(&idx);
            list = list.child(
                h_flex()
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        Checkbox::new(SharedString::from(format!("file-cb-{idx}")))
                            .checked(checked)
                            .label(f.name.clone())
                            .on_click(cx.listener(move |this, val: &bool, _, cx| {
                                if *val {
                                    this.selected_files.insert(idx);
                                } else {
                                    this.selected_files.remove(&idx);
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_3)
                            .flex_shrink_0()
                            .child(bytes_to_size(f.length)),
                    ),
            );
        }
        list
    }
}

fn kv_row(
    label: String,
    value: String,
    extra: Option<gpui_kit::AnyElement>,
    palette: RisukoPalette,
) -> Div {
    h_flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .text_size(px(12.))
        .child(
            div()
                .text_color(palette.text_3)
                .flex_shrink_0()
                .child(label),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(div().text_color(palette.text_1).truncate().child(value))
                .when_some(extra, |el, x| el.child(x)),
        )
}

impl TaskDetailPanel {
    fn render_footer(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        if self.selected_files != self.initial_files {
            return h_flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    UiBtn::new("detail-files-discard", t.t("app.reset"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selected_files = this.initial_files.clone();
                            cx.notify();
                        }))
                        .render(palette, cx),
                )
                .child(
                    UiBtn::new("detail-files-save", t.t("app.save"))
                        .primary()
                        .loading(self.saving_files.is_some())
                        .on_click(cx.listener(|this, _, w, cx| this.apply_file_selection(w, cx)))
                        .render(palette, cx),
                );
        }
        let task_opt = self.model.as_ref().map(|m| &m.task);
        let op = task_opt.map(|tk| tk.status.primary_toggle_op());
        let name = task_opt.map(|tk| tk.name.clone()).unwrap_or_default();
        let path = task_opt.and_then(|tk| tk.primary_path.clone());
        let uri = task_opt.and_then(|tk| tk.copy_uri.clone());
        h_flex()
            .gap(px(4.))
            .when_some(op, |row, op| {
                let icon = match op {
                    TaskToggleOp::StopSeeding => IconName::Square,
                    TaskToggleOp::Pause => IconName::Pause,
                    TaskToggleOp::StartNow | TaskToggleOp::Resume => IconName::Play,
                    TaskToggleOp::Restart => IconName::RotateCw,
                };
                row.child(
                    IconBtn::new("detail-act-toggle", icon)
                        .size_px(28., 14.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.toggle_task(op, name.clone(), w, cx);
                        }))
                        .render(palette),
                )
            })
            .when_some(path, |row, p| {
                row.child(
                    IconBtn::new("detail-act-folder", IconName::FolderOpen)
                        .size_px(28., 14.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            toast::reveal_folder(&p, &this.core.i18n(), w, cx);
                        }))
                        .render(palette),
                )
            })
            .when_some(uri, |row, u| {
                row.child(
                    IconBtn::new("detail-act-copy", IconName::Copy)
                        .size_px(28., 14.)
                        .on_click(cx.listener(move |this, _, w, cx| {
                            let ok = this.core.i18n().t("task.copy-link-success");
                            toast::copy_text(&this.core, u.clone(), ok, w, cx);
                        }))
                        .render(palette),
                )
            })
            .child(
                IconBtn::new("detail-act-refresh", IconName::RefreshCw)
                    .size_px(28., 14.)
                    .on_click(cx.listener(|this, _, w, cx| this.refresh(w, cx)))
                    .render(palette),
            )
    }
}

impl Render for TaskDetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let is_bt = self.model.as_ref().is_some_and(|m| m.task.is_bt);
        let tabs: &[DetailTab] = if is_bt {
            &[
                DetailTab::General,
                DetailTab::Activity,
                DetailTab::Trackers,
                DetailTab::Peers,
                DetailTab::Files,
            ]
        } else {
            &[DetailTab::General, DetailTab::Activity, DetailTab::Files]
        };
        if !tabs.contains(&self.tab) {
            self.tab = DetailTab::General;
        }
        let active_idx = tabs.iter().position(|&tb| tb == self.tab).unwrap_or(0);
        let tab_items: Vec<SegTabItem> = tabs
            .iter()
            .copied()
            .map(|tb| {
                let (key, icon) = tb.meta();
                SegTabItem::new(
                    SharedString::from(format!("detail-tab-{tb:?}")),
                    t.t(key),
                    cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }),
                )
                .icon(icon)
            })
            .collect();

        let body = if let Some(model) = &self.model {
            let content = match self.tab {
                DetailTab::General => self.render_general(&model.task, &t, palette, cx),
                DetailTab::Activity => self.render_activity(model, &t, palette),
                DetailTab::Trackers => self.render_trackers(&model.task, &t, palette, cx),
                DetailTab::Peers => self.render_peers(model, &t, palette),
                DetailTab::Files => self.render_files(&model.task, palette, cx),
            };
            mo_enter(
                content,
                SharedString::from(format!("detail-body-{:?}", self.tab)),
                EnterPreset::TabEnter,
                cx,
            )
        } else {
            div().into_any_element()
        };

        v_flex()
            .w_full()
            .h_full()
            .bg(palette.bg)
            .when(self.inline_mode && !rtl, |el| el.border_l_1())
            .when(self.inline_mode && rtl, |el| el.border_r_1())
            .border_color(palette.border)
            .child(
                h_flex()
                    .px(px(14.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.task-detail-title")),
                    )
                    .child(
                        IconBtn::new("detail-close-btn", IconName::X)
                            .on_click(cx.listener(|this, _, w, cx| (this.on_close)(w, cx)))
                            .render(palette),
                    ),
            )
            .child(div().px(px(12.)).pt(px(10.)).child(segmented_tabs(
                "detail-tab-pill",
                active_idx,
                tab_items,
                rtl,
                palette,
                window,
                cx,
            )))
            .child(
                v_flex()
                    .id("detail-scroll-body")
                    .flex_1()
                    .overflow_y_scroll()
                    .p(px(12.))
                    .child(body),
            )
            .child(
                h_flex()
                    .px(px(12.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(palette.border)
                    .child(self.render_footer(&t, palette, cx)),
            )
    }
}
