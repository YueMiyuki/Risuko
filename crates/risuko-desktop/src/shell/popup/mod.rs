#[cfg(target_os = "macos")]
mod macos;
pub(super) mod placement;

use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use gpui_kit::layer_shell::LayerShellNotSupportedError;
use gpui_kit::{
    px, size, AnyWindowHandle, App, AppContext as _, Entity, Global, Render, Size, Window,
    WindowOptions,
};

use super::{os_services, windows};
use crate::ui::clip_prompt::ClipPrompt;
use crate::ui::flyout::Flyout;
use crate::ui::shared::prefs;

const JUST_LEFT: Duration = Duration::from_millis(250);

#[derive(Default)]
struct Popups {
    flyout: Option<AnyWindowHandle>,
    flyout_left_at: Option<Instant>,
    prompt: Option<AnyWindowHandle>,
}

impl Global for Popups {}

fn close(handle: Option<AnyWindowHandle>, cx: &mut App) -> bool {
    let Some(handle) = handle else {
        return false;
    };
    let is_closed = cx
        .update_window(handle, |_, window, _| window.remove_window())
        .is_ok();
    let run_mode = prefs(cx).run_mode();
    os_services::set_macos_activation_policy(run_mode, windows::is_main_open(cx));
    is_closed
}

pub fn toggle_flyout(cx: &mut App) {
    let popups = cx.default_global::<Popups>();
    let just_left = popups.flyout_left_at.take();
    let open = popups.flyout.take();
    if close(open, cx) || just_left.is_some_and(|at| at.elapsed() < JUST_LEFT) {
        return;
    }
    let size = size(px(360.), px(520.));
    let opened = open_popup("risuko-flyout", size, cx, |window, cx| {
        cx.new(|cx| Flyout::new(window, cx))
    });
    cx.default_global::<Popups>().flyout = opened;
}

// The click on the tray icon that takes the focus away must not open it again
pub fn flyout_lost_focus(cx: &mut App) {
    cx.default_global::<Popups>().flyout_left_at = Some(Instant::now());
    // the flyout tells this from inside its own update, where it cannot be removed
    cx.defer(close_flyout);
}

pub fn close_flyout(cx: &mut App) {
    let open = cx.default_global::<Popups>().flyout.take();
    close(open, cx);
}

pub fn ask_about_link(link: String, cx: &mut App) {
    if !prefs(cx).terms_accepted() {
        return;
    }
    forget_link(cx);
    let size = size(px(380.), px(136.));
    let opened = open_popup("risuko-clip-prompt", size, cx, |window, cx| {
        let link = link.clone();
        cx.new(|cx| ClipPrompt::new(link, window, cx))
    });
    cx.default_global::<Popups>().prompt = opened;
}

pub fn forget_link(cx: &mut App) {
    let open = cx.default_global::<Popups>().prompt.take();
    close(open, cx);
}

fn open_popup<V: Render>(
    namespace: &str,
    size: Size<gpui_kit::Pixels>,
    cx: &mut App,
    mut build: impl FnMut(&mut Window, &mut App) -> Entity<V>,
) -> Option<AnyWindowHandle> {
    let mut open = |options: WindowOptions, cx: &mut App| {
        gpui_kit::open_window(options, cx, &mut build).map(|(handle, _)| handle)
    };
    #[cfg(target_os = "linux")]
    let opened = match placement::layer_shell(namespace, size, cx) {
        Some(options) => open(options, cx).or_else(|err| {
            if err.downcast_ref::<LayerShellNotSupportedError>().is_none() {
                return Err(err);
            }
            tracing::debug!("No layer shell here, opening a popup window");
            open(placement::popup(size, cx), cx)
        }),
        None => open(placement::popup(size, cx), cx),
    };
    #[cfg(not(target_os = "linux"))]
    let opened = open(placement::popup(size, cx), cx);
    match opened {
        Ok(handle) => {
            let _ = cx.update_window(handle, |_, window, cx| {
                windows::note_scale(window, cx);
                window.activate_window();
            });
            Some(handle)
        }
        Err(err) => {
            tracing::error!("Could not open {namespace}: {err}");
            None
        }
    }
}
