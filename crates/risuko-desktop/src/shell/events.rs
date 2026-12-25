use std::path::Path;

use gpui_kit::App;
use risuko_core::policies::{CoreEvent, StatUpdate};
use tokio::sync::mpsc::UnboundedReceiver;

use super::{app, app_menu, clipboard_watcher, os_services, tray, windows};
use crate::ui::shared::{core, core_events, i18n, prefs, reload_prefs, run_on_core};
use crate::ui::{kit::toast, settings::change_one, theme};

const LOOKS: &[&str] = &[
    "theme",
    "color-scheme-light",
    "color-scheme-dark",
    "color-scheme-custom-light",
    "color-scheme-custom-dark",
    "font-family",
    "font-size",
];

pub fn listen(mut events: UnboundedReceiver<CoreEvent>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Some(event) = events.recv().await {
            cx.update(|cx| handle(event, cx));
        }
    })
    .detach();
}

fn handle(event: CoreEvent, cx: &mut App) {
    match &event {
        CoreEvent::StatUpdated(stat) => show_activity(stat, cx),
        CoreEvent::PreferencesChanged => follow_prefs(reload_prefs, cx),
        CoreEvent::KeepAwake { awake } => os_services::set_sleep_inhibit(*awake, cx),
        CoreEvent::ShutdownTriggered => app::shut_down_computer(cx),
        CoreEvent::DownloadComplete {
            name,
            path,
            seeding,
            missing_parts,
            ..
        } => tell_finished(name, path, *seeding, *missing_parts, cx),
        CoreEvent::MissedSchedules { .. }
        | CoreEvent::CloudflareChallenge { .. }
        | CoreEvent::ScriptNeedsApproval { .. } => windows::open_main(cx),
        CoreEvent::TaskListChanged
        | CoreEvent::DownloadStarted { .. }
        | CoreEvent::DownloadStopped { .. }
        | CoreEvent::DownloadPaused { .. }
        | CoreEvent::DownloadFailed { .. }
        | CoreEvent::FilesChecked { .. }
        | CoreEvent::UploadsChanged
        | CoreEvent::ShareUpdated
        | CoreEvent::AuthChanged
        | CoreEvent::ShutdownCountdown { .. } => {}
    }
    core_events(cx).update(cx, |_, cx| cx.emit(event));
}

fn show_activity(stat: &StatUpdate, cx: &mut App) {
    tray::show_speed(stat, cx);
    let progress = stat.progress.filter(|_| prefs(cx).on("show-progress-bar"));
    os_services::set_taskbar_progress(progress);
}

fn tell_finished(name: &str, path: &str, seeding: bool, missing_parts: bool, cx: &mut App) {
    if !path.is_empty() {
        os_services::add_recent_document(Path::new(path));
    }
    if !prefs(cx).on("task-notification") {
        return;
    }
    let t = i18n(cx);
    let (title, hint) = match (seeding, missing_parts) {
        (true, _) => (
            "task.bt-download-complete-notify",
            Some("task.bt-download-complete-tips"),
        ),
        (false, true) => ("task.download-complete-notify", Some("task.missing-parts")),
        (false, false) => ("task.download-complete-notify", None),
    };
    let body = match hint {
        Some(hint) => format!("{name}\n{}", t.t(hint)),
        None => name.to_string(),
    };
    let folder = (!path.is_empty()).then(|| path.to_string());
    os_services::show_os_notification(t.t(title), body, folder, cx);
}

pub fn follow_prefs(update: impl FnOnce(&mut App), cx: &mut App) {
    let (before, language) = (prefs(cx), i18n(cx).locale());
    update(cx);
    let now = prefs(cx);
    let changed = |keys: &[&str]| now.differs(&before, keys);
    let speaks_anew = i18n(cx).locale() != language;
    if speaks_anew || changed(LOOKS) {
        theme::apply(&now, cx.window_appearance(), cx);
    }
    if speaks_anew || changed(&["hide-app-menu"]) {
        app_menu::update(cx);
    }
    if speaks_anew || changed(&["tray-speedometer", "run-mode"]) {
        tray::update(cx);
    }
    if changed(&["run-mode"]) {
        let is_open = windows::is_main_open(cx);
        os_services::set_macos_activation_policy(now.run_mode(), is_open);
    }
    if changed(&["show-progress-bar"]) && !now.on("show-progress-bar") {
        // no statistics arrive while nothing runs, which would leave the badge behind
        os_services::set_taskbar_progress(None);
    }
    if changed(&["clipboard-watch"]) {
        clipboard_watcher::follow(cx);
    }
    if changed(&["open-at-login"]) {
        set_autostart(now.on("open-at-login"), cx);
    }
    cx.refresh_windows();
}

fn set_autostart(enabled: bool, cx: &mut App) {
    let set = move || {
        let refused = os_services::sync_autostart(enabled).err()?;
        Some((refused, os_services::is_autostart_enabled()))
    };
    let done = run_on_core(&core(cx), move |_| tokio::task::spawn_blocking(set));
    cx.spawn(async move |cx| {
        let Ok(Ok(Some((refused, is_enabled)))) = done.await else {
            return;
        };
        cx.update(|cx| {
            if is_enabled != enabled {
                change_one("open-at-login", is_enabled, cx);
            }
            windows::on_main(cx, |window, cx| toast::error(refused, window, cx));
        });
    })
    .detach();
}
