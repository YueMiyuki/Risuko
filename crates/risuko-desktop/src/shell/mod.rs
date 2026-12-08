pub mod app_menu;
pub(crate) mod clipboard_watcher;
pub(crate) mod os_services;
pub(crate) mod protocol_handlers;
pub(crate) mod single_instance;
#[cfg(target_os = "macos")]
pub(crate) mod speedometer;
pub(crate) mod tray;
pub(crate) mod updater;
pub mod windows;

use gpui_kit::Global;

#[derive(Debug, Clone)]
pub enum ShellCommand {
    ShowMain,
    HideMain,
    ToggleFlyout,
    HideFlyout,
    ShowClipPrompt(String),
    HideClipPrompt,
    ClipPromptAccept(String),
    OpenNewTask(Option<String>),
    OpenNewBtTask,
    OpenCreateTorrent,
    OpenFileDialog,
    OpenLocalFile(String),
    OpenDeepLink(String),
    NavigateTasks,
    NavigatePreferences,
    PauseSelectedTasks,
    ResumeSelectedTasks,
    PauseAll,
    ResumeAll,
    ClearRecentTasks,
    CheckForUpdates,
    AutoUpdateAvailable(updater::UpdateInfo),
    ShowAbout,
    ConfirmQuit,
    QuitNow,
    RestartApp,
    ReloadUi,
    FocusSearch,
    SelectAllTasks,
    DeleteSelectedTasks,
    CloseWindow,
    MinimizeWindow,
    MaximizeWindow,
    ToggleFullscreen,
    BringAllToFront,
}

#[derive(Clone)]
pub struct ShellBus {
    pub tx: async_channel::Sender<ShellCommand>,
    pub rx: async_channel::Receiver<ShellCommand>,
}

impl ShellBus {
    pub fn new() -> Self {
        let (tx, rx) = async_channel::unbounded();
        Self { tx, rx }
    }

    pub fn send(&self, cmd: ShellCommand) {
        let _ = self.tx.try_send(cmd);
    }
}

impl Default for ShellBus {
    fn default() -> Self {
        Self::new()
    }
}

impl Global for ShellBus {}
