pub mod shell;
pub mod ui;

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use gpui_kit::{AssetSource, Result, SharedString};
use risuko_core::RisukoCore;
use serde_json::Value;

use crate::shell::{
    app_menu, clipboard_watcher, os_services, protocol_handlers, single_instance, tray, windows,
    ShellBus, ShellCommand,
};
use crate::ui::model::DesktopConfig;
use crate::ui::theme::apply_risuko_theme;

const LOGO_SVG: &[u8] = include_bytes!("../../../static/logo.svg");

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        ArrowDownNarrowWide,
        ArrowRight,
        ArrowUpNarrowWide,
        ChartBar,
        Clock,
        Cloud,
        Dices,
        Download,
        Eraser,
        FilePlus,
        FileUp,
        Files,
        Folder,
        FolderUp,
        GripVertical,
        Headphones,
        Image,
        Inbox,
        LayoutGrid,
        LayoutList,
        Link,
        ListChecks,
        Magnet,
        Maximize,
        Minimize,
        Minus,
        Network,
        Palette,
        Pencil,
        Power,
        Radar,
        Radio,
        RotateCcw,
        Rows3,
        Search,
        Settings2,
        Share2,
        ShieldAlert,
        SlidersHorizontal,
        Sparkles,
        Square,
        Trash,
        Users,
        Video,
        Wrench,
        X,
    ]
);

pub struct RisukoAssets;

impl AssetSource for RisukoAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == "logo.svg" {
            return Ok(Some(Cow::Borrowed(LOGO_SVG)));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit::assets::Assets.list(path)?;
        if "logo.svg".starts_with(path) {
            items.push("logo.svg".into());
        }
        for extra in ExtraIcons.list(path)? {
            if !items.contains(&extra) {
                items.push(extra);
            }
        }
        Ok(items)
    }
}

pub fn run() {
    let args: Vec<String> = std::env::args_os()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let paths = risuko_core::paths::AppPaths::resolve_desktop();
    if single_instance::try_forward_to_existing(&paths.config_dir, &args) {
        return;
    }

    let core = match RisukoCore::boot_desktop() {
        Ok(core) => core,
        Err(err) => {
            eprintln!("Failed to initialize Risuko core: {err}");
            std::process::exit(1);
        }
    };

    protocol_handlers::ensure_app_scheme_registered();

    let bus = ShellBus::new();
    let instance_guard = Arc::new(Mutex::new(single_instance::start_listener(
        &core.paths.config_dir,
        bus.clone(),
    )));
    let _clipboard_guard =
        clipboard_watcher::ClipboardWatcherHandle::start(core.clone(), bus.clone());

    let start_core = core.clone();
    core.runtime_handle().spawn(async move {
        if let Err(err) = start_core.start_engine().await {
            tracing::error!("Engine start failed: {err}");
        }
    });

    let cfg = core.get_config().unwrap_or(Value::Null);
    let run_mode = DesktopConfig::from_value(&cfg).run_mode;
    let hide_on_boot =
        os_services::is_opened_at_login() && run_mode != os_services::RUN_MODE_STANDARD;
    let initial_args = args;

    let url_bus = bus.clone();
    let reopen_bus = bus.clone();
    let quit_guard = instance_guard.clone();
    let lifecycle_guard = instance_guard;
    let app = gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .with_assets(RisukoAssets);
    app.on_open_urls(move |urls| {
        url_bus.send(ShellCommand::ShowMain);
        for raw in urls {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let local_path = risuko_http::Url::parse(trimmed)
                .ok()
                .filter(|u| u.scheme() == "file")
                .and_then(|u| u.to_file_path().ok());
            if let Some(path) = local_path {
                url_bus.send(ShellCommand::OpenLocalFile(
                    path.to_string_lossy().into_owned(),
                ));
                continue;
            }
            url_bus.send(ShellCommand::OpenDeepLink(trimmed.to_string()));
        }
    });
    app.on_reopen(move |_cx| {
        reopen_bus.send(ShellCommand::ShowMain);
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        cx.set_global(bus.clone());
        windows::install_app_lifecycle(lifecycle_guard.clone(), cx);
        let quit_core = core.clone();
        cx.on_app_quit(move |_| {
            if let Ok(mut slot) = quit_guard.lock() {
                if let Some(guard) = slot.take() {
                    guard.cleanup();
                }
            }
            let core_ref = quit_core.clone();
            async move {
                let rx = crate::ui::run_on_core(&core_ref, |c| async move {
                    let _ = c.stop_engine().await;
                });
                let _ = rx.await;
            }
        })
        .detach();
        let t = core.i18n();
        apply_risuko_theme(&cfg, gpui_kit::WindowAppearance::Light, cx);
        tray::init_tray(cx, bus.clone(), &t);
        app_menu::install_app_menus_and_keys(cx, &t);
        windows::install_shell_runtime(core.clone(), cx);

        if hide_on_boot {
            os_services::set_macos_activation_policy(run_mode, false);
        } else {
            windows::open_or_focus_main(core.clone(), cx);
        }
        if initial_args.len() > 1 {
            single_instance::dispatch_initial_args(&bus, &initial_args);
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
        let logo = RisukoAssets
            .load("logo.svg")
            .expect("logo load")
            .expect("logo present");
        assert!(!logo.is_empty());

        let icons = [
            IconName::Activity,
            IconName::ArrowDown,
            IconName::ArrowDownNarrowWide,
            IconName::ArrowRight,
            IconName::ArrowUp,
            IconName::ArrowUpNarrowWide,
            IconName::Calendar,
            IconName::ChartBar,
            IconName::Check,
            IconName::ChevronDown,
            IconName::ChevronRight,
            IconName::CircleAlert,
            IconName::CircleCheck,
            IconName::Clock,
            IconName::Cloud,
            IconName::Copy,
            IconName::Dices,
            IconName::Download,
            IconName::Eraser,
            IconName::ExternalLink,
            IconName::FilePlus,
            IconName::FileText,
            IconName::FileUp,
            IconName::Files,
            IconName::Folder,
            IconName::FolderOpen,
            IconName::FolderUp,
            IconName::GripVertical,
            IconName::Headphones,
            IconName::Image,
            IconName::Inbox,
            IconName::Info,
            IconName::LayoutGrid,
            IconName::LayoutList,
            IconName::Link,
            IconName::ListChecks,
            IconName::Magnet,
            IconName::Maximize,
            IconName::Minimize,
            IconName::Minus,
            IconName::Network,
            IconName::Palette,
            IconName::PanelLeftClose,
            IconName::PanelLeftOpen,
            IconName::Pause,
            IconName::Pencil,
            IconName::Play,
            IconName::Plus,
            IconName::Power,
            IconName::Radar,
            IconName::Radio,
            IconName::RefreshCw,
            IconName::RotateCcw,
            IconName::RotateCw,
            IconName::Rows3,
            IconName::Search,
            IconName::Settings,
            IconName::Settings2,
            IconName::Share2,
            IconName::ShieldAlert,
            IconName::SlidersHorizontal,
            IconName::Sparkles,
            IconName::Square,
            IconName::Trash,
            IconName::Users,
            IconName::Video,
            IconName::Wrench,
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
