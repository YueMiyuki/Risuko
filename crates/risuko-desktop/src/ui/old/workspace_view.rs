use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(not(target_os = "macos"))]
use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, FocusTrapElement as _};
use gpui_kit::component::input::{InputEvent, InputState, SelectAll as InputSelectAll};
use gpui_kit::component::theme::Theme;
#[cfg(not(target_os = "macos"))]
use gpui_kit::component::tooltip::Tooltip;
#[cfg(not(target_os = "macos"))]
use gpui_kit::component::Icon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, ActivityGuard, AnyElement, AppContext as _, Bounds, Context, Entity,
    ExternalPaths, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement, KeyDownEvent,
    Modifiers, ParentElement as _, Pixels, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, WeakEntity, Window, WindowControlArea,
};
use risuko_core::cloud_auth::LinkLoginOutcome;
use risuko_core::runtime_policies::{CheckedFiles, CoreEvent, MissedScheduleItem};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::{json, Value};

use crate::shell::{app_menu, os_services, single_instance, tray, updater, windows, ShellCommand};
use crate::ui::spacing::TITLEBAR_HEIGHT;

use super::action::{Dispatch, ModalAction, TaskMove, WorkspaceAction};
use super::detail_layer::{render_detail_layer, DetailFlight, DetailLayerProps, RowFlight};
use super::dialogs::about::{render_about_dialog, AboutProps, AboutUpdateState};
use super::dialogs::add_task::{AddTaskEvent, AddTaskTab, AddTaskView};
use super::dialogs::cloudflare::{CloudflareDialogView, CloudflareSpec};
use super::dialogs::create_torrent::CreateTorrentView;
use super::dialogs::edit_task::EditTaskView;
use super::dialogs::legal_gate::{render_legal_gate, LegalGateFocus};
use super::dialogs::login::LoginDialogView;
use super::dialogs::modals::{
    render_confirm_delete, render_confirm_quit, render_confirm_update, render_script_approval,
    render_shutdown_banner, ConfirmDeleteView,
};
use super::dialogs::schedule::{MissedScheduleDialogView, ScheduleDialogView};
use super::health_view::HealthView;
use super::log_inspector::LogInspectorView;
use super::model::{
    parse_snapshot, AppMenuMode, BackgroundRefreshMode, Completion, DeleteConfirm, DesktopConfig,
    SidebarLayout, SpeedometerMode, TaskItem, TaskStatus, TaskToggleOp, TaskViewState,
};
use super::motion::{modal_presence, overlay_opacity, page_swap};
use super::preferences_view::{PreferencesCallbacks, PreferencesView};
use super::share_view::ShareView;
use super::shared_element::{DetailMode, DetailMotion, FlightFrame, RowGeometry, SharedAnchor};
use super::sidebar::{bottom_pill_y, render_sidebar, top_pill_y, SidebarProps};
use super::soulseek_view::SoulseekView;
use super::stats_view::StatsView;
use super::task_detail::{HeaderTitle, TaskDetailPanel};
use super::task_row::{render_row_face, row_radius, RowFaceProps};
use super::tasks_view::{page_tasks, render_tasks_view, TaskToolbarMenu, TasksViewProps};
use super::theme::{apply_risuko_theme, sync_window_rem_size, tabular_nums, RisukoPalette};
use super::toast::{self, spawn_core, spawn_core_result, ToastKind};
use super::{input_is_composing, run_on_core, spawn_on_core, NavSection, TaskDensity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortDir {
    Asc,
    Desc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuitState {
    Running,
    Quitting,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskListCriteria {
    filter: TaskViewFilter,
    query: String,
    tag: Option<String>,
    sort_by: TaskSortBy,
    sort_dir: SortDir,
}

enum OverlaySlot<T> {
    Hidden,
    Open(T),
    Closing(T),
}

impl<T> OverlaySlot<T> {
    fn is_open(&self) -> bool {
        matches!(self, Self::Open(_))
    }

    fn value(&self) -> Option<&T> {
        match self {
            Self::Open(v) | Self::Closing(v) => Some(v),
            Self::Hidden => None,
        }
    }

    fn value_mut(&mut self) -> Option<&mut T> {
        match self {
            Self::Open(v) | Self::Closing(v) => Some(v),
            Self::Hidden => None,
        }
    }

    fn begin_close(&mut self) {
        if let Self::Open(v) = std::mem::replace(self, Self::Hidden) {
            *self = Self::Closing(v);
        }
    }

    fn finish_close_if_done(&mut self, still_rendering: bool) {
        if matches!(self, Self::Closing(_)) && !still_rendering {
            *self = Self::Hidden;
        }
    }
}

struct ShellProps<'a> {
    t: &'a risuko_core::i18n::I18n,
    palette: RisukoPalette,
    dispatch: &'a Dispatch,
}

struct DetailFrame {
    slot: Pixels,
    away_gid: Option<String>,
    layer: Option<gpui_kit::Stateful<gpui_kit::Div>>,
}

enum ActiveModal {
    AddTask(Entity<AddTaskView>),
    CreateTorrent(Entity<CreateTorrentView>),
    EditTask(Entity<EditTaskView>),
    Login(Entity<LoginDialogView>),
    Schedule(Entity<ScheduleDialogView>),
    LogInspector(Entity<LogInspectorView>),
    About {
        engine_version: String,
        enabled_features: Vec<String>,
        copied: bool,
        copy_seq: u64,
    },
    ConfirmUpdate {
        info: updater::UpdateInfo,
    },
    ConfirmQuit,
    ConfirmDelete {
        gids: Vec<String>,
        task_name: String,
        delete_files: bool,
        is_record: bool,
    },
    MissedSchedules(Entity<MissedScheduleDialogView>),
    Cloudflare(Entity<CloudflareDialogView>),
    ScriptApproval {
        command: String,
        args: String,
    },
}

impl ActiveModal {
    fn kind_key(&self) -> &'static str {
        match self {
            Self::AddTask(_) => "add-task",
            Self::CreateTorrent(_) => "create-torrent",
            Self::EditTask(_) => "edit-task",
            Self::Login(_) => "login",
            Self::Schedule(_) => "schedule",
            Self::LogInspector(_) => "log-inspector",
            Self::About { .. } => "about",
            Self::ConfirmUpdate { .. } => "confirm-update",
            Self::ConfirmQuit => "confirm-quit",
            Self::ConfirmDelete { .. } => "confirm-delete",
            Self::MissedSchedules(_) => "missed-schedules",
            Self::Cloudflare(_) => "cloudflare",
            Self::ScriptApproval { .. } => "script-approval",
        }
    }
}

struct PendingAddTask {
    tab: AddTaskTab,
    uris: Vec<String>,
    files: Vec<String>,
}

struct InitialViewState {
    section: NavSection,
    criteria: TaskListCriteria,
    page: usize,
    page_size: usize,
    page_map: HashMap<String, usize>,
    pending_update: Option<updater::UpdateInfo>,
}

#[derive(Default, Clone, Copy)]
struct TabByteTotals {
    total: u64,
    completed: u64,
}

pub struct WorkspaceView {
    core: Arc<RisukoCore>,
    focus_handle: FocusHandle,
    modal_focus: FocusHandle,
    detail_focus: FocusHandle,
    section: NavSection,
    sidebar_layout: SidebarLayout,
    filter: TaskViewFilter,
    tasks_criteria: TaskListCriteria,
    refresh_seq: u64,
    refresh_running: Option<u64>,
    reordered_at: u64,
    last_top_pill_y: f32,
    last_bottom_pill_y: f32,
    selected_tag: Option<String>,
    sort_by: TaskSortBy,
    sort_dir: SortDir,
    page: usize,
    pending_filter_page: Option<usize>,
    page_size: usize,
    page_map: HashMap<String, usize>,
    task_action_loading: Option<String>,
    density: TaskDensity,
    background_refresh: BackgroundRefreshMode,
    open_toolbar_menu: Option<TaskToolbarMenu>,
    refresh_spin_at: Option<Instant>,
    tasks: Vec<TaskItem>,
    tab_bytes: TabByteTotals,
    counts: TaskCounts,
    tags: Vec<String>,
    selected_gids: BTreeSet<String>,
    selection_anchor: Option<String>,
    collapsed_files_gids: BTreeSet<String>,
    download_speed: u64,
    upload_speed: u64,
    engine_mode: EngineMode,
    legal_accepted: bool,
    legal_card_focus: FocusHandle,
    legal_terms_focus: FocusHandle,
    legal_privacy_focus: FocusHandle,
    legal_agree_focus: FocusHandle,
    shutdown_seconds: Option<u32>,
    update_state: AboutUpdateState,
    external_pauses: BTreeSet<String>,
    starts_by_user: BTreeSet<String>,
    clipboard_notice_pending: bool,
    search_input: Entity<InputState>,
    share_view: Entity<ShareView>,
    soulseek_view: Entity<SoulseekView>,
    stats_view: Entity<StatsView>,
    health_view: Entity<HealthView>,
    preferences_view: Entity<PreferencesView>,
    detail: OverlaySlot<Entity<TaskDetailPanel>>,
    detail_underlay: Option<Entity<TaskDetailPanel>>,
    detail_motion: DetailMotion,
    detail_panel_frame: Rc<Cell<Option<Bounds<Pixels>>>>,
    row_geometry: RowGeometry,
    modal: OverlaySlot<ActiveModal>,
    pending_add_task: Option<PendingAddTask>,
    pending_script_approvals: VecDeque<(String, String)>,
    poll_running: bool,
    quit_state: QuitState,
    app_nap_guard: Option<ActivityGuard>,
    _subscriptions: Vec<Subscription>,
}

fn select_row(
    selected: &mut BTreeSet<String>,
    anchor: &mut Option<String>,
    page: &[TaskItem],
    gid: String,
    modifiers: Modifiers,
) {
    let Some(index) = page.iter().position(|t| t.gid == gid) else {
        return;
    };
    let multi = modifiers.control || modifiers.platform;
    if modifiers.shift {
        if let Some(anchor_gid) = anchor.as_deref() {
            if let Some(start) = page.iter().position(|t| t.gid == anchor_gid) {
                if !multi {
                    selected.clear();
                }
                selected.extend(
                    page[start.min(index)..=start.max(index)]
                        .iter()
                        .map(|t| t.gid.clone()),
                );
            } else {
                *selected = BTreeSet::from([gid]);
            }
            return;
        }
    } else {
        *anchor = Some(gid.clone());
    }
    if multi {
        if !selected.remove(&gid) {
            selected.insert(gid);
        }
    } else if selected.len() == 1 && selected.contains(&gid) {
        selected.clear();
    } else {
        *selected = BTreeSet::from([gid]);
    }
}

impl WorkspaceView {
    fn clear_task_selection(&mut self) {
        self.selected_gids.clear();
        self.selection_anchor = None;
    }

    fn select_page(&mut self, toggle: bool) {
        let tasks = page_tasks(&self.tasks, self.page, self.page_size);
        if toggle && !tasks.is_empty() && tasks.iter().all(|t| self.selected_gids.contains(&t.gid))
        {
            self.clear_task_selection();
        } else {
            self.selected_gids = tasks.iter().map(|t| t.gid.clone()).collect();
        }
    }

    fn current_criteria(&self, cx: &gpui_kit::App) -> TaskListCriteria {
        TaskListCriteria {
            filter: self.filter,
            query: self.search_input.read(cx).value().to_string(),
            tag: self.selected_tag.clone(),
            sort_by: self.sort_by,
            sort_dir: self.sort_dir,
        }
    }

    fn can_reorder(&self, cx: &gpui_kit::App) -> bool {
        let criteria = self.current_criteria(cx);
        self.tasks_criteria == criteria
            && !matches!(
                self.filter,
                TaskViewFilter::Completed | TaskViewFilter::Stopped
            )
            && self.sort_by == TaskSortBy::Default
            && self.selected_tag.is_none()
            && criteria.query.is_empty()
    }

    fn maybe_show_clipboard_notice(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.legal_accepted && std::mem::take(&mut self.clipboard_notice_pending) {
            toast::info(
                self.core.i18n().t("preferences.clipboard-watch-notice"),
                window,
                cx,
            );
            spawn_on_core(&self.core, |core| async move {
                let _ = core
                    .save_preference(json!({ "clipboard-watch-notice-seen": true }), false)
                    .await;
            });
        }
    }

    fn is_update_busy(&self) -> bool {
        matches!(
            self.update_state,
            AboutUpdateState::Checking
                | AboutUpdateState::Confirming { .. }
                | AboutUpdateState::Downloading(_)
        )
    }

    fn build_subscriptions(
        search_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        vec![
            cx.subscribe_in(search_input, window, |this, _, ev: &InputEvent, w, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.clear_task_selection();
                    this.page = this.pending_filter_page.take().unwrap_or(1);
                    this.refresh_tasks(w, cx);
                } else if matches!(ev, InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
                }
            }),
            cx.observe_window_appearance(window, |this, w, cx| {
                if let Ok(cfg) = this.core.get_config() {
                    apply_risuko_theme(&cfg, w.appearance(), cx);
                    cx.notify();
                }
            }),
            cx.observe_window_activation(window, |this, w, cx| {
                this.handle_window_focus_or_visibility_change(w, cx);
            }),
            cx.observe_window_visibility(window, |this, _, w, cx| {
                this.handle_window_focus_or_visibility_change(w, cx);
            }),
        ]
    }

    fn load_initial_view_state(
        core: &RisukoCore,
        search_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> InitialViewState {
        let view_state = TaskViewState::load(core);
        let sort_by = view_state.parsed_sort_by();
        let sort_dir = if view_state.sort_asc {
            SortDir::Asc
        } else {
            SortDir::Desc
        };
        let default_page = view_state
            .page_map
            .get(TaskViewState::filter_key(TaskViewFilter::All))
            .copied()
            .unwrap_or(1)
            .max(1);
        let (saved_ws, pending_update) = Self::restore_saved_inputs(search_input, window, cx);
        let section = saved_ws
            .as_ref()
            .map(|s| s.section)
            .unwrap_or(NavSection::Tasks);
        let filter = saved_ws
            .as_ref()
            .map(|s| s.filter)
            .unwrap_or(TaskViewFilter::All);
        let page = saved_ws
            .as_ref()
            .map(|s| s.page.max(1))
            .unwrap_or(default_page);
        let tag = saved_ws.as_ref().and_then(|s| s.selected_tag.clone());
        let query = saved_ws.map(|s| s.search).unwrap_or_default();
        InitialViewState {
            section,
            criteria: TaskListCriteria {
                filter,
                query,
                tag,
                sort_by,
                sort_dir,
            },
            page,
            page_size: view_state.page_size,
            page_map: view_state.page_map,
            pending_update,
        }
    }

    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let raw_cfg = core.get_config().unwrap_or_else(|_| json!({}));
        apply_risuko_theme(&raw_cfg, window.appearance(), cx);
        let cfg = DesktopConfig::from_value(&raw_cfg);
        let clipboard_notice_pending = raw_cfg
            .get("clipboard-watch")
            .and_then(Value::as_bool)
            .unwrap_or(true)
            && !raw_cfg
                .get("clipboard-watch-notice-seen")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let placeholder = core.i18n().t("task.filter-placeholder");
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let weak = cx.weak_entity();
        let (share_view, stats_view, health_view, preferences_view) =
            build_child_views(&core, &weak, window, cx);
        let soulseek_view = cx.new(|cx| SoulseekView::new(core.clone(), window, cx));
        let subs = Self::build_subscriptions(&search_input, window, cx);
        let init = Self::load_initial_view_state(&core, &search_input, window, cx);

        let mut ws = Self {
            core,
            focus_handle: cx.focus_handle(),
            modal_focus: cx.focus_handle(),
            detail_focus: cx.focus_handle(),
            section: init.section,
            sidebar_layout: cfg.sidebar_layout,
            filter: init.criteria.filter,
            selected_tag: init.criteria.tag.clone(),
            sort_by: init.criteria.sort_by,
            sort_dir: init.criteria.sort_dir,
            tasks_criteria: init.criteria,
            refresh_seq: 0,
            refresh_running: None,
            reordered_at: 0,
            last_top_pill_y: 0.0,
            last_bottom_pill_y: 0.0,
            page: init.page,
            pending_filter_page: None,
            page_size: init.page_size,
            page_map: init.page_map,
            task_action_loading: None,
            density: cfg.density,
            background_refresh: cfg.background_refresh,
            open_toolbar_menu: None,
            refresh_spin_at: None,
            tasks: Vec::new(),
            tab_bytes: TabByteTotals::default(),
            counts: TaskCounts::default(),
            tags: Vec::new(),
            selected_gids: BTreeSet::new(),
            selection_anchor: None,
            collapsed_files_gids: BTreeSet::new(),
            download_speed: 0,
            upload_speed: 0,
            engine_mode: cfg.engine_mode,
            legal_accepted: cfg.legal_accepted,
            legal_card_focus: cx.focus_handle(),
            legal_terms_focus: cx.focus_handle().tab_stop(true),
            legal_privacy_focus: cx.focus_handle().tab_stop(true),
            legal_agree_focus: cx.focus_handle().tab_stop(true),
            shutdown_seconds: None,
            update_state: AboutUpdateState::Idle,
            external_pauses: BTreeSet::new(),
            starts_by_user: BTreeSet::new(),
            clipboard_notice_pending,
            search_input,
            share_view,
            soulseek_view,
            stats_view,
            health_view,
            preferences_view,
            detail: OverlaySlot::Hidden,
            detail_underlay: None,
            detail_motion: DetailMotion::default(),
            detail_panel_frame: Rc::default(),
            row_geometry: RowGeometry::default(),
            modal: OverlaySlot::Hidden,
            pending_add_task: None,
            pending_script_approvals: VecDeque::new(),
            poll_running: false,
            quit_state: QuitState::Running,
            app_nap_guard: None,
            _subscriptions: subs,
        };
        windows::register_main_window(window.window_handle(), weak, cx);
        windows::install_shell_runtime(ws.core.clone(), cx);
        // A restored section never went through set_section
        if ws.section == NavSection::Soulseek {
            ws.soulseek_view
                .update(cx, |v, cx| v.set_visible(true, window, cx));
        }
        ws.finish_boot_setup(init.pending_update, window, cx);
        ws
    }

    fn restore_saved_inputs(
        search_input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        Option<windows::WorkspaceSavedState>,
        Option<updater::UpdateInfo>,
    ) {
        let saved_ws = windows::take_workspace_state(cx);
        if let Some(ref saved) = saved_ws {
            if !saved.search.is_empty() {
                search_input.update(cx, |s, cx| s.set_value(saved.search.clone(), window, cx));
            }
        }
        (saved_ws, windows::take_pending_auto_update(cx))
    }

    fn finish_boot_setup(
        &mut self,
        pending_update: Option<updater::UpdateInfo>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.section == NavSection::Stats {
            self.stats_view.update(cx, |v, cx| v.refresh(window, cx));
        } else if self.section == NavSection::Preferences {
            self.preferences_view
                .update(cx, |p, cx| p.set_visible(true, window, cx));
        }
        if self.legal_accepted {
            self.focus_handle.focus(window, cx);
            if self.clipboard_notice_pending {
                cx.spawn_in(window, async move |this, cx| {
                    let _ = this.update_in(cx, |ws, w, cx| ws.maybe_show_clipboard_notice(w, cx));
                })
                .detach();
            }
            if let Some(info) = pending_update {
                cx.spawn_in(window, async move |this, cx| {
                    let _ =
                        this.update_in(cx, |ws, w, cx| ws.prompt_and_download_update(info, w, cx));
                })
                .detach();
            }
        } else {
            self.legal_agree_focus.focus(window, cx);
        }
        self.refresh_tasks(window, cx);
    }

    pub(crate) fn snapshot_saved_state(&self, cx: &gpui_kit::App) -> windows::WorkspaceSavedState {
        windows::WorkspaceSavedState {
            section: self.section,
            filter: self.filter,
            search: self.search_input.read(cx).value().to_string(),
            selected_tag: self.selected_tag.clone(),
            page: self.page,
        }
    }

    fn set_section(&mut self, next: NavSection, window: &mut Window, cx: &mut Context<Self>) {
        self.section = next;
        if next != NavSection::Tasks {
            self.clear_task_selection();
            if self.detail.is_open() {
                if let Some(panel) = self.detail.value() {
                    panel.update(cx, |p, _| p.stop_polling());
                }
                self.detail.begin_close();
            }
        }
        self.health_view.update(cx, |h, cx| {
            h.set_visible(next == NavSection::Health, window, cx)
        });
        self.soulseek_view.update(cx, |v, cx| {
            v.set_visible(next == NavSection::Soulseek, window, cx)
        });
        self.preferences_view.update(cx, |p, cx| {
            p.set_visible(next == NavSection::Preferences, window, cx)
        });
        self.sync_background_refresh_guard(window, cx);
    }

    fn has_live_background_activity(&self, cx: &Context<Self>) -> bool {
        self.poll_running
            || self.counts.active > 0
            || self.counts.pending_waiting() > 0
            || self.detail.is_open()
            || self.section == NavSection::Health
            || (self.section == NavSection::Soulseek
                && self.soulseek_view.read(cx).has_live_activity())
    }

    fn sync_background_refresh_guard(&mut self, window: &Window, cx: &Context<Self>) {
        let needed = self.background_refresh == BackgroundRefreshMode::AllowBackground
            && window.is_visible()
            && !window.is_window_active()
            && self.has_live_background_activity(cx);
        if needed {
            if self.app_nap_guard.is_none() {
                self.app_nap_guard = Some(
                    cx.background_executor()
                        .prevent_app_nap("Refreshing visible window in background"),
                );
            }
        } else {
            self.app_nap_guard = None;
        }
    }

    fn handle_window_focus_or_visibility_change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sync_background_refresh_guard(window, cx);
        if self.background_refresh.should_refresh_window(window) {
            if self.counts.active > 0 || self.counts.pending_waiting() > 0 {
                self.refresh_tasks(window, cx);
                self.refresh_open_detail(window, cx);
            }
            if self.section == NavSection::Health {
                self.health_view
                    .update(cx, |h, cx| h.refresh_if_stale(window, cx));
            }
            if self.section == NavSection::Soulseek {
                self.soulseek_view
                    .update(cx, |v, cx| v.refresh_if_visible(window, cx));
            }
            if self.section == NavSection::Preferences {
                self.preferences_view
                    .update(cx, |p, cx| p.refresh_active_uploads(window, cx));
            }
        }
        cx.notify();
    }

    fn refresh_open_detail(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.is_open() {
            if let Some(panel) = self.detail.value() {
                panel.update(cx, |p, cx| p.refresh(window, cx));
            }
        }
    }

    fn drain_pending_add_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_add_task.take() {
            let joined = (!pending.uris.is_empty()).then(|| pending.uris.join("\n"));
            self.open_add_task(pending.tab, joined, window, cx);
            if !pending.files.is_empty() {
                if let Some(ActiveModal::AddTask(ent)) = self.modal.value() {
                    ent.update(cx, |v, cx| v.append_files(pending.files, window, cx));
                }
            }
        }
    }

    fn save_view_state(&self) {
        let state = TaskViewState {
            sort_by: TaskViewState::sort_key(self.sort_by).to_string(),
            sort_asc: self.sort_dir == SortDir::Asc,
            page_size: self.page_size,
            page_map: self.page_map.clone(),
        };
        state.save(&self.core);
    }

    fn open_modal(&mut self, modal: ActiveModal, cx: &mut Context<Self>) {
        if matches!(
            self.modal,
            OverlaySlot::Open(ActiveModal::ScriptApproval { .. })
        ) {
            match modal {
                ActiveModal::ConfirmQuit => {
                    if let OverlaySlot::Open(ActiveModal::ScriptApproval { command, args }) =
                        std::mem::replace(
                            &mut self.modal,
                            OverlaySlot::Open(ActiveModal::ConfirmQuit),
                        )
                    {
                        self.pending_script_approvals.push_front((command, args));
                    }
                    cx.notify();
                }
                ActiveModal::ScriptApproval { command, args } => {
                    self.pending_script_approvals.push_back((command, args));
                }
                ActiveModal::AddTask(_)
                | ActiveModal::CreateTorrent(_)
                | ActiveModal::EditTask(_)
                | ActiveModal::Login(_)
                | ActiveModal::Schedule(_)
                | ActiveModal::LogInspector(_)
                | ActiveModal::About { .. }
                | ActiveModal::ConfirmUpdate { .. }
                | ActiveModal::ConfirmDelete { .. }
                | ActiveModal::MissedSchedules(_)
                | ActiveModal::Cloudflare(_) => {}
            }
            return;
        }
        self.modal = OverlaySlot::Open(modal);
        cx.notify();
    }

    fn close_modal(&mut self, cx: &mut Context<Self>) {
        if let Some((command, args)) = self.pending_script_approvals.pop_front() {
            self.modal = OverlaySlot::Open(ActiveModal::ScriptApproval { command, args });
        } else {
            self.modal.begin_close();
        }
        cx.notify();
    }

    fn dismiss_modal_outside(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let OverlaySlot::Open(ActiveModal::ConfirmUpdate { info }) = &self.modal {
            self.update_state = AboutUpdateState::Available {
                version: info.version.clone(),
                url: info.url.clone(),
            };
            self.close_modal(cx);
            return;
        }
        if let OverlaySlot::Open(ActiveModal::Cloudflare(ent)) = &self.modal {
            if !ent.read(cx).is_busy() {
                ent.clone().update(cx, |v, cx| v.cancel(window, cx));
            }
            return;
        }
        if let OverlaySlot::Open(ActiveModal::CreateTorrent(ent)) = &self.modal {
            if !ent.read(cx).is_busy() {
                self.close_modal(cx);
                self.drain_pending_add_task(window, cx);
            }
            return;
        }
        if let OverlaySlot::Open(ActiveModal::ScriptApproval { command, args }) = &self.modal {
            let (command, args) = (command.clone(), args.clone());
            self.dispatch_modal_action(ModalAction::DeclineScript { command, args }, window, cx);
            return;
        }
        let can_close = match &self.modal {
            OverlaySlot::Hidden | OverlaySlot::Closing(_) => false,
            OverlaySlot::Open(ActiveModal::AddTask(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::EditTask(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::Login(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::Schedule(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::MissedSchedules(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(
                ActiveModal::LogInspector(_)
                | ActiveModal::About { .. }
                | ActiveModal::ConfirmUpdate { .. }
                | ActiveModal::ConfirmQuit
                | ActiveModal::ConfirmDelete { .. }
                | ActiveModal::CreateTorrent(_)
                | ActiveModal::Cloudflare(_)
                | ActiveModal::ScriptApproval { .. },
            ) => true,
        };
        if can_close {
            self.close_modal(cx);
        }
    }

    fn sync_config_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(raw) = self.core.get_config() {
            apply_risuko_theme(&raw, window.appearance(), cx);
            let cfg = DesktopConfig::from_value(&raw);
            self.legal_accepted = cfg.legal_accepted;
            self.sidebar_layout = cfg.sidebar_layout;
            self.density = cfg.density;
            self.background_refresh = cfg.background_refresh;
            self.engine_mode = cfg.engine_mode;
            self.health_view
                .update(cx, |h, _| h.set_background_refresh(cfg.background_refresh));
            self.soulseek_view
                .update(cx, |v, _| v.set_background_refresh(cfg.background_refresh));
            if let Some(panel) = self.detail.value() {
                panel.update(cx, |p, _| p.set_background_refresh(cfg.background_refresh));
            }
            os_services::set_macos_activation_policy(cfg.run_mode, true);
        }
        self.sync_background_refresh_guard(window, cx);
        let ph = self.core.i18n().t("task.filter-placeholder");
        self.search_input
            .update(cx, |s, cx| s.set_placeholder(ph, window, cx));
        self.soulseek_view
            .update(cx, |v, cx| v.sync_locale_ui(window, cx));
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || (self.counts.active == 0 && self.counts.pending_waiting() == 0) {
            return;
        }
        self.poll_running = true;
        self.sync_background_refresh_guard(window, cx);
        cx.spawn_in(window, async move |this, cx| loop {
            let interval = this
                .read_with(cx, |ws, _| {
                    let ms = 1500u64
                        .saturating_sub(80u64.saturating_mul(ws.counts.active as u64))
                        .clamp(1000, 6000);
                    Duration::from_millis(ms)
                })
                .unwrap_or(Duration::from_secs(2));
            cx.background_executor().timer(interval).await;
            let keep = this
                .update_in(cx, |ws, w, cx| {
                    if ws.counts.active > 0 || ws.counts.pending_waiting() > 0 {
                        if ws.background_refresh.should_refresh_window(w) {
                            ws.refresh_tasks(w, cx);
                        }
                        true
                    } else {
                        ws.poll_running = false;
                        ws.sync_background_refresh_guard(w, cx);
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

    pub fn refresh_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        if self.refresh_running.is_none() {
            self.query_tasks(window, cx);
        }
    }

    fn query_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_running = Some(self.refresh_seq);
        let criteria = self.current_criteria(cx);
        let filter = criteria.filter;
        let query = criteria.query.clone();
        let tag = criteria.tag.clone().unwrap_or_default();
        let sort_by = criteria.sort_by;
        let sort_desc = criteria.sort_dir == SortDir::Desc;

        spawn_core_result(
            &self.core,
            move |core| async move {
                core.list_tasks(filter, &query, &tag, sort_by, sort_desc)
                    .await
                    .map(parse_snapshot)
            },
            window,
            cx,
            move |ws, res, w, cx| {
                let Some(seq) = ws.refresh_running.take() else {
                    return;
                };
                // Shown even if newer requests wait, or steady events would starve the list
                let current = ws.current_criteria(cx) == criteria;
                if !current || ws.refresh_seq != seq {
                    ws.query_tasks(w, cx);
                }
                if let Some((snap, tasks)) = res.ok().filter(|_| current && seq > ws.reordered_at) {
                    ws.tasks = tasks;
                    ws.tab_bytes = TabByteTotals {
                        total: snap.tab_total_bytes,
                        completed: snap.tab_completed_bytes,
                    };
                    ws.tasks_criteria = criteria;
                    ws.counts = snap.counts;
                    ws.tags = snap.tags;
                    ws.download_speed = snap.download_speed;
                    ws.upload_speed = snap.upload_speed;
                    let total_pages = ws.tasks.len().div_ceil(ws.page_size.max(1)).max(1);
                    if ws.page > total_pages {
                        ws.page = total_pages;
                    }
                    let page = page_tasks(&ws.tasks, ws.page, ws.page_size);
                    ws.selected_gids
                        .retain(|g| page.iter().any(|t| t.gid == *g));
                    ws.selection_anchor
                        .take_if(|g| !page.iter().any(|t| t.gid == *g));
                    ws.ensure_active_poll(w, cx);
                    cx.notify();
                }
            },
        );
    }

    fn apply_global_stat(
        &mut self,
        download_speed: u64,
        upload_speed: u64,
        counts: [u64; 6],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.download_speed = download_speed;
        self.upload_speed = upload_speed;
        let [num_active, num_waiting, num_paused, num_scheduled, num_completed, num_stopped_error] =
            counts;
        let active = num_active as usize;
        let waiting = num_waiting.saturating_sub(num_scheduled) as usize;
        let paused = (num_paused as usize).min(waiting);
        let completed = num_completed as usize;
        let stopped = num_stopped_error as usize;
        let scheduled = num_scheduled as usize;
        self.counts = TaskCounts {
            all: active + waiting + completed + stopped + scheduled,
            active,
            waiting,
            paused,
            completed,
            stopped,
            scheduled,
            ..TaskCounts::default()
        };
        self.ensure_active_poll(window, cx);
        self.sync_background_refresh_guard(window, cx);
        if self.background_refresh.should_refresh_window(window) {
            cx.notify();
        }
    }

    pub(crate) fn handle_ui_core_event(
        &mut self,
        ev: CoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forget_start_that_never_came(&ev);
        match ev {
            CoreEvent::TaskListChanged => {
                self.refresh_tasks(window, cx);
                self.refresh_open_detail(window, cx);
            }
            CoreEvent::GlobalStatUpdated {
                download_speed,
                upload_speed,
                num_active,
                num_waiting,
                num_paused,
                num_scheduled,
                num_completed,
                num_stopped_error,
                ..
            } => {
                let c = [
                    num_active,
                    num_waiting,
                    num_paused,
                    num_scheduled,
                    num_completed,
                    num_stopped_error,
                ];
                self.apply_global_stat(download_speed, upload_speed, c, window, cx);
            }
            CoreEvent::DownloadStarted { gid, name } => self.toast_started(&gid, &name, window, cx),
            CoreEvent::DownloadStopped { name, .. } => {
                self.toast_task_name("task.download-stop-message", &name, window, cx);
            }
            CoreEvent::FilesChecked(found) => self.toast_files_checked(&found, window, cx),
            CoreEvent::DownloadPaused {
                gid,
                user_initiated: false,
                ..
            } => {
                self.handle_external_pause(gid, window, cx);
            }
            CoreEvent::DownloadComplete {
                name,
                seeded,
                missing_parts,
                ..
            } => {
                let completion = Completion::new(seeded, missing_parts);
                self.notify_download_complete(&name, completion, window, cx);
            }
            CoreEvent::DownloadError {
                gid,
                name,
                error_code,
                error_message,
                will_retry,
                ..
            } => {
                if !will_retry {
                    let notice = DownloadErrorNotice {
                        gid,
                        name,
                        error_code,
                        error_message,
                    };
                    self.handle_download_error(notice, window, cx);
                }
                self.refresh_tasks(window, cx);
            }
            CoreEvent::ShareUpdated => {
                self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
            }
            CoreEvent::AuthChanged => self.handle_auth_changed(window, cx),
            CoreEvent::MissedSchedules { gids, items } if !gids.is_empty() || !items.is_empty() => {
                self.open_missed_schedules(gids, items, window, cx);
            }
            CoreEvent::CloudflareChallenge {
                gid,
                host,
                url,
                task_name,
                retried,
            } => {
                let spec = CloudflareSpec {
                    gid,
                    host,
                    url,
                    task_name,
                    retried,
                };
                self.open_cloudflare_dialog(spec, window, cx);
            }
            CoreEvent::ScriptApprovalRequired { command, args, .. } => {
                self.open_modal(ActiveModal::ScriptApproval { command, args }, cx);
            }
            CoreEvent::ShutdownCountdown { seconds_left } => {
                self.shutdown_seconds = seconds_left;
                cx.notify();
            }
            CoreEvent::UploadChanged { .. } => {
                self.preferences_view
                    .update(cx, |v, cx| v.on_upload_changed(window, cx));
            }
            CoreEvent::DownloadPaused {
                user_initiated: true,
                ..
            }
            | CoreEvent::MissedSchedules { .. }
            | CoreEvent::DownloadActivityChanged { .. }
            | CoreEvent::ShutdownTriggered => {}
        }
    }

    fn forget_start_that_never_came(&mut self, ev: &CoreEvent) {
        if let CoreEvent::DownloadComplete { gid, .. }
        | CoreEvent::DownloadError {
            gid,
            will_retry: false,
            ..
        }
        | CoreEvent::FilesChecked(CheckedFiles { gid, .. }) = ev
        {
            self.starts_by_user.remove(gid);
        }
    }

    fn toast_started(
        &mut self,
        gid: &str,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = "task.download-start-message";
        if self.starts_by_user.remove(gid) {
            let msg = self.core.i18n().t_args(key, &[("taskName", name)]);
            toast::info(msg, window, cx);
        } else {
            self.toast_task_name(key, name, window, cx);
        }
    }

    fn toast_task_name(&self, key: &str, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let msg = self.core.i18n().t_args(key, &[("taskName", name)]);
        toast::push_about_task(ToastKind::Info, msg, window, cx);
    }

    fn toast_files_checked(
        &self,
        found: &CheckedFiles,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, key) = match found.missing {
            0 => (ToastKind::Success, "task.check-files-complete"),
            _ if found.paused => (ToastKind::Info, "task.check-files-missing"),
            _ => (ToastKind::Warning, "task.check-files-damaged"),
        };
        let size = bytes_to_size(found.missing);
        let args = [("taskName", found.name.as_str()), ("size", size.as_str())];
        toast::push(kind, self.core.i18n().t_args(key, &args), window, cx);
    }

    fn handle_auth_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.core.auth_snapshot().is_logged_in
            && matches!(self.modal, OverlaySlot::Open(ActiveModal::Login(_)))
        {
            self.close_modal(cx);
        }
        self.share_view.update(cx, |v, cx| {
            v.refresh_transfers(cx);
            v.resume_after_login(window, cx);
        });
        self.preferences_view.update(cx, |_, cx| cx.notify());
        cx.notify();
    }

    fn notify_download_complete(
        &mut self,
        name: &str,
        completion: Completion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        let message = |key| t.t_args(key, &[("taskName", name)]);
        let (kind, text) = match completion {
            Completion::Whole => (
                ToastKind::Success,
                message("task.download-complete-message"),
            ),
            Completion::MissingParts => (ToastKind::Warning, message("task.missing-parts-message")),
            Completion::Seeding => (
                ToastKind::Success,
                format!(
                    "{}\n{}",
                    message("task.bt-download-complete-message"),
                    t.t("task.bt-download-complete-tips")
                ),
            ),
        };
        toast::push_about_task(kind, text, window, cx);
        self.refresh_tasks(window, cx);
    }

    fn handle_external_pause(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let first = self.external_pauses.is_empty();
        self.external_pauses.insert(gid);
        if !first {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(400))
                .await;
            let Ok(rx) = this.update(cx, |ws, _| {
                let gids: Vec<String> = std::mem::take(&mut ws.external_pauses)
                    .into_iter()
                    .collect();
                run_on_core(&ws.core, |_| async move {
                    let manager = risuko_core::engine::get_manager().await?;
                    let tasks = manager
                        .tell_statuses(
                            &gids,
                            &[
                                "gid".into(),
                                "status".into(),
                                "files".into(),
                                "bittorrent".into(),
                            ],
                        )
                        .await;
                    Some(
                        tasks
                            .as_array()?
                            .iter()
                            .map(TaskItem::from_value)
                            .filter(|item| matches!(item.status, TaskStatus::Paused))
                            .map(|item| item.name)
                            .collect::<Vec<_>>(),
                    )
                })
            }) else {
                return;
            };
            if let Ok(Some(names)) = rx.await {
                let _ = this.update_in(cx, |ws, w, cx| {
                    let t = ws.core.i18n();
                    match names.as_slice() {
                        [] => {}
                        [name] => toast::info(
                            t.t_args("task.download-pause-message", &[("taskName", name)]),
                            w,
                            cx,
                        ),
                        many => toast::info(
                            t.t_args(
                                "task.download-pause-count-message",
                                &[("count", &many.len().to_string())],
                            ),
                            w,
                            cx,
                        ),
                    }
                });
            }
        })
        .detach();
    }

    fn handle_download_error(
        &mut self,
        err: DownloadErrorNotice,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let DownloadErrorNotice {
            gid,
            name,
            error_code,
            error_message,
        } = err;
        let cf_open = error_code == "315"
            && matches!(
                &self.modal,
                OverlaySlot::Open(ActiveModal::Cloudflare(ent))
                    if ent.read(cx).gid() == gid
            );
        if cf_open {
            return;
        }
        let lower = error_message.to_ascii_lowercase();
        let missing = error_code == "540"
            || lower.contains("yt-dlp is not available")
            || (lower.contains("yt-dlp") && lower.contains("command not found"));
        let key = match error_code.as_str() {
            _ if missing => "task.media-tool-required",
            "541" => "task.media-auth-required",
            "542" => "task.media-format-unavailable",
            _ => "task.download-error-message",
        };
        let t = self.core.i18n();
        let mut text = t.t_args(key, &[("taskName", &name)]);
        if !error_code.is_empty() {
            text.push_str(&format!(" ({error_code})"));
        }
        let doc_url = (error_code.len() == 3
            && error_code != "000"
            && error_code.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("https://risuko.app/docs/reference/error-codes#{error_code}"));
        let action_label = t.t("task.open-error-code-reference");

        let duration = if missing {
            Duration::from_secs(9)
        } else {
            Duration::from_secs(5)
        };

        if error_message.starts_with("PAR2 recovery is insufficient:") {
            let rx = run_on_core(&self.core, |_| async move {
                let manager = risuko_core::engine::get_manager().await?;
                let mut task = manager
                    .tell_status(&gid, &["usenetRepairFailure".into()])
                    .await
                    .ok()?;
                serde_json::from_value::<risuko_core::engine::task::UsenetRepairFailure>(
                    task["usenetRepairFailure"].take(),
                )
                .ok()
            });
            cx.spawn_in(window, async move |this, cx| {
                let repair = rx.await.ok().flatten();
                let _ = this.update_in(cx, |ws, w, cx| {
                    let t = ws.core.i18n();
                    let toast_dur = if let Some(failure) = repair {
                        let summary = t.t_args(
                            "task.usenet-repair-insufficient",
                            &[
                                ("neededBlocks", &failure.needed_blocks.to_string()),
                                ("availableBlocks", &failure.available_blocks.to_string()),
                            ],
                        );
                        let next = t.t(if failure.partials_retained {
                            "task.usenet-repair-partials-retained"
                        } else {
                            "task.usenet-repair-partials-unavailable"
                        });
                        text = format!("{summary} {next}");
                        if !error_code.is_empty() {
                            text.push_str(&format!(" ({error_code})"));
                        }
                        Duration::from_secs(9)
                    } else {
                        duration
                    };
                    push_error_toast(text, doc_url, action_label, toast_dur, &t, w, cx);
                });
            })
            .detach();
        } else {
            push_error_toast(text, doc_url, action_label, duration, &t, window, cx);
        }
    }

    pub(crate) fn handle_shell_command(
        &mut self,
        cmd: ShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.legal_accepted
            && !matches!(
                cmd,
                ShellCommand::QuitNow | ShellCommand::HideMain | ShellCommand::RestartApp
            )
        {
            return;
        }
        match cmd {
            ShellCommand::ShowMain | ShellCommand::BringAllToFront => {
                cx.activate(true);
                window.activate_window();
            }
            ShellCommand::HideMain | ShellCommand::CloseWindow => {
                windows::close_main_window_direct(&self.core, window, cx);
            }
            ShellCommand::MinimizeWindow => window.minimize_window(),
            ShellCommand::MaximizeWindow => window.zoom_window(),
            ShellCommand::ToggleFullscreen => window.toggle_fullscreen(),
            ShellCommand::ToggleFlyout => windows::toggle_flyout(self.core.clone(), cx),
            ShellCommand::HideFlyout => windows::close_flyout(&self.core, cx),
            ShellCommand::ShowClipPrompt(uri) => {
                windows::show_clip_prompt(self.core.clone(), uri, cx);
            }
            ShellCommand::HideClipPrompt => windows::close_clip_prompt(&self.core, cx),
            ShellCommand::ClipPromptAccept(uri) => {
                self.activate_and_open_add(Some(uri), window, cx)
            }
            ShellCommand::OpenNewTask(uri) => self.activate_and_open_add(uri, window, cx),
            ShellCommand::OpenNewBtTask | ShellCommand::OpenFileDialog => {
                self.activate_and_open_add(None, window, cx);
                if let Some(ActiveModal::AddTask(ent)) = self.modal.value() {
                    ent.update(cx, |v, cx| v.open_file_picker(window, cx));
                }
            }
            ShellCommand::OpenCreateTorrent => {
                cx.activate(true);
                window.activate_window();
                self.open_create_torrent(window, cx);
            }
            ShellCommand::OpenLocalFile(path) => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task_files(vec![path], window, cx);
            }
            ShellCommand::OpenDeepLink(url) => {
                cx.activate(true);
                window.activate_window();
                self.handle_deep_link(&url, window, cx);
            }
            ShellCommand::NavigateTasks => {
                self.set_section(NavSection::Tasks, window, cx);
                cx.notify();
            }
            ShellCommand::NavigatePreferences => {
                self.set_section(NavSection::Preferences, window, cx);
                cx.notify();
            }
            ShellCommand::PauseSelectedTasks => {
                if self.section == NavSection::Tasks
                    && !self.modal.is_open()
                    && !self.detail.is_open()
                    && !self.selected_gids.is_empty()
                {
                    self.run_pause_action(window, cx);
                }
            }
            ShellCommand::ResumeSelectedTasks => {
                if self.section == NavSection::Tasks
                    && !self.modal.is_open()
                    && !self.detail.is_open()
                    && !self.selected_gids.is_empty()
                {
                    self.run_resume_action(window, cx);
                }
            }
            ShellCommand::PauseAll => self.run_pause_all(window, cx),
            ShellCommand::ResumeAll => self.run_resume_all(window, cx),
            ShellCommand::ClearRecentTasks => self.run_purge_completed(window, cx),
            ShellCommand::CheckForUpdates => {
                self.open_about(cx);
                self.run_update_check(window, cx);
            }
            ShellCommand::AutoUpdateAvailable(info) => {
                self.prompt_and_download_update(info, window, cx);
            }
            ShellCommand::ShowAbout => self.open_about(cx),
            ShellCommand::ConfirmQuit => self.handle_confirm_quit_cmd(window, cx),
            ShellCommand::QuitNow => self.perform_quit(window, cx),
            ShellCommand::RestartApp => windows::perform_app_restart(&self.core, cx),
            ShellCommand::ReloadUi => self.refresh_tasks(window, cx),
            ShellCommand::FocusSearch => self.handle_focus_search_cmd(window, cx),
            ShellCommand::SelectAllTasks => self.handle_select_all_cmd(cx),
            ShellCommand::DeleteSelectedTasks => self.handle_delete_selected_cmd(window, cx),
        }
    }

    fn handle_focus_search_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal.is_open() {
            return;
        }
        if self.section == NavSection::Preferences {
            self.preferences_view
                .update(cx, |v, cx| v.focus_search(window, cx));
        } else if self.section == NavSection::Soulseek {
            self.soulseek_view
                .update(cx, |v, cx| v.focus_search(window, cx));
        } else {
            self.set_section(NavSection::Tasks, window, cx);
            self.search_input.focus_handle(cx).focus(window, cx);
            cx.notify();
        }
    }

    fn handle_select_all_cmd(&mut self, cx: &mut Context<Self>) {
        if self.modal.is_open() || self.detail.is_open() {
            return;
        }
        if self.section == NavSection::Tasks {
            self.select_page(true);
            cx.notify();
        } else if self.section == NavSection::Soulseek {
            self.soulseek_view
                .update(cx, |v, cx| v.select_all_active(cx));
        }
    }

    fn handle_delete_selected_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.section != NavSection::Tasks
            || self.modal.is_open()
            || self.detail.is_open()
            || self.selected_gids.is_empty()
        {
            return;
        }
        let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
        self.confirm_or_delete_tasks(gids, false, true, window, cx);
    }

    fn open_about(&mut self, cx: &mut Context<Self>) {
        let info = self.core.engine_version();
        let engine_version = info
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let enabled_features: Vec<String> = info
            .get("enabledFeatures")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        self.open_modal(
            ActiveModal::About {
                engine_version,
                enabled_features,
                copied: false,
                copy_seq: 0,
            },
            cx,
        );
    }

    fn open_log_inspector(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_close = Self::close_modal_cb(false, cx);
        let view = cx.new(|cx| {
            let mut v =
                LogInspectorView::new(self.core.clone(), window, cx, Some(Box::new(on_close)));
            v.reload(window, cx);
            v
        });
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::LogInspector(view), cx);
    }

    fn handle_confirm_quit_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit_state == QuitState::Quitting {
            return;
        }
        if matches!(self.modal, OverlaySlot::Open(ActiveModal::ConfirmQuit)) {
            self.perform_quit(window, cx);
            return;
        }
        windows::close_flyout(&self.core, cx);
        cx.activate(true);
        window.activate_window();
        self.focus_handle.focus(window, cx);
        self.open_modal(ActiveModal::ConfirmQuit, cx);
    }

    fn activate_and_open_add(
        &mut self,
        uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.activate(true);
        window.activate_window();
        self.open_add_task(AddTaskTab::Links, uri, window, cx);
    }

    fn change_page(&mut self, pg: usize, cx: &mut Context<Self>) {
        self.page = pg.max(1);
        self.page_map.insert(
            TaskViewState::filter_key(self.filter).to_string(),
            self.page,
        );
        self.clear_task_selection();
        self.save_view_state();
        cx.notify();
    }

    fn change_page_size(&mut self, ps: usize, cx: &mut Context<Self>) {
        self.page_size = ps;
        self.page = 1;
        self.page_map
            .insert(TaskViewState::filter_key(self.filter).to_string(), 1);
        self.clear_task_selection();
        self.open_toolbar_menu = None;
        self.save_view_state();
        cx.notify();
    }

    fn confirm_or_delete_tasks(
        &mut self,
        gids: Vec<String>,
        delete_files: bool,
        clear_selection: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if gids.is_empty() {
            return;
        }
        if DesktopConfig::load(&self.core).delete_confirm == DeleteConfirm::Skip {
            if clear_selection {
                self.clear_task_selection();
            }
            self.run_delete_tasks(gids, delete_files, window, cx);
        } else {
            self.open_confirm_delete(gids, delete_files, cx);
        }
    }

    fn dispatch(&mut self, action: WorkspaceAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            WorkspaceAction::OpenAddTask => self.open_add_task(AddTaskTab::Links, None, window, cx),
            WorkspaceAction::SelectFilter(flt) => self.select_filter(flt, window, cx),
            WorkspaceAction::SelectSection(sec) => self.select_section(sec, window, cx),
            WorkspaceAction::OpenAbout => self.open_about(cx),
            WorkspaceAction::ToggleEngineMode => self.toggle_engine_mode(window, cx),
            WorkspaceAction::SelectTask { gid, modifiers } => {
                self.select_task(gid, modifiers, cx);
            }
            WorkspaceAction::SetSelectedTasks(gids) => {
                self.selected_gids = gids.into_iter().collect();
                cx.notify();
            }
            WorkspaceAction::OpenDetail(gid) => self.open_detail(gid, window, cx),
            WorkspaceAction::CloseDetail => self.close_detail(window, cx),
            WorkspaceAction::ToggleTask {
                gid,
                name,
                op,
                show_restart_dialog,
            } => {
                if op == TaskToggleOp::Restart && show_restart_dialog {
                    self.restart_task_to_dialog(gid, name, window, cx);
                } else {
                    self.run_task_toggle(gid, name, op, window, cx);
                }
            }
            WorkspaceAction::DeleteTask { gid, delete_files } => {
                self.confirm_or_delete_tasks(vec![gid], delete_files, false, window, cx);
            }
            WorkspaceAction::OpenFile { path, name } => {
                toast::open_path(&path, &name, &self.core.i18n(), window, cx);
            }
            WorkspaceAction::RevealFolder { path, fallback_dir } => {
                toast::reveal_folder_with_fallback(
                    &path,
                    fallback_dir.as_deref(),
                    &self.core.i18n(),
                    window,
                    cx,
                );
            }
            WorkspaceAction::CopyLink(uri) => {
                let msg = self.core.i18n().t("task.copy-link-success");
                toast::copy_text(&self.core, uri, msg, window, cx);
            }
            WorkspaceAction::EditTask(gid) => self.open_edit_task(gid, window, cx),
            WorkspaceAction::ScheduleTask(gid) => self.open_schedule_dialog(gid, window, cx),
            WorkspaceAction::CheckFiles { gid, name } => {
                self.run_check_files(gid, name, window, cx);
            }
            WorkspaceAction::ToggleFiles(gid) => self.toggle_files(gid, cx),
            WorkspaceAction::MoveTask(mv) => self.run_move_task(mv, window, cx),
            WorkspaceAction::SelectTag(tag) => {
                self.selected_tag = tag;
                self.clear_task_selection();
                self.page = 1;
                self.open_toolbar_menu = None;
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ChangeSort(sb) => {
                self.sort_by = sb;
                self.open_toolbar_menu = None;
                self.save_view_state();
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ToggleSortDir => {
                self.sort_dir = match self.sort_dir {
                    SortDir::Asc => SortDir::Desc,
                    SortDir::Desc => SortDir::Asc,
                };
                self.save_view_state();
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ChangePageSize(ps) => self.change_page_size(ps, cx),
            WorkspaceAction::ChangePage(pg) => self.change_page(pg, cx),
            WorkspaceAction::ToggleMenu(menu) => {
                self.open_toolbar_menu = menu;
                cx.notify();
            }
            WorkspaceAction::ClearSearch => {
                self.search_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.selected_tag = None;
                self.clear_task_selection();
                self.page = 1;
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::Refresh => {
                self.refresh_spin_at = Some(Instant::now());
                self.refresh_tasks(window, cx);
                cx.notify();
            }
            WorkspaceAction::ResumeAction => self.run_resume_action(window, cx),
            WorkspaceAction::PauseAction => self.run_pause_action(window, cx),
            WorkspaceAction::PurgeCompleted => self.run_purge_completed(window, cx),
            WorkspaceAction::ToggleSelectAll => {
                self.select_page(true);
                cx.notify();
            }
            WorkspaceAction::BatchDelete { delete_files } => {
                let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
                self.confirm_or_delete_tasks(gids, delete_files, true, window, cx);
            }
            WorkspaceAction::Modal(act) => self.dispatch_modal_action(act, window, cx),
        }
    }

    fn toggle_files(&mut self, gid: String, cx: &mut Context<Self>) {
        if !self.collapsed_files_gids.insert(gid.clone()) {
            self.collapsed_files_gids.remove(&gid);
        }
        cx.notify();
    }

    fn select_filter(&mut self, flt: TaskViewFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.set_section(NavSection::Tasks, window, cx);
        self.filter = flt;
        self.selected_tag = None;
        self.clear_task_selection();
        let target_page = self
            .page_map
            .get(TaskViewState::filter_key(flt))
            .copied()
            .unwrap_or(1)
            .max(1);
        self.page = target_page;
        self.open_toolbar_menu = None;
        if !self.search_input.read(cx).value().is_empty() {
            self.pending_filter_page = Some(target_page);
            self.search_input
                .update(cx, |s, cx| s.set_value(String::new(), window, cx));
        }
        self.refresh_tasks(window, cx);
        cx.notify();
    }

    fn select_section(&mut self, sec: NavSection, window: &mut Window, cx: &mut Context<Self>) {
        if self.section == NavSection::Preferences && sec != NavSection::Preferences {
            let blocked = self
                .preferences_view
                .update(cx, |p, cx| p.request_leave_section(sec, window, cx));
            if blocked {
                return;
            }
        }
        self.complete_select_section(sec, window, cx);
    }

    fn complete_select_section(
        &mut self,
        sec: NavSection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_section(sec, window, cx);
        self.open_toolbar_menu = None;
        if sec == NavSection::Stats {
            self.stats_view.update(cx, |v, cx| v.refresh(window, cx));
        } else if sec == NavSection::Share {
            self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
        }
        cx.notify();
    }

    fn select_task(&mut self, gid: String, modifiers: Modifiers, cx: &mut Context<Self>) {
        self.open_toolbar_menu = None;
        select_row(
            &mut self.selected_gids,
            &mut self.selection_anchor,
            page_tasks(&self.tasks, self.page, self.page_size),
            gid,
            modifiers,
        );
        cx.notify();
    }

    fn toggle_engine_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.toggle_engine_mode().await },
            window,
            cx,
            |ws, res, w, cx| match res {
                Ok(mode) => {
                    ws.engine_mode = mode;
                    ws.preferences_view
                        .update(cx, |v, cx| v.reload_config_snapshot(w, cx));
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn dispatch_modal_action(
        &mut self,
        action: ModalAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            ModalAction::CancelShutdown => {
                self.core.policies.cancel_shutdown_countdown();
                self.shutdown_seconds = None;
                cx.notify();
            }
            ModalAction::OpenUrl(url) => {
                toast::open_url(&url, &self.core.i18n(), window, cx);
            }
            ModalAction::AcceptLegal => self.accept_legal(window, cx),
            ModalAction::ConfirmUpdate => self.confirm_signed_update(window, cx),
            ModalAction::CancelUpdate => self.cancel_signed_update(window, cx),
            ModalAction::Close => {
                if self.modal.is_open() {
                    self.close_modal(cx);
                    self.focus_handle.focus(window, cx);
                }
            }
            ModalAction::CheckUpdates => self.trigger_about_update_check(window, cx),
            ModalAction::CopyAboutInfo => self.copy_about_info(window, cx),
            ModalAction::ConfirmQuit => self.perform_quit(window, cx),
            ModalAction::ToggleDeleteFiles(val) => {
                if let Some(ActiveModal::ConfirmDelete { delete_files, .. }) =
                    self.modal.value_mut()
                {
                    *delete_files = val;
                    cx.notify();
                }
            }
            ModalAction::ConfirmDelete => {
                if let OverlaySlot::Open(ActiveModal::ConfirmDelete {
                    gids, delete_files, ..
                }) = &self.modal
                {
                    let gids = gids.clone();
                    let df = *delete_files;
                    self.close_modal(cx);
                    self.clear_task_selection();
                    self.run_delete_tasks(gids, df, window, cx);
                }
            }
            ModalAction::ApproveScript { command, args } => {
                self.close_modal(cx);
                spawn_core_result(
                    &self.core,
                    move |c| async move { c.approve_and_run_completion_script(&command, &args).await },
                    window,
                    cx,
                    |_, res, w, cx| {
                        if let Err(e) = res {
                            toast::error(e, w, cx);
                        }
                    },
                );
            }
            ModalAction::DeclineScript { command, args } => {
                self.core.decline_completion_script(&command, &args);
                self.close_modal(cx);
            }
        }
    }

    fn accept_legal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.legal_accepted = true;
        cx.notify();
        spawn_core_result(
            &self.core,
            |c| async move {
                c.save_preference(json!({ "legal-accepted": true }), false)
                    .await
            },
            window,
            cx,
            |ws, res, w, cx| {
                if res.is_err() {
                    ws.legal_accepted = false;
                    ws.legal_agree_focus.focus(w, cx);
                    toast::error(ws.core.i18n().t("app.legal-save-failed"), w, cx);
                    cx.notify();
                } else {
                    ws.maybe_show_clipboard_notice(w, cx);
                }
            },
        );
    }

    fn trigger_about_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_update_check(window, cx);
    }

    fn copy_about_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let eng_ver = match self.modal.value() {
            Some(ActiveModal::About { engine_version, .. })
                if !engine_version.trim().is_empty() =>
            {
                engine_version.clone()
            }
            _ => "--".to_string(),
        };
        let platform = if cfg!(target_os = "macos") {
            "macOS"
        } else if cfg!(target_os = "windows") {
            "Windows"
        } else {
            "Linux"
        };
        let info = format!(
            "Risuko {}\nEngine {eng_ver}\n{platform}",
            env!("CARGO_PKG_VERSION"),
        );
        let ok = self.core.i18n().t("about.copied");
        toast::copy_text(&self.core, info, ok, window, cx);
        let seq = if let Some(ActiveModal::About {
            copied, copy_seq, ..
        }) = self.modal.value_mut()
        {
            *copy_seq = copy_seq.wrapping_add(1);
            *copied = true;
            cx.notify();
            Some(*copy_seq)
        } else {
            None
        };
        if let Some(target_seq) = seq {
            cx.spawn_in(window, async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(1800))
                    .await;
                let _ = this.update(cx, |ws, cx| {
                    if let Some(ActiveModal::About {
                        copied, copy_seq, ..
                    }) = ws.modal.value_mut()
                    {
                        if *copy_seq == target_seq {
                            *copied = false;
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    fn restart_task_to_dialog(
        &mut self,
        gid: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let uri = self
            .tasks
            .iter()
            .find(|t| t.gid == gid)
            .and_then(|t| t.copy_uri.clone())
            .or_else(|| {
                self.detail
                    .value()
                    .filter(|p| p.read(cx).gid() == gid)
                    .and_then(|p| p.read(cx).copy_uri())
            });
        spawn_core_result(
            &self.core,
            move |c| async move { c.get_task_option(&gid).await },
            window,
            cx,
            move |ws, res, w, cx| {
                let opts = res.unwrap_or_else(|_| json!({}));
                ws.open_add_task(AddTaskTab::Links, uri.clone(), w, cx);
                if let Some(ActiveModal::AddTask(ent)) = ws.modal.value() {
                    ent.update(cx, |v, cx| {
                        v.apply_initial_options(&opts, (!name.is_empty()).then_some(name), w, cx);
                    });
                }
            },
        );
    }

    fn run_task_toggle(
        &mut self,
        gid: String,
        name: String,
        op: TaskToggleOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = gid.clone();
        match op {
            TaskToggleOp::StartNow | TaskToggleOp::Resume | TaskToggleOp::Restart => {
                self.starts_by_user.insert(gid.clone());
            }
            TaskToggleOp::StopSeeding | TaskToggleOp::Pause => {
                self.starts_by_user.remove(&gid);
            }
        }
        spawn_core_result(
            &self.core,
            move |c| async move {
                match op {
                    TaskToggleOp::StopSeeding => c.stop_seeding(&gid).await.map(|_| ()),
                    TaskToggleOp::Pause => c.pause_task(&gid).await.map(|_| ()),
                    TaskToggleOp::StartNow => c.start_task_now(&gid).await,
                    TaskToggleOp::Resume => c.unpause_task(&gid).await.map(|_| ()),
                    TaskToggleOp::Restart => c.restart_task(&gid).await.map(|_| ()),
                }
            },
            window,
            cx,
            move |ws, res, w, cx| {
                let t = ws.core.i18n();
                match res {
                    Ok(_) => match op {
                        TaskToggleOp::StopSeeding => {
                            toast::info_for(
                                t.t("task.bt-stopping-seeding-tip"),
                                Duration::from_secs(8),
                                w,
                                cx,
                            );
                        }
                        TaskToggleOp::Pause => {
                            toast::info(
                                t.t_args("task.download-pause-message", &[("taskName", &name)]),
                                w,
                                cx,
                            );
                        }
                        TaskToggleOp::StartNow | TaskToggleOp::Resume | TaskToggleOp::Restart => {}
                    },
                    Err(_) => {
                        ws.starts_by_user.remove(&started);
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
                ws.refresh_tasks(w, cx);
                ws.refresh_open_detail(w, cx);
            },
        );
    }

    fn run_check_files(
        &mut self,
        gid: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        // Told first, since a small torrent is checked before the call returns
        toast::info(
            t.t_args("task.check-files-message", &[("taskName", &name)]),
            window,
            cx,
        );
        spawn_core_result(
            &self.core,
            move |c| async move { c.check_task_files(&gid).await },
            window,
            cx,
            move |ws, res, w, cx| {
                if let Err(e) = res {
                    let t = ws.core.i18n();
                    let failed = t.t_args("task.check-files-fail", &[("taskName", &name)]);
                    toast::error(format!("{failed}: {e}"), w, cx);
                }
                ws.refresh_tasks(w, cx);
                ws.refresh_open_detail(w, cx);
            },
        );
    }

    fn run_delete_tasks(
        &mut self,
        gids: Vec<String>,
        delete_files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.task_action_loading.is_some() || gids.is_empty() {
            return;
        }
        self.starts_by_user.retain(|gid| !gids.contains(gid));
        if let Some(panel) = self.detail.value() {
            if gids.iter().any(|g| g == panel.read(cx).gid()) {
                panel.update(cx, |p, _| p.stop_polling());
                self.detail.begin_close();
            }
        }
        let single_info = (gids.len() == 1).then(|| {
            let task = self.tasks.iter().find(|t| t.gid == gids[0]);
            let name = task.map(|t| t.name.clone()).unwrap_or_default();
            let is_record = task.is_some_and(|t| t.status.is_record());
            (name, is_record)
        });
        let loading_key = match &single_info {
            Some((_, true)) => "task.loading-remove-record",
            Some((_, false)) => "task.loading-delete-task",
            None => "task.loading-batch-delete-task",
        };
        let started = Instant::now();
        self.task_action_loading = Some(self.core.i18n().t(loading_key));
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move {
                let res = if gids.len() == 1 {
                    c.remove_task_detailed(&gids[0], delete_files).await
                } else {
                    c.batch_remove_detailed(&gids, delete_files).await
                };
                let min_display = Duration::from_millis(400);
                if let Some(rem) = min_display.checked_sub(started.elapsed()) {
                    tokio::time::sleep(rem).await;
                }
                res
            },
            window,
            cx,
            move |ws, res, w, cx| {
                ws.task_action_loading = None;
                let t = ws.core.i18n();
                match (res, single_info) {
                    (Ok(out), Some((name, is_record))) => {
                        let key = if is_record {
                            "task.remove-record-success"
                        } else {
                            "task.delete-task-success"
                        };
                        toast::success(t.t_args(key, &[("taskName", &name)]), w, cx);
                        if out.file_cleanup_error.is_some() {
                            toast::error(t.t("task.remove-task-file-fail"), w, cx);
                        }
                    }
                    (Err(_), Some((name, is_record))) => {
                        let key = if is_record {
                            "task.remove-record-fail"
                        } else {
                            "task.delete-task-fail"
                        };
                        toast::error(t.t_args(key, &[("taskName", &name)]), w, cx);
                    }
                    (Ok(out), None) => {
                        toast::success(t.t("task.batch-delete-task-success"), w, cx);
                        if out.file_cleanup_error.is_some() {
                            toast::error(t.t("task.remove-task-file-fail"), w, cx);
                        }
                    }
                    (Err(_), None) => toast::error(t.t("task.batch-delete-task-fail"), w, cx),
                }
                ws.refresh_tasks(w, cx);
                cx.notify();
            },
        );
    }

    fn run_task_op<F, Fut, T>(
        &mut self,
        op: F,
        ok_key: &'static str,
        err_key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        F: FnOnce(Arc<RisukoCore>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
        T: Send + 'static,
    {
        spawn_core_result(&self.core, op, window, cx, move |ws, res, w, cx| {
            let t = ws.core.i18n();
            match res {
                Ok(_) => toast::success(t.t(ok_key), w, cx),
                Err(_) => toast::error(t.t(err_key), w, cx),
            }
            ws.refresh_tasks(w, cx);
        });
    }

    fn run_resume_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_gids.is_empty() {
            self.run_resume_all(window, cx);
        } else {
            let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
            self.run_task_op(
                move |c| async move { c.batch_resume(&gids).await },
                "task.resume-selected-tasks-success",
                "task.resume-selected-tasks-fail",
                window,
                cx,
            );
        }
    }

    fn run_pause_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_gids.is_empty() {
            self.run_pause_all(window, cx);
        } else {
            let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
            self.run_task_op(
                move |c| async move { c.batch_pause(&gids).await },
                "task.pause-selected-tasks-success",
                "task.pause-selected-tasks-fail",
                window,
                cx,
            );
        }
    }

    fn run_pause_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_task_op(
            |c| async move { c.pause_all().await },
            "task.pause-all-task-success",
            "task.pause-all-task-fail",
            window,
            cx,
        );
    }

    fn run_resume_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_task_op(
            |c| async move { c.unpause_all().await },
            "task.resume-all-task-success",
            "task.resume-all-task-fail",
            window,
            cx,
        );
    }

    fn run_purge_completed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.detail.value() {
            if panel.read(cx).is_record() {
                panel.update(cx, |p, _| p.stop_polling());
                self.detail.begin_close();
            }
        }
        self.run_task_op(
            |c| async move { c.purge_download_result().await },
            "task.purge-record-success",
            "task.purge-record-fail",
            window,
            cx,
        );
    }

    fn run_move_task(&mut self, mv: TaskMove, window: &mut Window, cx: &mut Context<Self>) {
        let page = page_tasks(&self.tasks, self.page, self.page_size);
        let group_of = |gid: &String| {
            page.iter()
                .find(|t| t.gid == *gid)
                .and_then(|t| t.status.reorder_group())
        };
        let Some(target_group) = group_of(&mv.target) else {
            return;
        };
        if !self.can_reorder(cx)
            || mv.gids.is_empty()
            || !mv.gids.iter().all(|g| group_of(g) == Some(target_group))
        {
            return;
        }
        let move_set: BTreeSet<&str> = mv.gids.iter().map(String::as_str).collect();
        let mut moved = Vec::new();
        let mut rest = Vec::with_capacity(self.tasks.len());
        for task in self.tasks.drain(..) {
            if move_set.contains(task.gid.as_str()) {
                moved.push(task);
            } else {
                rest.push(task);
            }
        }
        if let Some(pos) = rest.iter().position(|t| t.gid == mv.target) {
            let insert_at = if mv.after { pos + 1 } else { pos };
            rest.splice(insert_at..insert_at, moved);
        } else {
            rest.extend(moved);
        }
        self.tasks = rest;
        // A list read before this move would put the row back for a moment
        self.reordered_at = self.refresh_seq;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.reorder_tasks(mv.gids, mv.target, mv.after).await },
            window,
            cx,
            |ws, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                ws.refresh_tasks(w, cx);
                ws.refresh_open_detail(w, cx);
            },
        );
    }

    fn open_confirm_delete(
        &mut self,
        gids: Vec<String>,
        delete_files: bool,
        cx: &mut Context<Self>,
    ) {
        let first = gids
            .first()
            .and_then(|g| self.tasks.iter().find(|t| t.gid == *g));
        let task_name = first.map(|t| t.name.clone()).unwrap_or_default();
        let is_record = gids.len() == 1 && first.is_some_and(|t| t.status.is_record());
        self.open_modal(
            ActiveModal::ConfirmDelete {
                gids,
                task_name,
                delete_files,
                is_record,
            },
            cx,
        );
    }

    fn handle_deep_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("risuko://auth") {
            let code = risuko_http::Url::parse(url)
                .ok()
                .and_then(|p| {
                    p.query_pairs()
                        .find(|(k, _)| k == "code")
                        .map(|(_, v)| v.into_owned())
                })
                .unwrap_or_default();
            spawn_core(
                &self.core,
                move |c| async move { c.complete_github_login(&code).await },
                window,
                cx,
                |ws, res, w, cx| {
                    let t = ws.core.i18n();
                    match res {
                        Ok(LinkLoginOutcome::SignedIn) => {
                            if matches!(ws.modal, OverlaySlot::Open(ActiveModal::Login(_))) {
                                ws.close_modal(cx);
                            }
                            toast::success(t.t("sync.login-verify-success"), w, cx);
                            ws.share_view.update(cx, |v, cx| {
                                v.refresh_transfers(cx);
                                v.resume_after_login(w, cx);
                            });
                            ws.preferences_view.update(cx, |_, cx| cx.notify());
                        }
                        Ok(LinkLoginOutcome::Failed) | Err(_) => {
                            let outdated = ws
                                .core
                                .auth_snapshot()
                                .server_config
                                .is_some_and(|c| !c.login_handoff);
                            let msg = t.t(if outdated {
                                "sync.login-server-outdated"
                            } else {
                                "sync.login-link-fail"
                            });
                            toast::push_with_duration(
                                ToastKind::Error,
                                msg.clone(),
                                Duration::from_secs(10),
                                w,
                                cx,
                            );
                            if let Some(ActiveModal::Login(ent)) = ws.modal.value() {
                                ent.update(cx, |v, cx| v.set_status(msg, cx));
                            }
                        }
                        Ok(LinkLoginOutcome::Ignored) => {}
                    }
                    cx.notify();
                },
            );
            return;
        }
        if lower.starts_with("risuko://share/") {
            let owned = url.to_string();
            self.set_section(NavSection::Share, window, cx);
            self.share_view
                .update(cx, |v, cx| v.open_from_deep_link(&owned, window, cx));
            cx.notify();
            return;
        }
        if lower.starts_with("risuko://") || lower.starts_with("mo://") {
            return;
        }
        self.open_add_task(AddTaskTab::Links, Some(url.to_string()), window, cx);
    }

    fn perform_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quit_state == QuitState::Quitting {
            return;
        }
        self.quit_state = QuitState::Quitting;
        if matches!(self.modal.value(), Some(ActiveModal::ConfirmQuit)) {
            self.modal = OverlaySlot::Hidden;
            cx.notify();
        }
        let saving = self.core.i18n().t("app.quit-saving");
        let stopped = run_on_core(&self.core, |c| async move {
            let _ = c.stop_engine().await;
        });
        cx.spawn_in(window, async move |_, cx| {
            let _ = toast::tell_if_slow(stopped, saving, cx).await;
            // The window may be closed by now
            (**cx).update(|cx| cx.quit());
        })
        .detach();
    }

    fn update_proxy(&self, url: &str) -> Result<Option<String>, String> {
        let cfg = self.core.config.lock().map_err(|e| e.to_string())?;
        risuko_core::preferences::resolve_proxy_for_scope(
            cfg.get_user_config(),
            cfg.get_system_config(),
            "update-app",
            &risuko_http::Url::parse(url).map_err(|e| e.to_string())?,
        )
    }

    fn finish_update_outcome(
        &mut self,
        downloading: bool,
        state: AboutUpdateState,
        kind: ToastKind,
        msg: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.update_state = state;
        if downloading {
            toast::update_progress(msg, Some(kind), window, cx);
        } else {
            toast::push(kind, msg, window, cx);
        }
        cx.notify();
    }

    fn run_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_update_busy() {
            return;
        }
        let t = self.core.i18n();
        if !updater::is_signed_updater_available() {
            let (kind, state, msg) = if os_services::updates_via_package_manager() {
                (
                    ToastKind::Info,
                    AboutUpdateState::UpToDate,
                    t.t("app.update-unavailable"),
                )
            } else {
                let msg = t.t("app.update-unsigned");
                (ToastKind::Error, AboutUpdateState::Failed(msg.clone()), msg)
            };
            self.finish_update_outcome(false, state, kind, msg, window, cx);
            return;
        }
        self.update_state = AboutUpdateState::Checking;
        toast::info(t.t("app.update-checking"), window, cx);
        cx.notify();
        let proxy = self.update_proxy("https://risuko.app/api/update/");
        let rx = run_on_core(&self.core, |core| async move {
            let res = updater::check_for_updates(proxy?).await;
            if res.is_ok() {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                let _ = core
                    .save_preference(
                        serde_json::json!({ "last-check-update-time": now_ms }),
                        true,
                    )
                    .await;
            }
            res
        });
        cx.spawn_in(window, async move |this, cx| {
            let checked = rx.await.map_err(|e| e.to_string()).and_then(|r| r);
            match checked {
                Ok(None) => {
                    let _ = this.update_in(cx, |ws, w, cx| {
                        let msg = ws.core.i18n().t("app.update-unavailable");
                        ws.finish_update_outcome(
                            false,
                            AboutUpdateState::UpToDate,
                            ToastKind::Success,
                            msg,
                            w,
                            cx,
                        );
                    });
                }
                Ok(Some(info)) => {
                    let _ = this.update_in(cx, |ws, w, cx| {
                        ws.prompt_and_download_update(info, w, cx);
                    });
                }
                Err(err) => {
                    let _ = this.update_in(cx, |ws, w, cx| {
                        let msg = ws
                            .core
                            .i18n()
                            .t_args("app.update-error", &[("error", &err)]);
                        ws.finish_update_outcome(
                            false,
                            AboutUpdateState::Failed(msg.clone()),
                            ToastKind::Error,
                            msg,
                            w,
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    fn prompt_and_download_update(
        &mut self,
        info: updater::UpdateInfo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        if info
            .signature
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        {
            let msg = t.t("app.update-unsigned");
            self.finish_update_outcome(
                false,
                AboutUpdateState::Failed(msg.clone()),
                ToastKind::Error,
                msg,
                window,
                cx,
            );
            return;
        }
        self.update_state = AboutUpdateState::Confirming {
            version: info.version.clone(),
            url: info.url.clone(),
        };
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::ConfirmUpdate { info }, cx);
    }

    fn cancel_signed_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let OverlaySlot::Open(ActiveModal::ConfirmUpdate { info }) = &self.modal {
            self.update_state = AboutUpdateState::Available {
                version: info.version.clone(),
                url: info.url.clone(),
            };
        }
        self.close_modal(cx);
        self.focus_handle.focus(window, cx);
        toast::info_for(
            self.core.i18n().t("app.update-cancelled"),
            Duration::from_secs(4),
            window,
            cx,
        );
    }

    fn confirm_signed_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = match &self.modal {
            OverlaySlot::Open(ActiveModal::ConfirmUpdate { info }) => info.clone(),
            OverlaySlot::Hidden | OverlaySlot::Open(_) | OverlaySlot::Closing(_) => return,
        };
        self.close_modal(cx);
        self.focus_handle.focus(window, cx);
        let t = self.core.i18n();
        cx.spawn_in(window, async move |this, cx| {
            let mut downloading = false;
            let outcome = run_signed_update_flow(&this, info, &mut downloading, &t, cx).await;
            let (state, kind, msg) = outcome.unwrap_or_else(|error| {
                let msg = t.t_args("app.update-error", &[("error", &error)]);
                (AboutUpdateState::Failed(msg.clone()), ToastKind::Error, msg)
            });
            let _ = this.update_in(cx, |ws, w, cx| {
                ws.finish_update_outcome(downloading, state, kind, msg, w, cx);
            });
        })
        .detach();
    }

    fn open_add_task(
        &mut self,
        tab: AddTaskTab,
        initial_uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let OverlaySlot::Open(ActiveModal::CreateTorrent(ct)) = &self.modal {
            let entry = self.pending_add_task.get_or_insert(PendingAddTask {
                tab,
                uris: Vec::new(),
                files: Vec::new(),
            });
            if let Some(u) = initial_uri.filter(|s| !s.trim().is_empty()) {
                entry.uris.push(u);
            }
            ct.update(cx, |v, cx| v.set_add_task_waiting(true, cx));
            return;
        }
        if let OverlaySlot::Open(ActiveModal::AddTask(ent)) = &self.modal {
            if let Some(u) = initial_uri.filter(|s| !s.trim().is_empty()) {
                ent.update(cx, |v, cx| v.append_uris(&u, window, cx));
            }
            return;
        }
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            AddTaskView::new(
                self.core.clone(),
                tab,
                initial_uri,
                window,
                cx,
                move |ev, w, cx| {
                    let _ = weak.update(cx, |ws, cx| match ev {
                        AddTaskEvent::Done {
                            jump_to_downloading,
                        } => {
                            ws.close_modal(cx);
                            ws.focus_handle.focus(w, cx);
                            if jump_to_downloading {
                                ws.set_section(NavSection::Tasks, w, cx);
                                ws.filter = TaskViewFilter::Active;
                                ws.page = 1;
                            }
                            ws.refresh_tasks(w, cx);
                        }
                        AddTaskEvent::Cancel => {
                            ws.close_modal(cx);
                            ws.focus_handle.focus(w, cx);
                        }
                        AddTaskEvent::OpenCreateTorrent => ws.open_create_torrent(w, cx),
                    });
                },
            )
        });
        self.open_modal(ActiveModal::AddTask(view), cx);
    }

    fn open_add_task_files(
        &mut self,
        paths: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let OverlaySlot::Open(ActiveModal::CreateTorrent(ct)) = &self.modal {
            let entry = self.pending_add_task.get_or_insert(PendingAddTask {
                tab: AddTaskTab::Links,
                uris: Vec::new(),
                files: Vec::new(),
            });
            entry.files.extend(paths);
            ct.update(cx, |v, cx| v.set_add_task_waiting(true, cx));
            return;
        }
        if !matches!(self.modal, OverlaySlot::Open(ActiveModal::AddTask(_))) {
            self.open_add_task(AddTaskTab::Links, None, window, cx);
        }
        if let Some(ActiveModal::AddTask(ent)) = self.modal.value() {
            ent.update(cx, |v, cx| v.append_files(paths, window, cx));
        }
    }

    fn close_modal_cb(
        refresh: bool,
        cx: &Context<Self>,
    ) -> impl Fn(&mut Window, &mut gpui_kit::App) + 'static {
        let weak = cx.weak_entity();
        move |w, cx| {
            let _ = weak.update(cx, |ws, cx| {
                ws.close_modal(cx);
                ws.focus_handle.focus(w, cx);
                if refresh {
                    ws.refresh_tasks(w, cx);
                    ws.refresh_open_detail(w, cx);
                }
            });
        }
    }

    fn open_create_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            CreateTorrentView::new(self.core.clone(), window, cx, move |w, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.close_modal(cx);
                    ws.focus_handle.focus(w, cx);
                    ws.drain_pending_add_task(w, cx);
                });
            })
        });
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::CreateTorrent(view), cx);
    }

    fn open_edit_task(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let on_save = Self::close_modal_cb(true, cx);
        let on_cancel = Self::close_modal_cb(false, cx);
        let view =
            cx.new(|cx| EditTaskView::new(self.core.clone(), gid, window, cx, on_save, on_cancel));
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::EditTask(view), cx);
    }

    fn open_schedule_dialog(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let task = self.tasks.iter().find(|t| t.gid == gid);
        let task_name = task.map(|t| t.name.clone()).unwrap_or_default();
        let existing = task.and_then(|t| t.status.scheduled_start());
        let on_done = Self::close_modal_cb(true, cx);
        let on_cancel = Self::close_modal_cb(false, cx);
        let view = cx.new(|cx| {
            ScheduleDialogView::new(
                self.core.clone(),
                gid,
                task_name,
                existing,
                cx,
                on_done,
                on_cancel,
            )
        });
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::Schedule(view), cx);
    }

    fn open_missed_schedules(
        &mut self,
        gids: Vec<String>,
        items: Vec<MissedScheduleItem>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resolved: Vec<MissedScheduleItem> = if !items.is_empty() {
            items
        } else {
            gids.into_iter()
                .map(|gid| {
                    let t = self.tasks.iter().find(|it| it.gid == gid);
                    MissedScheduleItem {
                        name: t.map(|it| it.name.clone()).unwrap_or_else(|| gid.clone()),
                        start_at: t.and_then(|it| it.status.scheduled_start()).unwrap_or(0),
                        gid,
                    }
                })
                .collect()
        };
        let on_close = Self::close_modal_cb(true, cx);
        let view = cx.new(|_| MissedScheduleDialogView::new(self.core.clone(), resolved, on_close));
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::MissedSchedules(view), cx);
    }

    fn open_cloudflare_dialog(
        &mut self,
        spec: CloudflareSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on_close = Self::close_modal_cb(true, cx);
        let view =
            cx.new(|cx| CloudflareDialogView::new(self.core.clone(), spec, window, cx, on_close));
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::Cloudflare(view), cx);
    }

    fn open_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_close = Self::close_modal_cb(false, cx);
        self.modal_focus.focus(window, cx);
        let view = cx.new(|cx| LoginDialogView::new(self.core.clone(), window, cx, on_close));
        self.open_modal(ActiveModal::Login(view), cx);
    }

    fn open_detail(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.detail.is_open() {
            if let Some(prev) = self.detail.value() {
                if prev.read(cx).gid() == gid {
                    prev.update(cx, |p, cx| p.refresh(window, cx));
                    if window.viewport_size().width < px(1100.0) {
                        self.detail_focus.focus(window, cx);
                    }
                    cx.notify();
                    return;
                }
            }
        }
        let previous = self.detail.value().cloned();
        if let Some(prev) = &previous {
            prev.update(cx, |p, _| p.stop_polling());
        }
        if previous
            .as_ref()
            .is_none_or(|prev| prev.read(cx).gid() != gid)
        {
            let stays_under = self.detail.is_open() && self.detail_motion.is_docked();
            self.detail_underlay = previous.filter(|_| stays_under);
            self.detail_motion.launch(window, cx);
        }
        let initial_task = self.tasks.iter().find(|t| t.gid == gid).cloned();
        let w1 = cx.weak_entity();
        let w2 = cx.weak_entity();
        let w3 = cx.weak_entity();
        let dispatch: Dispatch = Rc::new(move |act, w, cx| {
            let _ = w3.update(cx, |ws, cx| ws.dispatch(act, w, cx));
        });
        let panel = cx.new(|cx| {
            TaskDetailPanel::new(
                self.core.clone(),
                gid,
                initial_task,
                dispatch,
                window,
                cx,
                move |w, cx| {
                    let _ = w1.update(cx, |ws, cx| ws.finish_detail_close(w, cx));
                },
                move |w, cx| {
                    let _ = w2.update(cx, |ws, cx| ws.refresh_tasks(w, cx));
                },
            )
        });
        self.detail = OverlaySlot::Open(panel);
        self.sync_background_refresh_guard(window, cx);
        if window.viewport_size().width < px(1100.0) {
            self.detail_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn close_detail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.detail.value() {
            panel.update(cx, |p, _| p.stop_polling());
        }
        self.finish_detail_close(window, cx);
    }

    fn finish_detail_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.detail.begin_close();
        self.sync_background_refresh_guard(window, cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn render_modal_content(
        &self,
        modal: &ActiveModal,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        match modal {
            ActiveModal::AddTask(v) => v.clone().into_any_element(),
            ActiveModal::CreateTorrent(v) => v.clone().into_any_element(),
            ActiveModal::EditTask(v) => v.clone().into_any_element(),
            ActiveModal::Login(v) => v.clone().into_any_element(),
            ActiveModal::Schedule(v) => v.clone().into_any_element(),
            ActiveModal::LogInspector(v) => {
                let win_size = window.viewport_size();
                let modal_w = (f32::from(win_size.width) * 0.92).clamp(520.0, 1100.0);
                let modal_h = (f32::from(win_size.height) * 0.84).clamp(380.0, 860.0);
                div()
                    .id("log-modal-card")
                    .w(px(modal_w))
                    .h(px(modal_h))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border_strong)
                    .shadow_xl()
                    .overflow_hidden()
                    .child(v.clone())
                    .into_any_element()
            }
            ActiveModal::About {
                engine_version,
                enabled_features,
                copied,
                ..
            } => render_about_dialog(
                AboutProps {
                    engine_version,
                    enabled_features,
                    update: &self.update_state,
                    copied: *copied,
                },
                t,
                palette,
                dispatch,
                cx,
            )
            .into_any_element(),
            ActiveModal::ConfirmUpdate { info } => {
                render_confirm_update(&info.version, t, palette, dispatch, cx).into_any_element()
            }
            ActiveModal::ConfirmQuit => {
                render_confirm_quit(self.counts.active, t, palette, dispatch, cx).into_any_element()
            }
            ActiveModal::ConfirmDelete {
                gids,
                task_name,
                delete_files,
                is_record,
            } => render_confirm_delete(
                ConfirmDeleteView {
                    count: gids.len(),
                    task_name,
                    delete_files: *delete_files,
                    is_record: *is_record,
                },
                t,
                palette,
                dispatch,
                cx,
            )
            .into_any_element(),
            ActiveModal::MissedSchedules(v) => v.clone().into_any_element(),
            ActiveModal::Cloudflare(v) => v.clone().into_any_element(),
            ActiveModal::ScriptApproval { command, args } => {
                render_script_approval(command, args, t, palette, dispatch, cx).into_any_element()
            }
        }
    }

    fn render_topbar(
        &self,
        rtl: bool,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        weak: &gpui_kit::WeakEntity<Self>,
        window: &Window,
    ) -> impl IntoElement {
        let bar = h_flex()
            .group("topbar")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(TITLEBAR_HEIGHT)
            .items_center();
        #[cfg(target_os = "macos")]
        {
            let _ = (rtl, t, palette, weak, window);
            bar.window_control_area(WindowControlArea::Drag)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let w_close = weak.clone();
            let maximized = window.is_maximized();
            let max_icon = if maximized {
                IconName::Minimize2
            } else {
                IconName::Maximize2
            };
            let drag_spacer = div()
                .flex_1()
                .h_full()
                .window_control_area(WindowControlArea::Drag);
            let controls = h_flex()
                .items_center()
                .opacity(0.45)
                .group_hover("topbar", |s| s.opacity(1.0))
                .child(win_ctrl_btn(
                    WinCtrlSpec {
                        id: "win-min",
                        icon: IconName::Minus,
                        label: t.t("window.minimize"),
                        area: WindowControlArea::Min,
                        danger: false,
                    },
                    palette,
                    |w, _| {
                        w.minimize_window();
                    },
                ))
                .child(win_ctrl_btn(
                    WinCtrlSpec {
                        id: "win-max",
                        icon: max_icon,
                        label: t.t("window.zoom"),
                        area: WindowControlArea::Max,
                        danger: false,
                    },
                    palette,
                    |w, _| {
                        w.zoom_window();
                    },
                ))
                .child(win_ctrl_btn(
                    WinCtrlSpec {
                        id: "win-close",
                        icon: IconName::X,
                        label: t.t("window.close"),
                        area: WindowControlArea::Close,
                        danger: true,
                    },
                    palette,
                    move |w, cx| {
                        let _ = w_close.update(cx, |ws, cx| {
                            if !ws.legal_accepted {
                                ws.perform_quit(w, cx);
                            } else {
                                ws.handle_shell_command(ShellCommand::HideMain, w, cx);
                            }
                        });
                    },
                ));
            if rtl {
                bar.child(controls).child(drag_spacer)
            } else {
                bar.child(drag_spacer).child(controls)
            }
        }
    }

    fn handle_external_drop(
        &mut self,
        paths: &ExternalPaths,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.legal_accepted
            || matches!(self.modal, OverlaySlot::Open(ActiveModal::CreateTorrent(_)))
        {
            return;
        }
        let supported: Vec<String> = paths
            .paths()
            .iter()
            .filter(|p| single_instance::is_supported_task_file(p))
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        if supported.is_empty() {
            toast::error(
                self.core.i18n().t("task.new-task-file-required"),
                window,
                cx,
            );
            return;
        }
        self.open_add_task_files(supported, window, cx);
    }
}

#[cfg(not(target_os = "macos"))]
struct WinCtrlSpec {
    id: &'static str,
    icon: IconName,
    label: String,
    area: WindowControlArea,
    danger: bool,
}

#[cfg(not(target_os = "macos"))]
fn win_ctrl_btn(
    spec: WinCtrlSpec,
    palette: RisukoPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let tip = gpui_kit::SharedString::from(spec.label.clone());
    let btn = h_flex()
        .id(spec.id)
        .w(px(44.))
        .h(px(36.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .aria_label(spec.label)
        .text_color(palette.text_2)
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .hover(move |s| {
            if spec.danger {
                s.bg(palette.danger).text_color(palette.danger_fg)
            } else {
                s.bg(palette.surface_2).text_color(palette.text_1)
            }
        })
        .child(Icon::new(spec.icon).size(px(12.)));
    #[cfg(target_os = "windows")]
    {
        let _ = on_click;
        btn.window_control_area(spec.area)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = spec.area;
        btn.on_mouse_down(gpui_kit::MouseButton::Left, |_, w, cx| {
            w.prevent_default();
            cx.stop_propagation();
        })
        .on_click(move |_, w, cx| {
            cx.stop_propagation();
            on_click(w, cx);
        })
    }
}

fn build_child_views(
    core: &Arc<RisukoCore>,
    weak: &WeakEntity<WorkspaceView>,
    window: &mut Window,
    cx: &mut Context<WorkspaceView>,
) -> (
    Entity<ShareView>,
    Entity<StatsView>,
    Entity<HealthView>,
    Entity<PreferencesView>,
) {
    let w_share = weak.clone();
    let share_view = cx.new(|cx| {
        ShareView::new(core.clone(), window, cx, move |w, cx| {
            let _ = w_share.update(cx, |ws, cx| ws.open_login(w, cx));
        })
    });
    let stats_view = cx.new(|cx| StatsView::new(core.clone(), cx));
    let w_health = weak.clone();
    let w_logs = weak.clone();
    let health_view = cx.new(|_| {
        HealthView::new(
            core.clone(),
            move |tab, w, cx| {
                let _ = w_health.update(cx, |ws, cx| {
                    ws.set_section(NavSection::Preferences, w, cx);
                    ws.preferences_view
                        .update(cx, |p, cx| p.open_tab(&tab, w, cx));
                    cx.notify();
                });
            },
            move |w, cx| {
                let _ = w_logs.update(cx, |ws, cx| ws.open_log_inspector(w, cx));
            },
        )
    });
    let w_pref = weak.clone();
    let w_login = weak.clone();
    let w_leave = weak.clone();
    let preferences_view = cx.new(|cx| {
        PreferencesView::new(
            core.clone(),
            window,
            cx,
            PreferencesCallbacks {
                on_config_changed: Box::new(move |w, cx| {
                    let _ = w_pref.update(cx, |ws, cx| {
                        ws.sync_config_ui(w, cx);
                        ws.refresh_tasks(w, cx);
                        let t = ws.core.i18n();
                        if let Ok(raw) = ws.core.get_config() {
                            let cfg = DesktopConfig::from_value(&raw);
                            tray::refresh_tray_preferences(
                                cx,
                                cfg.tray_speedometer == SpeedometerMode::Visible,
                                &t,
                            );
                            app_menu::set_app_menu_hidden(
                                cx,
                                cfg.app_menu == AppMenuMode::Hidden,
                                &t,
                            );
                            if cfg!(target_os = "macos") {
                                app_menu::update_native_menus(cx, &t);
                            }
                        } else {
                            tray::update_tray_labels(cx, &t);
                            app_menu::update_native_menus(cx, &t);
                        }
                        cx.notify();
                    });
                }),
                on_open_login: Box::new(move |w, cx| {
                    let _ = w_login.update(cx, |ws, cx| ws.open_login(w, cx));
                }),
                on_leave_section: Box::new(move |sec, w, cx| {
                    let _ = w_leave.update(cx, |ws, cx| ws.complete_select_section(sec, w, cx));
                }),
            },
        )
    });
    (share_view, stats_view, health_view, preferences_view)
}

impl WorkspaceView {
    fn render_main_pane(
        &self,
        page: NavSection,
        detail: &DetailFrame,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = self.core.i18n();
        match page {
            NavSection::Tasks => render_tasks_view(
                TasksViewProps {
                    filter: self.filter,
                    tasks_filter: self.tasks_criteria.filter,
                    tasks: &self.tasks,
                    tab_total_bytes: self.tab_bytes.total,
                    tab_completed_bytes: self.tab_bytes.completed,
                    tags: &self.tags,
                    selected_tag: self.selected_tag.as_deref(),
                    selected: &self.selected_gids,
                    collapsed_files: &self.collapsed_files_gids,
                    sort_by: self.sort_by,
                    sort_asc: self.sort_dir == SortDir::Asc,
                    page: self.page,
                    page_size: self.page_size,
                    density: self.density,
                    background_refresh: self.background_refresh,
                    search_input: &self.search_input,
                    can_reorder: self.can_reorder(cx),
                    open_menu: self.open_toolbar_menu,
                    refresh_spin_at: self.refresh_spin_at,
                    action_loading_text: self.task_action_loading.as_deref(),
                    detail_slot: detail.slot,
                    away_gid: detail.away_gid.as_deref(),
                    geometry: &self.row_geometry,
                },
                &t,
                palette,
                dispatch,
                window,
                cx,
            )
            .into_any_element(),
            NavSection::Share => self.share_view.clone().into_any_element(),
            NavSection::Soulseek => self.soulseek_view.clone().into_any_element(),
            NavSection::Stats => self.stats_view.clone().into_any_element(),
            NavSection::Health => self.health_view.clone().into_any_element(),
            NavSection::Preferences => self.preferences_view.clone().into_any_element(),
        }
    }

    fn row_flight(
        &self,
        panel: &Entity<TaskDetailPanel>,
        anchor: SharedAnchor,
        shell: &ShellProps<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<RowFlight> {
        let task = {
            let panel = panel.read(cx);
            self.tasks
                .iter()
                .find(|task| task.gid == panel.gid())
                .or_else(|| panel.task())
                .cloned()?
        };
        let face = render_row_face(
            &RowFaceProps {
                selected: self.selected_gids.contains(&task.gid),
                files_collapsed: self.collapsed_files_gids.contains(&task.gid),
                density: self.density,
                title_width: anchor.title.map(|title| title.size.width),
                task: &task,
            },
            shell.t,
            shell.palette,
            shell.dispatch,
            window,
            cx,
        );
        Some(RowFlight {
            anchor,
            name: face.name,
            surface: face.surface,
            content: face.content,
        })
    }

    fn render_detail(
        &mut self,
        page: NavSection,
        shell: &ShellProps<'_>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> DetailFrame {
        let rtl = shell.t.is_rtl();
        let mode = DetailMode::for_window(window.viewport_size().width);
        let on_page = page == NavSection::Tasks;
        let open = on_page && self.section == NavSection::Tasks && self.detail.is_open();
        let sample = self.detail_motion.sample(open, window, cx);
        self.detail
            .finish_close_if_done(on_page && sample.flight > 0.);
        let slot = mode.slot_width(sample.dock);
        let Some(panel) = self.detail.value().filter(|_| on_page).cloned() else {
            self.detail_underlay = None;
            self.detail_motion.settle();
            self.detail_motion.set_slot(slot);
            return DetailFrame {
                slot,
                away_gid: None,
                layer: None,
            };
        };

        let gid = panel.read(cx).gid().to_owned();
        let flying = !open || sample.flight < 1.;
        let anchor = if flying {
            let row = self.row_geometry.anchor(&gid);
            self.detail_motion.track(row, rtl)
        } else {
            self.detail_motion.settle();
            None
        };
        self.detail_motion.set_slot(slot);
        if !(open && flying) {
            self.detail_underlay = None;
        }

        let root = self.detail_motion.root(window);
        let dock = mode.dock_bounds(root, rtl);
        let flight = flying.then(|| DetailFlight {
            frame: match anchor {
                Some(anchor) => FlightFrame::from_row(
                    anchor.visible,
                    row_radius(self.density),
                    dock,
                    sample.flight,
                ),
                None => FlightFrame::from_edge(dock, rtl, sample.flight),
            },
            row: anchor.and_then(|a| self.row_flight(&panel, a, shell, window, cx)),
        });
        let title_travels = flight
            .as_ref()
            .and_then(|flight| flight.row.as_ref())
            .is_some_and(|row| row.anchor.title.is_some());
        let title = if title_travels {
            HeaderTitle::Travelling
        } else {
            HeaderTitle::Shown
        };
        panel.update(cx, |p, _| {
            p.set_presentation(mode == DetailMode::Inline, title);
        });
        let layer = render_detail_layer(
            DetailLayerProps {
                panel: &panel,
                underlay: self.detail_underlay.as_ref(),
                panel_frame: &self.detail_panel_frame,
                panel_title: panel.read(cx).title_bounds(),
                focus: &self.detail_focus,
                mode,
                open,
                rtl,
                sample,
                root,
                flight,
            },
            shell.palette,
            shell.dispatch,
        );
        DetailFrame {
            slot,
            away_gid: (mode == DetailMode::Sheet).then_some(gid),
            layer: Some(layer),
        }
    }

    fn render_modal_overlay(
        &mut self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        weak: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let modal_shade = overlay_opacity("modal-backdrop", self.modal.is_open(), window, cx);
        let modal_id = self.modal.value().map_or("no-modal", ActiveModal::kind_key);
        let sample = modal_presence(modal_id, self.modal.is_open(), window, cx);
        self.modal.finish_close_if_done(sample.should_render());
        if !sample.should_render() {
            return None;
        }
        let m = self.modal.value()?;
        let p = sample.progress.clamp(0.0, 1.0);
        let content = self.render_modal_content(m, t, palette, dispatch, window, cx);
        let w_bg = weak.clone();
        Some(
            div()
                .id("workspace-modal-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0.0, 0.0, 0.0, modal_shade))
                .when(self.modal.is_open(), |el| {
                    el.occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_click(move |_, w, cx| {
                            let _ = w_bg.update(cx, |ws, cx| {
                                ws.dismiss_modal_outside(w, cx);
                                if !ws.modal.is_open() {
                                    ws.focus_handle.focus(w, cx);
                                }
                            });
                        })
                })
                .test_support()
                .child(
                    div()
                        .id("workspace-modal-card")
                        .relative()
                        .top(px((1.0 - p) * if self.modal.is_open() { 4.0 } else { 2.0 }))
                        .opacity(p)
                        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(content)
                        .focus_trap("modal-input-focus", &self.modal_focus),
                ),
        )
    }
    fn render_shell_row(
        &mut self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        weak: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (gpui_kit::Div, Option<gpui_kit::Stateful<gpui_kit::Div>>) {
        let rtl = t.is_rtl();
        let sidebar = render_sidebar(
            &SidebarProps {
                collapsed: self.sidebar_layout == SidebarLayout::Collapsed,
                section: self.section,
                filter: self.filter,
                last_top_pill_y: self.last_top_pill_y,
                last_bottom_pill_y: self.last_bottom_pill_y,
                counts: self.counts.clone(),
                download_speed: self.download_speed,
                upload_speed: self.upload_speed,
                engine_mode: self.engine_mode,
            },
            t,
            palette,
            dispatch,
            window,
            cx,
        );
        let (page, opacity, offset) = page_swap("workspace-page", self.section, window, cx);
        let detail = self.render_detail(
            page,
            &ShellProps {
                t,
                palette,
                dispatch,
            },
            window,
            cx,
        );
        let main_pane = self.render_main_pane(page, &detail, palette, dispatch, window, cx);

        let row = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .when(rtl, |el| el.flex_row_reverse())
            .child(sidebar)
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_hidden()
                    .bg(palette.bg)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .pt(TITLEBAR_HEIGHT)
                            .child(
                                v_flex()
                                    .relative()
                                    .top(offset)
                                    .opacity(opacity)
                                    .flex_1()
                                    .min_h_0()
                                    .w_full()
                                    .child(main_pane)
                                    .when(page != self.section, |el| {
                                        el.child(div().absolute().inset_0().occlude())
                                    }),
                            ),
                    )
                    .child(self.render_topbar(rtl, t, palette, weak, window)),
            );
        (row, detail.layer.map(|layer| layer.opacity(opacity)))
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_window_rem_size(window, cx);
        let palette = RisukoPalette::current(cx);
        let font_family = Theme::global(cx).font_family.clone();
        let t = self.core.i18n();
        if let Some(y) = top_pill_y(self.section, self.filter) {
            self.last_top_pill_y = y;
        }
        if let Some(y) = bottom_pill_y(self.section) {
            self.last_bottom_pill_y = y;
        }

        let weak = cx.weak_entity();
        let w_disp = weak.clone();
        let dispatch: Dispatch = Rc::new(move |act, w, cx| {
            let _ = w_disp.update(cx, |ws, cx| ws.dispatch(act, w, cx));
        });
        let root_probe = self.detail_motion.root_probe();
        let (shell_row, detail_layer) =
            self.render_shell_row(&t, palette, &dispatch, &weak, window, cx);
        let modal_overlay = self.render_modal_overlay(&t, palette, &dispatch, &weak, window, cx);

        div()
            .id("workspace-root")
            .font_family(font_family)
            .font_features(tabular_nums())
            .track_focus(&self.focus_handle)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, w, cx| {
                this.handle_external_drop(paths, w, cx);
            }))
            .on_action(cx.listener(|this, _: &InputSelectAll, _, cx| {
                if this.legal_accepted
                    && !this.modal.is_open()
                    && !this.detail.is_open()
                    && this.section == NavSection::Tasks
                {
                    this.select_page(false);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, w, cx| {
                this.handle_key_down(ev, w, cx);
            }))
            .relative()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(palette.bg)
            .text_color(palette.text_1)
            .on_prepaint(move |bounds, _, _| root_probe.set(Some(bounds)))
            .child(shell_row)
            .when_some(detail_layer, |el, layer| el.child(layer))
            .when_some(self.shutdown_seconds, |el, secs| {
                el.child(render_shutdown_banner(secs, &t, palette, &dispatch, cx))
            })
            .when_some(modal_overlay, |el, ov| el.child(ov))
            .when(!self.legal_accepted, |el| {
                el.child(render_legal_gate(
                    &t,
                    palette,
                    LegalGateFocus {
                        card: &self.legal_card_focus,
                        terms: &self.legal_terms_focus,
                        privacy: &self.legal_privacy_focus,
                        agree: &self.legal_agree_focus,
                    },
                    &dispatch,
                    cx,
                ))
            })
            .test_support()
    }
}

impl WorkspaceView {
    fn handle_modal_enter(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        match &self.modal {
            OverlaySlot::Open(ActiveModal::ConfirmQuit) => self.perform_quit(w, cx),
            OverlaySlot::Open(ActiveModal::ConfirmDelete { .. }) => {
                self.dispatch_modal_action(ModalAction::ConfirmDelete, w, cx);
            }
            OverlaySlot::Open(ActiveModal::ConfirmUpdate { .. }) => {
                self.confirm_signed_update(w, cx);
            }
            OverlaySlot::Open(ActiveModal::ScriptApproval { command, args }) => {
                let (command, args) = (command.clone(), args.clone());
                self.dispatch_modal_action(ModalAction::ApproveScript { command, args }, w, cx);
            }
            OverlaySlot::Open(ActiveModal::Schedule(ent)) => {
                ent.clone().update(cx, |v, cx| v.confirm(w, cx));
            }
            OverlaySlot::Open(ActiveModal::MissedSchedules(ent)) => {
                ent.clone().update(cx, |v, cx| v.start_all(w, cx));
            }
            OverlaySlot::Hidden
            | OverlaySlot::Closing(_)
            | OverlaySlot::Open(
                ActiveModal::AddTask(_)
                | ActiveModal::CreateTorrent(_)
                | ActiveModal::EditTask(_)
                | ActiveModal::Login(_)
                | ActiveModal::LogInspector(_)
                | ActiveModal::About { .. }
                | ActiveModal::Cloudflare(_),
            ) => {}
        }
    }

    fn handle_key_down(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.legal_accepted {
            return;
        }
        if ev.keystroke.key.eq_ignore_ascii_case("escape") && !input_is_composing(w, cx) {
            if self.modal.is_open() {
                self.dismiss_modal_outside(w, cx);
                if !self.modal.is_open() {
                    self.focus_handle.focus(w, cx);
                }
            } else if self.open_toolbar_menu.is_some() {
                self.open_toolbar_menu = None;
                cx.notify();
            } else if self.detail.is_open() {
                self.close_detail(w, cx);
            }
        } else if ev.keystroke.key.eq_ignore_ascii_case("enter") && !input_is_composing(w, cx) {
            self.handle_modal_enter(w, cx);
        }
    }
}

struct DownloadErrorNotice {
    gid: String,
    name: String,
    error_code: String,
    error_message: String,
}

async fn run_signed_update_flow(
    this: &WeakEntity<WorkspaceView>,
    info: updater::UpdateInfo,
    downloading: &mut bool,
    t: &risuko_core::i18n::I18n,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Result<(AboutUpdateState, ToastKind, String), String> {
    let directory = this
        .update(cx, |ws, _| {
            let dir = ws.core.paths.cache_dir.join("updates");
            let _ = std::fs::create_dir_all(&dir);
            dir
        })
        .map_err(|e| e.to_string())?;
    let (tx, percentages) = async_channel::unbounded();
    let download = this
        .update_in(cx, |ws, w, cx| {
            *downloading = true;
            let start = t.t("app.update-download");
            ws.update_state = AboutUpdateState::Downloading(start.clone());
            toast::update_progress(start, None, w, cx);
            cx.notify();
            let proxy = ws.update_proxy(&info.url);
            run_on_core(&ws.core, move |_| async move {
                let _ = std::fs::read_dir(&directory).map(|entries| {
                    for entry in entries.flatten() {
                        let _ = std::fs::remove_file(entry.path());
                    }
                });
                updater::download_update(info, &directory, proxy?.as_deref(), |n| {
                    let _ = tx.try_send(n);
                })
                .await
            })
        })
        .map_err(|e| e.to_string())?;
    while let Ok(percent) = percentages.recv().await {
        let text = t.t_args("app.update-progress", &[("progress", &percent.to_string())]);
        this.update_in(cx, |ws, w, cx| {
            ws.update_state = AboutUpdateState::Downloading(text.clone());
            toast::update_progress(text, None, w, cx);
            cx.notify();
        })
        .map_err(|e| e.to_string())?;
    }
    match download.await.map_err(|e| e.to_string())? {
        Ok(path) => install_downloaded_update(this, path, t, cx).await,
        Err(updater::DownloadError::Signature) => {
            let msg = t.t("app.update-unsigned");
            Ok((AboutUpdateState::Failed(msg.clone()), ToastKind::Error, msg))
        }
        Err(updater::DownloadError::Other(message)) => Err(message),
    }
}

async fn install_downloaded_update(
    this: &WeakEntity<WorkspaceView>,
    path: std::path::PathBuf,
    t: &risuko_core::i18n::I18n,
    cx: &mut gpui_kit::AsyncWindowContext,
) -> Result<(AboutUpdateState, ToastKind, String), String> {
    let install_msg = t.t("app.update-install");
    let install_rx = this
        .update_in(cx, |ws, w, cx| {
            ws.update_state = AboutUpdateState::Downloading(install_msg.clone());
            toast::update_progress(install_msg, None, w, cx);
            cx.notify();
            windows::release_single_instance_guard(cx);
            let pkg = path.clone();
            run_on_core(&ws.core, move |core| async move {
                stop_and_install_update_package(&core, pkg).await
            })
        })
        .map_err(|e| e.to_string())?;
    match install_rx.await.map_err(|e| e.to_string())? {
        Ok(()) => {
            let relaunch = t.t("app.update-relaunching");
            (**cx).update(|cx| cx.quit());
            Ok((
                AboutUpdateState::Downloaded(relaunch.clone()),
                ToastKind::Success,
                relaunch,
            ))
        }
        Err(err) => {
            (**cx).update(|cx| windows::restore_single_instance_guard(cx));
            let msg = t.t_args("app.update-error", &[("error", &err)]);
            Ok((AboutUpdateState::Failed(msg.clone()), ToastKind::Error, msg))
        }
    }
}

async fn stop_and_install_update_package(
    core: &Arc<RisukoCore>,
    pkg: std::path::PathBuf,
) -> Result<(), String> {
    let active_gids: Vec<String> = if let Some(mgr) = risuko_core::engine::get_manager().await {
        mgr.tell_active(&["gid".into()])
            .await
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| {
                        v.get("gid")
                            .and_then(serde_json::Value::as_str)
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let _ = tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
    let _ = core.stop_engine().await;
    let install_res =
        tokio::task::spawn_blocking(move || updater::install_and_relaunch_package(&pkg))
            .await
            .map_err(|e| e.to_string())
            .and_then(|r| r);
    if install_res.is_err() {
        let _ = core.start_engine().await;
        if !active_gids.is_empty() {
            let _ = core.batch_resume(&active_gids).await;
        }
    }
    install_res
}

fn push_error_toast(
    text: String,
    doc_url: Option<String>,
    action_label: String,
    duration: Duration,
    t: &risuko_core::i18n::I18n,
    window: &mut Window,
    cx: &mut gpui_kit::App,
) {
    if !toast::has_room(ToastKind::Error, window, cx) {
        return;
    }
    if let Some(url) = doc_url {
        let open_failed = t.t("app.open-url-failed");
        toast::error_with_action_for(
            text,
            action_label,
            duration,
            move |w, cx| {
                let url = url.clone();
                let failed = open_failed.clone();
                toast::open_off_thread(
                    move || os_services::open_url(&url).map_err(|_| failed),
                    |_, _| {},
                    w,
                    cx,
                );
            },
            window,
            cx,
        );
    } else {
        toast::error_for(text, duration, window, cx);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::component::WindowExt as _;
    use gpui_kit::{
        px, size, AnyWindowHandle, AppContext as _, Bounds, Entity, TestAppContext,
        VisualTestContext, WindowBounds, WindowOptions, WindowVisibility,
    };
    use risuko_core::paths::AppPaths;
    use risuko_core::runtime_policies::{CheckedFiles, CoreEvent};
    use risuko_core::RisukoCore;
    use serde_json::json;

    use crate::shell::{app_menu, ShellBus};
    use crate::ui::model::{BackgroundRefreshMode, TaskToggleOp};
    use crate::ui::toast::{LastToast, ToastKind};

    use super::{ActiveModal, OverlaySlot, QuitState, WorkspaceView};

    pub(crate) fn open_test_workspace(
        cx: &mut TestAppContext,
    ) -> (
        tempfile::TempDir,
        Arc<RisukoCore>,
        AnyWindowHandle,
        Entity<WorkspaceView>,
    ) {
        cx.executor().allow_parking();
        let dir = tempfile::tempdir().expect("tempdir");
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(dir.path().to_path_buf()), false)
                .expect("boot core");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|s| s.local_addr())
            .map_or(16898, |a| a.port());
        let c = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c
                .save_preference(
                    json!({ "legal-accepted": true, "rpc-listen-port": port }),
                    true,
                )
                .await;
        });

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                gpui_kit::point(px(0.), px(0.)),
                size(px(1024.), px(768.)),
            ))),
            ..Default::default()
        };
        let (handle, view) = cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            cx.set_global(ShellBus::new());
            app_menu::install_app_menus_and_keys(cx, &core.i18n(), false);
            gpui_kit::open_window(opts, cx, |window, cx| {
                cx.new(|cx| WorkspaceView::new(core.clone(), window, cx))
            })
            .expect("open window")
        });
        cx.run_until_parked();
        (dir, core, handle, view)
    }

    fn emit_active_stat(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<WorkspaceView>,
    ) {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| {
                ws.handle_ui_core_event(
                    CoreEvent::GlobalStatUpdated {
                        download_speed: 1024,
                        upload_speed: 0,
                        num_active: 1,
                        num_waiting: 0,
                        num_paused: 0,
                        num_stopped: 0,
                        num_scheduled: 0,
                        num_missed: 0,
                        num_completed: 0,
                        num_stopped_error: 0,
                        num_retrying: 0,
                        num_checking: 0,
                        progress: 0.25,
                    },
                    window,
                    cx,
                );
            });
        })
        .expect("emit active stat");
    }

    static ENGINE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) fn lock_engine() -> std::sync::MutexGuard<'static, ()> {
        ENGINE_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn settle_tasks(cx: &mut TestAppContext, view: &Entity<WorkspaceView>) {
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.update(|cx| view.read(cx).refresh_running.is_none()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the task list refresh never finished");
    }

    fn request_refresh(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<WorkspaceView>,
    ) -> (Option<u64>, u64) {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| {
                ws.refresh_tasks(window, cx);
                (ws.refresh_running, ws.refresh_seq)
            })
        })
        .expect("refresh tasks")
    }

    #[gpui_kit::test]
    fn refreshes_share_one_query_and_always_run_a_trailing_one(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        settle_tasks(cx, &view);
        let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = seen.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&view, move |view, cx| {
                log.borrow_mut().push(view.read(cx).refresh_running);
            })
        });

        let (running, first) = request_refresh(cx, handle, &view);
        assert_eq!(running, Some(first));
        let (running, second) = request_refresh(cx, handle, &view);
        assert_eq!(running, Some(first), "a second query started");

        settle_tasks(cx, &view);
        assert!(seen.borrow().contains(&Some(second)), "no trailing query");
    }

    fn finished(i: usize) -> CoreEvent {
        CoreEvent::DownloadComplete {
            gid: i.to_string(),
            name: format!("{i}.bin"),
            folder_path: None,
            seeded: i.is_multiple_of(2),
            missing_parts: false,
        }
    }

    fn tell(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<WorkspaceView>,
        events: impl IntoIterator<Item = CoreEvent>,
    ) -> usize {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| {
                for event in events {
                    ws.handle_ui_core_event(event, window, cx);
                }
            });
            window.notifications(cx).len()
        })
        .expect("tell the events")
    }

    #[gpui_kit::test]
    fn a_start_the_user_asked_for_is_told_next_to_many_messages(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        let started = |gid: &str| CoreEvent::DownloadStarted {
            gid: gid.into(),
            name: format!("{gid}.bin"),
        };
        assert_eq!(tell(cx, handle, &view, (0..9).map(finished)), 5);
        let ops = [
            (TaskToggleOp::StartNow, 6),
            (TaskToggleOp::Resume, 7),
            (TaskToggleOp::Restart, 8),
            (TaskToggleOp::Pause, 8),
        ];
        for (op, messages) in ops {
            let gid = format!("{op:?}");
            let shown = cx.update_window(handle, |_, window, cx| {
                view.update(cx, |ws, cx| {
                    ws.run_task_toggle(gid.clone(), gid.clone(), op, window, cx);
                    ws.handle_ui_core_event(started(&gid), window, cx);
                    ws.handle_ui_core_event(started(&gid), window, cx);
                });
                window.notifications(cx).len()
            });
            assert_eq!(shown.expect("start"), messages, "{op:?}");
        }
    }

    #[gpui_kit::test]
    fn a_start_that_never_comes_is_not_remembered(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        let failed = CoreEvent::DownloadError {
            gid: "1".into(),
            name: "1.bin".into(),
            error_code: "404".into(),
            error_message: String::new(),
            will_retry: false,
            usenet_repair_failure: None,
        };
        let checked = CoreEvent::FilesChecked(CheckedFiles {
            gid: "2".into(),
            name: "2.bin".into(),
            missing: 0,
            paused: false,
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| {
                ws.starts_by_user = ["0", "1", "2", "3", "4"].map(String::from).into();
                for event in [finished(0), failed, checked] {
                    ws.handle_ui_core_event(event, window, cx);
                }
                assert_eq!(ws.starts_by_user, ["3", "4"].map(String::from).into());
                ws.run_delete_tasks(vec!["3".into()], false, window, cx);
                assert_eq!(ws.starts_by_user, ["4"].map(String::from).into());
            });
        })
        .expect("window");
    }

    #[gpui_kit::test]
    fn the_result_of_a_check_is_told(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, core, handle, view) = open_test_workspace(cx);
        assert_eq!(tell(cx, handle, &view, (0..9).map(finished)), 5);
        for (missing, paused, kind, key) in [
            (0, false, ToastKind::Success, "task.check-files-complete"),
            (0, true, ToastKind::Success, "task.check-files-complete"),
            (2048, true, ToastKind::Info, "task.check-files-missing"),
            (2048, false, ToastKind::Warning, "task.check-files-damaged"),
        ] {
            let found = CoreEvent::FilesChecked(CheckedFiles {
                gid: "a".into(),
                name: "a.bin".into(),
                missing,
                paused,
            });
            let toast = cx
                .update_window(handle, |_, window, cx| {
                    view.update(cx, |ws, cx| ws.handle_ui_core_event(found, window, cx));
                    cx.global::<LastToast>().clone()
                })
                .expect("tell the result");
            let args = [("taskName", "a.bin"), ("size", "2.00 KB")];
            assert_eq!(toast.kind, kind);
            assert_eq!(toast.message, core.i18n().t_args(key, &args));
        }
    }

    #[gpui_kit::test]
    fn a_burst_of_finished_downloads_queues_no_more_messages_than_fit(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        let failed = |i: usize| CoreEvent::DownloadError {
            gid: i.to_string(),
            name: format!("{i}.bin"),
            error_code: "404".into(),
            error_message: String::new(),
            will_retry: false,
            usenet_repair_failure: None,
        };
        assert_eq!(tell(cx, handle, &view, (0..40).map(finished)), 5);
        let told = tell(cx, handle, &view, [failed(40)]);
        assert_eq!(told, 6, "the failure went unseen");
        assert_eq!(tell(cx, handle, &view, (41..80).map(failed)), 10);
    }

    #[gpui_kit::test]
    fn a_list_read_before_a_row_move_is_not_shown_after_it(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (dir, core, handle, view) = open_test_workspace(cx);
        let options = json!({ "pause": "true", "dir": dir.path() });
        let c = core.clone();
        core.runtime_handle()
            .block_on(async move {
                let uris = ["first", "second"].map(|n| format!("http://127.0.0.1:9/{n}.bin"));
                c.add_uri(uris.into(), None, Some(options)).await
            })
            .expect("add paused tasks");
        request_refresh(cx, handle, &view);
        settle_tasks(cx, &view);
        let gids: Vec<String> = cx.update(|cx| {
            let tasks = &view.read(cx).tasks;
            tasks.iter().map(|t| t.gid.clone()).collect()
        });
        assert_eq!(gids.len(), 2);

        request_refresh(cx, handle, &view);
        // Lets that query read the old order
        std::thread::sleep(Duration::from_millis(300));
        let heads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = heads.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&view, move |view, cx| {
                let head = view.read(cx).tasks.first().map(|t| t.gid.clone());
                log.borrow_mut().push(head);
            })
        });
        let mv = crate::ui::action::TaskMove {
            gids: vec![gids[0].clone()],
            target: gids[1].clone(),
            after: true,
        };
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| ws.run_move_task(mv, window, cx));
        })
        .expect("move task");
        std::thread::sleep(Duration::from_millis(300));
        settle_tasks(cx, &view);
        let heads = heads.borrow();
        assert!(!heads.is_empty());
        assert!(
            heads.iter().all(|head| head.as_ref() == Some(&gids[1])),
            "{heads:?}"
        );
    }

    #[gpui_kit::test]
    fn many_active_tasks_are_polled_once_a_second(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        settle_tasks(cx, &view);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        vcx.update(|window, _| window.activate_window());
        settle_tasks(&mut vcx, &view);
        vcx.update(|window, cx| {
            view.update(cx, |ws, cx| {
                ws.apply_global_stat(0, 0, [20, 0, 0, 0, 0, 0], window, cx);
            });
        });
        vcx.run_until_parked();
        let seq = vcx.update(|_, cx| view.read(cx).refresh_seq);
        vcx.executor().advance_clock(Duration::from_millis(900));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| view.read(cx).refresh_seq), seq);
        vcx.executor().advance_clock(Duration::from_millis(200));
        vcx.run_until_parked();
        assert_eq!(vcx.update(|_, cx| view.read(cx).refresh_seq), seq + 1);
    }

    #[gpui_kit::test]
    fn active_poll_respects_background_refresh_mode_and_window_visibility(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, core, handle, view) = open_test_workspace(cx);
        let mut vcx = VisualTestContext::from_window(handle, cx);

        vcx.deactivate_window();
        emit_active_stat(&mut vcx, handle, &view);
        let seq_before_inactive = vcx.update(|_, cx| {
            let ws = view.read(cx);
            assert_eq!(ws.background_refresh, BackgroundRefreshMode::ForegroundOnly);
            assert!(ws.poll_running);
            assert!(ws.app_nap_guard.is_none());
            ws.refresh_seq
        });
        vcx.executor().advance_clock(Duration::from_secs(2));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).refresh_seq),
            seq_before_inactive,
            "inactive window should not poll tasks when refresh-in-background is off"
        );

        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| view.read(cx).refresh_seq) > seq_before_inactive,
            "activating window should immediately refresh tasks"
        );

        let c_enable = core.clone();
        core.runtime_handle().block_on(async move {
            let _ = c_enable
                .save_preference(json!({ "refresh-in-background": true }), true)
                .await;
        });
        vcx.deactivate_window();
        vcx.update(|window, cx| {
            view.update(cx, |ws, cx| ws.sync_config_ui(window, cx));
        });
        emit_active_stat(&mut vcx, handle, &view);
        let seq_before_bg = vcx.update(|_, cx| {
            let ws = view.read(cx);
            assert_eq!(
                ws.background_refresh,
                BackgroundRefreshMode::AllowBackground
            );
            assert!(ws.app_nap_guard.is_some());
            ws.refresh_seq
        });
        vcx.executor().advance_clock(Duration::from_secs(2));
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| view.read(cx).refresh_seq) > seq_before_bg,
            "inactive visible window should keep polling tasks when refresh-in-background is on"
        );

        vcx.simulate_visibility_change(WindowVisibility::Hidden);
        vcx.run_until_parked();
        emit_active_stat(&mut vcx, handle, &view);
        let seq_before_hidden = vcx.update(|_, cx| {
            let ws = view.read(cx);
            assert!(ws.app_nap_guard.is_none());
            ws.refresh_seq
        });
        vcx.executor().advance_clock(Duration::from_secs(2));
        vcx.run_until_parked();
        assert_eq!(
            vcx.update(|_, cx| view.read(cx).refresh_seq),
            seq_before_hidden,
            "hidden window should pause polling even when refresh-in-background is on"
        );

        vcx.simulate_visibility_change(WindowVisibility::Visible);
        vcx.run_until_parked();
        assert!(
            vcx.update(|_, cx| view.read(cx).refresh_seq) > seq_before_hidden,
            "becoming visible again should immediately refresh tasks"
        );
    }

    #[gpui_kit::test]
    fn confirm_quit_closes_immediately_and_blocks_reentry(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, _core, handle, view) = open_test_workspace(cx);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |ws, cx| {
                ws.handle_confirm_quit_cmd(window, cx);
                assert_eq!(ws.quit_state, QuitState::Running);
                assert!(matches!(
                    ws.modal,
                    OverlaySlot::Open(ActiveModal::ConfirmQuit)
                ));

                ws.dispatch_modal_action(crate::ui::action::ModalAction::ConfirmQuit, window, cx);
                assert_eq!(ws.quit_state, QuitState::Quitting);
                assert!(matches!(ws.modal, OverlaySlot::Hidden));

                ws.handle_confirm_quit_cmd(window, cx);
                assert!(matches!(ws.modal, OverlaySlot::Hidden));

                ws.perform_quit(window, cx);
                assert_eq!(ws.quit_state, QuitState::Quitting);
            });
        })
        .expect("confirm quit");
    }
}
