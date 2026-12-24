use std::sync::{Arc, LazyLock};

use gpui_kit::base::{LayoutDirection, Root, RootPlugin};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::Edges;
use gpui_kit::{
    point, px, rems, rgb, rgba, Anchor, App, BoxShadow, Context, Div, Empty, FontFallbacks,
    FontFeatures, Global, Hsla, IntoElement, Rems, Render, Rgba, Stateful, Styled as _, Window,
    WindowAppearance,
};
use risuko_core::i18n;
use risuko_core::theme::{
    ActiveColorScheme, DarkColorScheme, LightColorScheme, PaletteSeed, SchemePolarity,
};
use serde_json::Value;

use super::toast::ToastKind;

static TABULAR_NUMS: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".into(), 1)])));

pub fn tabular_nums() -> FontFeatures {
    TABULAR_NUMS.clone()
}

struct ArabicLetters;

impl Render for ArabicLetters {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RootPlugin for ArabicLetters {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, cx: &mut App) {
        if LayoutDirection::global(cx).is_rtl() {
            let fonts = FontFallbacks::from_fonts(vec!["Tahoma".into()]);
            surface.style().text.font_fallbacks = Some(fonts);
        }
    }
}

// GPUI draws the dots of the Arabic letters in the macOS system font at the wrong height
pub fn replace_arabic_letters(cx: &mut App) {
    if cfg!(target_os = "macos") {
        Root::register_plugin(cx, |_, _| ArabicLetters);
    }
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
    pub scheme: ActiveColorScheme,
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
    pub success_fg: Hsla,
    pub success_soft: Hsla,
    pub warning: Hsla,
    pub warning_fg: Hsla,
    pub warning_soft: Hsla,
    pub danger: Hsla,
    pub danger_fg: Hsla,
    pub danger_soft: Hsla,
    pub danger_hover: Hsla,
    pub danger_active: Hsla,
    pub info_fg: Hsla,
    pub status_active: Hsla,
    pub status_waiting: Hsla,
    pub status_complete: Hsla,
    pub status_error: Hsla,
    pub status_seeding: Hsla,
    pub status_scheduled: Hsla,
    pub chart_download: Hsla,
    pub chart_upload: Hsla,
    pub chart_other_download: Hsla,
    pub chart_other_upload: Hsla,
    pub detail_download: Hsla,
    pub marquee_fill: Hsla,
    pub marquee_border: Hsla,
    pub scrollbar_thumb: Hsla,
    pub scrollbar_thumb_hover: Hsla,
    pub graphic: [Hsla; 5],
    pub graphic_outline: Hsla,
    pub graphic_bg: Hsla,
}

impl Global for RisukoPalette {}

fn shift_lightness(color: Hsla, delta: f32) -> Hsla {
    gpui_kit::hsla(color.h, color.s, (color.l + delta).clamp(0.0, 1.0), color.a)
}

fn mix_hsla(base: Hsla, tint: Hsla, factor: f32) -> Hsla {
    let t = factor.clamp(0.0, 1.0);
    let inv = 1.0 - t;
    let a = Rgba::from(base);
    let b = Rgba::from(tint);
    Rgba {
        r: a.r * inv + b.r * t,
        g: a.g * inv + b.g * t,
        b: a.b * inv + b.b * t,
        a: a.a * inv + b.a * t,
    }
    .into()
}

impl RisukoPalette {
    pub fn light() -> Self {
        Self {
            is_dark: false,
            scheme: ActiveColorScheme::Light(LightColorScheme::Default),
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
            success_fg: rgb(0xffffff).into(),
            success_soft: rgba(0x22c55e24).into(),
            warning: rgb(0xf59e0b).into(),
            warning_fg: rgb(0xffffff).into(),
            warning_soft: rgba(0xf59e0b24).into(),
            danger: rgb(0xef4444).into(),
            danger_fg: rgb(0xffffff).into(),
            danger_soft: rgba(0xef444424).into(),
            danger_hover: rgb(0xdc2626).into(),
            danger_active: rgb(0xb91c1c).into(),
            info_fg: rgb(0xffffff).into(),
            status_active: rgb(0x619eff).into(),
            status_waiting: rgb(0xf59e0b).into(),
            status_complete: rgb(0x22c55e).into(),
            status_error: rgb(0xef4444).into(),
            status_seeding: rgb(0xa78bfa).into(),
            status_scheduled: rgb(0x38bdf8).into(),
            chart_download: rgb(0x619eff).into(),
            chart_upload: rgb(0x5c5f66).into(),
            chart_other_download: rgb(0x64748b).into(),
            chart_other_upload: rgb(0x94a3b8).into(),
            detail_download: rgb(0x39d353).into(),
            marquee_fill: Hsla::from(rgb(0xbad7fb)).opacity(0.7),
            marquee_border: gpui_kit::transparent_black(),
            scrollbar_thumb: rgba(0x00000026).into(),
            scrollbar_thumb_hover: rgba(0x0000004d).into(),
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
            scheme: ActiveColorScheme::Dark(DarkColorScheme::Default),
            primary: rgb(0x619eff).into(),
            primary_fg: rgb(0xffffff).into(),
            primary_hover: rgb(0x74aaff).into(),
            primary_active: rgb(0x84b3ff).into(),
            primary_soft: rgba(0x619eff24).into(),
            primary_soft_hover: rgba(0x619eff36).into(),
            primary_soft_active: rgba(0x619eff48).into(),
            primary_selected_border: rgba(0x619eff59).into(),
            bg: rgb(0x16161d).into(),
            surface_1: rgb(0x1c1c25).into(),
            surface_2: rgb(0x262631).into(),
            card: rgb(0x1c1c25).into(),
            popover: rgb(0x262631).into(),
            border: rgba(0xffffff14).into(),
            border_strong: rgba(0xffffff29).into(),
            text_1: rgb(0xececf3).into(),
            text_2: rgb(0xa6a6b5).into(),
            text_3: rgb(0x7a7a8c).into(),
            success: rgb(0x22c55e).into(),
            success_fg: rgb(0xffffff).into(),
            success_soft: rgba(0x22c55e26).into(),
            warning: rgb(0xf59e0b).into(),
            warning_fg: rgb(0xffffff).into(),
            warning_soft: rgba(0xf59e0b26).into(),
            danger: rgb(0xef4444).into(),
            danger_fg: rgb(0xffffff).into(),
            danger_soft: rgba(0xef444426).into(),
            danger_hover: rgb(0xf87171).into(),
            danger_active: rgb(0xdc2626).into(),
            info_fg: rgb(0xffffff).into(),
            status_active: rgb(0x619eff).into(),
            status_waiting: rgb(0xf59e0b).into(),
            status_complete: rgb(0x22c55e).into(),
            status_error: rgb(0xef4444).into(),
            status_seeding: rgb(0xa78bfa).into(),
            status_scheduled: rgb(0x38bdf8).into(),
            chart_download: rgb(0x619eff).into(),
            chart_upload: rgb(0xa6a6b5).into(),
            chart_other_download: rgb(0x64748b).into(),
            chart_other_upload: rgb(0x94a3b8).into(),
            detail_download: rgb(0x39d353).into(),
            marquee_fill: Hsla::from(rgb(0xbad7fb)).opacity(0.7),
            marquee_border: gpui_kit::transparent_black(),
            scrollbar_thumb: rgba(0xffffff1a).into(),
            scrollbar_thumb_hover: rgba(0xffffff33).into(),
            graphic: [
                rgb(0x0f0f14).into(),
                rgb(0x0e4429).into(),
                rgb(0x006d32).into(),
                rgb(0x26a641).into(),
                rgb(0x39d353).into(),
            ],
            graphic_outline: rgba(0xffffff0a).into(),
            graphic_bg: rgb(0x1c1c25).into(),
        }
    }

    pub fn oled_dark() -> Self {
        let dark = Self::dark();
        let [_, l1, l2, l3, l4] = dark.graphic;
        Self {
            scheme: ActiveColorScheme::Dark(DarkColorScheme::OledDark),
            bg: rgb(0x000000).into(),
            surface_1: rgb(0x0b0b0b).into(),
            surface_2: rgb(0x161616).into(),
            card: rgb(0x0b0b0b).into(),
            popover: rgb(0x161616).into(),
            text_1: rgb(0xececec).into(),
            text_2: rgb(0xa3a3a3).into(),
            text_3: rgb(0x808080).into(),
            chart_upload: rgb(0xa3a3a3).into(),
            graphic: [rgb(0x161616).into(), l1, l2, l3, l4],
            graphic_bg: rgb(0x0b0b0b).into(),
            ..dark
        }
    }

    pub fn from_light(scheme: LightColorScheme) -> Self {
        if scheme == LightColorScheme::Default {
            return Self::light();
        }
        Self::from_seed(ActiveColorScheme::Light(scheme), scheme.seed())
    }

    pub fn from_dark(scheme: DarkColorScheme) -> Self {
        match scheme {
            DarkColorScheme::Default => Self::dark(),
            DarkColorScheme::OledDark => Self::oled_dark(),
            DarkColorScheme::CatppuccinMocha
            | DarkColorScheme::CatppuccinMacchiato
            | DarkColorScheme::CatppuccinFrappe
            | DarkColorScheme::TokyoNightStorm
            | DarkColorScheme::Nord
            | DarkColorScheme::GruvboxDark
            | DarkColorScheme::RosePine => {
                Self::from_seed(ActiveColorScheme::Dark(scheme), scheme.seed())
            }
        }
    }

    pub fn from_active(scheme: ActiveColorScheme) -> Self {
        match scheme {
            ActiveColorScheme::Light(s) => Self::from_light(s),
            ActiveColorScheme::Dark(s) => Self::from_dark(s),
            ActiveColorScheme::Custom(custom) => Self::from_seed(scheme, custom.seed()),
        }
    }

    fn from_seed(scheme: ActiveColorScheme, seed: PaletteSeed) -> Self {
        let primary: Hsla = rgb(seed.primary).into();
        let on_accent: Hsla = rgb(seed.on_accent).into();
        let danger: Hsla = rgb(seed.danger).into();
        let success: Hsla = rgb(seed.success).into();
        let warning: Hsla = rgb(seed.warning).into();
        let surface_1: Hsla = rgb(seed.surface_1).into();
        let surface_2: Hsla = rgb(seed.surface_2).into();
        let border: Hsla = rgba(seed.border_rgba).into();
        let text_3: Hsla = rgb(seed.text_3).into();
        let (hover_delta, active_delta) = if seed.is_dark {
            (0.05, 0.09)
        } else {
            (-0.05, -0.09)
        };
        let (soft_a, soft_hover_a, soft_active_a, sel_border_a) = if seed.is_dark {
            (0.16, 0.22, 0.30, 0.42)
        } else {
            (0.12, 0.18, 0.24, 0.38)
        };
        Self {
            is_dark: seed.is_dark,
            scheme,
            primary,
            primary_fg: on_accent,
            primary_hover: shift_lightness(primary, hover_delta),
            primary_active: shift_lightness(primary, active_delta),
            primary_soft: primary.opacity(soft_a),
            primary_soft_hover: primary.opacity(soft_hover_a),
            primary_soft_active: primary.opacity(soft_active_a),
            primary_selected_border: primary.opacity(sel_border_a),
            bg: rgb(seed.bg).into(),
            surface_1,
            surface_2,
            card: rgb(seed.card).into(),
            popover: rgb(seed.popover).into(),
            border,
            border_strong: rgba(seed.border_strong_rgba).into(),
            text_1: rgb(seed.text_1).into(),
            text_2: rgb(seed.text_2).into(),
            text_3,
            success,
            success_fg: on_accent,
            success_soft: success.opacity(0.16),
            warning,
            warning_fg: on_accent,
            warning_soft: warning.opacity(0.16),
            danger,
            danger_fg: rgb(seed.danger_fg).into(),
            danger_soft: danger.opacity(0.16),
            danger_hover: shift_lightness(danger, hover_delta),
            danger_active: shift_lightness(danger, active_delta),
            info_fg: on_accent,
            status_active: primary,
            status_waiting: warning,
            status_complete: success,
            status_error: danger,
            status_seeding: rgb(seed.seeding).into(),
            status_scheduled: rgb(seed.scheduled).into(),
            chart_download: rgb(seed.chart_download).into(),
            chart_upload: rgb(seed.chart_upload).into(),
            chart_other_download: text_3,
            chart_other_upload: rgb(seed.text_2).into(),
            detail_download: rgb(seed.chart_download).into(),
            marquee_fill: primary.opacity(0.28),
            marquee_border: primary.opacity(sel_border_a),
            scrollbar_thumb: text_3.opacity(0.28),
            scrollbar_thumb_hover: text_3.opacity(0.48),
            graphic: [
                surface_2,
                mix_hsla(surface_2, success, 0.30),
                mix_hsla(surface_2, success, 0.55),
                mix_hsla(surface_2, success, 0.78),
                success,
            ],
            graphic_outline: border,
            graphic_bg: if seed.is_dark {
                surface_1
            } else {
                gpui_kit::transparent_black()
            },
        }
    }

    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().copied().unwrap_or_else(|| {
            if Theme::global(cx).is_dark() {
                Self::dark()
            } else {
                Self::light()
            }
        })
    }

    fn kind_accent(self, kind: ToastKind) -> Hsla {
        match kind {
            ToastKind::Success => self.success,
            ToastKind::Error => self.danger,
            ToastKind::Warning => self.warning,
            ToastKind::Info => self.primary,
        }
    }

    fn default_badge_fg(self, kind: ToastKind) -> Hsla {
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

    pub fn badge_fg(self, kind: ToastKind) -> Hsla {
        if self.scheme.uses_house_accents() {
            return self.default_badge_fg(kind);
        }
        let accent = self.kind_accent(kind);
        if self.is_dark {
            accent
        } else {
            mix_hsla(accent, self.text_1, 0.20)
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

    fn default_toast_colors(self, kind: ToastKind) -> (Hsla, Hsla, Hsla) {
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

    pub fn toast_colors(self, kind: ToastKind) -> (Hsla, Hsla, Hsla) {
        if self.scheme.uses_house_accents() {
            return self.default_toast_colors(kind);
        }
        let accent = self.kind_accent(kind);
        let base = if self.is_dark {
            self.surface_1
        } else {
            self.bg
        };
        let (bg_mix, border_mix, fg) = if self.is_dark {
            (0.14, 0.32, accent)
        } else {
            (0.12, 0.28, mix_hsla(accent, self.text_1, 0.16))
        };
        (
            mix_hsla(base, accent, bg_mix),
            mix_hsla(base, accent, border_mix),
            fg,
        )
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

    let polarity = if mode.is_dark() {
        SchemePolarity::Dark
    } else {
        SchemePolarity::Light
    };
    let palette = RisukoPalette::from_active(polarity.active_from_config(cfg));
    cx.set_global(palette);

    Theme::update(cx, |theme| {
        theme.colors.background = palette.bg;
        theme.colors.foreground = palette.text_1;
        theme.colors.muted = palette.surface_2;
        theme.colors.muted_foreground = palette.text_2;
        theme.colors.border = palette.border;
        theme.colors.primary = palette.primary;
        theme.colors.primary_hover = palette.primary_hover;
        theme.colors.primary_active = palette.primary_active;
        theme.colors.primary_foreground = palette.primary_fg;
        theme.colors.button_primary = palette.primary;
        theme.colors.button_primary_hover = palette.primary_hover;
        theme.colors.button_primary_active = palette.primary_active;
        theme.colors.button_primary_foreground = palette.primary_fg;
        theme.colors.input = palette.border_strong;
        theme.colors.caret = palette.text_1;
        theme.colors.selection = palette.primary.opacity(0.25);
        theme.colors.switch = palette.border_strong;
        theme.colors.switch_thumb = palette.primary_fg;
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
        theme.colors.danger_foreground = palette.danger_fg;
        theme.colors.success = palette.success;
        theme.colors.success_foreground = palette.success_fg;
        theme.colors.warning = palette.warning;
        theme.colors.warning_foreground = palette.warning_fg;
        theme.colors.info = palette.primary;
        theme.colors.info_foreground = palette.info_fg;
        theme.colors.popover = palette.popover;
        theme.colors.popover_foreground = palette.text_1;
        theme.colors.scrollbar = gpui_kit::transparent_black();
        theme.colors.scrollbar_thumb = palette.scrollbar_thumb;
        theme.colors.scrollbar_thumb_hover = palette.scrollbar_thumb_hover;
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

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};

    use super::*;

    struct FontProbe(Option<FontFallbacks>);

    impl Render for FontProbe {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0 = window.text_style().font_fallbacks;
            Empty
        }
    }

    #[gpui_kit::test]
    fn only_a_right_to_left_mac_window_replaces_arabic_letters(cx: &mut TestAppContext) {
        for dir in [LayoutDirection::Ltr, LayoutDirection::Rtl] {
            let (_, probe) = cx.update(|cx| {
                gpui_kit::init(cx);
                replace_arabic_letters(cx);
                LayoutDirection::set_global(dir, cx);
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                    cx.new(|_| FontProbe(None))
                })
                .expect("open window")
            });
            cx.run_until_parked();
            let fonts = cx.read(|cx| probe.read(cx).0.clone());
            let replaced = fonts.is_some_and(|fonts| fonts.fallback_list() == ["Tahoma"]);
            assert_eq!(replaced, dir.is_rtl() && cfg!(target_os = "macos"));
        }
    }

    #[test]
    fn default_schemes_keep_the_original_chart_and_selection_colors() {
        for palette in [
            RisukoPalette::from_light(LightColorScheme::Default),
            RisukoPalette::from_dark(DarkColorScheme::Default),
            RisukoPalette::from_dark(DarkColorScheme::OledDark),
        ] {
            let colors = [
                palette.detail_download,
                palette.chart_other_download,
                palette.chart_other_upload,
                palette.marquee_fill,
                palette.marquee_border,
            ];
            let expected: [Hsla; 5] = [
                rgb(0x39d353).into(),
                rgb(0x64748b).into(),
                rgb(0x94a3b8).into(),
                Hsla::from(rgb(0xbad7fb)).opacity(0.7),
                gpui_kit::transparent_black(),
            ];
            assert_eq!(colors, expected);
        }
    }

    #[test]
    fn house_dark_palettes_match_their_shared_seeds() {
        for scheme in [DarkColorScheme::Default, DarkColorScheme::OledDark] {
            let active = ActiveColorScheme::Dark(scheme);
            let (palette, seeded) = (
                RisukoPalette::from_active(active),
                RisukoPalette::from_seed(active, scheme.seed()),
            );
            let surfaces = |p: RisukoPalette| {
                [
                    p.bg,
                    p.surface_1,
                    p.surface_2,
                    p.card,
                    p.popover,
                    p.border,
                    p.text_1,
                    p.text_2,
                    p.text_3,
                    p.primary,
                ]
            };
            assert_eq!(surfaces(palette), surfaces(seeded));
            assert_eq!(palette.scheme, active);
        }
    }
}
