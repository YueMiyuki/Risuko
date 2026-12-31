use gpui_kit::{Action, App};

use super::updater::UpdateInfo;
use super::{app, os_services, popup, windows};
use crate::ui::shared::{core, run_on_core};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Hash)]
pub enum Place {
    Tasks,
    Share,
    Soulseek,
    Stats,
    Health,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAct {
    Toggle,
    Open,
    Details,
    Edit,
    Schedule,
    Restart,
    RestartWithOptions,
    CheckFiles,
    ShowInFolder,
    CopyLink,
    Delete,
    DeleteWithFiles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListAct {
    Refresh,
    Search,
    SelectAll,
    Pause,
    Resume,
    Delete,
    DeleteWithFiles,
    PauseAll,
    ResumeAll,
    ClearFinished,
    SortBy(risuko_core::tasks::TaskSort),
    TurnOrder(bool),
    SetPageSize(usize),
}

#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = risuko, no_json)]
pub enum Command {
    ShowMain,
    CloseMain,
    Minimize,
    Zoom,
    Fullscreen,
    HideApp,
    HideOthers,
    ShowOthers,
    ToggleFlyout,
    CloseFlyout,
    AskAboutLink(String),
    ForgetLink,
    Quit,
    QuitNow,
    Restart,
    Visit(&'static str),
    Go(Place),
    FindSetting(String),
    NewTask(Option<String>),
    PickFiles,
    CreateTorrent,
    OpenFile(String),
    OpenLink(String),
    About,
    CheckForUpdates,
    OfferUpdate(UpdateInfo),
    List(ListAct),
    PickTag(Option<String>),
    Task(TaskAct, String),
    ToggleSpeedLimit,
}

impl Command {
    pub fn send(self, cx: &mut App) {
        cx.defer(|cx| self.run(cx));
    }

    pub(super) fn run(self, cx: &mut App) {
        match self {
            Self::ShowMain => windows::open_main(cx),
            Self::CloseMain => windows::close_main(cx),
            Self::Minimize => windows::on_main(cx, |window, _| window.minimize_window()),
            Self::Zoom => windows::on_main(cx, |window, _| window.zoom_window()),
            Self::Fullscreen => windows::on_main(cx, |window, _| window.toggle_fullscreen()),
            Self::HideApp => cx.hide(),
            Self::HideOthers => cx.hide_other_apps(),
            Self::ShowOthers => cx.unhide_other_apps(),
            Self::ToggleFlyout => popup::toggle_flyout(cx),
            Self::CloseFlyout => popup::close_flyout(cx),
            Self::AskAboutLink(link) => popup::ask_about_link(link, cx),
            Self::ForgetLink => popup::forget_link(cx),
            Self::QuitNow => app::quit(cx),
            Self::Restart => app::restart(cx),
            Self::Visit(site) => os_services::open_url_detached(site),
            Self::List(act @ (ListAct::PauseAll | ListAct::ResumeAll))
                if !windows::is_main_open(cx) =>
            {
                run_on_core(&core(cx), move |core| async move {
                    if act == ListAct::PauseAll {
                        core.pause_all().await
                    } else {
                        core.resume_all().await
                    }
                });
            }
            Self::OfferUpdate(update) if !windows::is_main_open(cx) => {
                windows::keep_update(update, cx);
            }
            Self::Quit
            | Self::Go(_)
            | Self::FindSetting(_)
            | Self::NewTask(_)
            | Self::PickFiles
            | Self::CreateTorrent
            | Self::OpenFile(_)
            | Self::OpenLink(_)
            | Self::About
            | Self::CheckForUpdates => {
                windows::open_main(cx);
                windows::on_workspace(cx, |view, window, cx| view.run(self, window, cx));
            }
            Self::OfferUpdate(_)
            | Self::List(_)
            | Self::PickTag(_)
            | Self::Task(..)
            | Self::ToggleSpeedLimit => {
                windows::on_workspace(cx, |view, window, cx| view.run(self, window, cx));
            }
        }
    }
}

// Commands from threads that have no access to the app
#[derive(Clone)]
pub struct Outside(async_channel::Sender<Command>);

impl Outside {
    pub fn new() -> (Self, async_channel::Receiver<Command>) {
        let (tx, rx) = async_channel::unbounded();
        (Self(tx), rx)
    }

    pub fn send(&self, command: Command) {
        let _ = self.0.try_send(command);
    }
}

pub fn install(commands: async_channel::Receiver<Command>, cx: &mut App) {
    cx.on_action(|command: &Command, cx| command.clone().send(cx));
    cx.spawn(async move |cx| {
        while let Ok(command) = commands.recv().await {
            cx.update(|cx| command.run(cx));
        }
    })
    .detach();
}
