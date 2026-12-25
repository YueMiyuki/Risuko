use std::time::Duration;

use gpui_kit::{App, AsyncApp, Global};
use risuko_core::RisukoCore;
use tokio::sync::oneshot;

use super::{os_services, single_instance::SingleInstanceGuard, windows};
use crate::ui::kit::toast;
use crate::ui::settings::take_unsaved;
use crate::ui::shared::{core, i18n, run_on_core, tr};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Life {
    Running,
    Restarting,
    Quitting,
}

struct Process {
    only_instance: Option<SingleInstanceGuard>,
    life: Life,
}

impl Global for Process {}

pub fn install(only_instance: Option<SingleInstanceGuard>, cx: &mut App) {
    cx.set_global(Process {
        only_instance,
        life: Life::Running,
    });
    cx.on_app_quit(|cx| {
        cx.global_mut::<Process>().only_instance.take();
        let stopped = save_and_stop(cx);
        async move {
            let _ = stopped.await;
        }
    })
    .detach();
}

pub fn make_way_for_next_instance(cx: &App) {
    if let Some(guard) = &cx.global::<Process>().only_instance {
        guard.cleanup();
    }
}

pub fn stay_the_only_instance(cx: &App) {
    if let Some(guard) = &cx.global::<Process>().only_instance {
        guard.restore();
    }
}

pub async fn stop(core: &RisukoCore) -> Result<(), String> {
    let _ = tokio::task::spawn_blocking(os_services::cleanup_download_inhibit).await;
    core.stop_engine().await
}

fn save_and_stop(cx: &mut App) -> oneshot::Receiver<Result<(), String>> {
    let unsaved = take_unsaved(cx);
    run_on_core(&core(cx), |core| async move {
        if !unsaved.is_empty() {
            if let Err(err) = core.save_preference(unsaved.into(), false).await {
                tracing::warn!("The last changed settings were not saved: {err}");
            }
        }
        stop(&core).await
    })
}

fn start(life: Life, cx: &mut App) -> bool {
    let process = cx.global_mut::<Process>();
    let is_free = process.life == Life::Running;
    if is_free {
        process.life = life;
    }
    is_free
}

pub fn quit(cx: &mut App) {
    if !start(Life::Quitting, cx) {
        return;
    }
    let mut stopped = save_and_stop(cx);
    let slow = cx.background_executor().timer(Duration::from_millis(400));
    cx.spawn(async move |cx| {
        tokio::select! {
            _ = &mut stopped => {}
            () = slow => {
                cx.update(|cx| {
                    let saving = tr("app.quit-saving", cx);
                    windows::on_main(cx, |window, cx| {
                        toast::Toast::new(toast::Kind::Working, saving).show(window, cx);
                    });
                });
                let _ = stopped.await;
            }
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

pub fn restart(cx: &mut App) {
    if !start(Life::Restarting, cx) {
        return;
    }
    let text = tr("app.update-relaunching", cx);
    windows::on_main(cx, |window, cx| toast::info(text, window, cx));
    let stopped = save_and_stop(cx);
    cx.spawn(async move |cx| {
        let stopped = stopped.await.unwrap_or_else(|e| Err(e.to_string()));
        let left = stopped.and_then(|()| {
            cx.update(|cx| make_way_for_next_instance(cx));
            os_services::relaunch_current_exe()
        });
        match left {
            Ok(()) => cx.update(|cx| cx.quit()),
            Err(err) => carry_on(&err, cx),
        }
    })
    .detach();
}

fn carry_on(err: &str, cx: &mut AsyncApp) {
    tracing::error!("Restart failed: {err}");
    cx.update(|cx| {
        stay_the_only_instance(cx);
        cx.global_mut::<Process>().life = Life::Running;
        run_on_core(&core(cx), |core| async move { core.start_engine().await });
        let text = i18n(cx).t_args("app.restart-failed", &[("error", err)]);
        windows::on_main(cx, |window, cx| toast::error(text, window, cx));
    });
}

pub fn shut_down_computer(cx: &mut App) {
    let done = run_on_core(&core(cx), |core| async move {
        if let Err(err) = stop(&core).await {
            tracing::warn!("Engine stop before shutdown failed: {err}");
        }
        os_services::shutdown_system().await
    });
    cx.spawn(async move |cx| {
        if let Ok(Err(err)) = done.await {
            tracing::error!("System shutdown failed: {err}");
            cx.update(|cx| {
                let text = tr("preferences.shutdown-failed", cx);
                windows::on_main(cx, |window, cx| toast::error(text, window, cx));
            });
        }
    })
    .detach();
}
