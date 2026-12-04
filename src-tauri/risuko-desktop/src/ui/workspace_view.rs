use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, TestSupportExt as _, Window,
};
use risuko_core::runtime_policies::CoreEvent;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::{json, Value};

use crate::shell::{app_menu, os_services, tray, updater, windows, ShellBus, ShellCommand};

use super::dialogs::about::render_about_dialog;
use super::dialogs::add_task::{AddTaskTab, AddTaskView};
use super::dialogs::create_torrent::CreateTorrentView;
use super::dialogs::edit_task::EditTaskView;
use super::dialogs::legal_gate::render_legal_gate;
use super::dialogs::login::LoginDialogView;
use super::dialogs::modals::{
    render_cloudflare_modal, render_confirm_delete, render_confirm_quit, render_missed_schedules,
    render_script_approval, render_shutdown_banner,
};
use super::health_view::HealthView;
use super::preferences_view::PreferencesView;
use super::share_view::ShareView;
use super::sidebar::{render_sidebar, SidebarCallbacks, SidebarProps};
use super::stats_view::StatsView;
use super::task_detail::TaskDetailPanel;
use super::task_row::TaskRowCallbacks;
use super::tasks_view::{render_tasks_view, TasksViewCallbacks, TasksViewProps};
use super::theme::{apply_risuko_theme, RisukoPalette};
use super::{run_on_core, spawn_on_core, task_gid, task_primary_path, NavSection, TaskDensity};

enum ActiveModal {
    AddTask(Entity<AddTaskView>),
    CreateTorrent(Entity<CreateTorrentView>),
    EditTask(Entity<EditTaskView>),
    Login(Entity<LoginDialogView>),
    About {
        update_status: Option<String>,
    },
    ConfirmQuit,
    ConfirmDelete {
        gids: Vec<String>,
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

pub struct WorkspaceView {
    core: Arc<RisukoCore>,
    section: NavSection,
    sidebar_collapsed: bool,
    filter: TaskViewFilter,
    selected_tag: Option<String>,
    sort_by: TaskSortBy,
    sort_asc: bool,
    density: TaskDensity,
    tasks: Vec<Value>,
    counts: TaskCounts,
    tags: Vec<String>,
    selected_gids: BTreeSet<String>,
    expanded_gids: BTreeSet<String>,
    download_speed: u64,
    upload_speed: u64,
    engine_mode: EngineMode,
    show_speed_popover: bool,
    syncing: bool,
    legal_accepted: bool,
    shutdown_seconds: Option<u32>,
    search_input: Entity<InputState>,
    share_view: Entity<ShareView>,
    stats_view: Entity<StatsView>,
    health_view: Entity<HealthView>,
    preferences_view: Entity<PreferencesView>,
    detail_panel: Option<Entity<TaskDetailPanel>>,
    modal: Option<ActiveModal>,
    _subscriptions: Vec<Subscription>,
}

impl WorkspaceView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cfg = core.get_config().unwrap_or_else(|_| json!({}));
        apply_risuko_theme(&cfg, window.appearance(), cx);
        let legal_accepted = cfg
            .get("legal-disclaimer-accepted")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search tasks... (Cmd/Ctrl+F)"));
        let share_view = cx.new(|cx| ShareView::new(core.clone(), window, cx));
        let stats_view = cx.new(|cx| StatsView::new(core.clone(), window, cx));

        let weak_for_health = cx.weak_entity();
        let health_view = cx.new(|cx| {
            HealthView::new(core.clone(), window, cx, move |tab, cx| {
                let _ = weak_for_health.update(cx, |ws, cx| {
                    ws.section = NavSection::Preferences;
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
                move |_window, cx| {
                    let _ = weak_for_pref.update(cx, |ws, cx| {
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
                    this.refresh_tasks(window, cx);
                }
            },
        ));

        let mut ws = Self {
            core,
            section: NavSection::Tasks,
            sidebar_collapsed: false,
            filter: TaskViewFilter::All,
            selected_tag: None,
            sort_by: TaskSortBy::Default,
            sort_asc: false,
            density: TaskDensity::Card,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            tags: Vec::new(),
            selected_gids: BTreeSet::new(),
            expanded_gids: BTreeSet::new(),
            download_speed: 0,
            upload_speed: 0,
            engine_mode: EngineMode::Max,
            show_speed_popover: false,
            syncing: false,
            legal_accepted,
            shutdown_seconds: None,
            search_input,
            share_view,
            stats_view,
            health_view,
            preferences_view,
            detail_panel: None,
            modal: None,
            _subscriptions: subs,
        };
        ws.start_event_loops(window, cx);
        ws.refresh_tasks(window, cx);
        ws
    }

    fn start_event_loops(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut core_rx = self.core.subscribe();
        let (ev_tx, ev_rx) = async_channel::unbounded::<CoreEvent>();
        self.core.runtime_handle().spawn(async move {
            while let Ok(ev) = core_rx.recv().await {
                if ev_tx.send(ev).await.is_err() {
                    break;
                }
            }
        });

        cx.spawn_in(window, async move |this, cx| {
            while let Ok(ev) = ev_rx.recv().await {
                let alive = this
                    .update_in(cx, |ws, window, cx| {
                        ws.handle_core_event(ev, window, cx);
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        })
        .detach();

        if let Some(bus_rx) = cx.try_global::<ShellBus>().map(|b| b.rx.clone()) {
            cx.spawn_in(window, async move |this, cx| {
                while let Ok(cmd) = bus_rx.recv().await {
                    let alive = this
                        .update_in(cx, |ws, window, cx| {
                            ws.handle_shell_command(cmd, window, cx);
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }

        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let alive = this
                .update_in(cx, |ws, window, cx| {
                    if ws.counts.active > 0 || ws.counts.waiting > 0 {
                        ws.refresh_tasks(window, cx);
                    }
                })
                .is_ok();
            if !alive {
                break;
            }
        })
        .detach();
    }

    fn handle_core_event(&mut self, ev: CoreEvent, window: &mut Window, cx: &mut Context<Self>) {
        match ev {
            CoreEvent::TaskListChanged => self.refresh_tasks(window, cx),
            CoreEvent::GlobalStatUpdated {
                download_speed,
                upload_speed,
                ..
            } => {
                self.download_speed = download_speed;
                self.upload_speed = upload_speed;
                let show_speed = self
                    .core
                    .get_config()
                    .ok()
                    .and_then(|c| c.get("tray-speedometer").and_then(Value::as_bool))
                    .unwrap_or(false);
                let t = self.core.i18n();
                tray::update_tray_speed(cx, download_speed, upload_speed, show_speed, &t);
                cx.notify();
            }
            CoreEvent::DownloadComplete { name, .. } => {
                self.refresh_tasks(window, cx);
                let notify = self
                    .core
                    .get_config()
                    .ok()
                    .and_then(|c| c.get("task-notification").and_then(Value::as_bool))
                    .unwrap_or(true);
                if notify {
                    spawn_on_core(&self.core, |_| async move {
                        os_services::send_os_notification("Download Complete".into(), name).await;
                    });
                }
            }
            CoreEvent::DownloadActivityChanged { downloading } => {
                os_services::set_sleep_inhibit(downloading);
            }
            CoreEvent::ShareUpdated => {
                self.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
            }
            CoreEvent::MissedSchedules { gids } if !gids.is_empty() => {
                self.modal = Some(ActiveModal::MissedSchedules { gids });
                cx.notify();
            }
            CoreEvent::CloudflareChallenge { gid, host, url, .. } => {
                self.modal = Some(ActiveModal::Cloudflare { gid, host, url });
                cx.notify();
            }
            CoreEvent::ScriptApprovalRequired { command, args, .. } => {
                self.modal = Some(ActiveModal::ScriptApproval { command, args });
                cx.notify();
            }
            CoreEvent::ShutdownCountdown { seconds_left } => {
                self.shutdown_seconds = seconds_left;
                cx.notify();
            }
            CoreEvent::ShutdownTriggered => {
                spawn_on_core(&self.core, |core| async move {
                    let _ = core.stop_engine().await;
                    let _ = os_services::shutdown_system().await;
                });
            }
            _ => {}
        }
    }

    fn handle_shell_command(
        &mut self,
        cmd: ShellCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match cmd {
            ShellCommand::ShowMain => window.activate_window(),
            ShellCommand::HideMain => {
                let run_mode = self
                    .core
                    .get_config()
                    .ok()
                    .and_then(|c| c.get("run-mode").and_then(Value::as_i64))
                    .unwrap_or(1);
                os_services::set_macos_activation_policy(run_mode, false);
            }
            ShellCommand::ToggleFlyout => windows::toggle_flyout(self.core.clone(), cx),
            ShellCommand::HideFlyout => windows::close_flyout(cx),
            ShellCommand::ShowClipPrompt(uri) => {
                windows::show_clip_prompt(self.core.clone(), uri, cx);
            }
            ShellCommand::HideClipPrompt => windows::close_clip_prompt(cx),
            ShellCommand::ClipPromptAccept(uri) => {
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, Some(uri), window, cx);
            }
            ShellCommand::OpenNewTask(uri) => {
                window.activate_window();
                self.open_add_task(AddTaskTab::Links, uri, window, cx);
            }
            ShellCommand::OpenNewBtTask => {
                window.activate_window();
                self.open_add_task(AddTaskTab::Files, None, window, cx);
            }
            ShellCommand::OpenFileDialog => {
                window.activate_window();
                self.open_add_task(AddTaskTab::Files, None, window, cx);
            }
            ShellCommand::OpenLocalFile(path) => {
                window.activate_window();
                self.open_add_task(AddTaskTab::Files, None, window, cx);
                if let Some(ActiveModal::AddTask(ent)) = &self.modal {
                    ent.update(cx, |v, cx| v.set_local_files(vec![path], cx));
                }
            }
            ShellCommand::OpenDeepLink(url) => {
                window.activate_window();
                self.handle_deep_link(&url, window, cx);
            }
            ShellCommand::NavigateTasks => {
                self.section = NavSection::Tasks;
                cx.notify();
            }
            ShellCommand::NavigatePreferences => {
                self.section = NavSection::Preferences;
                cx.notify();
            }
            ShellCommand::NavigateShare => {
                self.section = NavSection::Share;
                cx.notify();
            }
            ShellCommand::NavigateStats => {
                self.section = NavSection::Stats;
                self.stats_view.update(cx, |v, cx| v.reload(window, cx));
                cx.notify();
            }
            ShellCommand::NavigateHealth => {
                self.section = NavSection::Health;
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
                self.modal = Some(ActiveModal::About {
                    update_status: Some("Checking for updates...".to_string()),
                });
                cx.notify();
                self.run_update_check(window, cx);
            }
            ShellCommand::ShowAbout => {
                self.modal = Some(ActiveModal::About {
                    update_status: None,
                });
                cx.notify();
            }
            ShellCommand::ConfirmQuit => {
                let confirm = self
                    .core
                    .get_config()
                    .ok()
                    .and_then(|c| c.get("confirm-exit").and_then(Value::as_bool))
                    .unwrap_or(false);
                if confirm {
                    self.modal = Some(ActiveModal::ConfirmQuit);
                    cx.notify();
                } else {
                    self.perform_quit(window, cx);
                }
            }
            ShellCommand::QuitNow => self.perform_quit(window, cx),
            ShellCommand::ReloadUi => self.refresh_tasks(window, cx),
            ShellCommand::FocusSearch => {
                self.section = NavSection::Tasks;
                self.search_input.focus_handle(cx).focus(window, cx);
                cx.notify();
            }
            ShellCommand::SelectAllTasks => {
                self.selected_gids = self.tasks.iter().map(|t| task_gid(t).to_string()).collect();
                cx.notify();
            }
            ShellCommand::DeleteSelectedTasks => {
                if !self.selected_gids.is_empty() {
                    let gids: Vec<String> = self.selected_gids.iter().cloned().collect();
                    self.modal = Some(ActiveModal::ConfirmDelete {
                        gids,
                        delete_files: false,
                    });
                    cx.notify();
                }
            }
        }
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
                        let _ = rx.await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }
            return;
        }
        if lower.starts_with("risuko://share/") {
            self.section = NavSection::Share;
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

    fn run_update_check(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let proxy = self.core.get_config().ok().and_then(|c| {
            c.get("all-proxy")
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        let rx = run_on_core(&self.core, |_| async move {
            updater::check_for_updates(proxy).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |ws, cx| {
                let status = match res {
                    Ok(Ok(Some(info))) => format!("Update available: v{}", info.version),
                    Ok(Ok(None)) => "Risuko is up to date".to_string(),
                    Ok(Err(e)) => format!("Update check failed: {e}"),
                    Err(_) => "Update check cancelled".to_string(),
                };
                ws.modal = Some(ActiveModal::About {
                    update_status: Some(status),
                });
                cx.notify();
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
                let _ = this.update(cx, |ws, cx| {
                    ws.tasks = snap.tasks;
                    ws.counts = snap.counts;
                    ws.tags = snap.tags;
                    ws.download_speed = snap.download_speed;
                    ws.upload_speed = snap.upload_speed;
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
        let view = cx.new(|cx| {
            AddTaskView::new(
                self.core.clone(),
                tab,
                initial_uri,
                window,
                cx,
                move |window, cx| {
                    let _ = weak1.update(cx, |ws, cx| {
                        ws.modal = None;
                        ws.refresh_tasks(window, cx);
                        cx.notify();
                    });
                },
                move |_window, cx| {
                    let _ = weak2.update(cx, |ws, cx| {
                        ws.modal = None;
                        cx.notify();
                    });
                },
            )
        });
        self.modal = Some(ActiveModal::AddTask(view));
        cx.notify();
    }

    fn open_create_torrent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            CreateTorrentView::new(self.core.clone(), window, cx, move |_window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.modal = None;
                    cx.notify();
                });
            })
        });
        self.modal = Some(ActiveModal::CreateTorrent(view));
        cx.notify();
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
                        ws.modal = None;
                        ws.refresh_tasks(window, cx);
                        cx.notify();
                    });
                },
                move |_window, cx| {
                    let _ = weak2.update(cx, |ws, cx| {
                        ws.modal = None;
                        cx.notify();
                    });
                },
            )
        });
        self.modal = Some(ActiveModal::EditTask(view));
        cx.notify();
    }

    fn open_login(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let view = cx.new(|cx| {
            LoginDialogView::new(self.core.clone(), window, cx, move |_window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.modal = None;
                    cx.notify();
                });
            })
        });
        self.modal = Some(ActiveModal::Login(view));
        cx.notify();
    }

    fn open_detail(&mut self, gid: String, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let panel = cx.new(|cx| {
            TaskDetailPanel::new(self.core.clone(), gid, window, cx, move |_window, cx| {
                let _ = weak.update(cx, |ws, cx| {
                    ws.detail_panel = None;
                    cx.notify();
                });
            })
        });
        self.detail_panel = Some(panel);
        cx.notify();
    }
}

impl Render for WorkspaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let auth = self.core.auth_snapshot();
        let user_email = auth.user.and_then(|u| u.email.or(u.github_username));

        let sidebar_props = SidebarProps {
            collapsed: self.sidebar_collapsed,
            section: self.section,
            filter: self.filter,
            selected_tag: self.selected_tag.clone(),
            tags: self.tags.clone(),
            counts: self.counts.clone(),
            download_speed: self.download_speed,
            upload_speed: self.upload_speed,
            engine_mode: self.engine_mode,
            user_email,
            syncing: self.syncing,
            show_speed_popover: self.show_speed_popover,
        };

        let weak = cx.weak_entity();
        let w_collapse = weak.clone();
        let w_add = weak.clone();
        let w_flt = weak.clone();
        let w_tag = weak.clone();
        let w_sec = weak.clone();
        let w_spd = weak.clone();
        let w_mode = weak.clone();
        let w_login = weak.clone();
        let w_sync = weak.clone();

        let sidebar = render_sidebar(
            &sidebar_props,
            &t,
            palette,
            SidebarCallbacks {
                on_toggle_collapse: Box::new(move |_, cx| {
                    let _ = w_collapse.update(cx, |ws, cx| {
                        ws.sidebar_collapsed = !ws.sidebar_collapsed;
                        cx.notify();
                    });
                }),
                on_add_task: Box::new(move |window, cx| {
                    let _ = w_add.update(cx, |ws, cx| {
                        ws.open_add_task(AddTaskTab::Links, None, window, cx);
                    });
                }),
                on_select_filter: Box::new(move |flt, window, cx| {
                    let _ = w_flt.update(cx, |ws, cx| {
                        ws.section = NavSection::Tasks;
                        ws.filter = flt;
                        ws.selected_tag = None;
                        ws.refresh_tasks(window, cx);
                        cx.notify();
                    });
                }),
                on_select_tag: Box::new(move |tag, window, cx| {
                    let _ = w_tag.update(cx, |ws, cx| {
                        ws.section = NavSection::Tasks;
                        ws.selected_tag = tag;
                        ws.refresh_tasks(window, cx);
                        cx.notify();
                    });
                }),
                on_select_section: Box::new(move |sec, window, cx| {
                    let _ = w_sec.update(cx, |ws, cx| {
                        ws.section = sec;
                        if sec == NavSection::Stats {
                            ws.stats_view.update(cx, |v, cx| v.reload(window, cx));
                        } else if sec == NavSection::Share {
                            ws.share_view.update(cx, |v, cx| v.refresh_transfers(cx));
                        }
                        cx.notify();
                    });
                }),
                on_toggle_speed_popover: Box::new(move |_, cx| {
                    let _ = w_spd.update(cx, |ws, cx| {
                        ws.show_speed_popover = !ws.show_speed_popover;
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
                on_open_login: Box::new(move |window, cx| {
                    let _ = w_login.update(cx, |ws, cx| ws.open_login(window, cx));
                }),
                on_sync_now: Box::new(move |window, cx| {
                    let _ = w_sync.update(cx, |ws, cx| {
                        ws.syncing = true;
                        cx.notify();
                        let rx =
                            run_on_core(&ws.core, |core| async move { core.sync_now(false).await });
                        cx.spawn_in(window, async move |this, cx| {
                            let _ = rx.await;
                            let _ = this.update(cx, |ws, cx| {
                                ws.syncing = false;
                                cx.notify();
                            });
                        })
                        .detach();
                    });
                }),
            },
        );

        let main_pane = match self.section {
            NavSection::Tasks => {
                let w1 = weak.clone();
                let w2 = weak.clone();
                let w3 = weak.clone();
                let w4 = weak.clone();
                let w5 = weak.clone();
                let w6 = weak.clone();
                let w7 = weak.clone();
                let w8 = weak.clone();
                let w9 = weak.clone();
                let w10 = weak.clone();
                let w11 = weak.clone();
                let w12 = weak.clone();
                let w13 = weak.clone();
                let w14 = weak.clone();
                let w15 = weak.clone();
                let w16 = weak.clone();
                let w17 = weak.clone();
                let w18 = weak.clone();
                let w19 = weak.clone();
                let w20 = weak.clone();
                let w21 = weak.clone();
                let w22 = weak.clone();

                let row_cb = TaskRowCallbacks {
                    on_select: Rc::new(move |gid, multi, _, cx| {
                        let _ = w1.update(cx, |ws, cx| {
                            if multi {
                                if !ws.selected_gids.insert(gid.clone()) {
                                    ws.selected_gids.remove(&gid);
                                }
                            } else {
                                ws.selected_gids.clear();
                                ws.selected_gids.insert(gid);
                            }
                            cx.notify();
                        });
                    }),
                    on_open_detail: Rc::new(move |gid, window, cx| {
                        let _ = w2.update(cx, |ws, cx| ws.open_detail(gid, window, cx));
                    }),
                    on_toggle_pause: Rc::new(move |gid, status, window, cx| {
                        let _ = w3.update(cx, |ws, cx| {
                            let rx = run_on_core(&ws.core, |c| async move {
                                if status == "active" || status == "waiting" {
                                    c.pause_task(&gid).await
                                } else {
                                    c.unpause_task(&gid).await
                                }
                            });
                            ws.refresh_after(rx, window, cx);
                        });
                    }),
                    on_delete: Rc::new(move |gid, shift_delete_files, window, cx| {
                        let _ = w4.update(cx, |ws, cx| {
                            if shift_delete_files {
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.remove_task(&gid, true).await
                                });
                                ws.refresh_after(rx, window, cx);
                            } else {
                                ws.modal = Some(ActiveModal::ConfirmDelete {
                                    gids: vec![gid],
                                    delete_files: false,
                                });
                                cx.notify();
                            }
                        });
                    }),
                    on_restart: Rc::new(move |gid, window, cx| {
                        let _ = w5.update(cx, |ws, cx| {
                            let rx =
                                run_on_core(
                                    &ws.core,
                                    |c| async move { c.restart_task(&gid).await },
                                );
                            ws.refresh_after(rx, window, cx);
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
                    on_edit: Rc::new(move |gid, window, cx| {
                        let _ = w8.update(cx, |ws, cx| ws.open_edit_task(gid, window, cx));
                    }),
                    on_toggle_expand: Rc::new(move |gid, _, cx| {
                        let _ = w9.update(cx, |ws, cx| {
                            if !ws.expanded_gids.insert(gid.clone()) {
                                ws.expanded_gids.remove(&gid);
                            }
                            cx.notify();
                        });
                    }),
                    on_move_up: Rc::new(move |gid, window, cx| {
                        let _ = w10.update(cx, |ws, cx| {
                            if let Some(idx) = ws.tasks.iter().position(|t| task_gid(t) == gid) {
                                if idx > 0 {
                                    let target = task_gid(&ws.tasks[idx - 1]).to_string();
                                    let rx = run_on_core(&ws.core, |c| async move {
                                        c.reorder_tasks(vec![gid], target, false).await
                                    });
                                    ws.refresh_after(rx, window, cx);
                                }
                            }
                        });
                    }),
                    on_move_down: Rc::new(move |gid, window, cx| {
                        let _ = w11.update(cx, |ws, cx| {
                            if let Some(idx) = ws.tasks.iter().position(|t| task_gid(t) == gid) {
                                if idx + 1 < ws.tasks.len() {
                                    let target = task_gid(&ws.tasks[idx + 1]).to_string();
                                    let rx = run_on_core(&ws.core, |c| async move {
                                        c.reorder_tasks(vec![gid], target, true).await
                                    });
                                    ws.refresh_after(rx, window, cx);
                                }
                            }
                        });
                    }),
                };

                render_tasks_view(
                    &TasksViewProps {
                        tasks: &self.tasks,
                        selected: &self.selected_gids,
                        expanded: &self.expanded_gids,
                        sort_by: self.sort_by,
                        sort_asc: self.sort_asc,
                        density: self.density,
                        search_input: &self.search_input,
                    },
                    &t,
                    palette,
                    TasksViewCallbacks {
                        row: row_cb,
                        on_change_sort: Rc::new(move |sb, window, cx| {
                            let _ = w12.update(cx, |ws, cx| {
                                if ws.sort_by == sb {
                                    ws.sort_asc = !ws.sort_asc;
                                } else {
                                    ws.sort_by = sb;
                                    ws.sort_asc = false;
                                }
                                ws.refresh_tasks(window, cx);
                            });
                        }),
                        on_toggle_density: Rc::new(move |_, cx| {
                            let _ = w13.update(cx, |ws, cx| {
                                ws.density = match ws.density {
                                    TaskDensity::Compact => TaskDensity::Card,
                                    TaskDensity::Card => TaskDensity::Compact,
                                };
                                cx.notify();
                            });
                        }),
                        on_resume_all: Rc::new(move |window, cx| {
                            let _ = w14.update(cx, |ws, cx| {
                                let rx =
                                    run_on_core(&ws.core, |c| async move { c.unpause_all().await });
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        on_pause_all: Rc::new(move |window, cx| {
                            let _ = w15.update(cx, |ws, cx| {
                                let rx =
                                    run_on_core(&ws.core, |c| async move { c.pause_all().await });
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        on_purge_completed: Rc::new(move |window, cx| {
                            let _ = w16.update(cx, |ws, cx| {
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.purge_download_result().await
                                });
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        on_select_all: Rc::new(move |_, cx| {
                            let _ = w17.update(cx, |ws, cx| {
                                ws.selected_gids =
                                    ws.tasks.iter().map(|t| task_gid(t).to_string()).collect();
                                cx.notify();
                            });
                        }),
                        on_batch_resume: Rc::new(move |window, cx| {
                            let _ = w18.update(cx, |ws, cx| {
                                let gids: Vec<String> = ws.selected_gids.iter().cloned().collect();
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.batch_resume(&gids).await
                                });
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        on_batch_pause: Rc::new(move |window, cx| {
                            let _ = w19.update(cx, |ws, cx| {
                                let gids: Vec<String> = ws.selected_gids.iter().cloned().collect();
                                let rx =
                                    run_on_core(
                                        &ws.core,
                                        |c| async move { c.batch_pause(&gids).await },
                                    );
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        on_batch_delete: Rc::new(move |delete_files, _, cx| {
                            let _ = w20.update(cx, |ws, cx| {
                                let gids: Vec<String> = ws.selected_gids.iter().cloned().collect();
                                ws.modal = Some(ActiveModal::ConfirmDelete { gids, delete_files });
                                cx.notify();
                            });
                        }),
                        on_add_task: Rc::new(move |window, cx| {
                            let _ = w21.update(cx, |ws, cx| {
                                ws.open_add_task(AddTaskTab::Links, None, window, cx);
                            });
                        }),
                        on_create_torrent: Rc::new(move |window, cx| {
                            let _ = w22.update(cx, |ws, cx| ws.open_create_torrent(window, cx));
                        }),
                    },
                )
                .into_any_element()
            }
            NavSection::Share => self.share_view.clone().into_any_element(),
            NavSection::Stats => self.stats_view.clone().into_any_element(),
            NavSection::Health => self.health_view.clone().into_any_element(),
            NavSection::Preferences => self.preferences_view.clone().into_any_element(),
        };

        let modal_overlay = self.modal.as_ref().map(|m| {
            let content = match m {
                ActiveModal::AddTask(v) => v.clone().into_any_element(),
                ActiveModal::CreateTorrent(v) => v.clone().into_any_element(),
                ActiveModal::EditTask(v) => v.clone().into_any_element(),
                ActiveModal::Login(v) => v.clone().into_any_element(),
                ActiveModal::About { update_status } => {
                    let w_upd = weak.clone();
                    let w_cls = weak.clone();
                    render_about_dialog(
                        palette,
                        update_status.clone(),
                        Rc::new(move |window, cx| {
                            let _ = w_upd.update(cx, |ws, cx| ws.run_update_check(window, cx));
                        }),
                        Rc::new(move |_, cx| {
                            let _ = w_cls.update(cx, |ws, cx| {
                                ws.modal = None;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
                }
                ActiveModal::ConfirmQuit => {
                    let w_q = weak.clone();
                    let w_c = weak.clone();
                    render_confirm_quit(
                        palette,
                        Rc::new(move |window, cx| {
                            let _ = w_q.update(cx, |ws, cx| ws.perform_quit(window, cx));
                        }),
                        Rc::new(move |_, cx| {
                            let _ = w_c.update(cx, |ws, cx| {
                                ws.modal = None;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
                }
                ActiveModal::ConfirmDelete { gids, delete_files } => {
                    let count = gids.len();
                    let df = *delete_files;
                    let gids_c = gids.clone();
                    let w_tog = weak.clone();
                    let w_ok = weak.clone();
                    let w_can = weak.clone();
                    render_confirm_delete(
                        count,
                        df,
                        palette,
                        Rc::new(move |val, _, cx| {
                            let _ = w_tog.update(cx, |ws, cx| {
                                if let Some(ActiveModal::ConfirmDelete { delete_files, .. }) =
                                    &mut ws.modal
                                {
                                    *delete_files = val;
                                    cx.notify();
                                }
                            });
                        }),
                        Rc::new(move |window, cx| {
                            let gids_now = gids_c.clone();
                            let _ = w_ok.update(cx, |ws, cx| {
                                let del_f = matches!(
                                    ws.modal,
                                    Some(ActiveModal::ConfirmDelete {
                                        delete_files: true,
                                        ..
                                    })
                                );
                                ws.modal = None;
                                ws.selected_gids.clear();
                                let rx = run_on_core(&ws.core, |c| async move {
                                    c.batch_remove(&gids_now, del_f).await
                                });
                                ws.refresh_after(rx, window, cx);
                            });
                        }),
                        Rc::new(move |_, cx| {
                            let _ = w_can.update(cx, |ws, cx| {
                                ws.modal = None;
                                cx.notify();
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
                        palette,
                        Rc::new(move |window, cx| {
                            let list = gids_c.clone();
                            let _ = w_st.update(cx, |ws, cx| {
                                ws.modal = None;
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
                                ws.modal = None;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
                }
                ActiveModal::Cloudflare { gid, host, url } => {
                    let gid_c = gid.clone();
                    let url_c = url.clone();
                    let w_ret = weak.clone();
                    let w_dis = weak.clone();
                    render_cloudflare_modal(
                        host,
                        url,
                        palette,
                        Rc::new(move |_, _| {
                            let _ = os_services::open_url(&url_c);
                        }),
                        Rc::new(move |window, cx| {
                            let g = gid_c.clone();
                            let _ = w_ret.update(cx, |ws, cx| {
                                ws.modal = None;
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
                                ws.modal = None;
                                cx.notify();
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
                        palette,
                        Rc::new(move |_, cx| {
                            let _ = w_ok.update(cx, |ws, cx| {
                                let _ = ws.core.approve_completion_script(&cmd_c, &args_c);
                                ws.modal = None;
                                cx.notify();
                            });
                        }),
                        Rc::new(move |_, cx| {
                            let _ = w_no.update(cx, |ws, cx| {
                                ws.core.decline_completion_script(&cmd_d, &args_d);
                                ws.modal = None;
                                cx.notify();
                            });
                        }),
                    )
                    .into_any_element()
                }
            };

            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.45))
                .child(content)
        });

        let w_legal_ok = weak.clone();
        let w_legal_no = weak.clone();
        let w_sd = weak.clone();

        div()
            .id("workspace-root")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.bg)
            .text_color(palette.text_1)
            .when_some(self.shutdown_seconds, |col, secs| {
                let w_sd = w_sd.clone();
                col.child(render_shutdown_banner(
                    secs,
                    palette,
                    Rc::new(move |cx| {
                        let _ = w_sd.update(cx, |ws, cx| {
                            ws.core.policies.cancel_shutdown_countdown();
                            ws.shutdown_seconds = None;
                            cx.notify();
                        });
                    }),
                ))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .child(sidebar)
                    .child(v_flex().flex_1().min_w_0().h_full().child(main_pane))
                    .when_some(self.detail_panel.clone(), |row, detail| row.child(detail)),
            )
            .when_some(modal_overlay, |root, ov| root.child(ov))
            .when(!self.legal_accepted, |root| {
                root.child(render_legal_gate(
                    &t,
                    palette,
                    Rc::new(move |_, cx| {
                        let _ = w_legal_ok.update(cx, |ws, cx| {
                            ws.legal_accepted = true;
                            spawn_on_core(&ws.core, |c| async move {
                                let _ = c
                                    .save_preference(
                                        json!({ "legal-disclaimer-accepted": true }),
                                        false,
                                    )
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
            .test_support()
    }
}
