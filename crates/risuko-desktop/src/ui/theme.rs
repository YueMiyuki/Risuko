use std::sync::{Arc, LazyLock};

use gpui_kit::base::{LayoutDirection, Root, RootPlugin};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    hsla, point, px, rems, rgb, rgba, transparent_black, App, BoxShadow, Context, Div, Empty,
    FontFallbacks, FontFeatures, Global, Hsla, IntoElement, Pixels, Rems, Render, Rgba,
    SharedString, Stateful, StyleRefinement, Styled as _, Subscription, Window, WindowAppearance,
};
use risuko_core::i18n;
use risuko_core::theme::{ActiveColorScheme, PaletteSeed, SchemePolarity};

use super::prefs::Prefs;
use super::shared::prefs;

const SYSTEM_FONT: &str = if cfg!(target_os = "macos") {
    ".AppleSystemUIFont"
} else if cfg!(target_os = "windows") {
    "Segoe UI"
} else {
    ".SystemUIFont"
};
const MONO_FONT: &str = if cfg!(target_os = "macos") {
    "Menlo"
} else if cfg!(target_os = "windows") {
    "Consolas"
} else {
    "monospace"
};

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

pub fn sp(px_at_default: f32) -> Rems {
    rems(px_at_default / 16.)
}

pub fn sync_window_rem_size(window: &mut Window, cx: &App) {
    let scale = (f32::from(Theme::global(cx).font_size) / 14.).clamp(0.85, 1.35);
    let target = px(16. * scale);
    if (f32::from(window.rem_size()) - f32::from(target)).abs() > 0.01 {
        window.set_rem_size(target);
    }
}

pub fn mono_font_family() -> &'static str {
    MONO_FONT
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub is_dark: bool,
    pub bg: Hsla,
    pub surface_1: Hsla,
    pub surface_2: Hsla,
    pub popover: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text_1: Hsla,
    pub text_2: Hsla,
    pub text_3: Hsla,
    pub fill: Hsla,
    pub fill_hover: Hsla,
    pub fill_press: Hsla,
    pub thumb: Hsla,
    pub primary: Hsla,
    pub primary_fg: Hsla,
    pub primary_hover: Hsla,
    pub primary_active: Hsla,
    pub primary_soft: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub danger_fg: Hsla,
    pub danger_hover: Hsla,
    pub danger_active: Hsla,
    pub danger_soft: Hsla,
    pub seeding: Hsla,
    pub scheduled: Hsla,
    pub chart_download: Hsla,
    pub chart_upload: Hsla,
}

impl Global for Palette {}

fn lighter(color: Hsla, by: f32) -> Hsla {
    hsla(color.h, color.s, (color.l + by).clamp(0., 1.), color.a)
}

pub fn mix(base: Hsla, tint: Hsla, share: f32) -> Hsla {
    let (a, b) = (Rgba::from(base), Rgba::from(tint));
    let between = |a: f32, b: f32| a + (b - a) * share.clamp(0., 1.);
    Rgba {
        r: between(a.r, b.r),
        g: between(a.g, b.g),
        b: between(a.b, b.b),
        a: between(a.a, b.a),
    }
    .into()
}

impl Palette {
    pub fn from_seed(seed: PaletteSeed) -> Self {
        let solid = |color: u32| Hsla::from(rgb(color));
        let (bg, text_1) = (solid(seed.bg), solid(seed.text_1));
        let (primary, danger) = (solid(seed.primary), solid(seed.danger));
        let (step, fills, soft) = if seed.is_dark {
            (0.05, [0.06, 0.1, 0.15], 0.16)
        } else {
            (-0.05, [0.045, 0.075, 0.12], 0.12)
        };
        let [fill, fill_hover, fill_press] = fills.map(|share| text_1.opacity(share));
        Self {
            is_dark: seed.is_dark,
            bg,
            surface_1: solid(seed.surface_1),
            surface_2: solid(seed.surface_2),
            popover: solid(seed.popover),
            border: rgba(seed.border_rgba).into(),
            border_strong: rgba(seed.border_strong_rgba).into(),
            text_1,
            text_2: solid(seed.text_2),
            text_3: solid(seed.text_3),
            fill,
            fill_hover,
            fill_press,
            thumb: if seed.is_dark {
                mix(bg, text_1, 0.2)
            } else {
                bg
            },
            primary,
            primary_fg: solid(seed.on_accent),
            primary_hover: lighter(primary, step),
            primary_active: lighter(primary, step * 1.8),
            primary_soft: primary.opacity(soft),
            success: solid(seed.success),
            warning: solid(seed.warning),
            danger,
            danger_fg: solid(seed.danger_fg),
            danger_hover: lighter(danger, step),
            danger_active: lighter(danger, step * 1.8),
            danger_soft: danger.opacity(soft),
            seeding: solid(seed.seeding),
            scheduled: solid(seed.scheduled),
            chart_download: solid(seed.chart_download),
            chart_upload: solid(seed.chart_upload),
        }
    }

    pub fn from_scheme(scheme: ActiveColorScheme) -> Self {
        Self::from_seed(scheme.seed())
    }

    pub fn current(cx: &App) -> Self {
        *cx.global::<Self>()
    }

    pub fn shadow_1(&self) -> Vec<BoxShadow> {
        self.shadow(1., 3., 0.1)
    }

    pub fn shadow_2(&self) -> Vec<BoxShadow> {
        self.shadow(4., 16., 0.12)
    }

    pub fn shadow_3(&self) -> Vec<BoxShadow> {
        self.shadow(16., 48., 0.22)
    }

    fn shadow(&self, drop: f32, blur: f32, strength: f32) -> Vec<BoxShadow> {
        let strength = if self.is_dark {
            strength * 2.5
        } else {
            strength
        };
        vec![BoxShadow {
            color: hsla(0., 0., 0., strength),
            offset: point(px(0.), px(drop)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        }]
    }
}

pub fn focus_ring(style: StyleRefinement, p: &Palette) -> StyleRefinement {
    ring(style, p.primary.opacity(0.6), px(2.))
}

// Drawn inside the edge, because a list fills its pane. A row at the cursor shows the focus itself
pub fn list_ring(style: StyleRefinement, has_cursor: bool, p: &Palette) -> StyleRefinement {
    if has_cursor {
        return style;
    }
    style.shadow(vec![BoxShadow {
        color: p.primary.opacity(0.6),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(2.),
        inset: true,
    }])
}

pub fn ring(style: StyleRefinement, color: Hsla, width: Pixels) -> StyleRefinement {
    style.shadow(vec![BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: width,
        inset: false,
    }])
}

fn theme_mode(preference: &str, system: WindowAppearance) -> ThemeMode {
    match preference {
        "light" => ThemeMode::Light,
        "dark" => ThemeMode::Dark,
        _ => match system {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => ThemeMode::Dark,
            WindowAppearance::Light | WindowAppearance::VibrantLight => ThemeMode::Light,
        },
    }
}

// A name that is not one of the four built in is an installed family
fn ui_font(preference: &str) -> SharedString {
    match preference.trim() {
        "rounded" if cfg!(target_os = "macos") => "SF Pro Rounded".into(),
        "rounded" if !cfg!(target_os = "windows") => "DejaVu Sans".into(),
        "serif" => "Georgia".into(),
        "mono" => MONO_FONT.into(),
        "" | "system" | "rounded" => SYSTEM_FONT.into(),
        family => family.to_string().into(),
    }
}

fn font_size(preference: &str) -> f32 {
    match preference {
        "small" => 13.,
        "large" => 15.,
        "extra-large" => 16.,
        _ => 14.,
    }
}

// The library lists every installed font at start unless its two default fonts are named
pub fn name_fonts_before_init(cx: &mut App) {
    if !cfg!(target_os = "linux") {
        let mut theme = Theme::default();
        theme.font_family = SYSTEM_FONT.into();
        theme.mono_font_family = if cfg!(target_os = "macos") {
            "Monaco".into()
        } else {
            "Courier New".into()
        };
        cx.set_global(theme);
    }
}

pub fn follow_system<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Subscription {
    let mode = theme_mode(prefs(cx).text("theme"), window.appearance());
    if mode.is_dark() != Palette::current(cx).is_dark {
        apply(&prefs(cx), window.appearance(), cx);
    }
    cx.observe_window_appearance(window, |_, window, cx| {
        apply(&prefs(cx), window.appearance(), cx);
    })
}

pub fn apply(prefs: &Prefs, system: WindowAppearance, cx: &mut App) {
    let mode = theme_mode(prefs.text("theme"), system);
    let polarity = if mode.is_dark() {
        SchemePolarity::Dark
    } else {
        SchemePolarity::Light
    };
    let palette = Palette::from_scheme(polarity.active_from_config(prefs.all()));
    let font = ui_font(prefs.text("font-family"));
    let size = font_size(prefs.text("font-size"));

    Theme::change(mode, None, cx);
    cx.set_global(palette);
    Theme::update(cx, |theme| {
        paint_library(theme, &palette);
        theme.font_family = font;
        theme.font_size = px(size);
        theme.radius = px(7.);
        theme.radius_lg = px(10.);
    });

    let locale = i18n::match_supported_locale(prefs.text("locale"));
    LayoutDirection::set_global(LayoutDirection::from_locale(locale), cx);
    cx.refresh_windows();
}

fn paint_library(theme: &mut Theme, p: &Palette) {
    let colors = &mut theme.colors;
    colors.background = p.bg;
    colors.foreground = p.text_1;
    colors.muted = p.surface_2;
    colors.muted_foreground = p.text_3;
    colors.border = p.border;
    colors.primary = p.primary;
    colors.primary_hover = p.primary_hover;
    colors.primary_active = p.primary_active;
    colors.primary_foreground = p.primary_fg;
    // Also the edge of a check box, which has nothing else to be seen by
    colors.input = p.text_1.opacity(0.3);
    colors.caret = p.text_1;
    colors.selection = p.primary.opacity(0.3);
    colors.switch = p.fill_press;
    colors.switch_thumb = gpui_kit::white();
    colors.secondary = p.surface_2;
    colors.secondary_hover = p.fill_hover;
    colors.secondary_active = p.fill_press;
    colors.secondary_foreground = p.text_1;
    colors.accent = p.fill_hover;
    colors.accent_foreground = p.text_1;
    colors.list_active = p.primary_soft;
    colors.list_hover = p.fill_hover;
    colors.ring = p.primary;
    colors.danger = p.danger;
    colors.danger_foreground = p.danger_fg;
    colors.popover = p.popover;
    colors.popover_foreground = p.text_1;
    colors.scrollbar = transparent_black();
    colors.scrollbar_thumb = p.text_3.opacity(0.35);
    colors.scrollbar_thumb_hover = p.text_3.opacity(0.6);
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
}
