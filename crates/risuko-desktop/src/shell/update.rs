use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{App, AsyncWindowContext, Global, Window};
use risuko_core::preferences::resolve_proxy_for_scope;
use risuko_core::{engine, RisukoCore};
use serde_json::{json, Value};

use super::updater::{self, DownloadError, UpdateInfo};
use super::{app, os_services, Command, Outside};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::toast::{self, Kind, Toast};
use crate::ui::shared::{core, i18n, run_on_core, tr};

const CHECK_URL: &str = "https://risuko.app/api/update/";
const LAST_CHECK: &str = "last-check-update-time";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const TOAST: &str = "update";

struct Busy;

impl Global for Busy {}

pub fn is_busy(cx: &App) -> bool {
    cx.has_global::<Busy>()
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap_or_default().as_millis() as u64
}

fn proxy_for(core: &RisukoCore, url: &str) -> Result<Option<String>, String> {
    let url = risuko_http::Url::parse(url).map_err(|e| e.to_string())?;
    let config = core.config.lock().map_err(|e| e.to_string())?;
    let (user, system) = (config.get_user_config(), config.get_system_config());
    resolve_proxy_for_scope(user, system, "update-app", &url)
}

async fn look_for_update(core: Arc<RisukoCore>) -> Result<Option<UpdateInfo>, String> {
    let found = updater::check_for_updates(proxy_for(&core, CHECK_URL)?).await?;
    let _ = core
        .save_preference(json!({ LAST_CHECK: now_ms() }), true)
        .await;
    Ok(found)
}

pub async fn check_once_a_day(core: Arc<RisukoCore>, outside: Outside) {
    if os_services::updates_via_package_manager() || !updater::is_signed_updater_available() {
        return;
    }
    let config = core.get_config().unwrap_or_default();
    let last = config.get(LAST_CHECK).and_then(Value::as_u64).unwrap_or(0);
    let is_wanted = config.get("auto-check-update") == Some(&Value::Bool(true));
    if !is_wanted || now_ms().saturating_sub(last) < DAY_MS {
        return;
    }
    if let Ok(Some(update)) = look_for_update(core).await {
        outside.send(Command::OfferUpdate(update));
    }
}

fn tell(kind: Kind, text: String, window: &Window, cx: &mut App) {
    Toast::new(kind, text).replacing(TOAST).show(window, cx);
}

fn tell_failure(err: &str, window: &Window, cx: &mut App) {
    let text = i18n(cx).t_args("app.update-error", &[("error", err)]);
    tell(Kind::Error, text, window, cx);
}

pub fn check(window: &mut Window, cx: &mut App) {
    if is_busy(cx) {
        return;
    }
    if !updater::is_signed_updater_available() {
        let (kind, key) = if os_services::updates_via_package_manager() {
            (Kind::Info, "app.update-unavailable")
        } else {
            (Kind::Error, "app.update-unsigned")
        };
        tell(kind, tr(key, cx), window, cx);
        return;
    }
    cx.set_global(Busy);
    tell(Kind::Working, tr("app.update-checking", cx), window, cx);
    let found = run_on_core(&core(cx), look_for_update);
    let checked = async move |cx: &mut AsyncWindowContext| {
        let found = found.await.unwrap_or_else(|e| Err(e.to_string()));
        let _ = cx.update(|window, cx| {
            cx.remove_global::<Busy>();
            match found {
                Ok(Some(update)) => {
                    toast::dismiss(TOAST, window, cx);
                    offer(update, window, cx);
                }
                Ok(None) => {
                    let text = tr("app.update-unavailable", cx);
                    tell(Kind::Success, text, window, cx);
                }
                Err(err) => tell_failure(&err, window, cx),
            }
        });
    };
    window.spawn(cx, checked).detach();
}

pub fn offer(update: UpdateInfo, window: &mut Window, cx: &mut App) {
    let signature = update.signature.as_deref().unwrap_or_default();
    if signature.trim().is_empty() {
        tell(Kind::Error, tr("app.update-unsigned", cx), window, cx);
        return;
    }
    let version = update.version.trim_start_matches('v');
    let text = format!("Risuko {version}\n{}", tr("app.update-relaunch", cx));
    Confirm::ask("update", tr("app.update-available", cx), cx)
        .text(text)
        .then(window, cx, |answer, window, cx| {
            if answer != Answer::No && !is_busy(cx) {
                cx.set_global(Busy);
                let work = async move |cx: &mut AsyncWindowContext| {
                    let done = download_and_install(update, cx).await;
                    let _ = cx.update(|window, cx| {
                        cx.remove_global::<Busy>();
                        if let Err(err) = done {
                            tell_failure(&err, window, cx);
                        }
                    });
                };
                window.spawn(cx, work).detach();
            }
        });
}

async fn download_and_install(
    update: UpdateInfo,
    cx: &mut AsyncWindowContext,
) -> Result<(), String> {
    let (tx, percentages) = async_channel::unbounded();
    let download = cx
        .update(|window, cx| {
            tell(Kind::Working, tr("app.update-download", cx), window, cx);
            run_on_core(&core(cx), |core| async move {
                let folder = core.paths.cache_dir.join("updates");
                let _ = tokio::fs::remove_dir_all(&folder).await;
                let made = tokio::fs::create_dir_all(&folder).await;
                made.map_err(|e| DownloadError::Other(e.to_string()))?;
                let proxy = proxy_for(&core, &update.url).map_err(DownloadError::Other)?;
                let on_progress = |percent| {
                    let _ = tx.try_send(percent);
                };
                updater::download_update(update, &folder, proxy.as_deref(), on_progress).await
            })
        })
        .map_err(|e| e.to_string())?;
    while let Ok(percent) = percentages.recv().await {
        let _ = cx.update(|window, cx| {
            let percent = percent.to_string();
            let text = i18n(cx).t_args("app.update-progress", &[("progress", &percent)]);
            tell(Kind::Working, text, window, cx);
        });
    }
    let package = download.await.map_err(|e| e.to_string())?;
    let package = match package {
        Ok(package) => package,
        Err(DownloadError::Other(err)) => return Err(err),
        Err(DownloadError::Signature) => {
            let _ = cx.update(|window, cx| {
                tell(Kind::Error, tr("app.update-unsigned", cx), window, cx);
            });
            return Ok(());
        }
    };
    let installed = cx
        .update(|window, cx| {
            tell(Kind::Working, tr("app.update-install", cx), window, cx);
            app::make_way_for_next_instance(cx);
            run_on_core(&core(cx), |core| install(core, package))
        })
        .map_err(|e| e.to_string())?;
    let installed = installed.await.unwrap_or_else(|e| Err(e.to_string()));
    let _ = cx.update(|_, cx| match installed {
        Ok(()) => cx.quit(),
        Err(_) => app::stay_the_only_instance(cx),
    });
    installed
}

async fn install(core: Arc<RisukoCore>, package: PathBuf) -> Result<(), String> {
    let running: Vec<String> = match engine::get_manager().await {
        Some(manager) => manager.active_gids().await.into_iter().collect(),
        None => Vec::new(),
    };
    let _ = app::stop(&core).await;
    let install = move || updater::install_and_relaunch_package(&package);
    let installed = tokio::task::spawn_blocking(install).await;
    let installed = installed.unwrap_or_else(|e| Err(e.to_string()));
    if installed.is_err() {
        let _ = core.start_engine().await;
        let _ = core.resume_tasks(&running).await;
    }
    installed
}

pub async fn run_later(core: Arc<RisukoCore>, outside: Outside) {
    tokio::time::sleep(Duration::from_secs(3)).await;
    check_once_a_day(core, outside).await;
}
