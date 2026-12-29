#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

use std::sync::{Arc, Mutex, PoisonError};

use gpui_kit::{App, Global};
use risuko_core::parsers::batch_links::is_clipboard_download_candidate_with_config;
use risuko_core::RisukoCore;
use serde_json::Value;

#[cfg(target_os = "linux")]
pub use linux::check_on_focus;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(target_os = "linux")]
use linux as platform;

use super::{Command, Outside};
use crate::ui::shared::{core, prefs};

const MAX_TEXT: usize = 8 * 1024;

// Shared by everything that reads the clipboard, so a link is offered once
#[derive(Clone)]
struct Offers {
    core: Arc<RisukoCore>,
    outside: Outside,
    last: Arc<Mutex<String>>,
}

impl Offers {
    fn offer(&self, copied: &str) {
        let text = copied.trim();
        if text.is_empty() || text.len() > MAX_TEXT {
            return;
        }
        let is_own = self.core.take_if_clipboard_self_write(text);
        {
            let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
            if *last == text {
                return;
            }
            text.clone_into(&mut last);
        }
        if is_own || !is_download_candidate(&self.core, text) {
            return;
        }
        #[cfg(target_os = "macos")]
        macos::remember_front_app();
        self.outside.send(Command::AskAboutLink(text.to_string()));
    }
}

fn is_download_candidate(core: &RisukoCore, text: &str) -> bool {
    let extensions: Option<Vec<String>> = core.config.lock().ok().and_then(|config| {
        let listed = config.get_user_config().get("clipboard-watch-extensions")?;
        let listed = listed.as_array()?.iter().filter_map(Value::as_str);
        Some(listed.map(str::to_string).collect())
    });
    is_clipboard_download_candidate_with_config(text, extensions.as_deref())
}

struct Watcher {
    offers: Offers,
    running: Option<platform::Running>,
}

impl Global for Watcher {}

fn watcher(cx: &mut App) -> &mut Watcher {
    if !cx.has_global::<Watcher>() {
        let offers = Offers {
            core: core(cx),
            outside: cx.global::<Outside>().clone(),
            last: Arc::default(),
        };
        let running = None;
        cx.set_global(Watcher { offers, running });
    }
    cx.global_mut::<Watcher>()
}

// Watches while the setting is on
pub fn follow(cx: &mut App) {
    let is_wanted = prefs(cx).on("clipboard-watch");
    let watcher = watcher(cx);
    if !is_wanted {
        // the event watchers of the other systems sleep until a copy, then look at the setting
        if cfg!(target_os = "macos") {
            watcher.running = None;
        }
    } else if watcher.running.is_none() {
        watcher.running = Some(platform::start(watcher.offers.clone()));
    }
}

pub fn clear_prev_focus() {
    #[cfg(target_os = "macos")]
    macos::forget_front_app();
}

pub fn restore_prev_focus() {
    #[cfg(target_os = "macos")]
    macos::return_to_front_app();
}

// A clipboard manager re-taking the selection raises an event for unchanged text
#[cfg(any(target_os = "linux", test))]
fn follow_selection(
    mut next_event: impl FnMut() -> bool,
    mut read: impl FnMut() -> Option<String>,
    mut on_new: impl FnMut(&str),
) {
    let mut last = read();
    while next_event() {
        let text = read();
        if text != last {
            if let Some(text) = &text {
                on_new(text);
            }
            last = text;
        }
    }
}

#[cfg(test)]
mod tests {
    use risuko_core::paths::AppPaths;

    use super::*;

    const LINK: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn selection_events_report_only_new_text() {
        let prompted = |reads: &[Option<&str>]| {
            let mut events = reads.len() - 1;
            let mut reads = reads.iter();
            let mut seen = Vec::new();
            follow_selection(
                || {
                    let has_more = events > 0;
                    events = events.saturating_sub(1);
                    has_more
                },
                || reads.next().copied().flatten().map(str::to_string),
                |text| seen.push(text.to_string()),
            );
            seen
        };
        let (a, b) = (Some("a"), Some("b"));
        assert_eq!(prompted(&[a, a, b, b, None, b]), ["b", "b"]);
        assert_eq!(prompted(&[None, a]), ["a"]);
    }

    #[test]
    fn a_link_is_offered_once_and_never_when_risuko_copied_it() {
        let dir = tempfile::tempdir().expect("folder");
        let paths = AppPaths::with_root(dir.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).expect("boot");
        let (outside, commands) = Outside::new();
        let offers = Offers {
            core: core.clone(),
            outside,
            last: Arc::default(),
        };
        core.mark_clipboard_self_write(LINK.to_string());
        offers.offer(LINK);
        offers.offer(LINK);
        assert!(commands.try_recv().is_err());

        offers.offer("something else");
        offers.offer(LINK);
        offers.offer(LINK);
        assert_eq!(commands.try_recv(), Ok(Command::AskAboutLink(LINK.into())));
        assert!(commands.try_recv().is_err());
    }
}
