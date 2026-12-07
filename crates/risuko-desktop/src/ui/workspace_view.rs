use std::collections::{BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(target_os = "macos"))]
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState, SelectAll as InputSelectAll};
#[cfg(not(target_os = "macos"))]
use gpui_kit::component::Icon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, AnyElement, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, WeakEntity,
    Window, WindowControlArea,
};
use risuko_core::cloud_auth::LinkLoginOutcome;
use risuko_core::cookie_ops::RetryWithCookiesPayload;
use risuko_core::runtime_policies::CoreEvent;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::json;

use crate::shell::{app_menu, os_services, tray, updater, windows, ShellCommand};

use super::action::{Dispatch, ModalAction, WorkspaceAction};
use super::dialogs::about::{render_about_dialog, AboutUpdateState};
use super::dialogs::add_task::{AddTaskEvent, AddTaskTab, AddTaskView};
use super::dialogs::create_torrent::CreateTorrentView;
use super::dialogs::edit_task::EditTaskView;
use super::dialogs::legal_gate::render_legal_gate;
use super::dialogs::login::LoginDialogView;
use super::dialogs::modals::{
    render_cloudflare_modal, render_confirm_delete, render_confirm_quit, render_missed_schedules,
    render_schedule_dialog, render_script_approval, render_shutdown_banner,
};
use super::health_view::HealthView;
use super::model::{DeleteConfirm, DesktopConfig, SidebarLayout, TaskItem, TaskToggleOp};
use super::motion::{inline_presence, mo_enter, modal_presence, sheet_presence, EnterPreset};
use super::preferences_view::PreferencesView;
use super::share_view::ShareView;
use super::sidebar::{bottom_pill_y, render_sidebar, top_pill_y, SidebarProps};
use super::stats_view::StatsView;
use super::task_detail::TaskDetailPanel;
use super::tasks_view::{render_tasks_view, TaskToolbarMenu, TasksViewProps};
use super::theme::{apply_risuko_theme, RisukoPalette};
use super::toast::{self, spawn_core, spawn_core_result};
use super::{run_on_core, NavSection, TaskDensity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortDir {
    Asc,
    Desc,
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

enum ActiveModal {
    AddTask(Entity<AddTaskView>),
    CreateTorrent(Entity<CreateTorrentView>),
    EditTask(Entity<EditTaskView>),
    Login(Entity<LoginDialogView>),
    Schedule {
        gid: String,
        minutes_input: Entity<InputState>,
    },
    About {
        update: AboutUpdateState,
        copied: bool,
    },
    ConfirmQuit,
    ConfirmDelete {
        gids: Vec<String>,
        task_name: String,
        delete_files: bool,
    },
    MissedSchedules {
        gids: Vec<String>,
    },
    Cloudflare {
        gid: String,
        host: String,
        url: String,
    },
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
            Self::Schedule { .. } => "schedule",
            Self::About { .. } => "about",
            Self::ConfirmQuit => "confirm-quit",
            Self::ConfirmDelete { .. } => "confirm-delete",
            Self::MissedSchedules { .. } => "missed-schedules",
            Self::Cloudflare { .. } => "cloudflare",
            Self::ScriptApproval { .. } => "script-approval",
        }
    }
}

pub struct WorkspaceView {
    core: Arc<RisukoCore>,
    focus_handle: FocusHandle,
    section: NavSection,
    sidebar_layout: SidebarLayout,
    filter: TaskViewFilter,
    tasks_filter: TaskViewFilter,
    refresh_seq: u64,
    last_top_pill_y: f32,
    last_bottom_pill_y: f32,
    selected_tag: Option<String>,
    sort_by: TaskSortBy,
    sort_dir: SortDir,
    page: usize,
    page_size: usize,
    density: TaskDensity,
    open_toolbar_menu: Option<TaskToolbarMenu>,
    refresh_spin_at: Option<Instant>,
    tasks: Vec<TaskItem>,
    counts: TaskCounts,
    tags: Vec<String>,
    selected_gids: BTreeSet<String>,
    collapsed_files_gids: BTreeSet<String>,
    download_speed: u64,
    upload_speed: u64,
    engine_mode: EngineMode,
    legal_accepted: bool,
    legal_terms_focus: FocusHandle,
    legal_privacy_focus: FocusHandle,
    shutdown_seconds: Option<u32>,
    search_input: Entity<InputState>,
    share_view: Entity<ShareView>,
    stats_view: Entity<StatsView>,
    health_view: Entity<HealthView>,
    preferences_view: Entity<PreferencesView>,
    detail: OverlaySlot<Entity<TaskDetailPanel>>,
    modal: OverlaySlot<ActiveModal>,
    pending_script_approvals: VecDeque<(String, String)>,
    poll_running: bool,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let raw_cfg = core.get_config().unwrap_or_else(|_| json!({}));
        apply_risuko_theme(&raw_cfg, window.appearance(), cx);
        let cfg = DesktopConfig::from_value(&raw_cfg);
        let placeholder = core.i18n().t("task.filter-placeholder");
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let weak = cx.weak_entity();
        let (share_view, stats_view, health_view, preferences_view) =
            build_child_views(&core, &weak, window, cx);
        let subs = vec![
            cx.subscribe_in(&search_input, window, |this, _, ev: &InputEvent, w, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.selected_gids.clear();
                    this.page = 1;
                    this.refresh_tasks(w, cx);
                }
            }),
            cx.observe_window_appearance(window, |this, w, cx| {
                if let Ok(cfg) = this.core.get_config() {
                    apply_risuko_theme(&cfg, w.appearance(), cx);
                    cx.notify();
                }
            }),
        ];

        let mut ws = Self {
            core,
            focus_handle: cx.focus_handle(),
            section: NavSection::Tasks,
            sidebar_layout: cfg.sidebar_layout,
            filter: TaskViewFilter::All,
            tasks_filter: TaskViewFilter::All,
            refresh_seq: 0,
            last_top_pill_y: 0.0,
            last_bottom_pill_y: 0.0,
            selected_tag: None,
            sort_by: TaskSortBy::Default,
            sort_dir: SortDir::Asc,
            page: 1,
            page_size: 20,
            density: cfg.density,
            open_toolbar_menu: None,
            refresh_spin_at: None,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            tags: Vec::new(),
            selected_gids: BTreeSet::new(),
            collapsed_files_gids: BTreeSet::new(),
            download_speed: 0,
            upload_speed: 0,
            engine_mode: cfg.engine_mode,
            legal_accepted: cfg.legal_accepted,
            legal_terms_focus: cx.focus_handle().tab_stop(true),
            legal_privacy_focus: cx.focus_handle().tab_stop(true),
            shutdown_seconds: None,
            search_input,
            share_view,
            stats_view,
            health_view,
            preferences_view,
            detail: OverlaySlot::Hidden,
            modal: OverlaySlot::Hidden,
            pending_script_approvals: VecDeque::new(),
            poll_running: false,
            _subscriptions: subs,
        };
        windows::register_main_window(window.window_handle(), weak, cx);
        windows::install_shell_runtime(ws.core.clone(), cx);
        ws.focus_handle.focus(window, cx);
        ws.refresh_tasks(window, cx);
        ws
    }

    fn set_section(&mut self, next: NavSection, window: &mut Window, cx: &mut Context<Self>) {
        self.section = next;
        self.health_view.update(cx, |h, cx| {
            h.set_visible(next == NavSection::Health, window, cx)
        });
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
                | ActiveModal::Schedule { .. }
                | ActiveModal::About { .. }
                | ActiveModal::ConfirmDelete { .. }
                | ActiveModal::MissedSchedules { .. }
                | ActiveModal::Cloudflare { .. } => {}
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

    fn dismiss_modal_outside(&mut self, cx: &mut Context<Self>) {
        let can_close = match &self.modal {
            OverlaySlot::Open(ActiveModal::ScriptApproval { .. })
            | OverlaySlot::Hidden
            | OverlaySlot::Closing(_) => false,
            OverlaySlot::Open(ActiveModal::CreateTorrent(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::AddTask(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(ActiveModal::EditTask(e)) => !e.read(cx).is_busy(),
            OverlaySlot::Open(
                ActiveModal::Login(_)
                | ActiveModal::Schedule { .. }
                | ActiveModal::About { .. }
                | ActiveModal::ConfirmQuit
                | ActiveModal::ConfirmDelete { .. }
                | ActiveModal::MissedSchedules { .. }
                | ActiveModal::Cloudflare { .. },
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
            self.engine_mode = cfg.engine_mode;
            os_services::set_macos_activation_policy(cfg.run_mode, true);
        }
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || (self.counts.active == 0 && self.counts.waiting == 0) {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let keep = this
                .update_in(cx, |ws, w, cx| {
                    if ws.counts.active > 0 || ws.counts.waiting > 0 {
                        ws.refresh_tasks(w, cx);
                        true
                    } else {
                        ws.poll_running = false;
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
        let seq = self.refresh_seq;
        let filter = self.filter;
        let query = self.search_input.read(cx).value().to_string();
        let tag = self.selected_tag.clone().unwrap_or_default();
        let sort_by = self.sort_by;
        let sort_desc = self.sort_dir == SortDir::Desc;

        spawn_core_result(
            &self.core,
            move |core| async move {
                core.list_tasks(filter, &query, &tag, sort_by, sort_desc)
                    .await
            },
            window,
            cx,
            move |ws, res, w, cx| {
                if ws.refresh_seq != seq {
                    return;
                }
                if let Ok(snap) = res {
                    ws.tasks = snap.tasks.iter().map(TaskItem::from_value).collect();
                    ws.tasks_filter = filter;
                    ws.counts = snap.counts;
                    ws.tags = snap.tags;
                    ws.download_speed = snap.download_speed;
                    ws.upload_speed = snap.upload_speed;
                    ws.selected_gids
                        .retain(|g| ws.tasks.iter().any(|t| t.gid == *g));
                    let total_pages = ws.tasks.len().div_ceil(ws.page_size.max(1)).max(1);
                    if ws.page > total_pages {
                        ws.page = total_pages;
                    }
                    ws.ensure_active_poll(w, cx);
                    cx.notify();
                }
            },
        );
    }

    pub(crate) fn handle_ui_core_event(
        &mut self,
        ev: CoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match ev {
            CoreEvent::TaskListChanged => self.refresh_tasks(window, cx),
            CoreEvent::GlobalStatUpdated {
                download_speed,
                upload_speed,
                ..
            } => {
                self.download_speed = download_speed;
                self.upload_speed = upload_speed;
                cx.notify();
            }
            CoreEvent::DownloadComplete { name, seeded, .. } => {
                let t = self.core.i18n();
                let key = if seeded {
                    "task.bt-download-complete-message"
                } else {
                    "task.download-complete-message"
                };
                toast::success(t.t_args(key, &[("taskName", &name)]), window, cx);
                self.refresh_tasks(window, cx);
            }
            CoreEvent::DownloadError {
                name,
                error_message,
                will_retry,
                ..
            } => {
                if !will_retry {
                    let t = self.core.i18n();
                    let head = t.t_args("task.download-error-message", &[("taskName", &name)]);
                    let msg = if error_message.is_empty() {
                        head
                    } else {
                        format!("{head}: {error_message}")
                    };
                    toast::error(msg, window, cx);
                }
                self.refresh_tasks(window, cx);
            }
            CoreEvent::ShareUpdated => {
                self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
            }
            CoreEvent::AuthChanged => {
                if self.core.auth_snapshot().is_logged_in
                    && matches!(self.modal, OverlaySlot::Open(ActiveModal::Login(_)))
                {
                    self.close_modal(cx);
                }
                self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
                self.preferences_view.update(cx, |_, cx| cx.notify());
                cx.notify();
            }
            CoreEvent::MissedSchedules { gids } if !gids.is_empty() => {
                self.open_modal(ActiveModal::MissedSchedules { gids }, cx);
            }
            CoreEvent::CloudflareChallenge { gid, host, url, .. } => {
                self.open_modal(ActiveModal::Cloudflare { gid, host, url }, cx);
            }
            CoreEvent::ScriptApprovalRequired { command, args, .. } => {
                self.open_modal(ActiveModal::ScriptApproval { command, args }, cx);
            }
            CoreEvent::ShutdownCountdown { seconds_left } => {
                self.shutdown_seconds = seconds_left;
                cx.notify();
            }
            CoreEvent::DownloadPaused { .. }
            | CoreEvent::MissedSchedules { .. }
            | CoreEvent::DownloadActivityChanged { .. }
            | CoreEvent::ShutdownTriggered
            | CoreEvent::UploadChanged { .. } => {}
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
            ShellCommand::ShowMain => {
                cx.activate(true);
                window.activate_window();
            }
            ShellCommand::HideMain => windows::close_main_window_direct(&self.core, window, cx),
            ShellCommand::ToggleFlyout => windows::toggle_flyout(self.core.clone(), cx),
            ShellCommand::HideFlyout => windows::close_flyout(cx),
            ShellCommand::ShowClipPrompt(uri) => {
                windows::show_clip_prompt(self.core.clone(), uri, cx);
            }
            ShellCommand::HideClipPrompt => windows::close_clip_prompt(cx),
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
            ShellCommand::OpenLocalFile(path) => {
                self.activate_and_open_add(None, window, cx);
                if let Some(ActiveModal::AddTask(ent)) = self.modal.value() {
                    ent.update(cx, |v, cx| v.set_local_files(vec![path], cx));
                }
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
            ShellCommand::PauseAll => self.run_pause_all(window, cx),
            ShellCommand::ResumeAll => self.run_resume_all(window, cx),
            ShellCommand::CheckForUpdates => {
                self.open_about(AboutUpdateState::Checking, cx);
                self.run_update_check(window, cx);
            }
            ShellCommand::ShowAbout => self.open_about(AboutUpdateState::Idle, cx),
            ShellCommand::ConfirmQuit => self.handle_confirm_quit_cmd(window, cx),
            ShellCommand::QuitNow => self.perform_quit(window, cx),
            ShellCommand::RestartApp => windows::perform_app_restart(&self.core, cx),
            ShellCommand::ReloadUi => self.refresh_tasks(window, cx),
            ShellCommand::FocusSearch => {
                if !self.modal.is_open() {
                    self.set_section(NavSection::Tasks, window, cx);
                    self.search_input.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }
            }
            ShellCommand::SelectAllTasks => {
                if !self.modal.is_open()
                    && !self.detail.is_open()
                    && self.section == NavSection::Tasks
                {
                    self.selected_gids = self.tasks.iter().map(|t| t.gid.clone()).collect();
                    cx.notify();
                }
            }
            ShellCommand::DeleteSelectedTasks => {
                if !self.selected_gids.is_empty() {
                    let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
                    self.open_confirm_delete(gids, false, cx);
                }
            }
        }
    }

    fn open_about(&mut self, update: AboutUpdateState, cx: &mut Context<Self>) {
        self.open_modal(
            ActiveModal::About {
                update,
                copied: false,
            },
            cx,
        );
    }

    fn handle_confirm_quit_cmd(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.modal, OverlaySlot::Open(ActiveModal::ConfirmQuit)) {
            self.perform_quit(window, cx);
            return;
        }
        windows::close_flyout(cx);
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

    fn dispatch(&mut self, action: WorkspaceAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            WorkspaceAction::OpenAddTask => self.open_add_task(AddTaskTab::Links, None, window, cx),
            WorkspaceAction::SelectFilter(flt) => self.select_filter(flt, window, cx),
            WorkspaceAction::SelectSection(sec) => self.select_section(sec, window, cx),
            WorkspaceAction::OpenAbout => self.open_about(AboutUpdateState::Idle, cx),
            WorkspaceAction::ToggleEngineMode => self.toggle_engine_mode(window, cx),
            WorkspaceAction::SelectTask { gid, multi } => self.select_task(gid, multi, cx),
            WorkspaceAction::OpenDetail(gid) => self.open_detail(gid, window, cx),
            WorkspaceAction::ToggleTask { gid, name, op } => {
                self.run_task_toggle(gid, name, op, window, cx);
            }
            WorkspaceAction::DeleteTask { gid, skip_confirm } => {
                let no_confirm = skip_confirm
                    || DesktopConfig::load(&self.core).delete_confirm == DeleteConfirm::Skip;
                if no_confirm {
                    self.run_delete_tasks(vec![gid], false, window, cx);
                } else {
                    self.open_confirm_delete(vec![gid], false, cx);
                }
            }
            WorkspaceAction::OpenFile { path, name } => {
                toast::open_path(&path, &name, &self.core.i18n(), window, cx);
            }
            WorkspaceAction::RevealFolder(path) => {
                toast::reveal_folder(&path, &self.core.i18n(), window, cx);
            }
            WorkspaceAction::CopyLink(uri) => {
                let msg = self.core.i18n().t("task.copy-link-success");
                toast::copy_text(&self.core, uri, msg, window, cx);
            }
            WorkspaceAction::EditTask(gid) => self.open_edit_task(gid, window, cx),
            WorkspaceAction::ScheduleTask(gid) => self.open_schedule_dialog(gid, window, cx),
            WorkspaceAction::ToggleFiles(gid) => {
                if !self.collapsed_files_gids.insert(gid.clone()) {
                    self.collapsed_files_gids.remove(&gid);
                }
                cx.notify();
            }
            WorkspaceAction::MoveTask { gid, down } => self.run_move_task(gid, down, window, cx),
            WorkspaceAction::SelectTag(tag) => {
                self.selected_tag = tag;
                self.selected_gids.clear();
                self.page = 1;
                self.open_toolbar_menu = None;
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ChangeSort(sb) => {
                self.sort_by = sb;
                self.open_toolbar_menu = None;
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ToggleSortDir => {
                self.sort_dir = match self.sort_dir {
                    SortDir::Asc => SortDir::Desc,
                    SortDir::Desc => SortDir::Asc,
                };
                self.refresh_tasks(window, cx);
            }
            WorkspaceAction::ChangePageSize(ps) => {
                self.page_size = ps;
                self.page = 1;
                self.open_toolbar_menu = None;
                cx.notify();
            }
            WorkspaceAction::ChangePage(pg) => {
                self.page = pg.max(1);
                cx.notify();
            }
            WorkspaceAction::ToggleMenu(menu) => {
                self.open_toolbar_menu = menu;
                cx.notify();
            }
            WorkspaceAction::ClearSearch => {
                self.search_input
                    .update(cx, |s, cx| s.set_value("", window, cx));
                self.selected_gids.clear();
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
            WorkspaceAction::ToggleSelectAll => self.toggle_select_all(cx),
            WorkspaceAction::BatchDelete { delete_files } => {
                let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
                if !gids.is_empty() {
                    self.open_confirm_delete(gids, delete_files, cx);
                }
            }
            WorkspaceAction::Modal(act) => self.dispatch_modal_action(act, window, cx),
        }
    }

    fn select_filter(&mut self, flt: TaskViewFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.set_section(NavSection::Tasks, window, cx);
        self.filter = flt;
        self.selected_gids.clear();
        self.page = 1;
        self.open_toolbar_menu = None;
        self.refresh_tasks(window, cx);
        cx.notify();
    }

    fn select_section(&mut self, sec: NavSection, window: &mut Window, cx: &mut Context<Self>) {
        self.set_section(sec, window, cx);
        self.open_toolbar_menu = None;
        if sec == NavSection::Stats {
            self.stats_view.update(cx, |v, cx| v.reload(window, cx));
        } else if sec == NavSection::Share {
            self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
        }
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
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn select_task(&mut self, gid: String, multi: bool, cx: &mut Context<Self>) {
        self.open_toolbar_menu = None;
        if multi {
            if !self.selected_gids.insert(gid.clone()) {
                self.selected_gids.remove(&gid);
            }
        } else if self.selected_gids.len() == 1 && self.selected_gids.contains(&gid) {
            self.selected_gids.clear();
        } else {
            self.selected_gids.clear();
            self.selected_gids.insert(gid);
        }
        cx.notify();
    }

    fn toggle_select_all(&mut self, cx: &mut Context<Self>) {
        if !self.tasks.is_empty() && self.selected_gids.len() >= self.tasks.len() {
            self.selected_gids.clear();
        } else {
            self.selected_gids = self.tasks.iter().map(|t| t.gid.clone()).collect();
        }
        cx.notify();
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
            ModalAction::OpenUrl(url) | ModalAction::OpenUpdateUrl(url) => {
                toast::open_url(&url, &self.core.i18n(), window, cx);
            }
            ModalAction::AcceptLegal => self.accept_legal(window, cx),
            ModalAction::DeclineLegal => self.perform_quit(window, cx),
            ModalAction::Close => {
                if self.modal.is_open() {
                    self.close_modal(cx);
                    self.focus_handle.focus(window, cx);
                }
            }
            ModalAction::SchedulePreset(mins) => {
                if let Some(ActiveModal::Schedule { minutes_input, .. }) = self.modal.value() {
                    minutes_input.update(cx, |s, cx| s.set_value(mins.to_string(), window, cx));
                }
            }
            ModalAction::ScheduleConfirm(gid) => self.confirm_schedule(gid, window, cx),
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
                    self.selected_gids.clear();
                    self.run_delete_tasks(gids, df, window, cx);
                }
            }
            ModalAction::StartMissedSchedules(gids) => {
                self.start_missed_schedules(gids, window, cx)
            }
            ModalAction::RetryCloudflare(gid) => self.retry_cloudflare(gid, window, cx),
            ModalAction::ApproveScript { command, args } => {
                if let Err(e) = self.core.approve_completion_script(&command, &args) {
                    toast::error(e, window, cx);
                }
                self.close_modal(cx);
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
                    toast::error(ws.core.i18n().t("app.legal-save-failed"), w, cx);
                    cx.notify();
                }
            },
        );
    }

    fn trigger_about_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let already = matches!(
            self.modal.value(),
            Some(ActiveModal::About {
                update: AboutUpdateState::Checking,
                ..
            })
        );
        if already {
            return;
        }
        if let Some(ActiveModal::About { update, .. }) = self.modal.value_mut() {
            *update = AboutUpdateState::Checking;
            cx.notify();
        }
        toast::info(self.core.i18n().t("app.update-checking"), window, cx);
        self.run_update_check(window, cx);
    }

    fn copy_about_info(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let info = format!(
            "Risuko v{} ({} / {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        let ok = self.core.i18n().t("about.copied");
        toast::copy_text(&self.core, info, ok, window, cx);
        if let Some(ActiveModal::About { copied, .. }) = self.modal.value_mut() {
            *copied = true;
            cx.notify();
        }
    }

    fn start_missed_schedules(
        &mut self,
        gids: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(cx);
        spawn_core(
            &self.core,
            move |c| async move {
                let mut failed = 0usize;
                for g in gids {
                    if c.start_task_now(&g).await.is_err() {
                        failed += 1;
                    }
                }
                failed
            },
            window,
            cx,
            |ws, res, w, cx| {
                let t = ws.core.i18n();
                match res {
                    Ok(0) => toast::success(t.t("task.resume-all-task-success"), w, cx),
                    Ok(n) => toast::error(
                        t.t_args(
                            "task.missed-schedule-start-all-fail",
                            &[("count", &n.to_string())],
                        ),
                        w,
                        cx,
                    ),
                    Err(e) => toast::error(e, w, cx),
                }
                ws.refresh_tasks(w, cx);
            },
        );
    }

    fn retry_cloudflare(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_modal(cx);
        spawn_core_result(
            &self.core,
            move |c| async move {
                c.retry_with_cookies(
                    &gid,
                    RetryWithCookiesPayload {
                        cookie: None,
                        user_agent: None,
                    },
                )
                .await
            },
            window,
            cx,
            |ws, res, w, cx| {
                match res {
                    Ok(()) => toast::info(ws.core.i18n().t("task.task-cloudflare-retry"), w, cx),
                    Err(e) => toast::error(e, w, cx),
                }
                ws.refresh_tasks(w, cx);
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
            move |ws, res, w, cx| {
                let t = ws.core.i18n();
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
                ws.refresh_tasks(w, cx);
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
        let single_name = (gids.len() == 1).then(|| {
            self.tasks
                .iter()
                .find(|t| t.gid == gids[0])
                .map(|t| t.name.clone())
                .unwrap_or_default()
        });
        spawn_core_result(
            &self.core,
            move |c| async move {
                if gids.len() == 1 {
                    c.remove_task(&gids[0], delete_files).await
                } else {
                    c.batch_remove(&gids, delete_files).await.map(|_| ())
                }
            },
            window,
            cx,
            move |ws, res, w, cx| {
                let t = ws.core.i18n();
                match (res, single_name) {
                    (Ok(()), Some(name)) => {
                        toast::success(
                            t.t_args("task.delete-task-success", &[("taskName", &name)]),
                            w,
                            cx,
                        );
                    }
                    (Err(_), Some(name)) => {
                        toast::error(
                            t.t_args("task.delete-task-fail", &[("taskName", &name)]),
                            w,
                            cx,
                        );
                    }
                    (Ok(()), None) => toast::success(t.t("task.batch-delete-task-success"), w, cx),
                    (Err(_), None) => toast::error(t.t("task.batch-delete-task-fail"), w, cx),
                }
                ws.refresh_tasks(w, cx);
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
        self.run_task_op(
            |c| async move { c.purge_download_result().await },
            "task.purge-record-success",
            "task.purge-record-fail",
            window,
            cx,
        );
    }

    fn run_move_task(
        &mut self,
        gid: String,
        down: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(idx) = self.tasks.iter().position(|t| t.gid == gid) else {
            return;
        };
        let target_idx = if down {
            (idx + 1 < self.tasks.len()).then_some(idx + 1)
        } else {
            idx.checked_sub(1)
        };
        let Some(t_idx) = target_idx else { return };
        let target = self.tasks[t_idx].gid.clone();
        spawn_core_result(
            &self.core,
            move |c| async move { c.reorder_tasks(vec![gid], target, down).await },
            window,
            cx,
            |ws, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                ws.refresh_tasks(w, cx);
            },
        );
    }

    fn confirm_schedule(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let raw_mins = match self.modal.value() {
            Some(ActiveModal::Schedule { minutes_input, .. }) => {
                minutes_input.read(cx).value().trim().to_string()
            }
            _ => return,
        };
        let mins = raw_mins
            .parse::<u64>()
            .unwrap_or(30)
            .clamp(1, 365 * 24 * 60);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let target = now.saturating_add(mins.saturating_mul(60));
        self.close_modal(cx);
        spawn_core_result(
            &self.core,
            move |c| async move { c.set_task_schedule(&gid, target).await },
            window,
            cx,
            move |ws, res, w, cx| {
                let t = ws.core.i18n();
                match res {
                    Ok(_) => {
                        let dur = format!("{mins}{}", t.t("app.minute"));
                        toast::success(
                            t.t_args("task.starting-after", &[("duration", &dur)]),
                            w,
                            cx,
                        );
                    }
                    Err(_) => toast::error(t.t("task.schedule-fail"), w, cx),
                }
                ws.refresh_tasks(w, cx);
            },
        );
    }

    fn open_confirm_delete(
        &mut self,
        gids: Vec<String>,
        delete_files: bool,
        cx: &mut Context<Self>,
    ) {
        let task_name = gids
            .first()
            .and_then(|g| {
                self.tasks
                    .iter()
                    .find(|t| t.gid == *g)
                    .map(|t| t.name.clone())
            })
            .unwrap_or_default();
        self.open_modal(
            ActiveModal::ConfirmDelete {
                gids,
                task_name,
                delete_files,
            },
            cx,
        );
    }

    fn handle_deep_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let lower = url.to_ascii_lowercase();
        if lower.starts_with("risuko://auth") {
            let code = risuko_http::Url::parse(url).ok().and_then(|p| {
                p.query_pairs()
                    .find(|(k, _)| k == "code")
                    .map(|(_, v)| v.into_owned())
            });
            if let Some(code) = code {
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
                                ws.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
                                ws.preferences_view.update(cx, |_, cx| cx.notify());
                            }
                            Ok(LinkLoginOutcome::Failed) | Err(_) => {
                                let msg = t.t("sync.login-link-fail");
                                toast::error(msg.clone(), w, cx);
                                if let Some(ActiveModal::Login(ent)) = ws.modal.value() {
                                    ent.update(cx, |v, cx| v.set_status(msg, cx));
                                }
                            }
                            Ok(LinkLoginOutcome::Ignored) => {}
                        }
                        cx.notify();
                    },
                );
            }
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
        self.open_add_task(AddTaskTab::Links, Some(url.to_string()), window, cx);
    }

    fn perform_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |c| async move {
            let _ = c.stop_engine().await;
        });
        cx.spawn_in(window, async move |_, cx| {
            let _ = rx.await;
            let _ = cx.update(|_, cx| cx.quit());
        })
        .detach();
    }

    fn run_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let proxy = self.core.config.lock().ok().and_then(|cfg| {
            let target = risuko_http::Url::parse("https://risuko.app/api/update/").ok()?;
            risuko_core::preferences::resolve_proxy_for_scope(
                cfg.get_user_config(),
                cfg.get_system_config(),
                "update-app",
                &target,
            )
            .ok()
            .flatten()
        });
        spawn_core_result(
            &self.core,
            move |_| async move { updater::check_for_updates(proxy).await },
            window,
            cx,
            |ws, res, w, cx| {
                let t = ws.core.i18n();
                let next = match res {
                    Ok(Some(info)) => {
                        toast::info(
                            format!("{}: v{}", t.t("app.update-available"), info.version),
                            w,
                            cx,
                        );
                        AboutUpdateState::Available {
                            version: info.version,
                            url: info.url,
                        }
                    }
                    Ok(None) => {
                        toast::success(t.t("app.update-unavailable"), w, cx);
                        AboutUpdateState::UpToDate
                    }
                    Err(e) => {
                        let msg = t.t_args("app.update-error", &[("error", &e)]);
                        toast::error(msg.clone(), w, cx);
                        AboutUpdateState::Failed(msg)
                    }
                };
                if let Some(ActiveModal::About { update, .. }) = ws.modal.value_mut() {
                    *update = next;
                    cx.notify();
                }
            },
        );
    }

    fn open_add_task(
        &mut self,
        tab: AddTaskTab,
        initial_uri: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
                }
            });
        }
    }

    fn open_create_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_close = Self::close_modal_cb(false, cx);
        let view = cx.new(|cx| CreateTorrentView::new(self.core.clone(), window, cx, on_close));
        self.focus_handle.focus(window, cx);
        self.open_modal(ActiveModal::CreateTorrent(view), cx);
    }

    fn open_edit_task(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let on_save = Self::close_modal_cb(true, cx);
        let on_cancel = Self::close_modal_cb(false, cx);
        let view =
            cx.new(|cx| EditTaskView::new(self.core.clone(), gid, window, cx, on_save, on_cancel));
        self.focus_handle.focus(window, cx);
        self.open_modal(ActiveModal::EditTask(view), cx);
    }

    fn open_schedule_dialog(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("30");
            s.set_value("30", window, cx);
            s
        });
        self.focus_handle.focus(window, cx);
        self.open_modal(
            ActiveModal::Schedule {
                gid,
                minutes_input: input,
            },
            cx,
        );
    }

    fn open_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let on_close = Self::close_modal_cb(false, cx);
        let view = cx.new(|cx| LoginDialogView::new(self.core.clone(), window, cx, on_close));
        self.focus_handle.focus(window, cx);
        self.open_modal(ActiveModal::Login(view), cx);
    }

    fn open_detail(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let w1 = cx.weak_entity();
        let w2 = cx.weak_entity();
        let panel = cx.new(|cx| {
            TaskDetailPanel::new(
                self.core.clone(),
                gid,
                window,
                cx,
                move |_, cx| {
                    let _ = w1.update(cx, |ws, cx| {
                        ws.detail.begin_close();
                        cx.notify();
                    });
                },
                move |w, cx| {
                    let _ = w2.update(cx, |ws, cx| ws.refresh_tasks(w, cx));
                },
            )
        });
        self.detail = OverlaySlot::Open(panel);
        cx.notify();
    }

    fn render_modal_content(
        &self,
        modal: &ActiveModal,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        cx: &gpui_kit::App,
    ) -> gpui_kit::AnyElement {
        match modal {
            ActiveModal::AddTask(v) => v.clone().into_any_element(),
            ActiveModal::CreateTorrent(v) => v.clone().into_any_element(),
            ActiveModal::EditTask(v) => v.clone().into_any_element(),
            ActiveModal::Login(v) => v.clone().into_any_element(),
            ActiveModal::Schedule { gid, minutes_input } => {
                render_schedule_dialog(gid, minutes_input, t, palette, dispatch, cx)
                    .into_any_element()
            }
            ActiveModal::About { update, copied } => {
                render_about_dialog(t, palette, update, *copied, dispatch, cx).into_any_element()
            }
            ActiveModal::ConfirmQuit => {
                render_confirm_quit(self.counts.active, t, palette, dispatch, cx).into_any_element()
            }
            ActiveModal::ConfirmDelete {
                gids,
                task_name,
                delete_files,
            } => render_confirm_delete(
                gids.len(),
                task_name,
                *delete_files,
                t,
                palette,
                dispatch,
                cx,
            )
            .into_any_element(),
            ActiveModal::MissedSchedules { gids } => {
                render_missed_schedules(gids, t, palette, dispatch, cx).into_any_element()
            }
            ActiveModal::Cloudflare { gid, host, url } => {
                render_cloudflare_modal(gid, host, url, t, palette, dispatch, cx).into_any_element()
            }
            ActiveModal::ScriptApproval { command, args } => {
                render_script_approval(command, args, t, palette, dispatch, cx).into_any_element()
            }
        }
    }

    fn render_topbar(
        &self,
        rtl: bool,
        palette: RisukoPalette,
        weak: &gpui_kit::WeakEntity<Self>,
    ) -> impl IntoElement {
        let bar = h_flex()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(36.))
            .window_control_area(WindowControlArea::Drag)
            .items_center()
            .when(!rtl, |el| el.justify_end())
            .when(rtl, |el| el.justify_start());
        #[cfg(target_os = "macos")]
        {
            let _ = (palette, weak);
            bar
        }
        #[cfg(not(target_os = "macos"))]
        {
            let w_close = weak.clone();
            bar.child(
                h_flex()
                    .items_center()
                    .child(win_ctrl_btn(
                        "win-min",
                        IconName::Minus,
                        false,
                        palette,
                        |w, _| {
                            w.minimize_window();
                        },
                    ))
                    .child(win_ctrl_btn(
                        "win-max",
                        IconName::Maximize,
                        false,
                        palette,
                        |w, _| {
                            w.zoom_window();
                        },
                    ))
                    .child(win_ctrl_btn(
                        "win-close",
                        IconName::X,
                        true,
                        palette,
                        move |w, cx| {
                            let _ = w_close.update(cx, |ws, cx| {
                                let cfg = DesktopConfig::load(&ws.core);
                                if cfg.run_mode != os_services::RUN_MODE_STANDARD {
                                    ws.handle_shell_command(ShellCommand::HideMain, w, cx);
                                } else if !ws.legal_accepted {
                                    ws.perform_quit(w, cx);
                                } else {
                                    ws.handle_shell_command(ShellCommand::ConfirmQuit, w, cx);
                                }
                            });
                        },
                    )),
            )
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn win_ctrl_btn(
    id: &'static str,
    icon: IconName,
    danger: bool,
    palette: RisukoPalette,
    on_click: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .w(px(44.))
        .h(px(36.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .opacity(0.4)
        .hover(move |s| {
            if danger {
                s.opacity(1.0)
                    .bg(palette.danger)
                    .text_color(gpui_kit::white())
            } else {
                s.opacity(1.0).bg(palette.surface_2)
            }
        })
        .on_click(move |_, w, cx| on_click(w, cx))
        .child(Icon::new(icon).size(px(14.)))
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
    let stats_view = cx.new(|cx| StatsView::new(core.clone(), window, cx));
    let w_health = weak.clone();
    let health_view = cx.new(|cx| {
        HealthView::new(core.clone(), window, cx, move |tab, cx| {
            let _ = w_health.update(cx, |ws, cx| {
                ws.section = NavSection::Preferences;
                ws.health_view.update(cx, |h, _| h.hide());
                ws.preferences_view.update(cx, |p, cx| p.open_tab(&tab, cx));
                cx.notify();
            });
        })
    });
    let w_pref = weak.clone();
    let w_login = weak.clone();
    let preferences_view = cx.new(|cx| {
        PreferencesView::new(
            core.clone(),
            window,
            cx,
            move |w, cx| {
                let _ = w_pref.update(cx, |ws, cx| {
                    ws.sync_config_ui(w, cx);
                    ws.refresh_tasks(w, cx);
                    let t = ws.core.i18n();
                    tray::update_tray_labels(cx, &t);
                    app_menu::update_native_menus(cx, &t);
                    cx.notify();
                });
            },
            move |w, cx| {
                let _ = w_login.update(cx, |ws, cx| ws.open_login(w, cx));
            },
        )
    });
    (share_view, stats_view, health_view, preferences_view)
}

impl WorkspaceView {
    fn render_main_pane(
        &self,
        inline_detail: Option<AnyElement>,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        dispatch: &Dispatch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let search_query = self.search_input.read(cx).value().to_string();
        match self.section {
            NavSection::Tasks => render_tasks_view(
                TasksViewProps {
                    filter: self.filter,
                    tasks_filter: self.tasks_filter,
                    tasks: &self.tasks,
                    tags: &self.tags,
                    selected_tag: self.selected_tag.as_deref(),
                    selected: &self.selected_gids,
                    collapsed_files: &self.collapsed_files_gids,
                    sort_by: self.sort_by,
                    sort_asc: self.sort_dir == SortDir::Asc,
                    page: self.page,
                    page_size: self.page_size,
                    density: self.density,
                    search_input: &self.search_input,
                    search_query: &search_query,
                    open_menu: self.open_toolbar_menu,
                    refresh_spin_at: self.refresh_spin_at,
                    inline_detail,
                },
                t,
                palette,
                dispatch,
                window,
                cx,
            )
            .into_any_element(),
            NavSection::Share => self.share_view.clone().into_any_element(),
            NavSection::Stats => self.stats_view.clone().into_any_element(),
            NavSection::Health => self.health_view.clone().into_any_element(),
            NavSection::Preferences => self.preferences_view.clone().into_any_element(),
        }
    }

    fn render_detail_panes(
        &mut self,
        rtl: bool,
        weak: &WeakEntity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (
        Option<AnyElement>,
        Option<gpui_kit::Stateful<gpui_kit::Div>>,
    ) {
        let win_w = window.viewport_size().width;
        let inline_mode = win_w >= px(1100.0);
        if let Some(panel) = self.detail.value() {
            panel.update(cx, |p, _| p.set_inline_mode(inline_mode));
        }
        let inline_sample = inline_presence(
            "task-detail-inline",
            inline_mode && self.detail.is_open(),
            180,
            140,
            window,
            cx,
        );
        let inline_detail = inline_sample
            .should_render()
            .then(|| {
                let p = inline_sample.progress.clamp(0.0, 1.0);
                self.detail.value().map(|panel| {
                    div()
                        .w(px(380.0 * p))
                        .h_full()
                        .flex_shrink_0()
                        .overflow_hidden()
                        .opacity(p)
                        .child(panel.clone())
                        .into_any_element()
                })
            })
            .flatten();

        let sample = sheet_presence(
            "task-detail-sheet",
            !inline_mode && self.detail.is_open(),
            window,
            cx,
        );
        self.detail
            .finish_close_if_done(sample.should_render() || inline_sample.should_render());
        if !sample.should_render() {
            return (inline_detail, None);
        }
        let Some(panel) = self.detail.value().cloned() else {
            return (inline_detail, None);
        };
        let p = sample.progress.clamp(0.0, 1.0);
        let drawer_w = (f32::from(win_w) * 0.75).clamp(320.0, 850.0);
        let offset = px((1.0 - p) * drawer_w);
        let w_bg = weak.clone();
        let sheet = div()
            .id("task-detail-sheet-overlay")
            .absolute()
            .inset_0()
            .bg(hsla(0.0, 0.0, 0.0, 0.80 * p))
            .when(self.detail.is_open(), |el| {
                el.occlude()
                    .on_scroll(|_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        let _ = w_bg.update(cx, |ws, cx| {
                            ws.detail.begin_close();
                            cx.notify();
                        });
                    })
            })
            .child(
                div()
                    .id("task-detail-sheet-panel")
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(px(drawer_w))
                    .when(!rtl, |el| el.right(-offset))
                    .when(rtl, |el| el.left(-offset))
                    .shadow_xl()
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .child(panel),
            );
        (inline_detail, Some(sheet))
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
        let sample = modal_presence("workspace-modal", self.modal.is_open(), window, cx);
        self.modal.finish_close_if_done(sample.should_render());
        if !sample.should_render() {
            return None;
        }
        let m = self.modal.value()?;
        let p = sample.progress.clamp(0.0, 1.0);
        let content = self.render_modal_content(m, t, palette, dispatch, cx);
        let kind_key = m.kind_key();
        let w_bg = weak.clone();
        Some(
            div()
                .id("workspace-modal-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(hsla(0.0, 0.0, 0.0, 0.45 * p))
                .when(self.modal.is_open(), |el| {
                    el.occlude()
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        .on_click(move |_, w, cx| {
                            let _ = w_bg.update(cx, |ws, cx| {
                                ws.dismiss_modal_outside(cx);
                                ws.focus_handle.focus(w, cx);
                            });
                        })
                })
                .test_support()
                .child(
                    div()
                        .id("workspace-modal-card")
                        .relative()
                        .when(!self.modal.is_open(), |el| {
                            el.top(px((1.0 - p) * 6.0)).opacity(p)
                        })
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(mo_enter(
                            div().child(content),
                            SharedString::from(format!("workspace-modal-kind-{kind_key}")),
                            EnterPreset::DialogEnter,
                            cx,
                        )),
                ),
        )
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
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
            &t,
            palette,
            &dispatch,
            window,
            cx,
        );
        let (inline_detail, sheet_overlay) = self.render_detail_panes(rtl, &weak, window, cx);
        let main_pane = self.render_main_pane(inline_detail, &t, palette, &dispatch, window, cx);
        let modal_overlay = self.render_modal_overlay(&t, palette, &dispatch, &weak, window, cx);

        let shell_row = h_flex()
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
                            .pt(px(36.))
                            .child(mo_enter(
                                v_flex().flex_1().min_h_0().w_full().child(main_pane),
                                SharedString::from(format!("workspace-page-{:?}", self.section)),
                                EnterPreset::PageEnter,
                                cx,
                            )),
                    )
                    .child(self.render_topbar(rtl, palette, &weak))
                    .when_some(sheet_overlay, |el, ov| el.child(ov)),
            );

        div()
            .id("workspace-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &InputSelectAll, _, cx| {
                if this.legal_accepted
                    && !this.modal.is_open()
                    && !this.detail.is_open()
                    && this.section == NavSection::Tasks
                {
                    this.selected_gids = this.tasks.iter().map(|t| t.gid.clone()).collect();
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
            .child(shell_row)
            .when_some(self.shutdown_seconds, |el, secs| {
                el.child(render_shutdown_banner(secs, &t, palette, &dispatch, cx))
            })
            .when_some(modal_overlay, |el, ov| el.child(ov))
            .when(!self.legal_accepted, |el| {
                el.child(render_legal_gate(
                    &t,
                    palette,
                    &self.legal_terms_focus,
                    &self.legal_privacy_focus,
                    &dispatch,
                    cx,
                ))
            })
            .test_support()
    }
}

impl WorkspaceView {
    fn handle_key_down(&mut self, ev: &KeyDownEvent, w: &mut Window, cx: &mut Context<Self>) {
        if !self.legal_accepted {
            return;
        }
        if ev.keystroke.key.eq_ignore_ascii_case("escape") {
            if self.modal.is_open() {
                self.dismiss_modal_outside(cx);
                self.focus_handle.focus(w, cx);
            } else if self.open_toolbar_menu.is_some() {
                self.open_toolbar_menu = None;
                cx.notify();
            } else if self.detail.is_open() {
                self.detail.begin_close();
                cx.notify();
            }
        } else if ev.keystroke.key.eq_ignore_ascii_case("enter")
            && matches!(self.modal, OverlaySlot::Open(ActiveModal::ConfirmQuit))
        {
            self.perform_quit(w, cx);
        }
    }
}
