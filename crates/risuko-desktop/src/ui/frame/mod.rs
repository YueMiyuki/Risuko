mod notices;
#[cfg(target_os = "macos")]
mod rest;
mod sidebar;
#[cfg(not(target_os = "macos"))]
mod window_buttons;

pub use notices::script_summary;

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::theme::Theme;
use gpui_kit::{
    div, px, ActivityGuard, AnyView, App, AppContext as _, Axis, Context, DragMoveEvent, Entity,
    ExternalPaths, InteractiveElement as _, IntoElement, ParentElement as _, PlatformInput, Render,
    Styled as _, Subscription, Window,
};
use risuko_core::cloud_auth::LinkLoginOutcome;
use risuko_core::policies::CoreEvent;
use risuko_core::tasks::TaskFilter;
use risuko_core::utils::speed_limit::EngineMode;
use serde_json::json;

use super::dialogs::add_task::{self, Seed};
use super::dialogs::confirm::{Answer, Confirm};
use super::dialogs::{about, create_torrent, login, terms};
use super::kit::modal::{self, Modals};
use super::kit::motion::page_slot;
use super::kit::toast::{self, Kind, Toast, ToastStack};
use super::kit::{top_row_end, Btn, TextStyle as _};
use super::pages::health::HealthPage;
use super::pages::share::SharePage;
use super::pages::soulseek::SoulseekPage;
use super::pages::stats::StatsPage;
use super::settings::SettingsPage;
use super::shared::{core, core_events, i18n, prefs, run_on_core, speed_limit, tr, AskCore as _};
use super::spacing::{gap, inset, page_inset};
use super::tasks::{may_follow, SavedList, TasksPage};
use super::theme::{self, tabular_nums, Palette};
use crate::shell::{app_menu, single_instance, update, Command, ListAct, Place, TaskAct};
use sidebar::Sidebar;

pub use notices::reference_of;
pub use sidebar::place_of;

const RAIL_BELOW: f32 = 680.;

// What the frame asks of a page
pub trait Page: Render + Sized {
    fn shown(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn hidden(&mut self, _cx: &mut Context<Self>) {}
    fn search(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn select_all(&mut self, _cx: &mut Context<Self>) {}
}

#[derive(Clone, Copy)]
enum Ask {
    Shown,
    Hidden,
    Search,
    SelectAll,
}

type AskPage = Rc<dyn Fn(Ask, &mut Window, &mut App)>;

#[derive(Clone)]
struct OpenPage {
    view: AnyView,
    ask: AskPage,
}

impl OpenPage {
    fn new<P: Page>(page: Entity<P>) -> Self {
        Self {
            view: page.clone().into(),
            ask: Rc::new(move |ask, window, cx| {
                page.update(cx, |page, cx| match ask {
                    Ask::Shown => page.shown(window, cx),
                    Ask::Hidden => page.hidden(cx),
                    Ask::Search => page.search(window, cx),
                    Ask::SelectAll => page.select_all(cx),
                });
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SavedPlace {
    place: Place,
    list: SavedList,
}

impl Default for SavedPlace {
    fn default() -> Self {
        Self {
            place: Place::Tasks,
            list: SavedList::default(),
        }
    }
}

pub struct Workspace {
    place: Place,
    slot: usize,
    tasks: Entity<TasksPage>,
    pages: HashMap<Place, OpenPage>,
    modals: Entity<Modals>,
    toasts: Entity<ToastStack>,
    // Until the terms are accepted
    held: Option<Vec<Command>>,
    shutdown_in: Option<u32>,
    stays_awake: Option<ActivityGuard>,
    #[cfg(target_os = "macos")]
    rest: rest::Rest,
    _watched: [Subscription; 5],
}

impl Workspace {
    pub fn new(saved: SavedPlace, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::ui::shared::attach_to_window(&cx.entity(), window, cx);
        let modals = Modals::attach(window, cx);
        let toasts = ToastStack::attach(window, cx);
        let tasks = cx.new(|cx| TasksPage::new(saved.list, window, cx));
        let events = core_events(cx);
        let feed = tasks.read(cx).feed().clone();
        let watched = [
            cx.subscribe_in(&events, window, |workspace, _, event, window, cx| {
                workspace.told(event, window, cx);
            }),
            cx.observe(&feed, |_, _, cx| cx.notify()),
            // The messages move out of the way of a dialog
            cx.observe(&modals, |workspace, _, cx| {
                workspace.toasts.update(cx, |_, cx| cx.notify());
            }),
            cx.observe_window_activation(window, |workspace, window, cx| {
                workspace.stay_awake(window, cx);
            }),
            theme::follow_system(window, cx),
        ];
        let mut workspace = Self {
            place: Place::Tasks,
            slot: 0,
            tasks,
            pages: HashMap::new(),
            modals,
            toasts,
            held: (!prefs(cx).terms_accepted()).then(Vec::new),
            shutdown_in: None,
            stays_awake: None,
            #[cfg(target_os = "macos")]
            rest: rest::Rest::default(),
            _watched: watched,
        };
        if saved.place != Place::Tasks {
            workspace.go(saved.place, window, cx);
        }
        let is_accepted = workspace.held.is_none();
        window.defer(cx, move |window, cx| {
            if is_accepted {
                explain_clipboard(window, cx);
            } else {
                terms::open(window, cx);
            }
        });
        workspace
    }

    pub fn place(&self, cx: &App) -> SavedPlace {
        SavedPlace {
            place: self.place,
            list: self.tasks.read(cx).saved(cx),
        }
    }

    fn told(&mut self, event: &CoreEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let CoreEvent::StatUpdated(_) = event {
            self.stay_awake(window, cx);
        } else if let CoreEvent::ShutdownCountdown { seconds_left } = event {
            self.shutdown_in = *seconds_left;
            cx.notify();
        } else if let CoreEvent::PreferencesChanged = event {
            let is_accepted = prefs(cx).terms_accepted();
            if let Some(held) = self.held.take_if(|_| is_accepted) {
                explain_clipboard(window, cx);
                held.into_iter().for_each(|command| command.send(cx));
            }
        } else {
            let event = event.clone();
            window.defer(cx, move |window, cx| notices::show(&event, window, cx));
        }
    }

    // macOS slows down windows in the background, also visible ones
    fn stay_awake(&mut self, window: &Window, cx: &Context<Self>) {
        let is_live = matches!(self.place, Place::Health | Place::Soulseek);
        let is_working = is_live || self.tasks.read(cx).is_working(cx);
        let needed = is_working && !window.is_window_active() && may_follow(window, cx);
        if !needed {
            self.stays_awake = None;
        } else if self.stays_awake.is_none() {
            let reason = "Refreshing visible window in background";
            self.stays_awake = Some(cx.background_executor().prevent_app_nap(reason));
        }
    }

    pub fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(held) = &mut self.held {
            if command == Command::Quit {
                Command::QuitNow.send(cx);
            } else {
                held.push(command);
            }
            return;
        }
        match command {
            Command::Quit => self.ask_to_quit(window, cx),
            Command::Go(place) => self.go(place, window, cx),
            Command::FindSetting(text) => {
                self.go(Place::Settings, window, cx);
                if let Some(page) = self.open_page::<SettingsPage>(Place::Settings, window, cx) {
                    page.update(cx, |page, cx| page.find(&text, window, cx));
                }
            }
            Command::NewTask(link) => {
                let links = link.into_iter().collect();
                self.add(
                    Seed {
                        links,
                        ..Seed::default()
                    },
                    window,
                    cx,
                );
            }
            Command::PickFiles => {
                let picks_files = true;
                self.add(
                    Seed {
                        picks_files,
                        ..Seed::default()
                    },
                    window,
                    cx,
                );
            }
            Command::OpenFile(path) => {
                let files = vec![path.into()];
                self.add(
                    Seed {
                        files,
                        ..Seed::default()
                    },
                    window,
                    cx,
                );
            }
            Command::OpenLink(link) => self.open_link(link, window, cx),
            Command::CreateTorrent => window.defer(cx, create_torrent::open),
            Command::About => window.defer(cx, about::open),
            Command::CheckForUpdates => window.defer(cx, update::check),
            Command::OfferUpdate(offered) => {
                window.defer(cx, move |window, cx| update::offer(offered, window, cx));
            }
            Command::List(act) => self.run_list(act, window, cx),
            Command::PickTag(tag) => self.tasks.update(cx, |tasks, cx| tasks.pick_tag(tag, cx)),
            Command::Task(act, gid) => self.act(act, gid, window, cx),
            Command::ToggleSpeedLimit => cx.try_ask(
                window,
                |core| async move { core.toggle_engine_mode().await },
                |_, mode, _, cx| {
                    // Without a number there is nothing to limit yet
                    if mode == EngineMode::Limit && speed_limit(cx).is_none() {
                        let field = tr("preferences.transfer-speed-download", cx);
                        Command::FindSetting(field).send(cx);
                    }
                    cx.notify();
                },
            ),
            Command::ShowMain
            | Command::CloseMain
            | Command::Minimize
            | Command::Zoom
            | Command::Fullscreen
            | Command::HideApp
            | Command::HideOthers
            | Command::ShowOthers
            | Command::ToggleFlyout
            | Command::CloseFlyout
            | Command::AskAboutLink(_)
            | Command::ForgetLink
            | Command::QuitNow
            | Command::Restart
            | Command::Visit(_) => {}
        }
    }

    fn add(&self, seed: Seed, window: &Window, cx: &mut Context<Self>) {
        window.defer(cx, move |window, cx| add_task::open(seed, window, cx));
    }

    fn act(&self, act: TaskAct, gid: String, window: &Window, cx: &mut Context<Self>) {
        let tasks = self.tasks.clone();
        window.defer(cx, move |window, cx| {
            tasks.update(cx, |tasks, cx| tasks.act(act, &gid, window, cx));
        });
    }

    fn run_list(&mut self, act: ListAct, window: &mut Window, cx: &mut Context<Self>) {
        if modal::is_open(window, cx) && !matches!(act, ListAct::PauseAll | ListAct::ResumeAll) {
            return;
        }
        let page = self.pages.get(&self.place).cloned();
        match (act, page) {
            (ListAct::Search, Some(page)) if self.has_search() => {
                (page.ask)(Ask::Search, window, cx);
            }
            (ListAct::SelectAll, Some(page)) => (page.ask)(Ask::SelectAll, window, cx),
            (ListAct::Search, Some(_)) => {
                // Keys only reach a field that is drawn, so this page comes in at once
                self.slot += 1;
                self.go(Place::Tasks, window, cx);
                self.run_list(act, window, cx);
            }
            (ListAct::PauseAll | ListAct::ResumeAll | ListAct::ClearFinished, _) | (_, None) => {
                self.tasks
                    .update(cx, |tasks, cx| tasks.run_list(act, window, cx));
            }
            (_, Some(_)) => {}
        }
    }

    fn has_search(&self) -> bool {
        matches!(
            self.place,
            Place::Settings | Place::Soulseek | Place::Health
        )
    }

    pub fn show_filter(&mut self, filter: TaskFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Place::Tasks, window, cx);
        self.tasks
            .update(cx, |tasks, cx| tasks.show(filter, window, cx));
    }

    fn page(
        &mut self,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<OpenPage> {
        if place == Place::Tasks {
            return None;
        }
        let page = self.pages.entry(place).or_insert_with(|| match place {
            Place::Tasks | Place::Share => OpenPage::new(cx.new(|cx| SharePage::new(window, cx))),
            Place::Soulseek => OpenPage::new(cx.new(|cx| SoulseekPage::new(window, cx))),
            Place::Stats => OpenPage::new(cx.new(|cx| StatsPage::new(window, cx))),
            Place::Health => OpenPage::new(cx.new(|cx| HealthPage::new(window, cx))),
            Place::Settings => OpenPage::new(cx.new(|cx| SettingsPage::new(window, cx))),
        });
        Some(page.clone())
    }

    fn open_page<P: Page>(
        &mut self,
        place: Place,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<P>> {
        self.page(place, window, cx)?.view.downcast().ok()
    }

    pub fn go(&mut self, place: Place, window: &mut Window, cx: &mut Context<Self>) {
        if place == self.place {
            return;
        }
        if let Some(left) = self.pages.get(&self.place).cloned() {
            (left.ask)(Ask::Hidden, window, cx);
        }
        self.place = place;
        self.tasks.update(cx, |tasks, cx| {
            tasks.set_shown(place == Place::Tasks, window, cx);
        });
        if let Some(page) = self.page(place, window, cx) {
            (page.ask)(Ask::Shown, window, cx);
        }
        self.stay_awake(window, cx);
        cx.notify();
    }

    pub fn close_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.go(Place::Tasks, window, cx);
        self.pages.clear();
    }

    fn open_link(&mut self, link: String, window: &mut Window, cx: &mut Context<Self>) {
        let lower = link.to_ascii_lowercase();
        if lower.starts_with("risuko://auth") {
            finish_login(&link, window, cx);
        } else if lower.starts_with("risuko://share/") {
            self.go(Place::Share, window, cx);
            if let Some(page) = self.open_page::<SharePage>(Place::Share, window, cx) {
                page.update(cx, |page, cx| page.open_link(&link, window, cx));
            }
        } else if !(lower.starts_with("risuko://") || lower.starts_with("mo://")) {
            let links = vec![link];
            self.add(
                Seed {
                    links,
                    ..Seed::default()
                },
                window,
                cx,
            );
        }
    }

    fn ask_to_quit(&self, window: &Window, cx: &mut Context<Self>) {
        let active = self.tasks.read(cx).feed().read(cx).list().counts.active;
        window.defer(cx, move |window, cx| {
            let is_quit = |open: &Confirm| open.id() == "quit";
            if modal::raise_if(is_quit, window, cx).is_some() {
                return Command::QuitNow.send(cx);
            }
            let t = i18n(cx);
            let text = match active {
                0 => t.t("app.quit-confirm"),
                count => t.t_args("app.quit-confirm-active", &[("count", &count.to_string())]),
            };
            let shortcut = [("shortcut", app_menu::QUIT_KEYS)];
            let hint = t.t_args("app.quit-confirm-shortcut", &shortcut);
            Confirm::ask("quit", t.t("app.quit"), cx)
                .text(format!("{text}\n{hint}"))
                .yes(t.t("app.quit"))
                .then(window, cx, |answer, _, cx| {
                    if answer != Answer::No {
                        Command::QuitNow.send(cx);
                    }
                });
        });
    }

    // GPUI drops nothing while a key was the last input, so the pointer has to speak up
    fn drag_files(moved: &DragMoveEvent<ExternalPaths>, window: &mut Window, cx: &mut App) {
        if window.last_input_was_keyboard() {
            let moved = PlatformInput::MouseMove(moved.event.clone());
            window.defer(cx, |window, cx| {
                window.dispatch_event(moved, cx);
            });
        }
    }

    fn drop_files(&mut self, dropped: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.held.is_some() || create_torrent::is_open(window, cx) {
            return;
        }
        let files = dropped.paths().iter();
        let files: Vec<_> = files
            .filter(|path| single_instance::is_supported_task_file(path))
            .cloned()
            .collect();
        if files.is_empty() {
            toast::error(tr("task.new-task-file-required", cx), window, cx);
        } else {
            self.add(
                Seed {
                    files,
                    ..Seed::default()
                },
                window,
                cx,
            );
        }
    }

    fn sidebar(&self, window: &Window, cx: &mut Context<Self>) -> Sidebar {
        let tasks = self.tasks.read(cx);
        let list = tasks.feed().read(cx).list();
        let workspace = cx.weak_entity();
        Sidebar {
            place: self.place,
            filter: tasks.filter(cx),
            counts: list.counts,
            download_speed: list.download_speed,
            upload_speed: list.upload_speed,
            is_rail: prefs(cx).on("sidebar-collapsed")
                || window.viewport_size().width < px(RAIL_BELOW),
            on_filter: Rc::new(move |filter, window, cx| {
                let _ = workspace.update(cx, |workspace, cx| {
                    workspace.show_filter(filter, window, cx);
                });
            }),
        }
    }

    fn shutdown_notice(&self, window: &Window, cx: &App) -> Option<impl IntoElement> {
        let p = Palette::current(cx);
        let seconds = self.shutdown_in?.to_string();
        let title = "preferences.shutdown-countdown-title";
        let title = i18n(cx).t_args(title, &[("seconds", &seconds)]);
        let cancel = tr("preferences.shutdown-countdown-cancel", cx);
        Some(
            h_flex()
                .id("shutdown-notice")
                .flex_row_dir(cx)
                .flex_shrink_0()
                .justify_between()
                .gap(gap::GROUP)
                .ps(page_inset(window), cx)
                .pe(top_row_end(window, cx), cx)
                .py(inset::CONTROL)
                .bg(p.danger_soft)
                .child(div().min_w_0().truncate().body(&p).child(title))
                .child(
                    Btn::new("shutdown-cancel", cancel)
                        .on_click(|_, _, cx| core(cx).policies.cancel_shutdown()),
                ),
        )
    }
}

fn explain_clipboard(window: &Window, cx: &mut App) {
    let prefs = prefs(cx);
    if !prefs.on("clipboard-watch") || prefs.on("clipboard-watch-notice-seen") {
        return;
    }
    toast::info(tr("preferences.clipboard-watch-notice", cx), window, cx);
    run_on_core(&core(cx), |core| async move {
        let seen = json!({ "clipboard-watch-notice-seen": true });
        core.save_preference(seen, false).await
    });
}

fn finish_login(link: &str, window: &Window, cx: &mut Context<Workspace>) {
    let link = risuko_http::Url::parse(link).ok();
    let code = link.and_then(|link| {
        let code = link.query_pairs().find(|(key, _)| key == "code");
        code.map(|(_, code)| code.into_owned())
    });
    let code = code.unwrap_or_default();
    cx.ask(
        window,
        |core| async move { core.complete_github_login(&code).await },
        |_, outcome, window, cx| match outcome {
            LinkLoginOutcome::SignedIn => {
                toast::success(tr("sync.login-verify-success", cx), window, cx);
            }
            LinkLoginOutcome::Failed => {
                login::stop_waiting(window, cx);
                let server = core(cx).auth_snapshot().server_config;
                let is_outdated = server.is_some_and(|server| !server.login_handoff);
                let text = if is_outdated {
                    "sync.login-server-outdated"
                } else {
                    "sync.login-link-fail"
                };
                Toast::new(Kind::Error, tr(text, cx))
                    .lasting(10)
                    .show(window, cx);
            }
            LinkLoginOutcome::Ignored => {}
        },
    );
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync_window_rem_size(window, cx);
        #[cfg(target_os = "macos")]
        self.drawn(window, cx);
        let p = Palette::current(cx);
        let id = ("page", self.slot);
        let (place, slot) = page_slot(id, self.place, Axis::Vertical, window, cx);
        let page = match self.pages.get(&place) {
            Some(page) => page.view.clone(),
            None => self.tasks.clone().into(),
        };
        let main = div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .children(self.shutdown_notice(window, cx))
            .child(slot.flex_1().min_h_0().w_full().child(page));
        let frame = div()
            .id("workspace")
            .relative()
            .flex()
            .flex_row_dir(cx)
            .size_full()
            .font_family(Theme::global(cx).font_family.clone())
            .font_features(tabular_nums())
            .bg(p.bg)
            .text_color(p.text_1)
            .on_drag_move(Self::drag_files)
            .on_drop(cx.listener(Self::drop_files))
            .child(self.sidebar(window, cx))
            .child(main);
        #[cfg(not(target_os = "macos"))]
        let frame = frame.child(window_buttons::window_buttons(window, cx));
        frame.child(self.modals.clone()).child(self.toasts.clone())
    }
}
