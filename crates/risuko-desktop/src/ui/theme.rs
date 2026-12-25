use std::sync::{Arc, LazyLock};

use gpui_kit::base::{LayoutDirection, Root, RootPlugin};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::{
    hsla, point, px, rems, rgb, rgba, transparent_black, App, BoxShadow, Context, Div, Empty,
    FontFallbacks, FontFeatures, Global, Hsla, IntoElement, Pixels, Rems, Render, Rgba,
    SharedString, Stateful, StyleRefinement, Styled as _, Subscription, Window, WindowAppearance,
};
use risuko_core::i18n;
use risuko_core::theme::contrast::{legible, SHAPE, TEXT};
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

// The font for letters that the system font lacks, or that GPUI draws badly
struct Letters(Option<FontFallbacks>);

impl Global for Letters {}

impl Letters {
    fn of(locale: &str) -> Self {
        let [mac, windows, linux] = match locale {
            // The dots of the Arabic letters in the macOS system font land at the wrong height
            "ar" | "fa" => ["Tahoma", "", ""],
            "ja" => ["Hiragino Sans", "Yu Gothic UI", "Noto Sans CJK JP"],
            "ko" => ["Apple SD Gothic Neo", "Malgun Gothic", "Noto Sans CJK KR"],
            "zh-CN" => ["PingFang SC", "Microsoft YaHei UI", "Noto Sans CJK SC"],
            "zh-TW" => ["PingFang TC", "Microsoft JhengHei UI", "Noto Sans CJK TC"],
            _ => return Self(None),
        };
        let name = if cfg!(target_os = "macos") {
            mac
        } else if cfg!(target_os = "windows") {
            windows
        } else {
            linux
        };
        Self((!name.is_empty()).then(|| FontFallbacks::from_fonts(vec![name.into()])))
    }
}

struct LetterFont;

impl Render for LetterFont {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

impl RootPlugin for LetterFont {
    fn style(&self, surface: &mut Stateful<Div>, _: &mut Window, cx: &mut App) {
        if let Some(fonts) = cx
            .try_global()
            .and_then(|letters: &Letters| letters.0.clone())
        {
            surface.style().text.font_fallbacks = Some(fonts);
        }
    }
}

pub fn follow_letters(cx: &mut App) {
    Root::register_plugin(cx, |_, _| LetterFont);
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

// A strong colour behind a label
#[derive(Debug, Clone, Copy)]
pub struct Fill {
    pub rest: Hsla,
    pub hover: Hsla,
    pub press: Hsla,
    pub label: Hsla,
}

impl Fill {
    fn new(color: u32, label: u32, step: f32) -> Self {
        let rest = solid(legible(color, label, TEXT));
        Self {
            rest,
            hover: lighter(rest, step),
            press: lighter(rest, step * 1.8),
            label: solid(label),
        }
    }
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
    pub track: Hsla,
    pub primary: Hsla,
    pub primary_soft: Hsla,
    pub primary_fill: Fill,
    pub success: Hsla,
    pub warning: Hsla,
    pub danger: Hsla,
    pub danger_soft: Hsla,
    pub danger_fill: Fill,
    pub seeding: Hsla,
    pub scheduled: Hsla,
    pub chart_download: Hsla,
    pub chart_upload: Hsla,
}

impl Global for Palette {}

fn solid(color: u32) -> Hsla {
    rgb(color).into()
}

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
        let (bg, text_1) = (solid(seed.bg), solid(seed.text_1));
        let words = |color: u32| solid(legible(color, seed.bg, TEXT));
        let mark = |color: u32| solid(legible(color, seed.bg, SHAPE));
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
            text_3: solid(seed.faint_text()),
            fill,
            fill_hover,
            fill_press,
            thumb: if seed.is_dark {
                mix(bg, text_1, 0.2)
            } else {
                bg
            },
            track: fill_press,
            primary: words(seed.primary),
            primary_soft: solid(seed.primary).opacity(soft),
            primary_fill: Fill::new(seed.primary, seed.on_accent, step),
            success: mark(seed.success),
            warning: mark(seed.warning),
            danger: words(seed.danger),
            danger_soft: solid(seed.danger).opacity(soft),
            danger_fill: Fill::new(seed.danger, seed.danger_fg, step),
            seeding: mark(seed.seeding),
            scheduled: mark(seed.scheduled),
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
    cx.set_global(Letters::of(locale));
    cx.refresh_windows();
}

fn paint_library(theme: &mut Theme, p: &Palette) {
    let colors = &mut theme.colors;
    colors.background = p.bg;
    colors.foreground = p.text_1;
    colors.muted = p.surface_2;
    colors.muted_foreground = p.text_3;
    colors.border = p.border;
    colors.primary = p.primary_fill.rest;
    colors.primary_hover = p.primary_fill.hover;
    colors.primary_active = p.primary_fill.press;
    colors.primary_foreground = p.primary_fill.label;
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
    colors.danger = p.danger_fill.rest;
    colors.danger_foreground = p.danger_fill.label;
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
    fn a_window_brings_the_letters_of_its_language(cx: &mut TestAppContext) {
        for locale in ["en-US", "zh-CN"] {
            let (_, probe) = cx.update(|cx| {
                gpui_kit::init(cx);
                follow_letters(cx);
                cx.set_global(Letters::of(locale));
                gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                    cx.new(|_| FontProbe(None))
                })
                .expect("open window")
            });
            cx.run_until_parked();
            let fonts = cx.read(|cx| probe.read(cx).0.clone());
            assert_eq!(fonts.is_some(), locale == "zh-CN");
        }
    }
}
