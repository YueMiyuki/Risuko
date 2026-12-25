use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
use gpui_kit::layer_shell::{
    Anchor, KeyboardInteractivity, Layer, LayerShellNotSupportedError, LayerShellOptions,
};
use gpui_kit::{
    point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, DisplayId, Entity, Global,
    Pixels, Render, Size, Window, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};

use super::{os_services, tray, windows};
use crate::ui::clip_prompt::ClipPrompt;
use crate::ui::flyout::Flyout;
use crate::ui::shared::prefs;

const POPUP_MARGIN_X: f64 = 10.0;
const POPUP_MARGIN_Y: f64 = 6.0;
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
    let policy = prefs(cx).run_mode();
    os_services::set_macos_activation_policy(policy, windows::is_main_open(cx));
    is_closed
}

pub fn toggle_flyout(cx: &mut App) {
    let popups = cx.default_global::<Popups>();
    let just_left = popups.flyout_left_at.take();
    let open = popups.flyout.take();
    if close(open, cx) || just_left.is_some_and(|at| at.elapsed() < JUST_LEFT) {
        return;
    }
    let opened = open_popup(
        "risuko-flyout",
        size(px(360.), px(520.)),
        cx,
        |window, cx| cx.new(|cx| Flyout::new(window, cx)),
    );
    match opened {
        Ok((handle, _)) => {
            cx.default_global::<Popups>().flyout = Some(handle);
            let _ = cx.update_window(handle, |_, window, cx| {
                windows::note_scale(window, cx);
                window.activate_window();
            });
        }
        Err(err) => tracing::error!("Could not open the quick panel: {err}"),
    }
}

// The click on the tray icon that takes the focus away must not open it again
pub fn flyout_lost_focus(cx: &mut App) {
    cx.default_global::<Popups>().flyout_left_at = Some(Instant::now());
    close_flyout(cx);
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
    let opened = open_popup(
        "risuko-clip-prompt",
        size(px(380.), px(136.)),
        cx,
        |window, cx| {
            let link = link.clone();
            cx.new(|cx| ClipPrompt::new(link, window, cx))
        },
    );
    match opened {
        Ok((handle, _)) => {
            cx.default_global::<Popups>().prompt = Some(handle);
            let _ = cx.update_window(handle, |_, window, cx| {
                windows::note_scale(window, cx);
                window.activate_window();
            });
        }
        Err(err) => tracing::error!("Could not open the link prompt: {err}"),
    }
}

pub fn forget_link(cx: &mut App) {
    let open = cx.default_global::<Popups>().prompt.take();
    close(open, cx);
}

fn popup_origin(
    icon: Option<(f64, f64, f64, f64)>,
    work: (f64, f64, f64, f64),
    win: (f64, f64),
    bottom_default: bool,
) -> (f64, f64) {
    let (wa_x, wa_y, wa_w, wa_h) = work;
    let (win_w, win_h) = win;

    let (min_x, max_x) = if wa_w >= win_w + POPUP_MARGIN_X * 2.0 {
        (wa_x + POPUP_MARGIN_X, wa_x + wa_w - win_w - POPUP_MARGIN_X)
    } else {
        (wa_x, (wa_x + wa_w - win_w).max(wa_x))
    };
    let (min_y, max_y) = if wa_h >= win_h + POPUP_MARGIN_Y * 2.0 {
        (wa_y + POPUP_MARGIN_Y, wa_y + wa_h - win_h - POPUP_MARGIN_Y)
    } else {
        (wa_y, (wa_y + wa_h - win_h).max(wa_y))
    };

    if let Some((ix, iy, iw, ih)) = icon.filter(|(_, _, w, h)| *w > 0.0 || *h > 0.0) {
        let icon_center_x = ix + iw / 2.0;
        let icon_center_y = iy + ih / 2.0;
        let in_top_half = icon_center_y < wa_y + wa_h / 2.0;
        let x = (icon_center_x - win_w / 2.0).clamp(min_x, max_x);
        let raw_y = if in_top_half {
            (iy + ih).max(wa_y) + POPUP_MARGIN_Y
        } else {
            iy - win_h - POPUP_MARGIN_Y
        };
        (x, raw_y.clamp(min_y, max_y))
    } else {
        let y = if bottom_default { max_y } else { min_y };
        (max_x, y)
    }
}

#[cfg(not(target_os = "macos"))]
type PopupWorkAndIcon = (
    Option<DisplayId>,
    (f64, f64, f64, f64),
    Option<(f64, f64, f64, f64)>,
);

#[cfg(not(target_os = "macos"))]
fn non_macos_popup_work_and_icon(cx: &App) -> PopupWorkAndIcon {
    let raw_anchor = tray::last_tray_anchor(cx).filter(|a| a.width > 0.0 || a.height > 0.0);
    let primary = cx.primary_display().or_else(|| {
        let displays = cx.displays();
        if let Some(a) = raw_anchor {
            if let Some(found) = displays.iter().find(|d| {
                let b = d.bounds();
                let bx = f64::from(f32::from(b.origin.x));
                let by = f64::from(f32::from(b.origin.y));
                let bw = f64::from(f32::from(b.size.width));
                let bh = f64::from(f32::from(b.size.height));
                a.x >= bx && a.x <= bx + bw && a.y >= by && a.y <= by + bh
            }) {
                return Some(found.clone());
            }
        }
        displays.into_iter().next()
    });
    let display_id = primary.as_ref().map(|d| d.id());
    let work = primary
        .as_ref()
        .map(|d| {
            let vb = d.visible_bounds();
            (
                f64::from(f32::from(vb.origin.x)),
                f64::from(f32::from(vb.origin.y)),
                f64::from(f32::from(vb.size.width)),
                f64::from(f32::from(vb.size.height)),
            )
        })
        .unwrap_or((0.0, 28.0, 1440.0, 872.0));

    let icon = raw_anchor.map(|a| {
        #[cfg(target_os = "linux")]
        if is_wayland_session() {
            // Wayland StatusNotifierItem coordinates are already logical pixels
            return (a.x, a.y, a.width, a.height);
        }
        let disp_w = primary
            .as_ref()
            .map(|d| f64::from(f32::from(d.bounds().size.width)))
            .unwrap_or(work.2);
        let fallback_scale = if disp_w > 0.0 && a.x > disp_w * 1.1 {
            2.0
        } else {
            1.0
        };
        let scale = super::windows::scale_factor(cx).unwrap_or(fallback_scale);
        (a.x / scale, a.y / scale, a.width / scale, a.height / scale)
    });

    (display_id, work, icon)
}

fn popup_window_placement(win_size: Size<Pixels>, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
    let win_w = f64::from(f32::from(win_size.width));
    let win_h = f64::from(f32::from(win_size.height));

    #[cfg(target_os = "macos")]
    {
        if let Some(anchor) = tray::macos_popup_screen_and_anchor(cx) {
            let target_id =
                (anchor.display_id != 0).then(|| DisplayId::new(u64::from(anchor.display_id)));
            let display_id = target_id
                .and_then(|id| {
                    cx.displays()
                        .into_iter()
                        .find(|d| d.id() == id)
                        .map(|d| d.id())
                })
                .or_else(|| cx.primary_display().map(|d| d.id()));
            let (x, y) = popup_origin(anchor.icon, anchor.work, (win_w, win_h), false);
            return (
                display_id,
                Bounds::new(point(px(x as f32), px(y as f32)), win_size),
            );
        }
        let primary = cx.primary_display();
        let display_id = primary.as_ref().map(|d| d.id());
        let work = primary
            .as_ref()
            .map(|d| {
                let vb = d.visible_bounds();
                (
                    f64::from(f32::from(vb.origin.x)),
                    f64::from(f32::from(vb.origin.y)),
                    f64::from(f32::from(vb.size.width)),
                    f64::from(f32::from(vb.size.height)),
                )
            })
            .unwrap_or((0.0, 28.0, 1440.0, 872.0));
        let (x, y) = popup_origin(None, work, (win_w, win_h), false);
        (
            display_id,
            Bounds::new(point(px(x as f32), px(y as f32)), win_size),
        )
    }

    #[cfg(not(target_os = "macos"))]
    {
        let (display_id, work, icon) = non_macos_popup_work_and_icon(cx);
        let (x, y) = popup_origin(icon, work, (win_w, win_h), cfg!(target_os = "windows"));
        (
            display_id,
            Bounds::new(point(px(x as f32), px(y as f32)), win_size),
        )
    }
}

#[cfg(target_os = "linux")]
fn is_wayland_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(target_os = "linux")]
fn layer_shell_placement(
    icon: Option<(f64, f64, f64, f64)>,
    work: (f64, f64, f64, f64),
    win: (f64, f64),
) -> (Anchor, (Pixels, Pixels, Pixels, Pixels)) {
    let (wa_x, wa_y, _, wa_h) = work;
    let Some((ix, iy, iw, ih)) = icon.filter(|(_, _, w, h)| *w > 0.0 || *h > 0.0) else {
        return (
            Anchor::TOP | Anchor::RIGHT,
            (px(0.), px(POPUP_MARGIN_X as f32), px(0.), px(0.)),
        );
    };
    let (ox, _) = popup_origin(Some((ix, iy, iw, ih)), work, win, false);
    let left_margin = (ox - wa_x).max(POPUP_MARGIN_X);
    let in_top_half = iy + ih / 2.0 < wa_y + wa_h / 2.0;
    if in_top_half {
        (
            Anchor::TOP | Anchor::LEFT,
            (px(0.), px(0.), px(0.), px(left_margin as f32)),
        )
    } else {
        (
            Anchor::BOTTOM | Anchor::LEFT,
            (px(0.), px(0.), px(0.), px(left_margin as f32)),
        )
    }
}

#[cfg(target_os = "linux")]
fn wayland_layer_shell_opts(namespace: &str, win_size: Size<Pixels>, cx: &App) -> WindowOptions {
    let (display_id, work, icon) = non_macos_popup_work_and_icon(cx);
    let win = (
        f64::from(f32::from(win_size.width)),
        f64::from(f32::from(win_size.height)),
    );
    let (anchor, margin) = layer_shell_placement(icon, work, win);
    // Match the output whose work area computed left_margin; let the compositor pick when anchored to top-right
    let target_display = if icon.is_some() { display_id } else { None };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            win_size,
        ))),
        display_id: target_display,
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some("app.risuko.Risuko".to_string()),
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: namespace.to_string(),
            layer: Layer::Overlay,
            anchor,
            exclusive_zone: None,
            exclusive_edge: None,
            margin: Some(margin),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
        }),
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    }
}

fn popup_window_opts(win_size: Size<Pixels>, cx: &App) -> WindowOptions {
    let (display_id, bounds) = popup_window_placement(win_size, cx);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id,
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    }
}

fn open_popup<V: Render>(
    namespace: &str,
    win_size: Size<Pixels>,
    cx: &mut App,
    mut build: impl FnMut(&mut Window, &mut App) -> Entity<V>,
) -> gpui_kit::Result<(AnyWindowHandle, Entity<V>)> {
    #[cfg(target_os = "linux")]
    if is_wayland_session() {
        let opts = wayland_layer_shell_opts(namespace, win_size, cx);
        match gpui_kit::open_window(opts, cx, &mut build) {
            Ok(pair) => return Ok(pair),
            Err(err) if err.downcast_ref::<LayerShellNotSupportedError>().is_some() => {
                tracing::debug!("LayerShell not supported by compositor, falling back to PopUp");
            }
            Err(err) => return Err(err),
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = namespace;
    gpui_kit::open_window(popup_window_opts(win_size, cx), cx, &mut build)
}

#[cfg(test)]
mod tests {
    use super::{popup_origin, POPUP_MARGIN_X, POPUP_MARGIN_Y};

    const MAC_WORK: (f64, f64, f64, f64) = (0.0, 37.0, 1512.0, 945.0);

    #[test]
    fn mac_top_right_tray_icon_clamps_to_right_edge() {
        let (x, y) = popup_origin(
            Some((1360.0, 0.0, 30.0, 37.0)),
            MAC_WORK,
            (376.0, 530.0),
            false,
        );
        assert_eq!(x, 1512.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 37.0 + POPUP_MARGIN_Y);
    }

    #[test]
    fn mac_fallback_without_icon_opens_at_top_right_edge() {
        let (x, y) = popup_origin(None, MAC_WORK, (376.0, 530.0), false);
        assert_eq!(x, 1512.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 37.0 + POPUP_MARGIN_Y);
    }

    #[test]
    fn windows_bottom_taskbar_opens_above_icon() {
        let work = (0.0, 0.0, 1920.0, 1040.0);
        let (x, y) = popup_origin(
            Some((1780.0, 1040.0, 32.0, 40.0)),
            work,
            (376.0, 530.0),
            true,
        );
        assert_eq!(x, 1920.0 - 376.0 - POPUP_MARGIN_X);
        assert_eq!(y, 1040.0 - 530.0 - POPUP_MARGIN_Y);
    }

    #[test]
    fn oversized_popup_clamps_safely_to_work_origin() {
        let (x, y) = popup_origin(
            Some((500.0, 0.0, 20.0, 24.0)),
            (10.0, 25.0, 300.0, 300.0),
            (500.0, 600.0),
            false,
        );
        assert_eq!((x, y), (10.0, 25.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_defaults_to_top_right_without_anchor() {
        use super::{layer_shell_placement, Anchor};
        use gpui_kit::px;

        let (anchor, margin) =
            layer_shell_placement(None, (0.0, 0.0, 1920.0, 1080.0), (396.0, 540.0));
        assert_eq!(anchor, Anchor::TOP | Anchor::RIGHT);
        assert_eq!(margin, (px(0.), px(POPUP_MARGIN_X as f32), px(0.), px(0.)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_aligns_horizontally_with_top_tray_click() {
        use super::{layer_shell_placement, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_placement(
            Some((1400.0, 14.0, 1.0, 1.0)),
            (0.0, 0.0, 1920.0, 1080.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!(margin.0, px(0.));
        assert_eq!(margin.3, px(1202.5));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_anchors_bottom_for_bottom_bar_click() {
        use super::{layer_shell_placement, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_placement(
            Some((1880.0, 1060.0, 1.0, 1.0)),
            (0.0, 0.0, 1920.0, 1080.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::BOTTOM | Anchor::LEFT);
        assert_eq!(margin.2, px(0.));
        assert_eq!(margin.3, px(1920.0 - 396.0 - POPUP_MARGIN_X as f32));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_converts_secondary_output_global_x_to_output_local_margin() {
        use super::{layer_shell_placement, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_placement(
            Some((3000.0, 14.0, 1.0, 1.0)),
            (2560.0, 0.0, 1280.0, 800.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!(margin.0, px(0.));
        assert_eq!(margin.3, px(242.5));
    }
}
