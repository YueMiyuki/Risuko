pub mod shell;
pub mod ui;

use std::borrow::Cow;
use std::sync::{Arc, Mutex};

use gpui_kit::{AssetSource, Result, SharedString};
use risuko_core::RisukoCore;
use serde_json::Value;

use crate::shell::{
    app_menu, clipboard_watcher, os_services, protocol_handlers, single_instance, tray, updater,
    windows, ShellBus, ShellCommand,
};
use crate::ui::model::{AppMenuMode, DesktopConfig, SpeedometerMode};
use crate::ui::theme::apply_risuko_theme;

const LOGO_SVG: &[u8] = include_bytes!("../../../static/logo.svg");

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        Archive,
        ArrowDownNarrowWide,
        ArrowLeft,
        ArrowRight,
        ArrowRightLeft,
        ArrowUpNarrowWide,
        Cable,
        CalendarClock,
        ChartBar,
        ChevronLeft,
        ChevronRight,
        CircleAlert,
        CircleCheck,
        CircleDashed,
        CircleUser,
        CircleX,
        Clock,
        Cloud,
        CloudOff,
        CloudUpload,
        Code,
        Cookie,
        Cpu,
        Database,
        Dices,
        Download,
        Eraser,
        ExternalLink,
        Eye,
        EyeOff,
        File,
        FileKey,
        FilePlus,
        FileText,
        FileUp,
        Files,
        Funnel,
        Folder,
        FolderDown,
        FolderOpen,
        FolderPlus,
        FolderTree,
        FolderUp,
        Github,
        Globe,
        GripVertical,
        HardDrive,
        Headphones,
        HeartPulse,
        Image,
        Inbox,
        KeyRound,
        LayoutGrid,
        LayoutList,
        Link,
        ListChecks,
        LoaderCircle,
        Lock,
        LogIn,
        Magnet,
        Maximize,
        Maximize2,
        Minimize,
        Minus,
        Monitor,
        Moon,
        Network,
        Newspaper,
        Palette,
        Pencil,
        Plug,
        Power,
        Radar,
        Radio,
        RefreshCw,
        RotateCcw,
        Rows3,
        ScrollText,
        Search,
        SearchX,
        Server,
        ServerOff,
        Settings2,
        Share2,
        Shield,
        ShieldAlert,
        ShieldCheck,
        ShieldOff,
        SlidersHorizontal,
        Sparkles,
        Square,
        Star,
        StarOff,
        Sun,
        Terminal,
        Trash,
        TriangleAlert,
        Upload,
        Users,
        Video,
        WandSparkles,
        Wifi,
        Wrench,
        X,
        Zap,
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

fn sync_boot_os_settings(cfg: &Value) {
    protocol_handlers::ensure_app_scheme_registered();
    let disabled_protocols: Vec<String> = cfg
        .get("default-client-off")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    if !disabled_protocols.is_empty() {
        protocol_handlers::reapply_disabled(&disabled_protocols);
    }
    let open_at_login = cfg
        .get("open-at-login")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if os_services::is_autostart_enabled() != open_at_login {
        let _ = os_services::set_autostart(open_at_login);
    }
}

fn dispatch_open_urls(bus: &ShellBus, urls: Vec<String>) {
    bus.send(ShellCommand::ShowMain);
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
            if single_instance::is_supported_task_file(&path) {
                bus.send(ShellCommand::OpenLocalFile(
                    path.to_string_lossy().into_owned(),
                ));
            }
            continue;
        }
        bus.send(ShellCommand::OpenDeepLink(trimmed.to_string()));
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

    let cfg = core.get_config().unwrap_or(Value::Null);
    sync_boot_os_settings(&cfg);

    let bus = ShellBus::new();
    let instance_guard = Arc::new(Mutex::new(single_instance::start_listener(
        &core.paths.config_dir,
        bus.clone(),
    )));
    let _clipboard_guard =
        clipboard_watcher::ClipboardWatcherHandle::start(core.clone(), bus.clone());

    let desktop_cfg = DesktopConfig::from_value(&cfg);
    let run_mode = desktop_cfg.run_mode;
    let hide_on_boot = os_services::is_opened_at_login();
    let initial_args = args;

    let url_bus = bus.clone();
    let reopen_bus = bus.clone();
    let quit_guard = instance_guard.clone();
    let lifecycle_guard = instance_guard;
    let app = gpui_kit::application()
        .with_quit_mode(gpui_kit::QuitMode::Explicit)
        .with_assets(RisukoAssets);
    app.on_open_urls(move |urls| dispatch_open_urls(&url_bus, urls));
    app.on_reopen(move |_cx| reopen_bus.send(ShellCommand::ShowMain));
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
                    let _ =
                        tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
                    let _ = c.stop_engine().await;
                });
                let _ = rx.await;
            }
        })
        .detach();
        let t = core.i18n();
        apply_risuko_theme(&cfg, os_services::detect_os_appearance(), cx);
        tray::init_tray(
            cx,
            bus.clone(),
            &t,
            run_mode,
            desktop_cfg.tray_speedometer == SpeedometerMode::Visible,
        );
        app_menu::install_app_menus_and_keys(cx, &t, desktop_cfg.app_menu == AppMenuMode::Hidden);
        windows::install_shell_runtime(core.clone(), cx);

        if hide_on_boot {
            os_services::set_macos_activation_policy(run_mode, false);
        } else {
            windows::open_or_focus_main(core.clone(), cx);
        }

        spawn_startup_tasks(core.clone(), bus.clone());

        if initial_args.len() > 1 {
            single_instance::dispatch_initial_args(&bus, &initial_args);
        }
    });
}

fn spawn_startup_tasks(core: Arc<RisukoCore>, bus: ShellBus) {
    let start_core = core.clone();
    core.runtime_handle().spawn(async move {
        if let Err(err) = start_core.start_engine().await {
            tracing::error!("Engine start failed: {err}");
        }
    });

    let tracker_core = core.clone();
    core.runtime_handle().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        if let Err(err) = tracker_core.auto_sync_trackers_if_due().await {
            tracing::warn!("Auto tracker sync failed: {err}");
        }
    });

    let update_core = core;
    update_core.runtime_handle().spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        maybe_auto_check_updates(&update_core, &bus).await;
    });
}

async fn maybe_auto_check_updates(core: &Arc<RisukoCore>, bus: &ShellBus) {
    if os_services::updates_via_package_manager() || !updater::is_signed_updater_available() {
        return;
    }
    let Ok(cfg) = core.get_config() else {
        return;
    };
    let auto_check = cfg
        .get("auto-check-update")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !auto_check {
        return;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let last_ms = cfg
        .get("last-check-update-time")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;
    if last_ms > 0 && now_ms.saturating_sub(last_ms) < DAY_MS {
        return;
    }
    let target_url = risuko_http::Url::parse("https://risuko.app/api/update/").ok();
    let proxy = cfg
        .as_object()
        .zip(target_url.as_ref())
        .and_then(|(obj, url)| {
            risuko_core::preferences::resolve_proxy_for_scope(obj, obj, "update-app", url)
                .ok()
                .flatten()
        });
    if let Ok(result) = updater::check_for_updates(proxy).await {
        let _ = core
            .save_preference(
                serde_json::json!({ "last-check-update-time": now_ms }),
                true,
            )
            .await;
        if let Some(info) = result {
            bus.send(ShellCommand::AutoUpdateAvailable(info));
        }
    }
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
