use std::collections::{BTreeSet, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(target_os = "macos"))]
use gpui_kit::assets::IconName;
use gpui_kit::base::FocusTrapElement as _;
use gpui_kit::component::input::{InputEvent, InputState, SelectAll as InputSelectAll};
#[cfg(not(target_os = "macos"))]
use gpui_kit::component::Icon;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    WindowControlArea,
};
use risuko_core::runtime_policies::CoreEvent;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::{json, Value};

use crate::shell::{app_menu, os_services, tray, updater, windows, ShellCommand};

use super::dialogs::about::render_about_dialog;
use super::dialogs::add_task::{AddTaskTab, AddTaskView};
use super::dialogs::create_torrent::CreateTorrentView;
use super::dialogs::edit_task::EditTaskView;
use super::dialogs::legal_gate::render_legal_gate;
use super::dialogs::login::LoginDialogView;
use super::dialogs::modals::{
    render_cloudflare_modal, render_confirm_delete, render_confirm_quit, render_missed_schedules,
    render_schedule_dialog, render_script_approval,
};
use super::health_view::HealthView;
use super::motion::{inline_presence, modal_presence, overlay_opacity, page_swap, sheet_presence};
use super::preferences_view::PreferencesView;
use super::share_view::ShareView;
use super::sidebar::{render_sidebar, SidebarCallbacks, SidebarProps};
use super::stats_view::StatsView;
use super::task_detail::TaskDetailPanel;
use super::task_row::TaskRowCallbacks;
use super::tasks_view::{
    page_tasks, render_tasks_view, TaskToolbarMenu, TasksViewCallbacks, TasksViewProps,
};
use super::theme::{apply_risuko_theme, RisukoPalette};
use super::toast::{ToastHost, Tone};
use super::{
    copy_to_clipboard, run_on_core, spawn_on_core, task_gid, task_primary_path, NavSection,
    TaskDensity,
};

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
    modal_focus: FocusHandle,
    section: NavSection,
    sidebar_collapsed: bool,
    filter: TaskViewFilter,
    tasks_filter: TaskViewFilter,
    refresh_seq: u64,
    last_top_pill_y: f32,
    last_bottom_pill_y: f32,
    selected_tag: Option<String>,
    sort_by: TaskSortBy,
    sort_asc: bool,
    page: usize,
    page_size: usize,
    density: TaskDensity,
    open_toolbar_menu: Option<TaskToolbarMenu>,
    refresh_spin_at: Option<Instant>,
    tasks: Vec<Value>,
    counts: TaskCounts,
    tags: Vec<String>,
    selected_gids: BTreeSet<String>,
    selection_anchor: Option<String>,
    collapsed_files_gids: BTreeSet<String>,
    download_speed: u64,
    upload_speed: u64,
    engine_mode: EngineMode,
    legal_accepted: bool,
    legal_terms_focus: FocusHandle,
    legal_privacy_focus: FocusHandle,
    toasts: Entity<ToastHost>,
    update_busy: bool,
    update_status: Option<String>,
    external_pauses: BTreeSet<String>,
    clipboard_notice_pending: bool,
    search_input: Entity<InputState>,
    share_view: Entity<ShareView>,
    stats_view: Entity<StatsView>,
    health_view: Entity<HealthView>,
    preferences_view: Entity<PreferencesView>,
    detail_open: bool,
    detail_panel: Option<Entity<TaskDetailPanel>>,
    modal_open: bool,
    modal: Option<ActiveModal>,
    pending_script_approvals: VecDeque<(String, String)>,
    poll_running: bool,
    _subscriptions: Vec<Subscription>,
}

fn select_row(
    selected: &mut BTreeSet<String>,
    anchor: &mut Option<String>,
    page: &[Value],
    gid: String,
    modifiers: gpui_kit::Modifiers,
) {
    let Some(index) = page.iter().position(|t| task_gid(t) == gid) else {
        return;
    };
    let multi = modifiers.control || modifiers.platform;
    if modifiers.shift {
        if let Some(anchor_gid) = anchor.as_deref() {
            if let Some(start) = page.iter().position(|t| task_gid(t) == anchor_gid) {
                if !multi {
                    selected.clear();
                }
                selected.extend(
                    page[start.min(index)..=start.max(index)]
                        .iter()
                        .map(|t| task_gid(t).to_owned()),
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
        if toggle
            && tasks
                .iter()
                .all(|t| self.selected_gids.contains(task_gid(t)))
        {
            self.clear_task_selection();
        } else {
            self.selected_gids = tasks.iter().map(|t| task_gid(t).to_owned()).collect();
        }
    }

    fn can_reorder(&self, cx: &gpui_kit::App) -> bool {
        self.filter == self.tasks_filter
            && !matches!(
                self.filter,
                TaskViewFilter::Completed | TaskViewFilter::Stopped
            )
            && self.sort_by == TaskSortBy::Default
            && self.selected_tag.is_none()
            && self.search_input.read(cx).value().is_empty()
    }

    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = core.get_config().unwrap_or_else(|_| json!({}));
        apply_risuko_theme(&cfg, window.appearance(), cx);
        let t = core.i18n();
        let legal_accepted = cfg
            .get("legal-accepted")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sidebar_collapsed = cfg
            .get("sidebar-collapsed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let density = match cfg.get("task-list-style").and_then(Value::as_str) {
            Some("card") => TaskDensity::Card,
            _ => TaskDensity::Compact,
        };
        let engine_mode = cfg
            .as_object()
            .map(EngineMode::from_config)
            .unwrap_or(EngineMode::Max);

        let placeholder = t.t("task.filter-placeholder");
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let weak_for_share_login = cx.weak_entity();
        let share_view = cx.new(|cx| {
            ShareView::new(core.clone(), window, cx, move |window, cx| {
                let _ = weak_for_share_login.update(cx, |ws, cx| {
                    ws.open_login(window, cx);
                });
            })
        });
        let stats_view = cx.new(|cx| StatsView::new(core.clone(), window, cx));

        let weak_for_health = cx.weak_entity();
        let health_view = cx.new(|cx| {
            HealthView::new(core.clone(), window, cx, move |tab, cx| {
                let _ = weak_for_health.update(cx, |ws, cx| {
                    ws.section = NavSection::Preferences;
                    ws.health_view.update(cx, |h, _| h.hide());
                    ws.preferences_view.update(cx, |p, cx| p.open_tab(&tab, cx));
                    cx.notify();
                });
            })
        });

        let weak_for_pref = cx.weak_entity();
        let weak_for_login = cx.weak_entity();
        let preferences_view = cx.new(|cx| {
            PreferencesView::new(
                core.clone(),
                window,
                cx,
                move |window, cx| {
                    let _ = weak_for_pref.update(cx, |ws, cx| {
                        ws.sync_config_ui(window, cx);
                        ws.refresh_tasks(window, cx);
                        let t = ws.core.i18n();
                        tray::update_tray_labels(cx, &t);
                        app_menu::update_native_menus(cx, &t);
                        cx.notify();
                    });
                },
                move |window, cx| {
                    let _ = weak_for_login.update(cx, |ws, cx| {
                        ws.open_login(window, cx);
                    });
                },
            )
        });

        let mut subs = Vec::new();
        subs.push(cx.subscribe_in(
            &search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.clear_task_selection();
                    this.page = 1;
                    this.refresh_tasks(window, cx);
                } else if matches!(ev, InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
                }
            },
        ));
        subs.push(cx.observe_window_appearance(window, |this, window, cx| {
            if let Ok(cfg) = this.core.get_config() {
                apply_risuko_theme(&cfg, window.appearance(), cx);
                cx.notify();
            }
        }));

        let legal_terms_focus = cx.focus_handle().tab_stop(true);
        let legal_privacy_focus = cx.focus_handle().tab_stop(true);

        let mut ws = Self {
            core,
            focus_handle: cx.focus_handle(),
            modal_focus: cx.focus_handle(),
            section: NavSection::Tasks,
            sidebar_collapsed,
            filter: TaskViewFilter::All,
            tasks_filter: TaskViewFilter::All,
            refresh_seq: 0,
            last_top_pill_y: 0.0,
            last_bottom_pill_y: 0.0,
            selected_tag: None,
            sort_by: TaskSortBy::Default,
            sort_asc: true,
            page: 1,
            page_size: 20,
            density,
            open_toolbar_menu: None,
            refresh_spin_at: None,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            tags: Vec::new(),
            selected_gids: BTreeSet::new(),
            selection_anchor: None,
            collapsed_files_gids: BTreeSet::new(),
            download_speed: 0,
            upload_speed: 0,
            engine_mode,
            legal_accepted,
            legal_terms_focus,
            legal_privacy_focus,
            toasts: ToastHost::mount(window, cx),
            update_busy: false,
            update_status: None,
            external_pauses: BTreeSet::new(),
            clipboard_notice_pending: cfg
                .get("clipboard-watch")
                .and_then(Value::as_bool)
                .unwrap_or(true)
                && !cfg
                    .get("clipboard-watch-notice-seen")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            search_input,
            share_view,
            stats_view,
            health_view,
            preferences_view,
            detail_open: false,
            detail_panel: None,
            modal_open: false,
            modal: None,
            pending_script_approvals: VecDeque::new(),
            poll_running: false,
            _subscriptions: subs,
        };
        let weak_self = cx.weak_entity();
        if !cx.has_global::<windows::WindowRegistry>() {
            cx.set_global(windows::WindowRegistry::default());
        }
        {
            let reg = cx.global_mut::<windows::WindowRegistry>();
            if reg.main.is_none() {
                reg.main = Some(window.window_handle());
            }
            reg.main_view = Some(weak_self);
        }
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

    fn enqueue_script_approval(&mut self, command: String, args: String, cx: &mut Context<Self>) {
        if self.modal_open && matches!(self.modal, Some(ActiveModal::ScriptApproval { .. })) {
            self.pending_script_approvals.push_back((command, args));
            return;
        }
        self.open_modal(ActiveModal::ScriptApproval { command, args }, cx);
    }

    fn open_modal(&mut self, modal: ActiveModal, cx: &mut Context<Self>) {
        if self.modal_open && matches!(self.modal, Some(ActiveModal::ScriptApproval { .. })) {
            match modal {
                ActiveModal::ConfirmQuit => {
                    if let Some(ActiveModal::ScriptApproval { command, args }) = self.modal.take() {
                        self.pending_script_approvals.push_front((command, args));
                    }
                    self.modal = Some(ActiveModal::ConfirmQuit);
                    self.modal_open = true;
                    cx.notify();
                }
                ActiveModal::ScriptApproval { command, args } => {
                    self.pending_script_approvals.push_back((command, args));
                }
                _ => {}
            }
            return;
        }
        self.modal = Some(modal);
        self.modal_open = true;
        cx.notify();
    }

    fn close_modal(&mut self, cx: &mut Context<Self>) {
        if let Some((command, args)) = self.pending_script_approvals.pop_front() {
            self.modal = Some(ActiveModal::ScriptApproval { command, args });
            self.modal_open = true;
        } else {
            self.modal_open = false;
        }
        cx.notify();
    }

    fn dismiss_modal_outside(&mut self, cx: &mut Context<Self>) {
        if !self.modal_open {
            return;
        }
        match &self.modal {
            Some(ActiveModal::ScriptApproval { .. }) | None => {}
            Some(ActiveModal::CreateTorrent(ent)) => {
                if !ent.read(cx).is_busy() {
                    self.close_modal(cx);
                }
            }
            Some(ActiveModal::AddTask(ent)) => {
                if !ent.read(cx).is_busy() {
                    self.close_modal(cx);
                }
            }
            Some(ActiveModal::EditTask(ent)) => {
                if !ent.read(cx).is_busy() {
                    self.close_modal(cx);
                }
            }
            Some(_) => self.close_modal(cx),
        }
    }

    fn sync_config_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(cfg) = self.core.get_config() {
            apply_risuko_theme(&cfg, window.appearance(), cx);
            self.legal_accepted = cfg
                .get("legal-accepted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.sidebar_collapsed = cfg
                .get("sidebar-collapsed")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            self.density = match cfg.get("task-list-style").and_then(Value::as_str) {
                Some("card") => TaskDensity::Card,
                _ => TaskDensity::Compact,
            };
            self.engine_mode = cfg
                .as_object()
                .map(EngineMode::from_config)
                .unwrap_or(EngineMode::Max);
        }
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || (self.counts.active == 0 && self.counts.waiting == 0) {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let keep_going = this
                .update_in(cx, |ws, window, cx| {
                    if ws.counts.active > 0 || ws.counts.waiting > 0 {
                        ws.refresh_tasks(window, cx);
                        true
                    } else {
                        ws.poll_running = false;
                        false
                    }
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
        .detach();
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
            CoreEvent::DownloadStarted { name, .. } => {
                Tone::Info.msg(
                    self.core
                        .i18n()
                        .t_args("task.download-start-message", &[("taskName", &name)]),
                    cx,
                );
            }
            CoreEvent::DownloadStopped { name, .. } => {
                Tone::Info.msg(
                    self.core
                        .i18n()
                        .t_args("task.download-stop-message", &[("taskName", &name)]),
                    cx,
                );
            }
            CoreEvent::DownloadPaused {
                gid,
                user_initiated: false,
                ..
            } => {
                let first = self.external_pauses.is_empty();
                self.external_pauses.insert(gid);
                if first {
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(400))
                            .await;
                        let Ok(rx) = this.update(cx, |ws, _| {
                            let gids = std::mem::take(&mut ws.external_pauses)
                                .into_iter()
                                .collect::<Vec<_>>();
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
                                        .filter(|task| super::task_status(task) == "paused")
                                        .map(super::task_name)
                                        .collect::<Vec<_>>(),
                                )
                            })
                        }) else {
                            return;
                        };
                        if let Ok(Some(names)) = rx.await {
                            let _ = this.update(cx, |ws, cx| {
                                let t = ws.core.i18n();
                                match names.as_slice() {
                                    [] => {}
                                    [name] => Tone::Info.msg(
                                        t.t_args(
                                            "task.download-pause-message",
                                            &[("taskName", name)],
                                        ),
                                        cx,
                                    ),
                                    names => Tone::Info.msg(
                                        t.t_args(
                                            "task.download-pause-count-message",
                                            &[("count", &names.len().to_string())],
                                        ),
                                        cx,
                                    ),
                                }
                            });
                        }
                    })
                    .detach();
                }
            }
            CoreEvent::DownloadComplete { name, seeded, .. } => {
                let t = self.core.i18n();
                let key = if seeded {
                    "task.bt-download-complete-message"
                } else {
                    "task.download-complete-message"
                };
                let mut text = t.t_args(key, &[("taskName", &name)]);
                if seeded {
                    text.push('\n');
                    text.push_str(&t.t("task.bt-download-complete-tips"));
                }
                Tone::Success.msg(text, cx);
                self.refresh_tasks(window, cx);
            }
            CoreEvent::DownloadError {
                gid,
                name,
                error_code,
                error_message,
                ..
            } => {
                if !(error_code == "315"
                    && self.modal_open
                    && matches!(&self.modal, Some(ActiveModal::Cloudflare {gid: challenged, ..}) if challenged == &gid))
                {
                    let tool_error = error_message.to_ascii_lowercase();
                    let missing = error_code == "540"
                        || tool_error.contains("yt-dlp is not available")
                        || (tool_error.contains("yt-dlp")
                            && tool_error.contains("command not found"));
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
                    let action = (error_code.len() == 3
                        && error_code != "000"
                        && error_code.bytes().all(|b| b.is_ascii_digit()))
                    .then(|| {
                        let url =
                            format!("https://risuko.app/docs/reference/error-codes#{error_code}");
                        (
                            t.t("task.open-error-code-reference"),
                            Rc::new(move |_: &mut gpui_kit::App| {
                                let _ = os_services::open_url(&url);
                            }) as Rc<dyn Fn(&mut gpui_kit::App)>,
                        )
                    });
                    if error_message.starts_with("PAR2 recovery is insufficient:") {
                        let rx = run_on_core(&self.core, |_| async move {
                            let manager = risuko_core::engine::get_manager().await?;
                            let mut task = manager
                                .tell_status(&gid, &["usenetRepairFailure".into()])
                                .await
                                .ok()?;
                            serde_json::from_value::<risuko_core::engine::task::UsenetRepairFailure>(task["usenetRepairFailure"].take()).ok()
                        });
                        cx.spawn(async move |this, cx| {
                            let repair = rx.await.ok().flatten();
                            let _ = this.update(cx, |ws, cx| {
                                if let Some(failure) = repair {
                                    let summary = t.t_args(
                                        "task.usenet-repair-insufficient",
                                        &[
                                            ("neededBlocks", &failure.needed_blocks.to_string()),
                                            (
                                                "availableBlocks",
                                                &failure.available_blocks.to_string(),
                                            ),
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
                                }
                                ws.toasts
                                    .update(cx, |host, cx| host.error_action(text, 9, action, cx));
                            });
                        })
                        .detach();
                    } else {
                        self.toasts.update(cx, |host, cx| {
                            host.error_action(text, if missing { 9 } else { 5 }, action, cx)
                        });
                    }
                }
                self.refresh_tasks(window, cx);
            }
            CoreEvent::ShareUpdated => {
                self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
            }
            CoreEvent::AuthChanged => {
                if self.core.auth_snapshot().is_logged_in
                    && self.modal_open
                    && matches!(self.modal, Some(ActiveModal::Login(_)))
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
                self.enqueue_script_approval(command, args, cx);
            }
            CoreEvent::ShutdownCountdown { seconds_left } => {
                let t = self.core.i18n();
                let text = seconds_left.map(|s| {
                    t.t_args(
                        "preferences.shutdown-countdown-title",
                        &[("seconds", &s.to_string())],
                    )
                });
                let core = self.core.clone();
                self.toasts.update(cx, |host, cx| {
                    host.countdown(
                        text,
                        (
                            t.t("preferences.shutdown-countdown-cancel"),
                            Rc::new(move |_| core.policies.cancel_shutdown_countdown()),
                        ),
                        cx,
                    )
                });
            }
            _ => {}
        }
    }

    pub(crate) fn handle_shell_command(
        &mut self,
        cmd: ShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.legal_accepted && !matches!(cmd, ShellCommand::QuitNow | ShellCommand::HideMain) {
            return;
        }
        match cmd {
            ShellCommand::ShowMain => {
                cx.activate(true);
                window.activate_window();
            }
            ShellCommand::HideMain => {
                let run_mode = self
                    .core
                    .get_config()
                    .ok()
                    .and_then(|c| c.get("run-mode").and_then(Value::as_i64))
                    .unwrap_or(os_services::RUN_MODE_STANDARD);
                if cx.has_global::<windows::WindowRegistry>() {
                    let reg = cx.global_mut::<windows::WindowRegistry>();
                    reg.main = None;
                    reg.main_view = None;
                }
                window.remove_window();
                os_services::set_macos_activation_policy(run_mode, false);
            }
            ShellCommand::ToggleFlyout => windows::toggle_flyout(self.core.clone(), cx),
            ShellCommand::HideFlyout => windows::close_flyout(cx),
            ShellCommand::ShowClipPrompt(uri) => {
                windows::show_clip_prompt(self.core.clone(), uri, cx);
            }
            ShellCommand::HideClipPrompt => windows::close_clip_prompt(cx),
            ShellCommand::ClipPromptAccept(uri) => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, Some(uri), window, cx);
            }
            ShellCommand::OpenNewTask(uri) => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, uri, window, cx);
            }
            ShellCommand::OpenNewBtTask => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, None, window, cx);
            }
            ShellCommand::OpenFileDialog => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, None, window, cx);
                if let Some(ActiveModal::AddTask(ent)) = &self.modal {
                    ent.update(cx, |v, cx| v.open_file_picker(window, cx));
                }
            }
            ShellCommand::OpenLocalFile(path) => {
                cx.activate(true);
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, None, window, cx);
                if let Some(ActiveModal::AddTask(ent)) = &self.modal {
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
            ShellCommand::PauseAll => {
                let rx = run_on_core(&self.core, |c| async move { c.pause_all().await });
                self.refresh_after(rx, window, cx);
            }
            ShellCommand::ResumeAll => {
                let rx = run_on_core(&self.core, |c| async move { c.unpause_all().await });
                self.refresh_after(rx, window, cx);
            }
            ShellCommand::CheckForUpdates => {
                self.open_modal(ActiveModal::About { copied: false }, cx);
                self.run_update_check(window, cx);
            }
            ShellCommand::ShowAbout => {
                self.open_modal(ActiveModal::About { copied: false }, cx);
            }
            ShellCommand::ConfirmQuit => {
                if self.modal_open && matches!(self.modal, Some(ActiveModal::ConfirmQuit)) {
                    self.perform_quit(window, cx);
                } else {
                    windows::close_flyout(cx);
                    cx.activate(true);
                    window.activate_window();
                    self.focus_handle.focus(window, cx);
                    self.open_modal(ActiveModal::ConfirmQuit, cx);
                }
            }
            ShellCommand::QuitNow => self.perform_quit(window, cx),
            ShellCommand::ReloadUi => self.refresh_tasks(window, cx),
            ShellCommand::FocusSearch => {
                if !self.modal_open {
                    self.set_section(NavSection::Tasks, window, cx);
                    self.search_input.focus_handle(cx).focus(window, cx);
                    cx.notify();
                }
            }
            ShellCommand::SelectAllTasks => {
                if !self.modal_open && !self.detail_open && self.section == NavSection::Tasks {
                    self.select_page(false);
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

    fn task_message(&self, gid: &str, key: &str) -> String {
        let name = self
            .tasks
            .iter()
            .find(|task| task_gid(task) == gid)
            .map(super::task_name)
            .unwrap_or_else(|| gid.to_owned());
        self.core.i18n().t_args(key, &[("taskName", &name)])
    }

    fn task_result<T: Send + 'static>(
        &self,
        rx: futures_channel::oneshot::Receiver<Result<T, String>>,
        success: Option<String>,
        failure: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            let _ = this.update_in(cx, |ws, window, cx| {
                match result {
                    Ok(Ok(_)) => {
                        if let Some(text) = success {
                            Tone::Success.msg(text, cx);
                        }
                    }
                    Ok(Err(_)) => Tone::Error.msg(failure, cx),
                    Err(_) => {}
                }
                ws.refresh_tasks(window, cx);
            });
        })
        .detach();
    }

    fn remove_with_feedback(
        &self,
        gids: Vec<String>,
        files: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (ok, err) = if let [gid] = gids.as_slice() {
            let record = self
                .tasks
                .iter()
                .find(|task| task_gid(task) == gid)
                .is_some_and(|task| {
                    matches!(super::task_status(task), "complete" | "error" | "removed")
                });
            let (ok, err) = if record {
                ("task.remove-record-success", "task.remove-record-fail")
            } else {
                ("task.delete-task-success", "task.delete-task-fail")
            };
            (self.task_message(gid, ok), self.task_message(gid, err))
        } else {
            let t = self.core.i18n();
            (
                t.t("task.batch-delete-task-success"),
                t.t("task.batch-delete-task-fail"),
            )
        };
        let rx = run_on_core(&self.core, |c| async move {
            let mut result = Ok(());
            for gid in gids {
                if let Err(e) = c.remove_task(&gid, files).await {
                    result = Err(e);
                }
            }
            result
        });
        self.task_result(rx, Some(ok), err, window, cx);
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
                    .find(|t| task_gid(t) == g.as_str())
                    .map(super::task_name)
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
            if let Ok(parsed) = risuko_http::Url::parse(url) {
                if let Some((_, code)) = parsed.query_pairs().find(|(k, _)| k == "code") {
                    let code_owned = code.into_owned();
                    let rx = run_on_core(&self.core, |core| async move {
                        core.complete_github_login(&code_owned).await
                    });
                    cx.spawn_in(window, async move |this, cx| {
                        let outcome = rx.await.ok();
                        let _ = this.update(cx, |ws, cx| {
                            match outcome {
                                Some(risuko_core::cloud_auth::LinkLoginOutcome::SignedIn) => {
                                    if ws.modal_open
                                        && matches!(ws.modal, Some(ActiveModal::Login(_)))
                                    {
                                        ws.close_modal(cx);
                                    }
                                    ws.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
                                    ws.preferences_view.update(cx, |_, cx| cx.notify());
                                }
                                Some(risuko_core::cloud_auth::LinkLoginOutcome::Failed) => {
                                    let msg = ws.core.i18n().t("sync.login-link-fail");
                                    if ws.modal_open {
                                        if let Some(ActiveModal::Login(ent)) = &ws.modal {
                                            ent.update(cx, |v, cx| v.set_status(msg, cx));
                                        }
                                    }
                                }
                                _ => {}
                            }
                            cx.notify();
                        });
                    })
                    .detach();
                }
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
        let rx = run_on_core(&self.core, |core| async move {
            let _ = core.stop_engine().await;
        });
        cx.spawn_in(window, async move |_, cx| {
            let _ = rx.await;
            let _ = cx.update(|_, cx| cx.quit());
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

    fn show_update_progress(
        &mut self,
        text: String,
        finished: Option<Tone>,
        cx: &mut Context<Self>,
    ) {
        self.update_status = Some(text.clone());
        self.toasts
            .update(cx, |host, cx| host.update_download(text, finished, cx));
        cx.notify();
    }

    fn run_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.update_busy {
            return;
        }
        let t = self.core.i18n();
        if !updater::is_signed_updater_available() {
            let (tone, status) = if os_services::updates_via_package_manager() {
                (Tone::Info, t.t("app.update-unavailable"))
            } else {
                (Tone::Error, t.t("app.update-unsigned"))
            };
            tone.show(status.clone(), cx);
            self.update_status = Some(status);
            cx.notify();
            return;
        }
        self.update_busy = true;
        let checking = t.t("app.update-checking");
        self.update_status = Some(checking.clone());
        Tone::Info.show(checking, cx);
        cx.notify();
        let proxy = self.update_proxy("https://risuko.app/api/update/");
        let rx = run_on_core(&self.core, |_| async move {
            updater::check_for_updates(proxy?).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let mut downloading = false;
            let result: Result<_, String> = async {
                let Some(info) = rx.await.map_err(|e| e.to_string())?? else {
                    return Ok((Tone::Success, t.t("app.update-unavailable")));
                };
                if info
                    .signature
                    .as_deref()
                    .is_none_or(|s| s.trim().is_empty())
                {
                    return Ok((Tone::Error, t.t("app.update-unsigned")));
                }
                let available = format!(
                    "{} (v{})",
                    t.t("app.update-available"),
                    info.version.trim_start_matches(['v', 'V'])
                );
                let confirm = this
                    .update_in(cx, |ws, window, cx| {
                        ws.update_status = Some(available.clone());
                        cx.notify();
                        window.prompt(
                            gpui_kit::PromptLevel::Info,
                            &available,
                            None,
                            &[
                                gpui_kit::PromptButton::ok(t.t("task.clipboard-download-accept")),
                                gpui_kit::PromptButton::cancel(t.t("app.cancel")),
                            ],
                            cx,
                        )
                    })
                    .map_err(|e| e.to_string())?;
                if confirm.await.ok() != Some(0) {
                    return Ok((Tone::Info, t.t("app.update-cancelled")));
                }
                let picker = this
                    .update(cx, |_, cx| super::prompt_directory(cx))
                    .map_err(|e| e.to_string())?;
                let Some(directory) = picker
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| e.to_string())?
                    .and_then(|paths| paths.into_iter().next())
                else {
                    return Ok((Tone::Info, t.t("app.update-cancelled")));
                };
                let (tx, percentages) = async_channel::unbounded();
                let download = this
                    .update(cx, |ws, cx| {
                        downloading = true;
                        ws.show_update_progress(t.t("app.update-download"), None, cx);
                        let proxy = ws.update_proxy(&info.url);
                        run_on_core(&ws.core, |_| async move {
                            updater::download_update(info, &directory, proxy?.as_deref(), |n| {
                                let _ = tx.try_send(n);
                            })
                            .await
                        })
                    })
                    .map_err(|e| e.to_string())?;
                while let Ok(percent) = percentages.recv().await {
                    let text =
                        t.t_args("app.update-progress", &[("progress", &percent.to_string())]);
                    this.update(cx, |ws, cx| ws.show_update_progress(text, None, cx))
                        .map_err(|e| e.to_string())?;
                }
                match download.await.map_err(|e| e.to_string())? {
                    Ok(path) => Ok((
                        Tone::Success,
                        format!(
                            "100% · {}: {}",
                            t.t("task.create-torrent-saved-to"),
                            path.display()
                        ),
                    )),
                    Err(updater::DownloadError::Signature) => {
                        Ok((Tone::Error, t.t("app.update-unsigned")))
                    }
                    Err(updater::DownloadError::Other(message)) => Err(message),
                }
            }
            .await;
            let (tone, status) = result.unwrap_or_else(|error| {
                (
                    Tone::Error,
                    t.t_args("app.update-error", &[("error", &error)]),
                )
            });
            let _ = this.update(cx, |ws, cx| {
                ws.update_busy = false;
                if downloading {
                    ws.show_update_progress(status, Some(tone), cx);
                } else {
                    ws.update_status = Some(status.clone());
                    tone.show(status, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn refresh_after<T: Send + 'static>(
        &self,
        rx: futures_channel::oneshot::Receiver<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let _ = rx.await;
            let _ = this.update_in(cx, |ws, window, cx| ws.refresh_tasks(window, cx));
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
        let sort_desc = !self.sort_asc;

        let rx = run_on_core(&self.core, |core| async move {
            core.list_tasks(filter, &query, &tag, sort_by, sort_desc)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = this.update_in(cx, |ws, window, cx| {
                    if ws.refresh_seq != seq {
                        return;
                    }
                    if ws.legal_accepted && std::mem::take(&mut ws.clipboard_notice_pending) {
                        Tone::Info.msg_for(
                            ws.core.i18n().t("preferences.clipboard-watch-notice"),
                            8,
                            cx,
                        );
                        spawn_on_core(&ws.core, |core| async move {
                            let _ = core
                                .save_preference(
                                    json!({"clipboard-watch-notice-seen": true}),
                                    false,
                                )
                                .await;
                        });
                    }
                    ws.tasks = snap.tasks;
                    ws.tasks_filter = filter;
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
                        .retain(|g| page.iter().any(|t| task_gid(t) == g));
                    ws.selection_anchor
                        .take_if(|g| !page.iter().any(|t| task_gid(t) == g));
                    ws.ensure_active_poll(window, cx);
                    cx.notify();
                });
            }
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
        let weak1 = cx.weak_entity();
        let weak2 = cx.weak_entity();
        let weak3 = cx.weak_entity();
        let view = cx.new(|cx| {
            AddTaskView::new(
                self.core.clone(),
                tab,
                initial_uri,
                window,
                cx,
                move |jump_to_downloading, window, cx| {
                    let _ = weak1.update(cx, |ws, cx| {
                        ws.close_modal(cx);
                        ws.focus_handle.focus(window, cx);
                        if jump_to_downloading {
                            ws.set_section(NavSection::Tasks, window, cx);
                            ws.filter = TaskViewFilter::Active;
                            ws.page = 1;
                        }
                        ws.refresh_tasks(window, cx);
                    });
                },
                move |window, cx| {
                    let _ = weak2.update(cx, |ws, cx| {
                        ws.close_modal(cx);
                        ws.focus_handle.focus(window, cx);
                    });
                },
                move |window, cx| {
                    let _ = weak3.update(cx, |ws, cx| {
                        ws.open_create_torrent(window, cx);
                    });
                },
            )
        });
        self.open_modal(ActiveModal::AddTask(view), cx);
    }

    fn open_create_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            CreateTorrentView::new(self.core.clone(), window, cx, move |window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.close_modal(cx);
                    ws.focus_handle.focus(window, cx);
                });
            })
        });
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::CreateTorrent(view), cx);
    }

    fn open_edit_task(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak1 = cx.weak_entity();
        let weak2 = cx.weak_entity();
        let view = cx.new(|cx| {
            EditTaskView::new(
                self.core.clone(),
                gid,
                window,
                cx,
                move |window, cx| {
                    let _ = weak1.update(cx, |ws, cx| {
                        ws.close_modal(cx);
                        ws.focus_handle.focus(window, cx);
                        ws.refresh_tasks(window, cx);
                    });
                },
                move |window, cx| {
                    let _ = weak2.update(cx, |ws, cx| {
                        ws.close_modal(cx);
                        ws.focus_handle.focus(window, cx);
                    });
                },
            )
        });
        self.modal_focus.focus(window, cx);
        self.open_modal(ActiveModal::EditTask(view), cx);
    }

    fn open_schedule_dialog(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("30");
            s.set_value("30", window, cx);
            s
        });
        input.focus_handle(cx).focus(window, cx);
        self.open_modal(
            ActiveModal::Schedule {
                gid,
                minutes_input: input,
            },
            cx,
        );
    }

    fn open_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        self.modal_focus.focus(window, cx);
        let view = cx.new(|cx| {
            LoginDialogView::new(self.core.clone(), window, cx, move |window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.close_modal(cx);
                    ws.focus_handle.focus(window, cx);
                });
            })
        });
        self.open_modal(ActiveModal::Login(view), cx);
    }

    fn open_detail(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak1 = cx.weak_entity();
        let weak2 = cx.weak_entity();
        let panel = cx.new(|cx| {
            TaskDetailPanel::new(
                self.core.clone(),
                gid,
                window,
                cx,
                move |_window, cx| {
                    let _ = weak1.update(cx, |ws, cx| {
                        ws.detail_open = false;
                        cx.notify();
                    });
                },
                move |window, cx| {
                    let _ = weak2.update(cx, |ws, cx| {
                        ws.refresh_tasks(window, cx);
                    });
                },
            )
        });
        self.detail_panel = Some(panel);
        self.detail_open = true;
        cx.notify();
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let win_w = window.viewport_size().width;
        let inline_detail_mode = win_w >= px(1100.0);

        if let Some(panel) = &self.detail_panel {
            panel.update(cx, |p, _| p.set_inline_mode(inline_detail_mode));
        }

        match self.section {
            NavSection::Tasks => {
                let idx = match self.filter {
                    TaskViewFilter::All => 0,
                    TaskViewFilter::Active => 1,
                    TaskViewFilter::Waiting => 2,
                    TaskViewFilter::Completed => 3,
                    TaskViewFilter::Stopped => 4,
                    TaskViewFilter::Scheduled => 5,
                };
                self.last_top_pill_y = idx as f32 * 31.0;
            }
            NavSection::Share => self.last_top_pill_y = 199.0,
            NavSection::Health => self.last_top_pill_y = 230.0,
            NavSection::Stats => self.last_bottom_pill_y = 0.0,
            NavSection::Preferences => self.last_bottom_pill_y = 31.0,
        }

        let sidebar_props = SidebarProps {
            collapsed: self.sidebar_collapsed,
            section: self.section,
            filter: self.filter,
            last_top_pill_y: self.last_top_pill_y,
            last_bottom_pill_y: self.last_bottom_pill_y,
            counts: self.counts.clone(),
            download_speed: self.download_speed,
            upload_speed: self.upload_speed,
            engine_mode: self.engine_mode,
        };

        let weak = cx.weak_entity();
        let w_add = weak.clone();
        let w_flt = weak.clone();
        let w_sec = weak.clone();
        let w_mode = weak.clone();
        let w_about = weak.clone();

        let sidebar = render_sidebar(
            &sidebar_props,
            &t,
            palette,
            SidebarCallbacks {
                on_add_task: Box::new(move |window, cx| {
                    let _ = w_add.update(cx, |ws, cx| {
                        ws.open_add_task(AddTaskTab::Links, None, window, cx);
                    });
                }),
                on_select_filter: Box::new(move |flt, window, cx| {
                    let _ = w_flt.update(cx, |ws, cx| {
                        ws.set_section(NavSection::Tasks, window, cx);
                        ws.filter = flt;
                        ws.clear_task_selection();
                        ws.page = 1;
                        ws.open_toolbar_menu = None;
                        ws.refresh_tasks(window, cx);
                        cx.notify();
                    });
                }),
                on_select_section: Box::new(move |sec, window, cx| {
                    let _ = w_sec.update(cx, |ws, cx| {
                        ws.set_section(sec, window, cx);
                        ws.open_toolbar_menu = None;
                        if sec == NavSection::Stats {
                            ws.stats_view.update(cx, |v, cx| v.reload(window, cx));
                        } else if sec == NavSection::Share {
                            ws.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
                        }
                        cx.notify();
                    });
                }),
                on_toggle_engine_mode: Box::new(move |window, cx| {
                    let _ =
                        w_mode.update(cx, |ws, cx| {
                            let rx = run_on_core(&ws.core, |core| async move {
                                core.toggle_engine_mode().await
                            });
                            cx.spawn_in(window, async move |this, cx| {
                                if let Ok(Ok(mode)) = rx.await {
                                    let _ = this.update(cx, |ws, cx| {
                                        ws.engine_mode = mode;
                                        cx.notify();
                                    });
                                }
                            })
                            .detach();
                        });
                }),
                on_open_about: Box::new(move |_, cx| {
                    let _ = w_about.update(cx, |ws, cx| {
                        ws.open_modal(ActiveModal::About { copied: false }, cx);
                    });
                }),
            },
            window,
            cx,
        );

        let inline_detail_should_open =
            inline_detail_mode && self.detail_open && self.detail_panel.is_some();
        let inline_detail_sample = inline_presence(
            "task-detail-inline",
            inline_detail_should_open,
            180,
            140,
            window,
            cx,
        );
        let inline_detail = if inline_detail_sample.should_render() {
            let p = inline_detail_sample.progress.clamp(0.0, 1.0);
            self.detail_panel.clone().map(|panel| {
                div()
                    .w(px(380.0 * p))
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .opacity(p)
                    .child(panel)
                    .into_any_element()
            })
        } else {
            None
        };

        let (page, opacity, offset) = page_swap("workspace-page", self.section, window, cx);
        let main_pane = match page {
            NavSection::Tasks => {
                let w1 = weak.clone();
                let w2 = weak.clone();
                let w3 = weak.clone();
                let w3b = weak.clone();
                let w4 = weak.clone();
                let w5 = weak.clone();
                let w6 = weak.clone();
                let w7 = weak.clone();
                let w8 = weak.clone();
                let w8b = weak.clone();
                let w9 = weak.clone();
                let w10 = weak.clone();
                let w12 = weak.clone();
                let w13 = weak.clone();
                let w14 = weak.clone();
                let w15 = weak.clone();
                let w16 = weak.clone();
                let w17 = weak.clone();
                let w19 = weak.clone();
                let w20 = weak.clone();
                let w21 = weak.clone();
                let w22 = weak.clone();
                let w23 = weak.clone();
                let w24 = weak.clone();

                let row_cb = TaskRowCallbacks {
                    on_select: Rc::new(move |gid, modifiers, _, cx| {
                        let _ = w1.update(cx, |ws, cx| {
                            ws.open_toolbar_menu = None;
                            select_row(
                                &mut ws.selected_gids,
                                &mut ws.selection_anchor,
                                page_tasks(&ws.tasks, ws.page, ws.page_size),
                                gid,
                                modifiers,
                            );
                            cx.notify();
                        });
                    }),
                    on_open_detail: Rc::new(move |gid, window, cx| {
                        let _ = w2.update(cx, |ws, cx| ws.open_detail(gid, window, cx));
                    }),
                    on_toggle_pause: Rc::new(move |gid, status, window, cx| {
                        let _ = w3.update(cx, |ws, cx| {
                            let failure = ws.task_message(
                                &gid,
                                match status.as_str() {
                                    "active" => "task.pause-task-fail",
                                    "scheduled" => "task.start-now-fail",
                                    _ => "task.resume-task-fail",
                                },
                            );
                            if status == "active" {
                                Tone::Info
                                    .msg(ws.task_message(&gid, "task.download-pause-message"), cx);
                            }
                            let rx = run_on_core(&ws.core, |c| async move {
                                match status.as_str() {
                                    "active" => c.pause_task(&gid).await.map(|_| ()),
                                    "scheduled" => c.start_task_now(&gid).await,
                                    _ => c.unpause_task(&gid).await.map(|_| ()),
                                }
                            });
                            ws.task_result(rx, None, failure, window, cx);
                        });
                    }),
                    on_stop_seeding: Rc::new(move |gid, window, cx| {
                        let _ = w3b.update(cx, |ws, cx| {
                            Tone::Info.msg_for(
                                ws.core.i18n().t("task.bt-stopping-seeding-tip"),
                                8,
                                cx,
                            );
                            let rx =
                                run_on_core(&ws.core, |c| async move { c.pause_task(&gid).await });
                            ws.refresh_after(rx, window, cx);
                        });
                    }),
                    on_delete: Rc::new(move |gid, shift_skip_confirm, window, cx| {
                        let _ = w4.update(cx, |ws, cx| {
                            let no_confirm = shift_skip_confirm
                                || ws
                                    .core
                                    .get_config()
                                    .ok()
                                    .and_then(|c| {
                                        c.get("no-confirm-before-delete-task")
                                            .and_then(Value::as_bool)
                                    })
                                    .unwrap_or(false);
                            if no_confirm {
                                ws.remove_with_feedback(vec![gid], false, window, cx);
                            } else {
                                ws.open_confirm_delete(vec![gid], false, cx);
                            }
                        });
                    }),
                    on_restart: Rc::new(move |gid, window, cx| {
                        let _ = w5.update(cx, |ws, cx| {
                            let failure = ws.task_message(&gid, "task.resume-task-fail");
                            let rx =
                                run_on_core(
                                    &ws.core,
                                    |c| async move { c.restart_task(&gid).await },
                                );
                            ws.task_result(rx, None, failure, window, cx);
                        });
                    }),
                    on_open_file: Rc::new(move |gid, _, cx| {
                        let _ = w6.update(cx, |ws, _| {
                            if let Some(path) = ws
                                .tasks
                                .iter()
                                .find(|t| task_gid(t) == gid)
                                .and_then(task_primary_path)
                            {
                                let _ = os_services::open_path(Path::new(&path));
                            }
                        });
                    }),
                    on_reveal_folder: Rc::new(move |gid, _, cx| {
                        let _ = w7.update(cx, |ws, _| {
                            if let Some(path) = ws
                                .tasks
                                .iter()
                                .find(|t| task_gid(t) == gid)
                                .and_then(task_primary_path)
                            {
                                let _ = os_services::reveal_in_folder(Path::new(&path));
                            }
                        });
                    }),
                    on_copy_link: {
                        let copy_core = self.core.clone();
                        Rc::new(move |uri, _, cx| {
                            copy_to_clipboard(&copy_core, uri, cx);
                            Tone::Success.msg(copy_core.i18n().t("task.copy-link-success"), cx);
                        })
                    },
                    on_edit: Rc::new(move |gid, window, cx| {
                        let _ = w8.update(cx, |ws, cx| ws.open_edit_task(gid, window, cx));
                    }),
                    on_schedule: Rc::new(move |gid, window, cx| {
                        let _ = w8b.update(cx, |ws, cx| ws.open_schedule_dialog(gid, window, cx));
                    }),
                    on_toggle_files: Rc::new(move |gid, _, cx| {
                        let _ = w9.update(cx, |ws, cx| {
                            if !ws.collapsed_files_gids.insert(gid.clone()) {
                                ws.collapsed_files_gids.remove(&gid);
                            }
                            cx.notify();
                        });
                    }),
                    on_move: Rc::new(move |mv, window, cx| {
                        let _ = w10.update(cx, |ws, cx| {
                            let page = page_tasks(&ws.tasks, ws.page, ws.page_size);
                            let visible = |gid: &String| page.iter().any(|t| task_gid(t) == gid);
                            if ws.can_reorder(cx)
                                && visible(&mv.target)
                                && mv.gids.iter().all(visible)
                            {
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.reorder_tasks(mv.gids, mv.target, mv.after).await
                                });
                                ws.refresh_after(rx, window, cx);
                            }
                        });
                    }),
                };

                render_tasks_view(
                    TasksViewProps {
                        filter: self.filter,
                        tasks_filter: self.tasks_filter,
                        tasks: &self.tasks,
                        tags: &self.tags,
                        selected_tag: self.selected_tag.as_deref(),
                        selected: &self.selected_gids,
                        collapsed_files: &self.collapsed_files_gids,
                        sort_by: self.sort_by,
                        sort_asc: self.sort_asc,
                        page: self.page,
                        page_size: self.page_size,
                        density: self.density,
                        search_input: &self.search_input,
                        can_reorder: self.can_reorder(cx),
                        open_menu: self.open_toolbar_menu,
                        refresh_spin_at: self.refresh_spin_at,
                        inline_detail,
                    },
                    &t,
                    palette,
                    TasksViewCallbacks {
                        row: row_cb,
                        on_select_tag: Rc::new(move |tag, window, cx| {
                            let _ = w12.update(cx, |ws, cx| {
                                ws.selected_tag = tag;
                                ws.clear_task_selection();
                                ws.page = 1;
                                ws.open_toolbar_menu = None;
                                ws.refresh_tasks(window, cx);
                            });
                        }),
                        on_change_sort: Rc::new(move |sb, window, cx| {
                            let _ = w13.update(cx, |ws, cx| {
                                ws.sort_by = sb;
                                ws.open_toolbar_menu = None;
                                ws.refresh_tasks(window, cx);
                            });
                        }),
                        on_toggle_sort_dir: Rc::new(move |window, cx| {
                            let _ = w14.update(cx, |ws, cx| {
                                ws.sort_asc = !ws.sort_asc;
                                ws.refresh_tasks(window, cx);
                            });
                        }),
                        on_change_page_size: Rc::new(move |ps, _, cx| {
                            let _ = w15.update(cx, |ws, cx| {
                                ws.page_size = ps;
                                ws.page = 1;
                                ws.clear_task_selection();
                                ws.open_toolbar_menu = None;
                                cx.notify();
                            });
                        }),
                        on_change_page: Rc::new(move |pg, _, cx| {
                            let _ = w16.update(cx, |ws, cx| {
                                ws.page = pg.max(1);
                                ws.clear_task_selection();
                                cx.notify();
                            });
                        }),
                        on_toggle_menu: Rc::new(move |menu, _, cx| {
                            let _ = w17.update(cx, |ws, cx| {
                                ws.open_toolbar_menu = menu;
                                cx.notify();
                            });
                        }),
                        on_refresh: Rc::new(move |window, cx| {
                            let _ = w19.update(cx, |ws, cx| {
                                ws.refresh_spin_at = Some(Instant::now());
                                ws.refresh_tasks(window, cx);
                                cx.notify();
                            });
                        }),
                        on_resume_action: Rc::new(move |window, cx| {
                            let _ =
                                w20.update(cx, |ws, cx| {
                                    if ws.selected_gids.is_empty() {
                                        let rx = run_on_core(&ws.core, |c| async move {
                                            c.unpause_all().await
                                        });
                                        ws.refresh_after(rx, window, cx);
                                    } else {
                                        let gids: Vec<String> =
                                            ws.selected_gids.iter().cloned().collect();
                                        let rx = run_on_core(&ws.core, |c| async move {
                                            c.batch_resume(&gids).await
                                        });
                                        ws.refresh_after(rx, window, cx);
                                    }
                                });
                        }),
                        on_pause_action: Rc::new(move |window, cx| {
                            let _ =
                                w21.update(cx, |ws, cx| {
                                    if ws.selected_gids.is_empty() {
                                        let rx = run_on_core(&ws.core, |c| async move {
                                            c.pause_all().await
                                        });
                                        ws.refresh_after(rx, window, cx);
                                    } else {
                                        let gids: Vec<String> =
                                            ws.selected_gids.iter().cloned().collect();
                                        let rx = run_on_core(&ws.core, |c| async move {
                                            c.batch_pause(&gids).await
                                        });
                                        ws.refresh_after(rx, window, cx);
                                    }
                                });
                        }),
                        on_purge_completed: Rc::new(move |window, cx| {
                            let _ = w22.update(cx, |ws, cx| {
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.purge_download_result().await
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    let result = rx.await;
                                    let _ = this.update_in(cx, |ws, window, cx| {
                                        let t = ws.core.i18n();
                                        if matches!(result, Ok(Ok(()))) {
                                            Tone::Success
                                                .show(t.t("task.purge-record-success"), cx);
                                        } else {
                                            Tone::Error.show(t.t("task.purge-record-fail"), cx);
                                        }
                                        ws.refresh_tasks(window, cx);
                                    });
                                })
                                .detach();
                            });
                        }),
                        on_toggle_select_all: Rc::new(move |_, cx| {
                            let _ = w23.update(cx, |ws, cx| {
                                ws.select_page(true);
                                cx.notify();
                            });
                        }),
                        on_batch_delete: Rc::new(move |delete_files, _, cx| {
                            let _ = w24.update(cx, |ws, cx| {
                                let gids: Vec<String> = ws.selected_gids.iter().cloned().collect();
                                if !gids.is_empty() {
                                    ws.open_confirm_delete(gids, delete_files, cx);
                                }
                            });
                        }),
                        on_add_task: {
                            let w_add_empty = weak.clone();
                            Rc::new(move |window, cx| {
                                let _ = w_add_empty.update(cx, |ws, cx| {
                                    ws.open_add_task(AddTaskTab::Links, None, window, cx);
                                });
                            })
                        },
                    },
                    window,
                    cx,
                )
                .into_any_element()
            }
            NavSection::Share => self.share_view.clone().into_any_element(),
            NavSection::Stats => self.stats_view.clone().into_any_element(),
            NavSection::Health => self.health_view.clone().into_any_element(),
            NavSection::Preferences => self.preferences_view.clone().into_any_element(),
        };

        let sheet_should_open =
            !inline_detail_mode && self.detail_open && self.detail_panel.is_some();
        let sheet_sample = sheet_presence("task-detail-sheet", sheet_should_open, window, cx);
        let sheet_shade = overlay_opacity("sheet-backdrop", sheet_should_open, window, cx);
        if !self.detail_open
            && !sheet_sample.should_render()
            && !inline_detail_sample.should_render()
        {
            self.detail_panel = None;
        }
        let sheet_overlay = if sheet_sample.should_render() {
            self.detail_panel.clone().map(|panel| {
                let p = sheet_sample.progress.clamp(0.0, 1.0);
                let drawer_w = (f32::from(win_w) * 0.75).clamp(320.0, 850.0);
                let offset = px((1.0 - p) * drawer_w);
                let w_bg = weak.clone();
                div()
                    .id("task-detail-sheet-overlay")
                    .absolute()
                    .inset_0()
                    .bg(hsla(0.0, 0.0, 0.0, sheet_shade))
                    .when(self.detail_open, |el| {
                        el.occlude()
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                let _ = w_bg.update(cx, |ws, cx| {
                                    ws.detail_open = false;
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
                            .opacity(p)
                            .when(!rtl, |el| el.right(-offset))
                            .when(rtl, |el| el.left(-offset))
                            .shadow_xl()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(panel),
                    )
            })
        } else {
            None
        };

        let modal_shade = overlay_opacity("modal-backdrop", self.modal_open, window, cx);
        let modal_sample = modal_presence(
            self.modal
                .as_ref()
                .map_or("no-modal", ActiveModal::kind_key),
            self.modal_open && self.modal.is_some(),
            window,
            cx,
        );
        if !self.modal_open && !modal_sample.should_render() {
            self.modal = None;
        }
        let modal_overlay = if modal_sample.should_render() {
            self.modal.as_ref().map(|m| {
                let p = modal_sample.progress.clamp(0.0, 1.0);
                let content = match m {
                    ActiveModal::AddTask(v) => v.clone().into_any_element(),
                    ActiveModal::CreateTorrent(v) => v.clone().into_any_element(),
                    ActiveModal::EditTask(v) => v.clone().into_any_element(),
                    ActiveModal::Login(v) => v.clone().into_any_element(),
                    ActiveModal::Schedule { gid, minutes_input } => {
                        let gid_c = gid.clone();
                        let input_c = minutes_input.clone();
                        let input_p = minutes_input.clone();
                        let w_pr = weak.clone();
                        let w_ok = weak.clone();
                        let w_can = weak.clone();
                        render_schedule_dialog(
                            minutes_input,
                            &t,
                            palette,
                            Rc::new(move |mins, window, cx| {
                                let _ = w_pr.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    input_p.update(cx, |s, cx| {
                                        s.set_value(mins.to_string(), window, cx);
                                    });
                                });
                            }),
                            Rc::new(move |window, cx| {
                                let mins: u64 = input_c
                                    .read(cx)
                                    .value()
                                    .trim()
                                    .parse::<u64>()
                                    .unwrap_or(30)
                                    .clamp(1, 365 * 24 * 60);
                                let now_secs = SystemTime::now()
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                let target = now_secs.saturating_add(mins.saturating_mul(60));
                                let g = gid_c.clone();
                                let _ = w_ok.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                    let rx = run_on_core(&ws.core, |c| async move {
                                        c.set_task_schedule(&g, target).await
                                    });
                                    ws.refresh_after(rx, window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_can.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                    ActiveModal::About { copied } => {
                        let w_upd = weak.clone();
                        let w_cp = weak.clone();
                        let w_cls = weak.clone();
                        render_about_dialog(
                            &t,
                            palette,
                            self.update_status.clone(),
                            *copied,
                            Rc::new(move |window, cx| {
                                let _ = w_upd.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.run_update_check(window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let info = format!(
                                    "Risuko v{} ({} / {})",
                                    env!("CARGO_PKG_VERSION"),
                                    std::env::consts::OS,
                                    std::env::consts::ARCH
                                );
                                let _ = w_cp.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    copy_to_clipboard(&ws.core, info, cx);
                                    if let Some(ActiveModal::About { copied, .. }) = &mut ws.modal {
                                        *copied = true;
                                        cx.notify();
                                    }
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_cls.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                            cx,
                        )
                        .into_any_element()
                    }
                    ActiveModal::ConfirmQuit => {
                        let w_q = weak.clone();
                        let w_c = weak.clone();
                        render_confirm_quit(
                            self.counts.active,
                            &t,
                            palette,
                            Rc::new(move |window, cx| {
                                let _ = w_q.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.perform_quit(window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_c.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                    ActiveModal::ConfirmDelete {
                        gids,
                        task_name,
                        delete_files,
                    } => {
                        let count = gids.len();
                        let df = *delete_files;
                        let gids_c = gids.clone();
                        let w_tog = weak.clone();
                        let w_ok = weak.clone();
                        let w_can = weak.clone();
                        render_confirm_delete(
                            count,
                            task_name,
                            df,
                            &t,
                            palette,
                            Rc::new(move |val, _, cx| {
                                let _ = w_tog.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    if let Some(ActiveModal::ConfirmDelete {
                                        delete_files, ..
                                    }) = &mut ws.modal
                                    {
                                        *delete_files = val;
                                        cx.notify();
                                    }
                                });
                            }),
                            Rc::new(move |window, cx| {
                                let gids_now = gids_c.clone();
                                let _ = w_ok.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    let del_f = matches!(
                                        ws.modal,
                                        Some(ActiveModal::ConfirmDelete {
                                            delete_files: true,
                                            ..
                                        })
                                    );
                                    ws.close_modal(cx);
                                    ws.clear_task_selection();
                                    ws.remove_with_feedback(gids_now, del_f, window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_can.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                    ActiveModal::MissedSchedules { gids } => {
                        let gids_c = gids.clone();
                        let w_st = weak.clone();
                        let w_dis = weak.clone();
                        render_missed_schedules(
                            gids,
                            &t,
                            palette,
                            Rc::new(move |window, cx| {
                                let list = gids_c.clone();
                                let _ = w_st.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                    let rx = run_on_core(&ws.core, |c| async move {
                                        for g in list {
                                            let _ = c.start_task_now(&g).await;
                                        }
                                    });
                                    ws.refresh_after(rx, window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_dis.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                    ActiveModal::Cloudflare { gid, host, url } => {
                        let gid_c = gid.clone();
                        let url_c = url.clone();
                        let w_op = weak.clone();
                        let w_ret = weak.clone();
                        let w_dis = weak.clone();
                        render_cloudflare_modal(
                            host,
                            url,
                            &t,
                            palette,
                            Rc::new(move |_, cx| {
                                let _ = w_op.update(cx, |ws, _| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    let _ = os_services::open_url(&url_c);
                                });
                            }),
                            Rc::new(move |window, cx| {
                                let g = gid_c.clone();
                                let _ = w_ret.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                    let rx = run_on_core(&ws.core, |c| async move {
                                        c.retry_with_cookies(
                                            &g,
                                            risuko_core::cookie_ops::RetryWithCookiesPayload {
                                                cookie: None,
                                                user_agent: None,
                                            },
                                        )
                                        .await
                                    });
                                    ws.refresh_after(rx, window, cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_dis.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                    ActiveModal::ScriptApproval { command, args } => {
                        let cmd_c = command.clone();
                        let args_c = args.clone();
                        let cmd_d = command.clone();
                        let args_d = args.clone();
                        let w_ok = weak.clone();
                        let w_no = weak.clone();
                        render_script_approval(
                            command,
                            args,
                            &t,
                            palette,
                            Rc::new(move |_, cx| {
                                let _ = w_ok.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    let _ = ws.core.approve_completion_script(&cmd_c, &args_c);
                                    ws.close_modal(cx);
                                });
                            }),
                            Rc::new(move |_, cx| {
                                let _ = w_no.update(cx, |ws, cx| {
                                    if !ws.modal_open {
                                        return;
                                    }
                                    ws.core.decline_completion_script(&cmd_d, &args_d);
                                    ws.close_modal(cx);
                                });
                            }),
                        )
                        .into_any_element()
                    }
                };

                let w_backdrop = weak.clone();
                div()
                    .id("workspace-modal-backdrop")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(hsla(0.0, 0.0, 0.0, modal_shade))
                    .when(self.modal_open, |el| {
                        el.occlude()
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .on_click(move |_, window, cx| {
                                let _ = w_backdrop.update(cx, |ws, cx| {
                                    ws.dismiss_modal_outside(cx);
                                    if !ws.modal_open {
                                        ws.focus_handle.focus(window, cx);
                                    }
                                });
                            })
                    })
                    .test_support()
                    .child(
                        div()
                            .id("workspace-modal-card")
                            .relative()
                            .top(px((1. - p) * if self.modal_open { 4. } else { 2. }))
                            .opacity(p)
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(content)
                            .focus_trap("modal-input-focus", &self.modal_focus),
                    )
            })
        } else {
            None
        };

        let content_topbar = {
            #[allow(unused_mut)]
            let mut bar = h_flex()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(36.))
                .window_control_area(WindowControlArea::Drag)
                .items_center()
                .when(!rtl, |el| el.justify_end())
                .when(rtl, |el| el.justify_start());

            #[cfg(not(target_os = "macos"))]
            {
                let w_close = weak.clone();
                bar = bar.child(
                    h_flex()
                        .items_center()
                        .child(
                            h_flex()
                                .id("win-min")
                                .w(px(44.))
                                .h(px(36.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .opacity(0.4)
                                .hover(|s| s.opacity(1.0).bg(palette.surface_2))
                                .on_click(|_, window, _| window.minimize_window())
                                .child(Icon::new(IconName::Minus).size(px(14.))),
                        )
                        .child(
                            h_flex()
                                .id("win-max")
                                .w(px(44.))
                                .h(px(36.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .opacity(0.4)
                                .hover(|s| s.opacity(1.0).bg(palette.surface_2))
                                .on_click(|_, window, _| window.zoom_window())
                                .child(Icon::new(IconName::Maximize).size(px(13.))),
                        )
                        .child(
                            h_flex()
                                .id("win-close")
                                .w(px(44.))
                                .h(px(36.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .opacity(0.4)
                                .hover(|s| {
                                    s.opacity(1.0)
                                        .bg(palette.danger)
                                        .text_color(gpui_kit::white())
                                })
                                .on_click(move |_, window, cx| {
                                    let _ = w_close.update(cx, |ws, cx| {
                                        let run_mode = ws
                                            .core
                                            .get_config()
                                            .ok()
                                            .and_then(|c| c.get("run-mode").and_then(Value::as_i64))
                                            .unwrap_or(os_services::RUN_MODE_STANDARD);
                                        if run_mode != os_services::RUN_MODE_STANDARD {
                                            ws.handle_shell_command(
                                                ShellCommand::HideMain,
                                                window,
                                                cx,
                                            );
                                        } else if !ws.legal_accepted {
                                            ws.perform_quit(window, cx);
                                        } else {
                                            ws.handle_shell_command(
                                                ShellCommand::ConfirmQuit,
                                                window,
                                                cx,
                                            );
                                        }
                                    });
                                })
                                .child(Icon::new(IconName::X).size(px(14.))),
                        ),
                );
            }
            bar
        };

        let w_legal_ok = weak.clone();
        let w_legal_no = weak.clone();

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
                        v_flex().flex_1().min_h_0().w_full().pt(px(36.)).child(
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
                    .child(content_topbar)
                    .when_some(sheet_overlay, |el, ov| el.child(ov)),
            );

        div()
            .id("workspace-root")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &InputSelectAll, _, cx| {
                if !this.legal_accepted {
                    return;
                }
                if !this.modal_open && !this.detail_open && this.section == NavSection::Tasks {
                    this.select_page(false);
                    cx.notify();
                }
            }))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if !this.legal_accepted {
                    return;
                }
                if !super::input_is_composing(window, cx)
                    && this.toasts.update(cx, |host, cx| {
                        host.key(&ev.keystroke.key, ev.keystroke.modifiers.alt, window, cx)
                    })
                {
                    cx.stop_propagation();
                    return;
                }
                if ev.keystroke.key.eq_ignore_ascii_case("escape")
                    && !super::input_is_composing(window, cx)
                {
                    if this.modal_open {
                        this.dismiss_modal_outside(cx);
                        if !this.modal_open {
                            this.focus_handle.focus(window, cx);
                        }
                    } else if this.open_toolbar_menu.is_some() {
                        this.open_toolbar_menu = None;
                        cx.notify();
                    } else if this.detail_open {
                        this.detail_open = false;
                        cx.notify();
                    }
                } else if ev.keystroke.key.eq_ignore_ascii_case("enter")
                    && this.modal_open
                    && matches!(this.modal, Some(ActiveModal::ConfirmQuit))
                {
                    this.perform_quit(window, cx);
                }
            }))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.bg)
            .text_color(palette.text_1)
            .child(shell_row)
            .when_some(modal_overlay, |root, ov| root.child(ov))
            .when(!self.legal_accepted, |root| {
                root.child(render_legal_gate(
                    &t,
                    palette,
                    &self.legal_terms_focus,
                    &self.legal_privacy_focus,
                    Rc::new(move |_, cx| {
                        let _ = w_legal_ok.update(cx, |ws, cx| {
                            ws.legal_accepted = true;
                            spawn_on_core(&ws.core, |c| async move {
                                let _ = c
                                    .save_preference(json!({ "legal-accepted": true }), false)
                                    .await;
                            });
                            cx.notify();
                        });
                    }),
                    Rc::new(move |window, cx| {
                        let _ = w_legal_no.update(cx, |ws, cx| ws.perform_quit(window, cx));
                    }),
                ))
            })
            .child(self.toasts.clone())
            .test_support()
    }
}
