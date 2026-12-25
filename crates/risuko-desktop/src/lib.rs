mod assets;
mod shell;
mod ui;

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{App, QuitMode};
use risuko_core::paths::AppPaths;
use risuko_core::RisukoCore;

use assets::RisukoAssets;
use shell::{
    app_menu, clipboard_watcher, os_services, protocol_handlers, single_instance, tray, update,
    windows, Command, Outside,
};
use ui::shared::{self, core, prefs};
use ui::theme;

const APP_IDENTIFIER: &str = "app.risuko.Risuko";

fn open_urls(outside: &Outside, urls: Vec<String>) {
    outside.send(Command::ShowMain);
    for url in urls
        .iter()
        .map(|url| url.trim())
        .filter(|url| !url.is_empty())
    {
        let parsed = risuko_http::Url::parse(url).ok();
        let Some(file) = parsed.filter(|url| url.scheme() == "file") else {
            outside.send(Command::OpenLink(url.to_string()));
            continue;
        };
        let path = file.to_file_path().ok();
        if let Some(path) = path.filter(|path| single_instance::is_supported_task_file(path)) {
            outside.send(Command::OpenFile(path.to_string_lossy().into_owned()));
        }
    }
}

pub fn run() {
    let args = std::env::args_os().map(|arg| arg.to_string_lossy().into_owned());
    let args: Vec<String> = args.collect();
    let config_dir = AppPaths::resolve_desktop().config_dir;
    if single_instance::try_forward_to_existing(&config_dir, &args) {
        return;
    }
    let core = match RisukoCore::boot_desktop() {
        Ok(core) => core,
        Err(err) => {
            eprintln!("Failed to initialize Risuko core: {err}");
            std::process::exit(1);
        }
    };
    start_engine(core.clone());
    let (outside, commands) = Outside::new();
    let only_instance = single_instance::start_listener(&config_dir, outside.clone());
    let _clipboard =
        clipboard_watcher::ClipboardWatcherHandle::start(core.clone(), outside.clone());

    let app = gpui_kit::application()
        .with_quit_mode(QuitMode::Explicit)
        .with_assets(RisukoAssets);
    let (urls, reopen) = (outside.clone(), outside.clone());
    app.on_open_urls(move |opened| open_urls(&urls, opened));
    app.on_reopen(move |_| reopen.send(Command::ShowMain));
    app.run(move |cx| {
        prepare_ui(core, cx);
        cx.set_app_identity(APP_IDENTIFIER, "Risuko");
        shell::install(only_instance, outside.clone(), commands, cx);
        if os_services::is_opened_at_login() {
            os_services::set_macos_activation_policy(prefs(cx).run_mode(), false);
            finish_start(cx);
        } else {
            windows::open_main(cx);
            windows::on_main(cx, |window, _| {
                window.on_next_frame(|_, cx| cx.defer(finish_start));
            });
        }
        single_instance::dispatch_initial_args(&outside, &args);
    });
}

fn prepare_ui(core: Arc<RisukoCore>, cx: &mut App) {
    shared::install(core, cx);
    theme::name_fonts_before_init(cx);
    gpui_kit::init(cx);
    theme::replace_arabic_letters(cx);
    theme::apply(&prefs(cx), cx.window_appearance(), cx);
}

fn start_engine(core: Arc<RisukoCore>) {
    core.clone().runtime_handle().spawn(async move {
        if let Err(err) = core.start_engine().await {
            tracing::error!("Engine start failed: {err}");
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        if let Err(err) = core.auto_sync_trackers_if_due().await {
            tracing::warn!("Auto tracker sync failed: {err}");
        }
    });
}

// Everything the first frame can do without
fn finish_start(cx: &mut App) {
    app_menu::install(cx);
    tray::install(cx);
    let core = core(cx);
    let prefs = prefs(cx);
    let refused = prefs.list("default-client-off");
    let open_at_login = prefs.on("open-at-login");
    let runtime = core.runtime_handle();
    runtime.spawn_blocking(move || {
        protocol_handlers::ensure_app_scheme_registered();
        if !refused.is_empty() {
            protocol_handlers::reapply_disabled(&refused);
        }
        if let Err(err) = os_services::sync_autostart(open_at_login) {
            tracing::warn!("Could not sync login item: {err}");
        }
    });
    runtime.spawn(update::run_later(core, cx.global::<Outside>().clone()));
}
