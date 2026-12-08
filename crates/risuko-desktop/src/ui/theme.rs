use gpui_kit::base::LayoutDirection;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::Edges;
use gpui_kit::{px, rgb, rgba, Anchor, App, Hsla, WindowAppearance};
use risuko_core::i18n;
use serde_json::Value;

#[derive(Debug, Clone, Copy)]
pub struct RisukoPalette {
    pub is_dark: bool,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub primary_active: Hsla,
    pub primary_soft: Hsla,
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
    pub warning: Hsla,
    pub danger: Hsla,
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
            primary_hover: rgb(0x578ee6).into(),
            primary_active: rgb(0x5082d1).into(),
            primary_soft: rgba(0x619eff1a).into(),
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
            warning: rgb(0xf59e0b).into(),
            danger: rgb(0xef4444).into(),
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
            graphic_bg: rgb(0xf8f8f9).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            primary: rgb(0x619eff).into(),
            primary_hover: rgb(0x74aaff).into(),
            primary_active: rgb(0x84b3ff).into(),
            primary_soft: rgba(0x619eff24).into(),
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
            warning: rgb(0xf59e0b).into(),
            danger: rgb(0xef4444).into(),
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
            #[cfg(not(target_os = "macos"))]
            {
                "ui-rounded"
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
        theme.colors.muted = palette.surface_1;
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
        theme.notification.placement = Anchor::BottomRight;
        theme.notification.max_items = 5;
        theme.notification.width = px(340.0);
        theme.notification.margins = Edges {
            top: px(44.0),
            right: px(16.0),
            bottom: px(56.0),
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
}
