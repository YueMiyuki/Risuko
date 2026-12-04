use gpui_kit::base::LayoutDirection;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{px, rgb, App, Hsla, WindowAppearance};
use risuko_core::i18n;
use serde_json::Value;

#[derive(Debug, Clone, Copy)]
pub struct RisukoPalette {
    pub is_dark: bool,
    pub primary: Hsla,
    pub primary_hover: Hsla,
    pub bg: Hsla,
    pub surface_1: Hsla,
    pub surface_2: Hsla,
    pub border: Hsla,
    pub text_1: Hsla,
    pub text_2: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
}

impl RisukoPalette {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            primary: rgb(0x4c6ef5).into(),
            primary_hover: rgb(0x3b5bdb).into(),
            bg: rgb(0xffffff).into(),
            surface_1: rgb(0xf8f9fa).into(),
            surface_2: rgb(0xf1f3f5).into(),
            border: rgb(0xe9ecef).into(),
            text_1: rgb(0x18181b).into(),
            text_2: rgb(0x52525b).into(),
            success: rgb(0x16a34a).into(),
            warning: rgb(0xd97706).into(),
            danger: rgb(0xdc2626).into(),
        }
    }

    pub fn dark() -> Self {
        Self {
            is_dark: true,
            primary: rgb(0x5c7cfa).into(),
            primary_hover: rgb(0x748ffc).into(),
            bg: rgb(0x111113).into(),
            surface_1: rgb(0x16161a).into(),
            surface_2: rgb(0x1e1e24).into(),
            border: rgb(0x26262e).into(),
            text_1: rgb(0xf4f4f6).into(),
            text_2: rgb(0xa1a1aa).into(),
            success: rgb(0x34d399).into(),
            warning: rgb(0xfbbf24).into(),
            danger: rgb(0xf87171).into(),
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
            _ => ThemeMode::Light,
        },
    }
}

pub fn font_family_for_pref(pref: &str) -> &'static str {
    match pref.trim().to_ascii_lowercase().as_str() {
        "inter" => "Inter",
        "jetbrains-mono" => "JetBrains Mono",
        "fira-code" => "Fira Code",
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
        .unwrap_or("medium");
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
        theme.colors.primary_active = palette.primary_hover;
        theme.colors.button_primary = palette.primary;
        theme.colors.button_primary_hover = palette.primary_hover;
        theme.colors.button_primary_active = palette.primary_hover;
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
        theme.colors.success = palette.success;
        theme.colors.warning = palette.warning;
        theme.font_family = font_family_for_pref(font_pref).into();
        theme.font_size = px(font_size_for_pref(size_pref));
        theme.radius = px(8.0);
    });

    let resolved_locale = i18n::match_supported_locale(locale);
    let dir = if i18n::is_rtl(resolved_locale) {
        LayoutDirection::Rtl
    } else {
        LayoutDirection::Ltr
    };
    LayoutDirection::set_global(dir, cx);
}
