mod activity;
mod files;
mod general;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, LogicalStyledExt as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, Bounds, Context, Div, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};

use crate::ui::action::{Dispatch, WorkspaceAction};
use crate::ui::model::{
    BackgroundRefreshMode, DesktopConfig, TaskDetailModel, TaskItem, TaskStatus, TaskToggleOp,
};
use crate::ui::motion::{mo_enter, EnterPreset};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, tabular_nums, RisukoPalette};
use crate::ui::toast::{self, spawn_core_outcome, spawn_core_result, CoreOutcome};
use crate::ui::widgets::{card_box, pill_badge, segmented_tabs, IconBtn, SegTabItem, UiBtn};
use crate::ui::BoxUiAction;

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
            Self::Trackers => ("task.detail-tab-trackers", IconName::Radar),
            Self::Peers => ("task.detail-tab-peers", IconName::Users),
            Self::Files => ("task.detail-tab-files", IconName::Files),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeaderTitle {
    Shown,
    Travelling,
}

pub struct TaskDetailPanel {
    pub(super) core: Arc<RisukoCore>,
    gid: String,
    tab: DetailTab,
    pub(super) model: Option<TaskDetailModel>,
    initial_files: BTreeSet<usize>,
    pub(super) selected_files: BTreeSet<usize>,
    last_file_count: usize,
    refresh_seq: u64,
    pending_refresh: Option<u64>,
    save_seq: u64,
    saving_files: Option<u64>,
    inline_mode: bool,
    header_title: HeaderTitle,
    title_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    poll_running: bool,
    closed: bool,
    background_refresh: BackgroundRefreshMode,
    dispatch: Dispatch,
    on_close: BoxUiAction,
    on_mutated: BoxUiAction,
}

impl TaskDetailPanel {
    #[expect(
        clippy::too_many_arguments,
        reason = "constructs task detail with core, initial preview, callbacks, and GPUI context"
    )]
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        initial_task: Option<TaskItem>,
        dispatch: Dispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
        on_mutated: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> Self {
        let (model, selected_files, last_file_count) = if let Some(task) = initial_task {
            let sel: BTreeSet<usize> = task
                .files
                .iter()
                .filter(|f| f.selected)
                .map(|f| f.index)
                .collect();
            let count = task.files.len();
            let m = TaskDetailModel {
                task,
                peers: Vec::new(),
                options: Value::Null,
                download_history: Vec::new(),
                upload_history: Vec::new(),
                piece_grid: Vec::new(),
            };
            (Some(m), sel, count)
        } else {
            (None, BTreeSet::new(), 0)
        };
        let background_refresh = DesktopConfig::load(&core).background_refresh;
        let mut panel = Self {
            core,
            gid,
            tab: DetailTab::General,
            model,
            initial_files: selected_files.clone(),
            selected_files,
            last_file_count,
            refresh_seq: 0,
            pending_refresh: None,
            save_seq: 0,
            saving_files: None,
            inline_mode: false,
            header_title: HeaderTitle::Shown,
            title_bounds: Rc::default(),
            poll_running: false,
            closed: false,
            background_refresh,
            dispatch,
            on_close: Box::new(on_close),
            on_mutated: Box::new(on_mutated),
        };
        panel.refresh(window, cx);
        panel
    }

    pub fn gid(&self) -> &str {
        &self.gid
    }

    pub fn is_record(&self) -> bool {
        self.model
            .as_ref()
            .is_some_and(|m| m.task.status.is_record())
    }

    pub fn copy_uri(&self) -> Option<String> {
        self.model.as_ref().and_then(|m| m.task.copy_uri.clone())
    }

    pub fn set_presentation(&mut self, inline: bool, title: HeaderTitle) {
        self.inline_mode = inline;
        self.header_title = title;
    }

    pub fn title_bounds(&self) -> Option<Bounds<Pixels>> {
        self.title_bounds.get()
    }

    pub fn task(&self) -> Option<&TaskItem> {
        self.model.as_ref().map(|m| &m.task)
    }

    pub fn set_background_refresh(&mut self, mode: BackgroundRefreshMode) {
        self.background_refresh = mode;
    }

    pub fn stop_polling(&mut self) {
        self.closed = true;
        self.poll_running = false;
    }

    fn should_poll(&self) -> bool {
        if self.closed {
            return false;
        }
        self.model.as_ref().is_some_and(|m| {
            m.task.status.is_active_or_waiting()
                || matches!(m.task.status, TaskStatus::Scheduled { .. })
        })
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || !self.should_poll() {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            let interval = this
                .read_with(cx, |p, _| {
                    if p.tab == DetailTab::Peers && p.model.as_ref().is_some_and(|m| m.task.is_bt) {
                        Duration::from_secs(3)
                    } else {
                        Duration::from_secs(1)
                    }
                })
                .unwrap_or(Duration::from_secs(1));
            cx.background_executor().timer(interval).await;
            let keep = this
                .update_in(cx, |p, w, cx| {
                    if !p.should_poll() {
                        p.poll_running = false;
                        return false;
                    }
                    if p.background_refresh.should_refresh_window(w) {
                        if p.pending_refresh.is_none() {
                            p.refresh(w, cx);
                        } else {
                            cx.notify();
                        }
                    }
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.closed {
            return;
        }
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        if self.pending_refresh.is_none() {
            self.query_detail(window, cx);
        }
    }

    fn should_drop_stale_detail(&self, superseded: bool, include_peers: bool) -> bool {
        superseded && (self.model.is_some() || (!include_peers && self.tab == DetailTab::Peers))
    }

    fn query_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_refresh = Some(self.refresh_seq);
        let gid = self.gid.clone();
        let include_peers = self.tab == DetailTab::Peers;
        spawn_core_outcome(
            &self.core,
            move |c| async move {
                c.task_detail_with_scopes(&gid, include_peers, false)
                    .await
                    .map(TaskDetailModel::from)
            },
            window,
            cx,
            move |p, res, w, cx| {
                let superseded = p.pending_refresh.take() != Some(p.refresh_seq);
                if p.closed {
                    return;
                }
                if superseded {
                    p.query_detail(w, cx);
                }
                let drop_stale = p.should_drop_stale_detail(superseded, include_peers);
                match res {
                    CoreOutcome::Ok(model) if !drop_stale => {
                        let dirty = p.selected_files != p.initial_files;
                        let count_changed = model.task.files.len() != p.last_file_count;
                        if p.model.is_none() || (!dirty && count_changed) {
                            p.selected_files = model
                                .task
                                .files
                                .iter()
                                .filter(|f| f.selected)
                                .map(|f| f.index)
                                .collect();
                            p.initial_files = p.selected_files.clone();
                            p.last_file_count = model.task.files.len();
                        }
                        p.model = Some(model);
                        p.ensure_active_poll(w, cx);
                        cx.notify();
                    }
                    CoreOutcome::Err(e) if !superseded => {
                        toast::error(e, w, cx);
                        p.model = None;
                        p.stop_polling();
                        (p.on_close)(w, cx);
                        cx.notify();
                    }
                    CoreOutcome::Ok(_) | CoreOutcome::Err(_) | CoreOutcome::Cancelled => {
                        cx.notify();
                    }
                }
            },
        );
    }

    fn apply_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving_files.is_some() {
            return;
        }
        if self.selected_files.is_empty() {
            toast::warning(self.core.i18n().t("task.select-at-least-one"), window, cx);
            return;
        }
        let all_selected = self.model.as_ref().is_some_and(|m| {
            !m.task.files.is_empty() && self.selected_files.len() == m.task.files.len()
        });
        let submitted = self.selected_files.clone();
        let spec = if all_selected {
            String::new()
        } else {
            submitted
                .iter()
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(",")
        };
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

    fn render_trackers(
        &self,
        task: &TaskItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let all = task.trackers.join("\n");
        let mut col = v_flex().gap(gap::PEER).child(
            h_flex().flex_row_dir(cx).justify_flex_end().child(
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
        for (idx, tr) in task.trackers.iter().enumerate() {
            let tr_click = tr.clone();
            let tr_tip = SharedString::from(tr.clone());
            col = col.child(
                div()
                    .id(SharedString::from(format!("detail-tracker-{idx}")))
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .bg(palette.surface_1)
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .hover(move |s| s.border_color(palette.border_strong).bg(palette.surface_2))
                    .font_family(mono_font_family())
                    .text_size(sp(11.5))
                    .text_color(palette.text_2)
                    .tooltip(move |w, cx| Tooltip::new(tr_tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        let ok = this.core.i18n().t("share.copied");
                        toast::copy_text(&this.core, tr_click.clone(), ok, w, cx);
                    }))
                    .child(tr.clone()),
            );
        }
        col
    }

    fn render_peer_card(p: &crate::ui::model::PeerItem, palette: RisukoPalette, cx: &App) -> Div {
        let mut card = card_box(palette).p(inset::WELL).gap(gap::BOUND).child(
            h_flex()
                .flex_row_dir(cx)
                .justify_between()
                .items_center()
                .gap(gap::PEER)
                .text_size(sp(12.))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::PEER)
                        .min_w_0()
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .font_medium()
                                .text_color(palette.text_1)
                                .truncate()
                                .child(format!("{}:{}", p.ip, p.port)),
                        )
                        .when(p.seeder, |el| {
                            el.child(pill_badge(
                                "SEED",
                                palette.status_seeding,
                                palette.status_seeding.opacity(0.14),
                            ))
                        }),
                )
                .child(
                    div()
                        .font_features(tabular_nums())
                        .font_medium()
                        .text_color(palette.primary)
                        .flex_shrink_0()
                        .child(format!("{}%", p.percent)),
                ),
        );
        if !p.client.is_empty() {
            card = card.child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .truncate()
                    .child(p.client.clone()),
            );
        }
        if p.download_speed > 0 || p.upload_speed > 0 {
            card = card.child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .text_size(sp(11.))
                    .font_features(tabular_nums())
                    .text_color(palette.text_2)
                    .child(format!("↓ {}/s", bytes_to_size(p.download_speed)))
                    .child(format!("↑ {}/s", bytes_to_size(p.upload_speed))),
            );
        }
        card
    }

    fn render_peers(
        &self,
        model: &TaskDetailModel,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if model.peers.is_empty() {
            return v_flex()
                .py(inset::EMPTY)
                .items_center()
                .child(
                    div()
                        .text_size(sp(12.5))
                        .text_color(palette.text_3)
                        .child(t.t("task.no-peers")),
                )
                .into_any_element();
        }
        if model.peers.len() > 40 {
            return div()
                .w_full()
                .h(px(360.))
                .child(
                    uniform_list(
                        "detail-peers-vlist",
                        model.peers.len(),
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            let pal = RisukoPalette::current(cx);
                            let Some(m) = this.model.as_ref() else {
                                return Vec::new();
                            };
                            range
                                .filter_map(|ix| m.peers.get(ix))
                                .map(|p| {
                                    div()
                                        .w_full()
                                        .pb(gap::PEER)
                                        .child(Self::render_peer_card(p, pal, cx))
                                })
                                .collect()
                        }),
                    )
                    .size_full(),
                )
                .into_any_element();
        }
        let mut col = v_flex().gap(gap::PEER);
        for p in &model.peers {
            col = col.child(Self::render_peer_card(p, palette, cx));
        }
        col.into_any_element()
    }

    fn detail_toggle_btn(
        &self,
        task: &TaskItem,
        t: &I18n,
        palette: RisukoPalette,
    ) -> gpui_kit::AnyElement {
        let op = task.status.primary_toggle_op();
        let (d_tog, g_tog, n_tog, is_comp) = (
            self.dispatch.clone(),
            task.gid.clone(),
            task.name.clone(),
            matches!(task.status, TaskStatus::Complete),
        );
        IconBtn::new("detail-act-toggle", op.icon())
            .size_px(28., 14.)
            .tooltip(t.t(op.label_key()))
            .on_click(move |ev, w, cx| {
                d_tog(
                    WorkspaceAction::ToggleTask {
                        gid: g_tog.clone(),
                        name: n_tog.clone(),
                        op,
                        show_restart_dialog: op == TaskToggleOp::Restart
                            && (is_comp || ev.modifiers().alt),
                    },
                    w,
                    cx,
                );
            })
            .render(palette)
    }

    fn render_footer_actions(
        &self,
        task: &TaskItem,
        t: &I18n,
        palette: RisukoPalette,
        cx: &App,
    ) -> Div {
        let mut row = h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(self.detail_toggle_btn(task, t, palette));
        if task.status.can_edit() {
            let (d, g) = (self.dispatch.clone(), task.gid.clone());
            row = row.child(
                IconBtn::new("detail-act-edit", IconName::Pencil)
                    .size_px(28., 14.)
                    .tooltip(t.t("task.edit-task"))
                    .on_click(move |_, w, cx| d(WorkspaceAction::EditTask(g.clone()), w, cx))
                    .render(palette),
            );
        }
        if task.status.can_schedule() && !task.is_bt {
            let (d, g) = (self.dispatch.clone(), task.gid.clone());
            let key = if matches!(task.status, TaskStatus::Scheduled { .. }) {
                "task.reschedule-task"
            } else {
                "task.schedule-task"
            };
            row = row.child(
                IconBtn::new("detail-act-sched", IconName::Clock)
                    .size_px(28., 14.)
                    .tooltip(t.t(key))
                    .on_click(move |_, w, cx| d(WorkspaceAction::ScheduleTask(g.clone()), w, cx))
                    .render(palette),
            );
        }
        let (d_del, g_del) = (self.dispatch.clone(), task.gid.clone());
        let del_key = if task.status.is_record() {
            "task.remove-record"
        } else {
            "task.delete-task"
        };
        row = row.child(
            IconBtn::new("detail-act-delete", IconName::Trash)
                .size_px(28., 14.)
                .danger()
                .tooltip(t.t(del_key))
                .on_click(move |ev, w, cx| {
                    d_del(
                        WorkspaceAction::DeleteTask {
                            gid: g_del.clone(),
                            delete_files: ev.modifiers().shift,
                        },
                        w,
                        cx,
                    );
                })
                .render(palette),
        );
        if let Some(path) = task.primary_path.clone() {
            let (d, fallback_dir) = (
                self.dispatch.clone(),
                (!task.dir.is_empty()).then(|| task.dir.clone()),
            );
            row = row.child(
                IconBtn::new("detail-act-folder", IconName::Folder)
                    .size_px(28., 14.)
                    .tooltip(t.t("task.show-in-folder"))
                    .on_click(move |_, w, cx| {
                        let act = WorkspaceAction::RevealFolder {
                            path: path.clone(),
                            fallback_dir: fallback_dir.clone(),
                        };
                        d(act, w, cx);
                    })
                    .render(palette),
            );
        }
        if let Some(u) = task.copy_uri.clone() {
            let d = self.dispatch.clone();
            row = row.child(
                IconBtn::new("detail-act-copy", IconName::Link)
                    .size_px(28., 14.)
                    .tooltip(t.t("task.copy-link"))
                    .on_click(move |_, w, cx| d(WorkspaceAction::CopyLink(u.clone()), w, cx))
                    .render(palette),
            );
        }
        if task.has_files_to_check() && self.selected_files == self.initial_files {
            let (d, gid, name) = (self.dispatch.clone(), task.gid.clone(), task.name.clone());
            let checking = matches!(task.status, TaskStatus::Checking { .. });
            let key = if checking {
                "task.checking-files"
            } else {
                "task.check-files"
            };
            row = row.child(
                IconBtn::new("detail-act-check", IconName::FileCheck)
                    .size_px(28., 14.)
                    .busy(checking)
                    .tooltip(t.t(key))
                    .test_support()
                    .on_click(move |_, w, cx| {
                        let (gid, name) = (gid.clone(), name.clone());
                        d(WorkspaceAction::CheckFiles { gid, name }, w, cx);
                    })
                    .render(palette),
            );
        }
        row
    }

    fn render_footer(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let dirty = self.selected_files != self.initial_files;
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_between()
            .gap(gap::PEER)
            .child(div().when(dirty, |el| {
                el.child(
                    UiBtn::new("detail-files-discard", t.t("app.reset"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selected_files = this.initial_files.clone();
                            cx.notify();
                        }))
                        .render(palette, cx),
                )
            }))
            .child(
                h_flex()
                    .flex_1()
                    .justify_center()
                    .when_some(self.model.as_ref().map(|m| &m.task), |el, tk| {
                        el.child(self.render_footer_actions(tk, t, palette, cx))
                    }),
            )
            .child(div().when(dirty, |el| {
                el.child(
                    UiBtn::new("detail-files-save", t.t("app.save"))
                        .primary()
                        .loading(self.saving_files.is_some())
                        .on_click(cx.listener(|this, _, w, cx| this.apply_file_selection(w, cx)))
                        .render(palette, cx),
                )
            }))
    }
    fn render_header(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let header_name = self
            .model
            .as_ref()
            .map(|m| {
                if m.task.name.is_empty() {
                    t.t("task.get-task-name")
                } else {
                    m.task.name.clone()
                }
            })
            .unwrap_or_else(|| t.t("task.task-detail-title"));
        let name_tip = SharedString::from(header_name.clone());
        let title_bounds = self.title_bounds.clone();
        let status_badge = self.model.as_ref().map(|m| {
            let col = m.task.status.dot_color(&palette);
            pill_badge(m.task.status.badge_text(), col, col.opacity(0.12))
        });
        h_flex()
            .flex_row_dir(cx)
            .px(inset::CARD)
            .py(inset::WELL)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(gap::PEER)
                    .child(
                        div()
                            .id("detail-header-name")
                            .min_w_0()
                            .truncate()
                            .relative()
                            .text_size(sp(14.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .when(self.header_title == HeaderTitle::Travelling, |el| {
                                el.opacity(0.)
                            })
                            .tooltip(move |w, cx| Tooltip::new(name_tip.clone()).build(w, cx))
                            .tooltip_show_delay(Duration::from_millis(300))
                            .child(header_name)
                            .on_prepaint(move |bounds, _, _| title_bounds.set(Some(bounds))),
                    )
                    .when_some(status_badge, |el, b| el.child(b)),
            )
            .child(
                IconBtn::new("detail-close-btn", IconName::X)
                    .tooltip(t.t("window.close"))
                    .on_click(cx.listener(|this, _, w, cx| {
                        this.stop_polling();
                        (this.on_close)(w, cx);
                    }))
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
        let no_room_for_icons = self.inline_mode && is_bt;
        let tab_items: Vec<SegTabItem> = tabs
            .iter()
            .copied()
            .map(|tb| {
                let (key, icon) = tb.meta();
                let tab = SegTabItem::new(
                    SharedString::from(format!("detail-tab-{tb:?}")),
                    t.t(key),
                    cx.listener(move |this, _, w, cx| {
                        if this.tab == DetailTab::Files && tb != DetailTab::Files {
                            this.selected_files = this.initial_files.clone();
                        }
                        this.tab = tb;
                        if tb == DetailTab::Peers {
                            this.refresh(w, cx);
                        }
                        cx.notify();
                    }),
                )
                .test_support();
                if no_room_for_icons {
                    tab
                } else {
                    tab.icon(icon)
                }
            })
            .collect();

        let body = if let Some(model) = &self.model {
            let content: AnyElement = match self.tab {
                DetailTab::General => {
                    general::render_general(&model.task, &t, palette, cx).into_any_element()
                }
                DetailTab::Activity => {
                    activity::render_activity(model, self.inline_mode, &t, palette, cx)
                        .into_any_element()
                }
                DetailTab::Trackers => self
                    .render_trackers(&model.task, &t, palette, cx)
                    .into_any_element(),
                DetailTab::Peers => self.render_peers(model, &t, palette, cx),
                DetailTab::Files => {
                    files::render_files(&self.selected_files, &model.task, &t, palette, cx)
                        .into_any_element()
                }
            };
            mo_enter(
                div().w_full().child(content),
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
            .border_s(px(1.), cx)
            .border_color(palette.border)
            .child(self.render_header(&t, palette, cx))
            .child(div().px(inset::CARD).py(inset::WELL).child(segmented_tabs(
                "detail-tab-pill",
                active_idx,
                tab_items,
                rtl,
                palette,
                window,
                cx,
            )))
            .child(
                div().flex_1().min_h_0().child(
                    div()
                        .id("detail-body-scroll")
                        .size_full()
                        .px(inset::CARD)
                        .pb(inset::CARD)
                        .child(body)
                        .overflow_y_scrollbar(),
                ),
            )
            .child(
                div()
                    .px(inset::CARD)
                    .py(inset::WELL)
                    .border_t_1()
                    .border_color(palette.border)
                    .child(self.render_footer(&t, palette, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext};
    use serde_json::json;

    use super::{DetailTab, TaskDetailPanel};
    use crate::ui::workspace_view::tests::{lock_engine, open_test_workspace};

    #[gpui_kit::test]
    fn refreshes_share_one_query_and_always_run_a_trailing_one(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (dir, core, handle, _) = open_test_workspace(cx);
        let options = json!({ "pause": "true", "dir": dir.path() });
        let c = core.clone();
        let gids = core
            .runtime_handle()
            .block_on(async move {
                let uris = vec!["http://127.0.0.1:9/file.bin".into()];
                c.add_uri(uris, None, Some(options)).await
            })
            .expect("add paused task");
        let panel = cx
            .update_window(handle, |_, window, cx| {
                cx.new(|cx| {
                    let dispatch = Rc::new(|_, _: &mut _, _: &mut _| {});
                    let (core, gid) = (core.clone(), gids[0].clone());
                    TaskDetailPanel::new(
                        core,
                        gid,
                        None,
                        dispatch,
                        window,
                        cx,
                        |_, _| {},
                        |_, _| {},
                    )
                })
            })
            .expect("open panel");
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..500 {
                cx.run_until_parked();
                if cx.update(|cx| panel.read(cx).pending_refresh.is_none()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the detail refresh never finished");
        };
        settle(cx);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&panel, move |panel, cx| {
                log.borrow_mut().push(panel.read(cx).pending_refresh);
            })
        });
        let refresh = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                panel.update(cx, |p, cx| {
                    p.refresh(window, cx);
                    (p.pending_refresh, p.refresh_seq)
                })
            })
            .expect("refresh panel")
        };

        let (pending, first) = refresh(cx);
        assert_eq!(pending, Some(first));
        let (pending, second) = refresh(cx);
        assert_eq!(pending, Some(first), "a second query started");

        settle(cx);
        assert!(seen.borrow().contains(&Some(second)), "no trailing query");
    }

    #[gpui_kit::test]
    fn superseded_responses_do_not_overwrite_model_or_flash_empty_peers(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (dir, core, handle, _) = open_test_workspace(cx);
        let options = json!({ "pause": "true", "dir": dir.path() });
        let c = core.clone();
        let gids = core
            .runtime_handle()
            .block_on(async move {
                let uris = vec!["http://127.0.0.1:9/file.bin".into()];
                c.add_uri(uris, None, Some(options)).await
            })
            .expect("add paused task");
        let panel = cx
            .update_window(handle, |_, window, cx| {
                cx.new(|cx| {
                    let dispatch = Rc::new(|_, _: &mut _, _: &mut _| {});
                    let (core, gid) = (core.clone(), gids[0].clone());
                    TaskDetailPanel::new(
                        core,
                        gid,
                        None,
                        dispatch,
                        window,
                        cx,
                        |_, _| {},
                        |_, _| {},
                    )
                })
            })
            .expect("open panel");
        let settle = |cx: &mut TestAppContext| {
            for _ in 0..500 {
                cx.run_until_parked();
                if cx.update(|cx| panel.read(cx).pending_refresh.is_none()) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            panic!("the detail refresh never finished");
        };
        settle(cx);

        let snapshots = Rc::new(RefCell::new(Vec::new()));
        let log = snapshots.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&panel, move |panel, cx| {
                let p = panel.read(cx);
                log.borrow_mut().push((
                    p.pending_refresh,
                    p.model.as_ref().map(|m| m.task.name.clone()),
                ));
            })
        });

        let second = cx
            .update_window(handle, |_, window, cx| {
                panel.update(cx, |p, cx| {
                    p.model.as_mut().expect("loaded").task.name = "sentinel".to_string();
                    p.refresh(window, cx);
                    p.refresh(window, cx);
                    p.refresh_seq
                })
            })
            .expect("supersede with model");
        settle(cx);
        let during_trailing = snapshots
            .borrow()
            .iter()
            .find(|(pending, _)| *pending == Some(second))
            .cloned();
        assert_eq!(
            during_trailing.and_then(|(_, name)| name).as_deref(),
            Some("sentinel"),
            "superseded query overwrote existing model"
        );

        snapshots.borrow_mut().clear();
        let peers_second = cx
            .update_window(handle, |_, window, cx| {
                panel.update(cx, |p, cx| {
                    p.model = None;
                    p.tab = DetailTab::General;
                    p.refresh(window, cx);
                    p.tab = DetailTab::Peers;
                    p.refresh(window, cx);
                    p.refresh_seq
                })
            })
            .expect("supersede peers switch");
        settle(cx);
        let during_peers_trailing = snapshots
            .borrow()
            .iter()
            .find(|(pending, _)| *pending == Some(peers_second))
            .cloned();
        assert_eq!(
            during_peers_trailing.and_then(|(_, name)| name),
            None,
            "non-peers superseded response flashed on peers tab"
        );
    }
}
