mod app;
pub mod app_menu;
pub(crate) mod clipboard_watcher;
mod commands;
pub(crate) mod events;
pub(crate) mod os_services;
pub(crate) mod popup;
pub(crate) mod protocol_handlers;
pub(crate) mod single_instance;
#[cfg(target_os = "macos")]
pub(crate) mod speedometer;
pub(crate) mod tray;
pub(crate) mod update;
pub(crate) mod updater;
pub(crate) mod windows;

use gpui_kit::{App, Global};
use risuko_core::policies::CoreEvent;
use tokio::sync::mpsc::UnboundedReceiver;

pub use commands::{Command, ListAct, Outside, Place, TaskAct};
pub use events::follow_prefs;

impl Global for Outside {}

pub fn install(
    instance: single_instance::SingleInstance,
    outside: Outside,
    commands: async_channel::Receiver<Command>,
    events: UnboundedReceiver<CoreEvent>,
    cx: &mut App,
) {
    cx.set_global(outside);
    app::install(instance, cx);
    commands::install(commands, cx);
    events::listen(events, cx);
    os_services::install_notification_handler(cx);
}
