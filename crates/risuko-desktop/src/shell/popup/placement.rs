#[cfg(target_os = "linux")]
use gpui_kit::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui_kit::{
    point, px, App, Bounds, DisplayId, Pixels, Size, WindowBounds, WindowDecorations, WindowKind,
    WindowOptions,
};

const MARGIN_X: f64 = 10.0;
const MARGIN_Y: f64 = 6.0;

// In logical pixels, from the top left
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Area {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn of(bounds: Bounds<Pixels>) -> Self {
        let logical = |length: Pixels| f64::from(f32::from(length));
        Self::new(
            logical(bounds.origin.x),
            logical(bounds.origin.y),
            logical(bounds.size.width),
            logical(bounds.size.height),
        )
    }

    fn is_empty(self) -> bool {
        self.width <= 0.0 && self.height <= 0.0
    }
}

// The display with the tray icon, its usable part and the icon if the system tells
pub(super) struct Surroundings {
    pub display: Option<DisplayId>,
    pub work: Area,
    pub icon: Option<Area>,
}

const UNKNOWN_WORK: Area = Area::new(0.0, 28.0, 1440.0, 872.0);

pub(super) fn work_of(display: Option<&std::rc::Rc<dyn gpui_kit::PlatformDisplay>>) -> Area {
    display.map_or(UNKNOWN_WORK, |d| Area::of(d.visible_bounds()))
}

#[cfg(target_os = "macos")]
use super::macos::surroundings;

#[cfg(not(target_os = "macos"))]
fn surroundings(cx: &App) -> Surroundings {
    let anchor = crate::shell::tray::last_anchor(cx).filter(|icon| !icon.is_empty());
    let display = cx.primary_display().or_else(|| {
        let displays = cx.displays();
        let holds_icon = displays.iter().find(|d| {
            let area = Area::of(d.bounds());
            anchor.is_some_and(|icon| {
                icon.x >= area.x
                    && icon.x <= area.x + area.width
                    && icon.y >= area.y
                    && icon.y <= area.y + area.height
            })
        });
        holds_icon.cloned().or_else(|| displays.into_iter().next())
    });
    let work = work_of(display.as_ref());
    let icon = anchor.map(|icon| {
        // Wayland StatusNotifierItem coordinates are already logical pixels
        #[cfg(target_os = "linux")]
        if is_wayland() {
            return icon;
        }
        let width = display
            .as_ref()
            .map_or(work.width, |d| Area::of(d.bounds()).width);
        let guessed = if width > 0.0 && icon.x > width * 1.1 {
            2.0
        } else {
            1.0
        };
        let scale = crate::shell::windows::scale_factor(cx).unwrap_or(guessed);
        Area::new(
            icon.x / scale,
            icon.y / scale,
            icon.width / scale,
            icon.height / scale,
        )
    });
    Surroundings {
        display: display.map(|d| d.id()),
        work,
        icon,
    }
}

// Next to the icon, otherwise in the corner where trays usually are
fn origin(icon: Option<Area>, work: Area, window: (f64, f64), is_tray_below: bool) -> (f64, f64) {
    let (width, height) = window;
    let range = |from: f64, room: f64, size: f64, margin: f64| {
        if room >= size + margin * 2.0 {
            (from + margin, from + room - size - margin)
        } else {
            (from, (from + room - size).max(from))
        }
    };
    let (min_x, max_x) = range(work.x, work.width, width, MARGIN_X);
    let (min_y, max_y) = range(work.y, work.height, height, MARGIN_Y);
    let Some(icon) = icon.filter(|icon| !icon.is_empty()) else {
        return (max_x, if is_tray_below { max_y } else { min_y });
    };
    let x = (icon.x + icon.width / 2.0 - width / 2.0).clamp(min_x, max_x);
    let y = if is_in_top_half(icon, work) {
        (icon.y + icon.height).max(work.y) + MARGIN_Y
    } else {
        icon.y - height - MARGIN_Y
    };
    (x, y.clamp(min_y, max_y))
}

fn is_in_top_half(icon: Area, work: Area) -> bool {
    icon.y + icon.height / 2.0 < work.y + work.height / 2.0
}

fn window_size(size: Size<Pixels>) -> (f64, f64) {
    (
        f64::from(f32::from(size.width)),
        f64::from(f32::from(size.height)),
    )
}

pub(super) fn popup(size: Size<Pixels>, cx: &App) -> WindowOptions {
    let around = surroundings(cx);
    let tray_below = cfg!(target_os = "windows");
    let (x, y) = origin(around.icon, around.work, window_size(size), tray_below);
    let bounds = Bounds::new(point(px(x as f32), px(y as f32)), size);
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: around.display,
        window_decorations: Some(WindowDecorations::Client),
        kind: WindowKind::PopUp,
        titlebar: None,
        is_resizable: false,
        ..Default::default()
    }
}

#[cfg(target_os = "linux")]
fn is_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(target_os = "linux")]
fn layer_shell_anchor(
    icon: Option<Area>,
    work: Area,
    window: (f64, f64),
) -> (Anchor, (Pixels, Pixels, Pixels, Pixels)) {
    let none = px(0.);
    let Some(icon) = icon.filter(|icon| !icon.is_empty()) else {
        let margin = (none, px(MARGIN_X as f32), none, none);
        return (Anchor::TOP | Anchor::RIGHT, margin);
    };
    let (x, _) = origin(Some(icon), work, window, false);
    let left = px((x - work.x).max(MARGIN_X) as f32);
    let edge = if is_in_top_half(icon, work) {
        Anchor::TOP
    } else {
        Anchor::BOTTOM
    };
    (edge | Anchor::LEFT, (none, none, none, left))
}

// Wayland windows cannot be placed, a layer surface can
#[cfg(target_os = "linux")]
pub(super) fn layer_shell(namespace: &str, size: Size<Pixels>, cx: &App) -> Option<WindowOptions> {
    if !is_wayland() {
        return None;
    }
    let around = surroundings(cx);
    let (anchor, margin) = layer_shell_anchor(around.icon, around.work, window_size(size));
    Some(WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size,
        ))),
        // the output the margin was computed for, the compositor picks in the corner
        display_id: around.icon.and(around.display),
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
    })
}

#[cfg(test)]
mod tests {
    use super::{origin, Area, MARGIN_X, MARGIN_Y};

    const MAC_WORK: Area = Area::new(0.0, 37.0, 1512.0, 945.0);

    #[test]
    fn mac_top_right_tray_icon_clamps_to_right_edge() {
        let (x, y) = origin(
            Some(Area::new(1360.0, 0.0, 30.0, 37.0)),
            MAC_WORK,
            (376.0, 530.0),
            false,
        );
        assert_eq!(x, 1512.0 - 376.0 - MARGIN_X);
        assert_eq!(y, 37.0 + MARGIN_Y);
    }

    #[test]
    fn mac_fallback_without_icon_opens_at_top_right_edge() {
        let (x, y) = origin(None, MAC_WORK, (376.0, 530.0), false);
        assert_eq!(x, 1512.0 - 376.0 - MARGIN_X);
        assert_eq!(y, 37.0 + MARGIN_Y);
    }

    #[test]
    fn windows_bottom_taskbar_opens_above_icon() {
        let work = Area::new(0.0, 0.0, 1920.0, 1040.0);
        let (x, y) = origin(
            Some(Area::new(1780.0, 1040.0, 32.0, 40.0)),
            work,
            (376.0, 530.0),
            true,
        );
        assert_eq!(x, 1920.0 - 376.0 - MARGIN_X);
        assert_eq!(y, 1040.0 - 530.0 - MARGIN_Y);
    }

    #[test]
    fn oversized_popup_clamps_safely_to_work_origin() {
        let (x, y) = origin(
            Some(Area::new(500.0, 0.0, 20.0, 24.0)),
            Area::new(10.0, 25.0, 300.0, 300.0),
            (500.0, 600.0),
            false,
        );
        assert_eq!((x, y), (10.0, 25.0));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_defaults_to_top_right_without_anchor() {
        use super::{layer_shell_anchor, Anchor};
        use gpui_kit::px;

        let (anchor, margin) =
            layer_shell_anchor(None, Area::new(0.0, 0.0, 1920.0, 1080.0), (396.0, 540.0));
        assert_eq!(anchor, Anchor::TOP | Anchor::RIGHT);
        assert_eq!(margin, (px(0.), px(MARGIN_X as f32), px(0.), px(0.)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_aligns_horizontally_with_top_tray_click() {
        use super::{layer_shell_anchor, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_anchor(
            Some(Area::new(1400.0, 14.0, 1.0, 1.0)),
            Area::new(0.0, 0.0, 1920.0, 1080.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!(margin.0, px(0.));
        assert_eq!(margin.3, px(1202.5));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_anchors_bottom_for_bottom_bar_click() {
        use super::{layer_shell_anchor, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_anchor(
            Some(Area::new(1880.0, 1060.0, 1.0, 1.0)),
            Area::new(0.0, 0.0, 1920.0, 1080.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::BOTTOM | Anchor::LEFT);
        assert_eq!(margin.2, px(0.));
        assert_eq!(margin.3, px(1920.0 - 396.0 - MARGIN_X as f32));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_layer_shell_converts_secondary_output_global_x_to_output_local_margin() {
        use super::{layer_shell_anchor, Anchor};
        use gpui_kit::px;

        let (anchor, margin) = layer_shell_anchor(
            Some(Area::new(3000.0, 14.0, 1.0, 1.0)),
            Area::new(2560.0, 0.0, 1280.0, 800.0),
            (396.0, 540.0),
        );
        assert_eq!(anchor, Anchor::TOP | Anchor::LEFT);
        assert_eq!(margin.0, px(0.));
        assert_eq!(margin.3, px(242.5));
    }
}
