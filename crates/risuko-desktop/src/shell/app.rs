use std::time::Duration;

use gpui_kit::{App, AsyncApp, Global};
use tokio::sync::oneshot;

use super::{os_services, single_instance::SingleInstance, windows};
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
    instance: SingleInstance,
    life: Life,
}

impl Global for Process {}

pub fn install(instance: SingleInstance, cx: &mut App) {
    cx.set_global(Process {
        instance,
        life: Life::Running,
    });
    cx.on_app_quit(|cx| {
        cx.global::<Process>().instance.withdraw();
        // gpui gives the returned future 200 ms, which a busy engine may not make
        let _ = save_and_stop(cx).blocking_recv();
        async {}
    })
    .detach();
}

pub fn make_way_for_next_instance(cx: &mut App) {
    cx.global_mut::<Process>().instance.release();
}

pub fn save_and_stop(cx: &mut App) -> oneshot::Receiver<Result<(), String>> {
    let unsaved = take_unsaved(cx);
    run_on_core(&core(cx), |core| async move {
        if !unsaved.is_empty() {
            if let Err(err) = core.save_preference(unsaved.into(), false).await {
                tracing::warn!("The last changed settings were not saved: {err}");
            }
        }
        core.stop_engine().await
    })
}

fn start(life: Life, cx: &mut App) -> bool {
    let process = cx.global_mut::<Process>();
    let is_free = process.life == Life::Running;
    if is_free {
        process.life = life;
        // links sent from here on would be lost, their sender waits for the successor
        process.instance.withdraw();
    }
    is_free
}

pub fn quit(cx: &mut App) {
    if !start(Life::Quitting, cx) {
        return;
    }
    // A field gives up what was typed in it when its page goes
    windows::on_workspace(cx, |view, window, cx| view.close_pages(window, cx));
    cx.spawn(async move |cx| {
        let mut stopped = cx.update(save_and_stop);
        let slow = cx.background_executor().timer(Duration::from_millis(400));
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

// A quit in the middle of replacing the program would leave it half installed
pub fn begin_replacing(cx: &mut App) -> bool {
    start(Life::Restarting, cx)
}

// What was stopped to leave runs again
pub fn recover(stopped: Vec<String>, cx: &mut App) {
    let process = cx.global_mut::<Process>();
    process.instance.reclaim();
    process.life = Life::Running;
    run_on_core(&core(cx), |core| async move {
        if let Err(err) = core.start_engine().await {
            tracing::error!("Engine start failed: {err}");
        }
        core.resume_tasks(&stopped).await
    });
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
            cx.update(make_way_for_next_instance);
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
        recover(Vec::new(), cx);
        let text = i18n(cx).t_args("app.restart-failed", &[("error", err)]);
        windows::on_main(cx, |window, cx| toast::error(text, window, cx));
    });
}

pub fn shut_down_computer(cx: &mut App) {
    let stopped = save_and_stop(cx);
    let done = run_on_core(&core(cx), |_| async move {
        if let Ok(Err(err)) = stopped.await {
            tracing::warn!("Engine stop before shutdown failed: {err}");
        }
        os_services::shutdown_system().await
    });
    cx.spawn(async move |cx| {
        if let Ok(Err(err)) = done.await {
            tracing::error!("System shutdown failed: {err}");
            cx.update(|cx| {
                run_on_core(&core(cx), |core| async move { core.start_engine().await });
                let text = tr("preferences.shutdown-failed", cx);
                windows::on_main(cx, |window, cx| toast::error(text, window, cx));
            });
        }
    })
    .detach();
}
