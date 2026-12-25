use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, Global, WeakEntity, Window, WindowId,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::policies::CoreEvent;
use risuko_core::settings::{split_speed, Setting};
use risuko_core::utils::format::format_speed;
use risuko_core::RisukoCore;
use serde_json::{Map, Value};
use tokio::sync::oneshot;

use super::kit::toast;
use super::prefs::Prefs;

pub struct CoreEvents;

impl EventEmitter<CoreEvent> for CoreEvents {}

struct Shared {
    core: Arc<RisukoCore>,
    prefs: Arc<Prefs>,
    // Changed here and not saved by the core yet
    unsaved: Map<String, Value>,
    i18n: I18n,
    events: Entity<CoreEvents>,
}

impl Global for Shared {}

pub fn install(core: Arc<RisukoCore>, cx: &mut App) {
    let events = cx.new(|_| CoreEvents);
    cx.set_global(Shared {
        prefs: Arc::new(Prefs::load(&core)),
        unsaved: Map::new(),
        i18n: core.i18n(),
        core,
        events,
    });
}

pub fn reload_prefs(cx: &mut App) {
    let core = core(cx);
    let saved = Prefs::load(&core);
    let shared = cx.global_mut::<Shared>();
    shared.prefs = Arc::new(saved.with(&shared.unsaved));
    shared.i18n = core.i18n();
}

pub fn show_unsaved(patch: &Map<String, Value>, cx: &mut App) {
    let shared = cx.global_mut::<Shared>();
    shared.unsaved.extend(patch.clone());
    shared.prefs = Arc::new(shared.prefs.with(patch));
}

pub fn forget_unsaved(patch: &Map<String, Value>, cx: &mut App) {
    let unsaved = &mut cx.global_mut::<Shared>().unsaved;
    unsaved.retain(|key, value| patch.get(key) != Some(value));
    reload_prefs(cx);
}

pub fn core(cx: &App) -> Arc<RisukoCore> {
    cx.global::<Shared>().core.clone()
}

pub fn prefs(cx: &App) -> Arc<Prefs> {
    cx.global::<Shared>().prefs.clone()
}

pub fn i18n(cx: &App) -> I18n {
    cx.global::<Shared>().i18n.clone()
}

// The limit the switch turns on, such as "2 MB/s". The one for downloads counts first
pub fn speed_limit(cx: &App) -> Option<String> {
    let limit = |key, mark: &str| {
        let text = Setting::find(key)?.text(prefs(cx).all());
        let (amount, unit) = split_speed(&text);
        (amount > 0).then(|| format!("{mark}{amount} {unit}B/s"))
    };
    limit("max-overall-download-limit", "").or_else(|| limit("max-overall-upload-limit", "↑ "))
}

// The arrow stays in front of the number in right to left lines too
pub fn speed_text(arrow: &str, speed: u64, cx: &App) -> String {
    ltr_value(
        i18n(cx).locale(),
        &format!("{arrow} {}", format_speed(speed)),
    )
}

// A value that reads left to right inside a right to left line, punctuation and all
pub fn ltr_run(locale: &str, value: &str) -> String {
    let marked = ltr_value(locale, value);
    if marked == value {
        marked
    } else {
        marked + "\u{200E}"
    }
}

pub fn tr(key: &str, cx: &App) -> String {
    cx.global::<Shared>().i18n.t(key)
}

pub fn core_events(cx: &App) -> Entity<CoreEvents> {
    cx.global::<Shared>().events.clone()
}

pub fn run_on_core<T, Fut>(
    core: &Arc<RisukoCore>,
    work: impl FnOnce(Arc<RisukoCore>) -> Fut,
) -> oneshot::Receiver<T>
where
    T: Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = oneshot::channel();
    let work = work(core.clone());
    core.runtime_handle().spawn(async move {
        let _ = tx.send(work.await);
    });
    rx
}

pub fn ask_core<T, Fut>(
    work: impl FnOnce(Arc<RisukoCore>) -> Fut,
    window: &Window,
    cx: &mut App,
    then: impl FnOnce(T, &mut Window, &mut App) + 'static,
) where
    T: Send + 'static,
    Fut: Future<Output = T> + Send + 'static,
{
    let answer = run_on_core(&core(cx), work);
    window
        .spawn(cx, async move |cx| {
            if let Ok(answer) = answer.await {
                let _ = cx.update(|window, cx| then(answer, window, cx));
            }
        })
        .detach();
}

pub fn tell_error(answer: Result<(), String>, window: &mut Window, cx: &mut App) {
    if let Err(err) = answer {
        toast::error(err, window, cx);
    }
}

pub trait AskCore<V: 'static> {
    fn ask<T, Fut>(
        &mut self,
        window: &Window,
        work: impl FnOnce(Arc<RisukoCore>) -> Fut,
        then: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = T> + Send + 'static;

    fn try_ask<T, Fut>(
        &mut self,
        window: &Window,
        work: impl FnOnce(Arc<RisukoCore>) -> Fut,
        then: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
    {
        self.ask(window, work, |view, answer, window, cx| match answer {
            Ok(value) => then(view, value, window, cx),
            Err(err) => toast::error(err, window, cx),
        });
    }
}

impl<V: 'static> AskCore<V> for Context<'_, V> {
    fn ask<T, Fut>(
        &mut self,
        window: &Window,
        work: impl FnOnce(Arc<RisukoCore>) -> Fut,
        then: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
    ) where
        T: Send + 'static,
        Fut: Future<Output = T> + Send + 'static,
    {
        let answer = run_on_core(&core(self), work);
        self.spawn_in(window, async move |view, cx| {
            if let Ok(answer) = answer.await {
                let _ = view.update_in(cx, |view, window, cx| then(view, answer, window, cx));
            }
        })
        .detach();
    }
}

struct PerWindow<T>(HashMap<WindowId, WeakEntity<T>>);

impl<T: 'static> Global for PerWindow<T> {}

pub fn attach_to_window<T: 'static>(part: &Entity<T>, window: &Window, cx: &mut App) {
    if !cx.has_global::<PerWindow<T>>() {
        cx.set_global(PerWindow::<T>(HashMap::new()));
    }
    let parts = &mut cx.global_mut::<PerWindow<T>>().0;
    parts.retain(|_, part| part.upgrade().is_some());
    parts.insert(window.window_handle().window_id(), part.downgrade());
}

pub fn part_of_window<T: 'static>(window: &Window, cx: &App) -> Option<Entity<T>> {
    let parts = cx.try_global::<PerWindow<T>>()?;
    parts.0.get(&window.window_handle().window_id())?.upgrade()
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Asking {
    #[default]
    Idle,
    Busy,
    BusyAndStale,
}

// Asks one question at a time, and once more when something changed meanwhile
#[derive(Debug, Default)]
pub struct Turn(Asking);

impl Turn {
    pub fn take(&mut self) -> bool {
        let is_free = self.0 == Asking::Idle;
        self.0 = if is_free {
            Asking::Busy
        } else {
            Asking::BusyAndStale
        };
        is_free
    }

    pub fn end(&mut self) -> bool {
        std::mem::take(&mut self.0) == Asking::BusyAndStale
    }
}
