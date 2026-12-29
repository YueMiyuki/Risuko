use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, Context, Global, Pixels,
    TitlebarOptions, WeakEntity, Window, WindowBounds, WindowOptions,
};
#[cfg(target_os = "macos")]
use objc2::rc::Retained;
#[cfg(target_os = "macos")]
use objc2_app_kit::NSView;
#[cfg(target_os = "macos")]
use objc2_quartz_core::CAMetalLayer;
#[cfg(target_os = "macos")]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[cfg(target_os = "linux")]
use super::clipboard_watcher;
use super::updater::UpdateInfo;
use super::{os_services, Command};
use crate::ui::frame::{SavedPlace, Workspace};
use crate::ui::shared::prefs;

#[derive(Default)]
struct MainWindow {
    open: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
    bounds: Option<Bounds<Pixels>>,
    saved: Option<SavedPlace>,
    update: Option<UpdateInfo>,
    #[cfg(not(target_os = "macos"))]
    scale: Option<f64>,
}

impl Global for MainWindow {}

pub fn is_main_open(cx: &App) -> bool {
    let main = cx
        .try_global::<MainWindow>()
        .and_then(|main| main.open.as_ref());
    main.is_some_and(|(_, view)| view.upgrade().is_some())
}

pub fn on_main(cx: &mut App, act: impl FnOnce(&mut Window, &mut App)) {
    let open = cx
        .try_global::<MainWindow>()
        .and_then(|main| main.open.clone());
    if let Some((handle, _)) = open {
        let _ = cx.update_window(handle, |_, window, cx| act(window, cx));
    }
}

pub fn on_workspace(
    cx: &mut App,
    act: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    let open = cx
        .try_global::<MainWindow>()
        .and_then(|main| main.open.clone());
    if let Some((handle, view)) = open {
        let _ = cx.update_window(handle, |_, window, cx| {
            let _ = view.update(cx, |view, cx| act(view, window, cx));
        });
    }
}

pub fn keep_update(update: UpdateInfo, cx: &mut App) {
    cx.default_global::<MainWindow>().update = Some(update);
}

// Tray positions come in physical pixels except on macOS
#[cfg(not(target_os = "macos"))]
pub fn scale_factor(cx: &App) -> Option<f64> {
    cx.try_global::<MainWindow>()?.scale
}

#[cfg(not(target_os = "macos"))]
pub fn settle(window: &Window, cx: &mut App) {
    let scale = f64::from(window.scale_factor());
    if scale > 0. {
        cx.default_global::<MainWindow>().scale = Some(scale);
    }
}

#[cfg(target_os = "macos")]
fn layer(window: &Window) -> Option<Retained<CAMetalLayer>> {
    let handle = HasWindowHandle::window_handle(window).ok()?.as_raw();
    let RawWindowHandle::AppKit(handle) = handle else {
        return None;
    };
    // SAFETY: the view lives as long as the window borrowed here
    let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    view.layer()?.downcast::<CAMetalLayer>().ok()
}

// Two pictures the size of the window are enough here, gpui keeps three
#[cfg(target_os = "macos")]
pub fn settle(window: &Window, _: &App) {
    if let Some(layer) = layer(window) {
        layer.setMaximumDrawableCount(2);
    }
}

// The layer drops every picture that is not on screen when this setting changes
#[cfg(target_os = "macos")]
pub fn release_spare_picture(window: &Window) {
    if let Some(layer) = layer(window) {
        layer.setFramebufferOnly(true);
        layer.setFramebufferOnly(false);
    }
}

pub fn open_main(cx: &mut App) {
    os_services::set_macos_activation_policy(prefs(cx).run_mode(), true);
    cx.activate(true);
    if is_main_open(cx) {
        on_main(cx, |window, _| window.activate_window());
        return;
    }

    let bounds = cx.default_global::<MainWindow>().bounds;
    let bounds = bounds.unwrap_or_else(|| Bounds::centered(None, size(px(1024.), px(768.)), cx));
    make_main(bounds, cx);
}

pub fn make_main(bounds: Bounds<Pixels>, cx: &mut App) -> Option<AnyWindowHandle> {
    let saved = cx.default_global::<MainWindow>().saved.take();
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(478.), px(420.))),
        app_id: Some("app.risuko.Risuko".to_string()),
        titlebar: Some(TitlebarOptions {
            title: Some("Risuko".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(18.), px(18.))),
        }),
        app_owns_titlebar_drag: true,
        ..WindowOptions::default()
    };
    let opened = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Workspace::new(saved.unwrap_or_default(), window, cx))
    });
    let (handle, view) = match opened {
        Ok(opened) => opened,
        Err(err) => {
            tracing::error!("Could not open the main window: {err}");
            return None;
        }
    };
    let main = cx.default_global::<MainWindow>();
    main.open = Some((handle, view.downgrade()));
    if let Some(update) = main.update.take() {
        Command::OfferUpdate(update).send(cx);
    }
    let _ = cx.update_window(handle, |_, window, cx| {
        settle(window, cx);
        window.on_window_should_close(cx, |window, cx| {
            let may_close = prefs(cx).terms_accepted();
            if may_close {
                forget_main(window, cx);
            } else {
                Command::QuitNow.send(cx);
            }
            may_close
        });
        window.activate_window();
    });
    #[cfg(target_os = "linux")]
    check_clipboard_on_focus(handle, &view, cx);
    Some(handle)
}

#[cfg(target_os = "linux")]
fn check_clipboard_on_focus(
    handle: AnyWindowHandle,
    view: &gpui_kit::Entity<Workspace>,
    cx: &mut App,
) {
    let _ = cx.update_window(handle, |_, window, cx| {
        view.update(cx, |_, cx| {
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    clipboard_watcher::check_on_focus(cx);
                }
            })
            .detach();
        });
    });
    clipboard_watcher::check_on_focus(cx);
}

fn forget_main(window: &Window, cx: &mut App) {
    let bounds = window.bounds();
    let main = cx.default_global::<MainWindow>();
    main.bounds = Some(bounds);
    let view = main.open.take().and_then(|(_, view)| view.upgrade());
    if let Some(view) = view {
        let saved = view.read(cx).place(cx);
        cx.default_global::<MainWindow>().saved = Some(saved);
    }
    os_services::set_macos_activation_policy(prefs(cx).run_mode(), false);
}

pub fn close_main(cx: &mut App) {
    on_main(cx, |window, cx| {
        forget_main(window, cx);
        window.remove_window();
    });
}
