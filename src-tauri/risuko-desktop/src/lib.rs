pub mod shell;
pub mod ui;

use risuko_core::RisukoCore;
use serde_json::Value;

use crate::shell::{
    app_menu, clipboard_watcher, os_services, single_instance, tray, windows, ShellBus,
};
use crate::ui::theme::apply_risuko_theme;

pub fn run() {
    let args: Vec<String> = std::env::args().collect();
    let core = match RisukoCore::boot_desktop() {
        Ok(core) => core,
        Err(err) => {
            eprintln!("Failed to initialize Risuko core: {err}");
            std::process::exit(1);
        }
    };

    if single_instance::try_forward_to_existing(&core.paths.config_dir, &args) {
        return;
    }

    let bus = ShellBus::new();
    let _instance_guard = single_instance::start_listener(&core.paths.config_dir, bus.clone());
    let _clipboard_guard =
        clipboard_watcher::ClipboardWatcherHandle::start(core.clone(), bus.clone());

    let start_core = core.clone();
    core.runtime_handle().spawn(async move {
        if let Err(err) = start_core.start_engine().await {
            tracing::error!("Engine start failed: {err}");
        }
    });

    let cfg = core.get_config().unwrap_or(Value::Null);
    let run_mode = cfg
        .get("run-mode")
        .and_then(Value::as_i64)
        .unwrap_or(os_services::RUN_MODE_STANDARD);
    let hide_on_boot =
        os_services::is_opened_at_login() && run_mode != os_services::RUN_MODE_STANDARD;
    let initial_args = args;

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(move |cx| {
            gpui_kit::init(cx);
            cx.set_global(bus.clone());
            let t = core.i18n();
            apply_risuko_theme(&cfg, gpui_kit::WindowAppearance::Light, cx);
            tray::init_tray(cx, bus.clone(), &t);
            app_menu::install_app_menus_and_keys(cx, &t);

            if hide_on_boot {
                os_services::set_macos_activation_policy(run_mode, false);
            } else {
                windows::open_or_focus_main(core.clone(), cx);
            }
            if initial_args.len() > 1 {
                single_instance::dispatch_forwarded_args(&bus, &initial_args);
            }
        });
}
