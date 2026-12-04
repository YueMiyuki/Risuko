pub mod shell;
pub mod ui;

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};
use risuko_core::RisukoCore;
use serde_json::Value;

use crate::shell::{
    app_menu, clipboard_watcher, os_services, single_instance, tray, windows, ShellBus,
};
use crate::ui::theme::apply_risuko_theme;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity, ChartBar, Clock, FilePlus, FileUp, FolderUp, LayoutGrid, LayoutList, Pencil,
        Rows3, Share2, Trash, X,
    ]
);

struct RisukoAssets;

impl AssetSource for RisukoAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        for extra in ExtraIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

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
        .with_assets(RisukoAssets)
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

#[cfg(test)]
mod tests {
    use gpui_kit::assets::IconName;
    use gpui_kit::AssetSource as _;

    use super::RisukoAssets;

    #[test]
    fn all_desktop_icons_resolve_from_risuko_assets() {
        let icons = [
            IconName::Activity,
            IconName::ArrowDown,
            IconName::ArrowUp,
            IconName::Calendar,
            IconName::ChartBar,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::CircleAlert,
            IconName::CircleCheck,
            IconName::Clock,
            IconName::Copy,
            IconName::ExternalLink,
            IconName::FilePlus,
            IconName::FileText,
            IconName::FileUp,
            IconName::FolderOpen,
            IconName::FolderUp,
            IconName::Info,
            IconName::LayoutGrid,
            IconName::LayoutList,
            IconName::PanelLeftClose,
            IconName::PanelLeftOpen,
            IconName::Pause,
            IconName::Pencil,
            IconName::Play,
            IconName::Plus,
            IconName::RefreshCw,
            IconName::RotateCw,
            IconName::Rows3,
            IconName::Settings,
            IconName::Share2,
            IconName::Trash,
            IconName::X,
        ];
        for icon in icons {
            let path = icon.path();
            let data = RisukoAssets
                .load(&path)
                .expect("asset load")
                .expect("asset present");
            assert!(!data.is_empty(), "empty icon svg: {path}");
        }
    }
}
