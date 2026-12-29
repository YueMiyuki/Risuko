use std::time::Duration;

use gpui_kit::{App, Global};
use risuko_core::config_keys::is_startup_only_key;
use serde_json::{Map, Value};

use crate::shell::{follow_prefs, windows};
use crate::ui::kit::toast::{self, Kind, Toast};
use crate::ui::shared::{core, forget_unsaved, run_on_core, show_unsaved, tr};

const PAUSE: Duration = Duration::from_millis(900);

#[derive(Default)]
struct Queue {
    // Each save of these restarts the engine, so they go together once the changes pause
    later: Map<String, Value>,
    ready: Map<String, Value>,
    is_saving: bool,
    round: u64,
}

impl Global for Queue {}

pub fn change(patch: Map<String, Value>, cx: &mut App) {
    follow_prefs(|cx| show_unsaved(&patch, cx), cx);
    let (later, ready): (Map<_, _>, Map<_, _>) = patch
        .into_iter()
        .partition(|(key, _)| is_startup_only_key(key));
    let queue = cx.default_global::<Queue>();
    queue.ready.extend(ready);
    if !later.is_empty() {
        queue.later.extend(later);
        queue.round += 1;
        let round = queue.round;
        cx.spawn(async move |cx| {
            cx.background_executor().timer(PAUSE).await;
            cx.update(|cx| {
                if cx.global::<Queue>().round == round {
                    save_everything(cx);
                }
            });
        })
        .detach();
    }
    save_ready(cx);
}

pub fn change_one(key: &str, value: impl Into<Value>, cx: &mut App) {
    change(Map::from_iter([(key.to_string(), value.into())]), cx);
}

pub fn take_unsaved(cx: &mut App) -> Map<String, Value> {
    let queue = cx.default_global::<Queue>();
    let mut unsaved = std::mem::take(&mut queue.ready);
    unsaved.extend(std::mem::take(&mut queue.later));
    unsaved
}

fn save_everything(cx: &mut App) {
    let queue = cx.global_mut::<Queue>();
    let later = std::mem::take(&mut queue.later);
    queue.ready.extend(later);
    save_ready(cx);
}

fn save_ready(cx: &mut App) {
    let queue = cx.global_mut::<Queue>();
    if queue.is_saving || queue.ready.is_empty() {
        return;
    }
    queue.is_saving = true;
    let patch = std::mem::take(&mut queue.ready);
    let sent = Value::Object(patch.clone());
    let saved = run_on_core(&core(cx), |core| async move {
        core.save_preference(sent, false).await.map(|_| ())
    });
    cx.spawn(async move |cx| {
        let saved = saved.await.unwrap_or_else(|err| Err(err.to_string()));
        cx.update(|cx| {
            cx.global_mut::<Queue>().is_saving = false;
            follow_prefs(|cx| forget_unsaved(&patch, cx), cx);
            tell(saved, cx);
            save_ready(cx);
        });
    })
    .detach();
}

fn tell(saved: Result<(), String>, cx: &mut App) {
    let done = tr("preferences.save-success-message", cx);
    windows::on_main(cx, |window, cx| match saved {
        Ok(()) => Toast::new(Kind::Success, done)
            .lasting(2)
            .replacing("settings")
            .show(window, cx),
        Err(err) => toast::error(err, window, cx),
    });
}
