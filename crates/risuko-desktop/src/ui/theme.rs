use std::sync::{Arc, LazyLock};

use gpui_kit::base::LayoutDirection;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::Edges;
use gpui_kit::{
    point, px, rems, rgb, rgba, Anchor, App, BoxShadow, FontFeatures, Hsla, Rems, Window,
    WindowAppearance,
};
use risuko_core::i18n;
use serde_json::Value;

use super::toast::ToastKind;

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

pub fn tabular_nums() -> FontFeatures {
    TABULAR_NUMS.clone()
}

pub fn font_scale(cx: &App) -> f32 {
    (f32::from(Theme::global(cx).font_size) / 14.0).clamp(0.85, 1.35)
}

pub fn sp(px_at_default: f32) -> Rems {
    rems(px_at_default / 16.0)
}

pub fn sync_window_rem_size(window: &mut Window, cx: &App) {
    let target = px(16.0 * font_scale(cx));
    if (f32::from(window.rem_size()) - f32::from(target)).abs() > 0.01 {
        window.set_rem_size(target);
    }
}

pub fn mono_font_family() -> &'static str {
    font_family_for_pref("mono")
}

#[derive(Debug, Clone, Copy)]
pub struct RisukoPalette {
    pub is_dark: bool,
    pub primary: Hsla,
    pub primary_fg: Hsla,
    pub primary_hover: Hsla,
    pub primary_active: Hsla,
    pub primary_soft: Hsla,
    pub primary_soft_hover: Hsla,
    pub primary_soft_active: Hsla,
    pub primary_selected_border: Hsla,
    pub bg: Hsla,
    pub surface_1: Hsla,
    pub surface_2: Hsla,
    pub card: Hsla,
    pub popover: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_1: Hsla,
    pub text_2: Hsla,
    pub text_3: Hsla,
    pub success: Hsla,
    pub success_soft: Hsla,
    pub warning: Hsla,
    pub warning_soft: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub danger_hover: Hsla,
    pub danger_active: Hsla,
    pub status_active: Hsla,
    pub status_waiting: Hsla,
    pub status_complete: Hsla,
    pub status_error: Hsla,
    pub status_seeding: Hsla,
    pub status_scheduled: Hsla,
    pub graphic: [Hsla; 5],
    pub graphic_outline: Hsla,
    pub graphic_bg: Hsla,
}

impl RisukoPalette {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            primary: rgb(0x619eff).into(),
            primary_fg: rgb(0xffffff).into(),
            primary_hover: rgb(0x578ee6).into(),
            primary_active: rgb(0x5082d1).into(),
            primary_soft: rgba(0x619eff1a).into(),
            primary_soft_hover: rgba(0x619eff2b).into(),
            primary_soft_active: rgba(0x619eff3b).into(),
            primary_selected_border: rgba(0x619eff59).into(),
            bg: rgb(0xffffff).into(),
            surface_1: rgb(0xf8f8f9).into(),
            surface_2: rgb(0xf0f0f2).into(),
            card: rgb(0xffffff).into(),
            popover: rgb(0xffffff).into(),
            border: rgba(0x00000012).into(),
            border_strong: rgba(0x00000024).into(),
            text_1: rgb(0x17181a).into(),
            text_2: rgb(0x5c5f66).into(),
            text_3: rgb(0x9498a1).into(),
            success: rgb(0x22c55e).into(),
            success_soft: rgba(0x22c55e24).into(),
            warning: rgb(0xf59e0b).into(),
            warning_soft: rgba(0xf59e0b24).into(),
            danger: rgb(0xef4444).into(),
            danger_soft: rgba(0xef444424).into(),
            danger_hover: rgb(0xdc2626).into(),
            danger_active: rgb(0xb91c1c).into(),
            status_active: rgb(0x619eff).into(),
            status_waiting: rgb(0xf59e0b).into(),
            status_complete: rgb(0x22c55e).into(),
            status_error: rgb(0xef4444).into(),
            status_seeding: rgb(0xa78bfa).into(),
            status_scheduled: rgb(0x38bdf8).into(),
            graphic: [
                rgb(0xebedf0).into(),
                rgb(0x9be9a8).into(),
                rgb(0x40c463).into(),
                rgb(0x30a14e).into(),
                rgb(0x39d353).into(),
            ],
            graphic_outline: rgba(0x1b1f230f).into(),
            graphic_bg: gpui_kit::transparent_black(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            primary: rgb(0x619eff).into(),
            primary_fg: rgb(0xffffff).into(),
            primary_hover: rgb(0x74aaff).into(),
            primary_active: rgb(0x84b3ff).into(),
            primary_soft: rgba(0x619eff24).into(),
            primary_soft_hover: rgba(0x619eff36).into(),
            primary_soft_active: rgba(0x619eff48).into(),
            primary_selected_border: rgba(0x619eff59).into(),
            bg: rgb(0x111111).into(),
            surface_1: rgb(0x161616).into(),
            surface_2: rgb(0x1e1e1e).into(),
            card: rgb(0x161616).into(),
            popover: rgb(0x1e1e1e).into(),
            border: rgba(0xffffff14).into(),
            border_strong: rgba(0xffffff29).into(),
            text_1: rgb(0xececec).into(),
            text_2: rgb(0xa3a3a3).into(),
            text_3: rgb(0x6f6f6f).into(),
            success: rgb(0x22c55e).into(),
            success_soft: rgba(0x22c55e26).into(),
            warning: rgb(0xf59e0b).into(),
            warning_soft: rgba(0xf59e0b26).into(),
            danger: rgb(0xef4444).into(),
            danger_soft: rgba(0xef444426).into(),
            danger_hover: rgb(0xf87171).into(),
            danger_active: rgb(0xdc2626).into(),
            status_active: rgb(0x619eff).into(),
            status_waiting: rgb(0xf59e0b).into(),
            status_complete: rgb(0x22c55e).into(),
            status_error: rgb(0xef4444).into(),
            status_seeding: rgb(0xa78bfa).into(),
            status_scheduled: rgb(0x38bdf8).into(),
            graphic: [
                rgb(0x080808).into(),
                rgb(0x0e4429).into(),
                rgb(0x006d32).into(),
                rgb(0x26a641).into(),
                rgb(0x39d353).into(),
            ],
            graphic_outline: rgba(0xffffff0a).into(),
            graphic_bg: rgb(0x161616).into(),
        }
    }

    pub fn current(cx: &App) -> Self {
        if Theme::global(cx).is_dark() {
            Self::dark()
        } else {
            Self::light()
        }
    }

    pub fn badge_fg(self, kind: ToastKind) -> Hsla {
        if self.is_dark {
            match kind {
                ToastKind::Success => rgb(0x9de7b2).into(),
                ToastKind::Error => rgb(0xffb4b4).into(),
                ToastKind::Warning => rgb(0xfbbf24).into(),
                ToastKind::Info => rgb(0x7dd3fc).into(),
            }
        } else {
            match kind {
                ToastKind::Success => rgb(0x256f38).into(),
                ToastKind::Error => rgb(0xa33232).into(),
                ToastKind::Warning => rgb(0xb45309).into(),
                ToastKind::Info => rgb(0x075985).into(),
            }
        }
    }

    pub fn shadow_2(self) -> Vec<BoxShadow> {
        let alpha = if self.is_dark { 0.4 } else { 0.08 };
        vec![BoxShadow {
            color: gpui_kit::hsla(0., 0., 0., alpha),
            offset: point(px(0.), px(4.)),
            blur_radius: px(16.),
            spread_radius: px(0.),
            inset: false,
        }]
    }

    pub fn toast_colors(self, kind: ToastKind) -> (Hsla, Hsla, Hsla) {
        if self.is_dark {
            match kind {
                ToastKind::Success => (
                    rgb(0x001f0f).into(),
                    rgb(0x003d1c).into(),
                    rgb(0x59f3a6).into(),
                ),
                ToastKind::Info => (
                    rgb(0x001429).into(),
                    rgb(0x002952).into(),
                    rgb(0x70b8ff).into(),
                ),
                ToastKind::Warning => (
                    rgb(0x1f1500).into(),
                    rgb(0x3d2900).into(),
                    rgb(0xf3cf58).into(),
                ),
                ToastKind::Error => (
                    rgb(0x2d0607).into(),
                    rgb(0x4d0408).into(),
                    rgb(0xff9ea1).into(),
                ),
            }
        } else {
            match kind {
                ToastKind::Success => (
                    rgb(0xecfdf3).into(),
                    rgb(0xd3fde5).into(),
                    rgb(0x008a2e).into(),
                ),
                ToastKind::Info => (
                    rgb(0xf0f8ff).into(),
                    rgb(0xd3e0fd).into(),
                    rgb(0x0973dc).into(),
                ),
                ToastKind::Warning => (
                    rgb(0xfffcf0).into(),
                    rgb(0xfdf5d3).into(),
                    rgb(0xdc7609).into(),
                ),
                ToastKind::Error => (
                    rgb(0xfff0f0).into(),
                    rgb(0xffe0e1).into(),
                    rgb(0xe60000).into(),
                ),
            }
        }
    }
}

pub fn resolve_theme_mode(theme_pref: &str, appearance: WindowAppearance) -> ThemeMode {
    match theme_pref.trim().to_ascii_lowercase().as_str() {
        "dark" => ThemeMode::Dark,
        "light" => ThemeMode::Light,
        _ => match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        },
    }
}

pub fn font_family_for_pref(pref: &str) -> &'static str {
    match pref.trim().to_ascii_lowercase().as_str() {
        "rounded" => {
            #[cfg(target_os = "macos")]
            {
                "SF Pro Rounded"
            }
            #[cfg(target_os = "windows")]
            {
                "Segoe UI"
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                "DejaVu Sans"
            }
        }
        "serif" => "Georgia",
        "mono" => {
            #[cfg(target_os = "macos")]
            {
                "Menlo"
            }
            #[cfg(target_os = "windows")]
            {
                "Consolas"
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                "monospace"
            }
        }
        _ => ".SystemUIFont",
    }
}

pub fn font_size_for_pref(pref: &str) -> f32 {
    match pref.trim().to_ascii_lowercase().as_str() {
        "small" => 13.0,
        "large" => 15.0,
        "extra-large" => 16.0,
        _ => 14.0,
    }
}

pub fn apply_risuko_theme(cfg: &Value, appearance: WindowAppearance, cx: &mut App) {
    let theme_pref = cfg.get("theme").and_then(Value::as_str).unwrap_or("auto");
    let font_pref = cfg
        .get("font-family")
        .and_then(Value::as_str)
        .unwrap_or("system");
    let size_pref = cfg
        .get("font-size")
        .and_then(Value::as_str)
        .unwrap_or("default");
    let locale = cfg.get("locale").and_then(Value::as_str).unwrap_or("auto");

    let mode = resolve_theme_mode(theme_pref, appearance);
    Theme::change(mode, None, cx);

    let palette = if mode.is_dark() {
        RisukoPalette::dark()
    } else {
        RisukoPalette::light()
    };

    Theme::update(cx, |theme| {
        theme.colors.background = palette.bg;
        theme.colors.foreground = palette.text_1;
        theme.colors.muted = palette.surface_2;
        theme.colors.muted_foreground = palette.text_2;
        theme.colors.border = palette.border;
        theme.colors.primary = palette.primary;
        theme.colors.primary_hover = palette.primary_hover;
        theme.colors.primary_active = palette.primary_active;
        theme.colors.primary_foreground = gpui_kit::white();
        theme.colors.button_primary = palette.primary;
        theme.colors.button_primary_hover = palette.primary_hover;
        theme.colors.button_primary_active = palette.primary_active;
        theme.colors.button_primary_foreground = gpui_kit::white();
        theme.colors.input = palette.border_strong;
        theme.colors.caret = palette.text_1;
        theme.colors.selection = palette.primary.opacity(0.25);
        theme.colors.switch = palette.border_strong;
        theme.colors.switch_thumb = gpui_kit::white();
        theme.colors.secondary = palette.surface_2;
        theme.colors.secondary_foreground = palette.text_1;
        theme.colors.sidebar = palette.surface_1;
        theme.colors.sidebar_border = palette.border;
        theme.colors.sidebar_foreground = palette.text_1;
        theme.colors.sidebar_accent = palette.surface_2;
        theme.colors.sidebar_accent_foreground = palette.text_1;
        theme.colors.sidebar_primary = palette.primary;
        theme.colors.ring = palette.primary;
        theme.colors.danger = palette.danger;
        theme.colors.danger_foreground = gpui_kit::white();
        theme.colors.success = palette.success;
        theme.colors.success_foreground = gpui_kit::white();
        theme.colors.warning = palette.warning;
        theme.colors.warning_foreground = gpui_kit::white();
        theme.colors.info = palette.primary;
        theme.colors.info_foreground = gpui_kit::white();
        theme.colors.popover = palette.popover;
        theme.colors.popover_foreground = palette.text_1;
        theme.colors.scrollbar = gpui_kit::transparent_black();
        theme.colors.scrollbar_thumb = if palette.is_dark {
            rgba(0xffffff1a).into()
        } else {
            rgba(0x00000026).into()
        };
        theme.colors.scrollbar_thumb_hover = if palette.is_dark {
            rgba(0xffffff33).into()
        } else {
            rgba(0x0000004d).into()
        };
        theme.notification.placement = Anchor::TopCenter;
        theme.notification.max_items = 5;
        theme.notification.width = px(380.0);
        theme.notification.margins = Edges {
            top: px(8.0),
            right: px(16.0),
            bottom: px(16.0),
            left: px(16.0),
        };
        theme.font_family = font_family_for_pref(font_pref).into();
        theme.font_size = px(font_size_for_pref(size_pref));
        theme.radius = px(6.0);
        theme.radius_lg = px(8.0);
    });

    let resolved_locale = i18n::match_supported_locale(locale);
    let dir = if i18n::is_rtl(resolved_locale) {
        LayoutDirection::Rtl
    } else {
        LayoutDirection::Ltr
    };
    LayoutDirection::set_global(dir, cx);
    cx.refresh_windows();
}
