use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::{App, AsyncApp, Global, Window};
use risuko_core::preferences::resolve_proxy_for_scope;
use risuko_core::{engine, RisukoCore};
use serde_json::{json, Value};

use super::updater::{self, DownloadError, UpdateInfo};
use super::{app, os_services, windows, Command, Outside};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::toast::{self, Kind, Toast};
use crate::ui::shared::{core, i18n, run_on_core, tr};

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
    let found = updater::check_for_updates(proxy_for(&core, updater::UPDATE_URL)?).await?;
    let _ = core
        .save_preference(json!({ LAST_CHECK: now_ms() }), true)
        .await;
    Ok(found)
}

pub async fn check_once_a_day(core: Arc<RisukoCore>, outside: Outside) {
    if !updater::is_signed_updater_available() {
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

fn tell_main(kind: Kind, text: String, cx: &mut App) {
    windows::on_main(cx, |window, cx| tell(kind, text, window, cx));
}

fn failure(err: &str, cx: &App) -> String {
    i18n(cx).t_args("app.update-error", &[("error", err)])
}

// The window may be closed before the answer is there, so the app waits for it
fn finish(cx: &mut App) {
    cx.remove_global::<Busy>();
    cx.refresh_windows();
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
    cx.spawn(async move |cx| {
        let found = found.await.unwrap_or_else(|e| Err(e.to_string()));
        cx.update(|cx| {
            finish(cx);
            match found {
                Ok(Some(update)) => {
                    windows::on_main(cx, |window, cx| toast::dismiss(TOAST, window, cx));
                    Command::OfferUpdate(update).send(cx);
                }
                Ok(None) => tell_main(Kind::Success, tr("app.update-unavailable", cx), cx),
                Err(err) => tell_main(Kind::Error, failure(&err, cx), cx),
            }
        });
    })
    .detach();
}

pub fn offer(update: UpdateInfo, window: &mut Window, cx: &mut App) {
    let signature = update.signature.as_deref().unwrap_or_default();
    if signature.trim().is_empty() {
        tell(Kind::Error, tr("app.update-bad-signature", cx), window, cx);
        return;
    }
    let version = update.version.trim_start_matches('v');
    let text = format!("Risuko {version}\n{}", tr("app.update-relaunch", cx));
    Confirm::ask("update", tr("app.update-available", cx), cx)
        .text(text)
        .then(window, cx, |answer, _, cx| {
            if answer != Answer::No && !is_busy(cx) {
                cx.set_global(Busy);
                cx.spawn(async move |cx| {
                    let done = download_and_install(update, cx).await;
                    cx.update(|cx| {
                        finish(cx);
                        if let Err(err) = done {
                            tell_main(Kind::Error, err, cx);
                        }
                    });
                })
                .detach();
            }
        });
}

// The error is the text to show
async fn download_and_install(update: UpdateInfo, cx: &mut AsyncApp) -> Result<(), String> {
    let (tx, percentages) = async_channel::unbounded();
    let download = cx.update(|cx| {
        tell_main(Kind::Working, tr("app.update-download", cx), cx);
        run_on_core(&core(cx), |core| async move {
            let folder = updates_folder(&core);
            let _ = tokio::fs::remove_dir_all(&folder).await;
            let made = tokio::fs::create_dir_all(&folder).await;
            made.map_err(|e| DownloadError::Other(e.to_string()))?;
            let proxy = proxy_for(&core, &update.url).map_err(DownloadError::Other)?;
            let on_progress = |percent| {
                let _ = tx.try_send(percent);
            };
            updater::download_update(update, &folder, proxy.as_deref(), on_progress).await
        })
    });
    while let Ok(percent) = percentages.recv().await {
        cx.update(|cx| {
            let percent = percent.to_string();
            let text = i18n(cx).t_args("app.update-progress", &[("progress", &percent)]);
            tell_main(Kind::Working, text, cx);
        });
    }
    let package = download.await;
    let package = package.unwrap_or_else(|e| Err(DownloadError::Other(e.to_string())));
    let package = package.map_err(|err| {
        cx.update(|cx| match err {
            DownloadError::Signature => tr("app.update-bad-signature", cx),
            DownloadError::Other(err) => failure(&err, cx),
        })
    })?;
    install(package, cx)
        .await
        .map_err(|err| cx.update(|cx| failure(&err, cx)))
}

async fn install(package: PathBuf, cx: &mut AsyncApp) -> Result<(), String> {
    // false while quitting, which leaves the package for the next check
    if !cx.update(app::begin_replacing) {
        return Ok(());
    }
    let listed = cx.update(|cx| {
        tell_main(Kind::Working, tr("app.update-install", cx), cx);
        run_on_core(&core(cx), |_| async move {
            match engine::get_manager().await {
                Some(manager) => manager.active_gids().await.into_iter().collect(),
                None => Vec::<String>::new(),
            }
        })
    });
    let running = listed.await.unwrap_or_default();
    let _ = cx.update(app::save_and_stop).await;
    // Only now, or the new version could start beside an engine that still writes
    cx.update(app::make_way_for_next_instance);
    let installed = cx
        .background_executor()
        .spawn(async move { updater::install_and_relaunch_package(&package) });
    let installed = installed.await;
    cx.update(|cx| {
        if installed.is_ok() {
            cx.quit();
        } else {
            app::recover(running, cx);
        }
    });
    installed
}

fn updates_folder(core: &RisukoCore) -> PathBuf {
    core.paths.cache_dir.join("updates")
}

pub async fn run_later(core: Arc<RisukoCore>, outside: Outside) {
    // what an interrupted download or a finished installer left
    let _ = tokio::fs::remove_dir_all(updates_folder(&core)).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    check_once_a_day(core, outside).await;
}
