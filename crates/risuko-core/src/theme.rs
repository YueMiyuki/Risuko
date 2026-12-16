use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightColorScheme {
    #[default]
    Default,
    CatppuccinLatte,
    TokyoNightDay,
    NordLight,
    GruvboxLight,
    RosePineDawn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DarkColorScheme {
    #[default]
    Default,
    OledDark,
    CatppuccinMocha,
    CatppuccinMacchiato,
    CatppuccinFrappe,
    TokyoNightStorm,
    Nord,
    GruvboxDark,
    RosePine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveColorScheme {
    Light(LightColorScheme),
    Dark(DarkColorScheme),
    Custom(CustomColorScheme),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltInColorScheme {
    Light(LightColorScheme),
    Dark(DarkColorScheme),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemeName {
    Proper(&'static str),
    Localized(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemePolarity {
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorRole {
    Accent,
    Background,
    Text,
    Success,
    Warning,
    Danger,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyColors {
    pub accent: u32,
    pub background: u32,
    pub text: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomColorScheme {
    base: BuiltInColorScheme,
    colors: KeyColors,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaletteSeed {
    pub is_dark: bool,
    pub bg: u32,
    pub surface_1: u32,
    pub surface_2: u32,
    pub card: u32,
    pub popover: u32,
    pub border_rgba: u32,
    pub border_strong_rgba: u32,
    pub text_1: u32,
    pub text_2: u32,
    pub text_3: u32,
    pub primary: u32,
    pub on_accent: u32,
    pub danger_fg: u32,
    pub success: u32,
    pub warning: u32,
    pub danger: u32,
    pub seeding: u32,
    pub scheduled: u32,
    pub chart_download: u32,
    pub chart_upload: u32,
}

impl LightColorScheme {
    pub const ALL: [Self; 6] = [
        Self::Default,
        Self::CatppuccinLatte,
        Self::TokyoNightDay,
        Self::NordLight,
        Self::GruvboxLight,
        Self::RosePineDawn,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::CatppuccinLatte => "catppuccin-latte",
            Self::TokyoNightDay => "tokyo-night-day",
            Self::NordLight => "nord-light",
            Self::GruvboxLight => "gruvbox-light",
            Self::RosePineDawn => "rose-pine-dawn",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "catppuccin" | "catppuccin-latte" => Self::CatppuccinLatte,
            "tokyo-night" | "tokyo-night-day" => Self::TokyoNightDay,
            "nord" | "nord-light" => Self::NordLight,
            "gruvbox" | "gruvbox-light" => Self::GruvboxLight,
            "rose-pine" | "rose-pine-dawn" => Self::RosePineDawn,
            _ => Self::Default,
        }
    }

    pub fn name(self) -> SchemeName {
        match self {
            Self::Default => SchemeName::Localized("preferences.color-scheme-default"),
            Self::CatppuccinLatte => SchemeName::Proper("Catppuccin Latte"),
            Self::TokyoNightDay => SchemeName::Proper("Tokyo Night Day"),
            Self::NordLight => SchemeName::Proper("Nord Light"),
            Self::GruvboxLight => SchemeName::Proper("Gruvbox Light"),
            Self::RosePineDawn => SchemeName::Proper("Rosé Pine Dawn"),
        }
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Default => DEFAULT_LIGHT,
            Self::CatppuccinLatte => CATPPUCCIN_LATTE,
            Self::TokyoNightDay => TOKYO_NIGHT_DAY,
            Self::NordLight => NORD_LIGHT,
            Self::GruvboxLight => GRUVBOX_LIGHT,
            Self::RosePineDawn => ROSE_PINE_DAWN,
        }
    }
}

impl DarkColorScheme {
    pub const ALL: [Self; 9] = [
        Self::Default,
        Self::OledDark,
        Self::CatppuccinMocha,
        Self::CatppuccinMacchiato,
        Self::CatppuccinFrappe,
        Self::TokyoNightStorm,
        Self::Nord,
        Self::GruvboxDark,
        Self::RosePine,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::OledDark => "oled-dark",
            Self::CatppuccinMocha => "catppuccin-mocha",
            Self::CatppuccinMacchiato => "catppuccin-macchiato",
            Self::CatppuccinFrappe => "catppuccin-frappe",
            Self::TokyoNightStorm => "tokyo-night-storm",
            Self::Nord => "nord",
            Self::GruvboxDark => "gruvbox-dark",
            Self::RosePine => "rose-pine",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "oled-dark" => Self::OledDark,
            "catppuccin" | "catppuccin-mocha" => Self::CatppuccinMocha,
            "catppuccin-macchiato" => Self::CatppuccinMacchiato,
            "catppuccin-frappe" => Self::CatppuccinFrappe,
            "tokyo-night" | "tokyo-night-storm" => Self::TokyoNightStorm,
            "nord" => Self::Nord,
            "gruvbox" | "gruvbox-dark" => Self::GruvboxDark,
            "rose-pine" => Self::RosePine,
            _ => Self::Default,
        }
    }

    pub fn name(self) -> SchemeName {
        match self {
            Self::Default => SchemeName::Localized("preferences.theme-dark"),
            Self::OledDark => SchemeName::Localized("preferences.color-scheme-oled-dark"),
            Self::CatppuccinMocha => SchemeName::Proper("Catppuccin Mocha"),
            Self::CatppuccinMacchiato => SchemeName::Proper("Catppuccin Macchiato"),
            Self::CatppuccinFrappe => SchemeName::Proper("Catppuccin Frappé"),
            Self::TokyoNightStorm => SchemeName::Proper("Tokyo Night Storm"),
            Self::Nord => SchemeName::Proper("Nord"),
            Self::GruvboxDark => SchemeName::Proper("Gruvbox Dark"),
            Self::RosePine => SchemeName::Proper("Rosé Pine"),
        }
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Default => DEFAULT_DARK,
            Self::OledDark => OLED_DARK,
            Self::CatppuccinMocha => CATPPUCCIN_MOCHA,
            Self::CatppuccinMacchiato => CATPPUCCIN_MACCHIATO,
            Self::CatppuccinFrappe => CATPPUCCIN_FRAPPE,
            Self::TokyoNightStorm => TOKYO_NIGHT_STORM,
            Self::Nord => NORD_DARK,
            Self::GruvboxDark => GRUVBOX_DARK,
            Self::RosePine => ROSE_PINE_MAIN,
        }
    }
}

impl ActiveColorScheme {
    pub fn is_dark(self) -> bool {
        match self {
            Self::Light(_) => false,
            Self::Dark(_) => true,
            Self::Custom(custom) => custom.is_dark(),
        }
    }

    pub fn uses_house_accents(self) -> bool {
        matches!(
            self,
            Self::Light(LightColorScheme::Default)
                | Self::Dark(DarkColorScheme::Default | DarkColorScheme::OledDark)
        )
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Light(scheme) => scheme.seed(),
            Self::Dark(scheme) => scheme.seed(),
            Self::Custom(custom) => custom.seed(),
        }
    }

    pub fn to_custom(self) -> CustomColorScheme {
        match self {
            Self::Light(scheme) => CustomColorScheme::copy_of(BuiltInColorScheme::Light(scheme)),
            Self::Dark(scheme) => CustomColorScheme::copy_of(BuiltInColorScheme::Dark(scheme)),
            Self::Custom(custom) => custom,
        }
    }
}

impl From<BuiltInColorScheme> for ActiveColorScheme {
    fn from(scheme: BuiltInColorScheme) -> Self {
        match scheme {
            BuiltInColorScheme::Light(s) => Self::Light(s),
            BuiltInColorScheme::Dark(s) => Self::Dark(s),
        }
    }
}

impl BuiltInColorScheme {
    pub fn id(self) -> &'static str {
        match self {
            Self::Light(s) => s.id(),
            Self::Dark(s) => s.id(),
        }
    }

    pub fn name(self) -> SchemeName {
        match self {
            Self::Light(s) => s.name(),
            Self::Dark(s) => s.name(),
        }
    }

    pub fn seed(self) -> PaletteSeed {
        match self {
            Self::Light(s) => s.seed(),
            Self::Dark(s) => s.seed(),
        }
    }
}

pub const CUSTOM_SCHEME_ID: &str = "custom";

impl SchemePolarity {
    pub fn select_key(self) -> &'static str {
        match self {
            Self::Light => "color-scheme-light",
            Self::Dark => "color-scheme-dark",
        }
    }

    pub fn custom_key(self) -> &'static str {
        match self {
            Self::Light => "color-scheme-custom-light",
            Self::Dark => "color-scheme-custom-dark",
        }
    }

    fn built_in(self, raw: &str) -> BuiltInColorScheme {
        match self {
            Self::Light => BuiltInColorScheme::Light(LightColorScheme::parse(raw)),
            Self::Dark => BuiltInColorScheme::Dark(DarkColorScheme::parse(raw)),
        }
    }

    fn selected(self, cfg: &Value) -> &str {
        cfg.get(self.select_key())
            .and_then(Value::as_str)
            .unwrap_or("default")
    }

    pub fn active_from_config(self, cfg: &Value) -> ActiveColorScheme {
        let raw = self.selected(cfg);
        if is_custom_id(raw) {
            ActiveColorScheme::Custom(self.custom_from_config(cfg))
        } else {
            self.built_in(raw).into()
        }
    }

    pub fn has_saved_custom(self, cfg: &Value) -> bool {
        cfg.get(self.custom_key()).is_some_and(Value::is_object)
    }

    pub fn custom_from_config(self, cfg: &Value) -> CustomColorScheme {
        if let Some(saved) = cfg.get(self.custom_key()).and_then(Value::as_object) {
            return CustomColorScheme::from_map(self, saved);
        }
        let raw = self.selected(cfg);
        let base = if is_custom_id(raw) {
            self.built_in("default")
        } else {
            self.built_in(raw)
        };
        CustomColorScheme::copy_of(base)
    }

    pub fn recolored_custom(self, cfg: &Value, role: ColorRole, rgb: u32) -> Value {
        let mut value = self
            .custom_from_config(cfg)
            .with_color(role, rgb)
            .to_value();
        let saved_base = cfg
            .get(self.custom_key())
            .and_then(|saved| saved.get("base"))
            .and_then(Value::as_str);
        // A base from a newer version reads as the default, keep its name for that version
        if let Some(base) = saved_base.filter(|base| !self.knows(base)) {
            value["base"] = Value::from(base);
        }
        value
    }

    fn knows(self, raw: &str) -> bool {
        raw.trim().eq_ignore_ascii_case("default") || self.built_in(raw) != self.built_in("default")
    }
}

fn is_custom_id(raw: &str) -> bool {
    raw.trim().eq_ignore_ascii_case(CUSTOM_SCHEME_ID)
}

impl ColorRole {
    pub const ALL: [Self; 6] = [
        Self::Accent,
        Self::Background,
        Self::Text,
        Self::Success,
        Self::Warning,
        Self::Danger,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Accent => "accent",
            Self::Background => "background",
            Self::Text => "text",
            Self::Success => "success",
            Self::Warning => "warning",
            Self::Danger => "danger",
        }
    }
}

impl KeyColors {
    pub fn of(seed: PaletteSeed) -> Self {
        Self {
            accent: seed.primary,
            background: seed.bg,
            text: seed.text_1,
            success: seed.success,
            warning: seed.warning,
            danger: seed.danger,
        }
    }

    pub fn get(self, role: ColorRole) -> u32 {
        match role {
            ColorRole::Accent => self.accent,
            ColorRole::Background => self.background,
            ColorRole::Text => self.text,
            ColorRole::Success => self.success,
            ColorRole::Warning => self.warning,
            ColorRole::Danger => self.danger,
        }
    }

    fn set(&mut self, role: ColorRole, rgb: u32) {
        let slot = match role {
            ColorRole::Accent => &mut self.accent,
            ColorRole::Background => &mut self.background,
            ColorRole::Text => &mut self.text,
            ColorRole::Success => &mut self.success,
            ColorRole::Warning => &mut self.warning,
            ColorRole::Danger => &mut self.danger,
        };
        *slot = rgb & 0x00ff_ffff;
    }
}

impl CustomColorScheme {
    pub fn copy_of(base: BuiltInColorScheme) -> Self {
        Self {
            base,
            colors: KeyColors::of(base.seed()),
        }
    }

    fn from_map(polarity: SchemePolarity, saved: &Map<String, Value>) -> Self {
        let base_raw = saved
            .get("base")
            .and_then(Value::as_str)
            .unwrap_or("default");
        let mut scheme = Self::copy_of(polarity.built_in(base_raw));
        for role in ColorRole::ALL {
            if let Some(rgb) = saved
                .get(role.key())
                .and_then(Value::as_str)
                .and_then(parse_hex_rgb)
            {
                scheme.colors.set(role, rgb);
            }
        }
        scheme
    }

    pub fn to_value(self) -> Value {
        let mut map = Map::new();
        map.insert("base".into(), Value::from(self.base.id()));
        for role in ColorRole::ALL {
            map.insert(
                role.key().into(),
                Value::from(format_hex_rgb(self.colors.get(role))),
            );
        }
        Value::Object(map)
    }

    pub fn base(self) -> BuiltInColorScheme {
        self.base
    }

    pub fn colors(self) -> KeyColors {
        self.colors
    }

    pub fn with_color(mut self, role: ColorRole, rgb: u32) -> Self {
        self.colors.set(role, rgb);
        self
    }

    pub fn reset(self) -> Self {
        Self::copy_of(self.base)
    }

    pub fn is_dark(self) -> bool {
        matches!(self.base, BuiltInColorScheme::Dark(_))
    }

    pub fn seed(self) -> PaletteSeed {
        let base = self.base.seed();
        let c = self.colors;
        let mut seed = base;
        if c.background != base.bg || c.text != base.text_1 {
            let (s1, s2, border_a, strong_a) = if base.is_dark {
                (0.025, 0.06, 0x14, 0x29)
            } else {
                (0.03, 0.065, 0x12, 0x24)
            };
            seed.bg = c.background;
            seed.text_1 = c.text;
            seed.surface_1 = mix_rgb(c.background, c.text, s1);
            seed.surface_2 = mix_rgb(c.background, c.text, s2);
            seed.card = if base.is_dark {
                seed.surface_1
            } else {
                c.background
            };
            seed.popover = if base.is_dark {
                seed.surface_2
            } else {
                c.background
            };
            seed.border_rgba = (c.text << 8) | border_a;
            seed.border_strong_rgba = (c.text << 8) | strong_a;
            seed.text_2 = mix_rgb(c.text, c.background, 0.31);
            seed.text_3 = mix_rgb(c.text, c.background, 0.55);
        }
        if c.accent != base.primary {
            seed.primary = c.accent;
            if base.chart_download == base.primary {
                seed.chart_download = c.accent;
            }
            seed.on_accent = readable_on(c.accent, base.on_accent);
        }
        if c.danger != base.danger {
            seed.danger = c.danger;
            seed.danger_fg = readable_on(c.danger, base.danger_fg);
        }
        seed.success = c.success;
        seed.warning = c.warning;
        seed
    }
}

pub fn parse_hex_rgb(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#').unwrap_or(trimmed);
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

pub fn format_hex_rgb(rgb: u32) -> String {
    format!("#{:06x}", rgb & 0x00ff_ffff)
}

fn channels(rgb: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as f32)
}

fn mix_rgb(from: u32, to: u32, amount: f32) -> u32 {
    let a = channels(from);
    let b = channels(to);
    (0..3).fold(0, |acc, i| {
        let v = (a[i] + (b[i] - a[i]) * amount).round().clamp(0.0, 255.0) as u32;
        (acc << 8) | v
    })
}

fn luminance(rgb: u32) -> f32 {
    let [r, g, b] = channels(rgb).map(|c| {
        let c = c / 255.0;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

fn contrast(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn readable_on(fill: u32, preferred: u32) -> u32 {
    const LIGHT_INK: u32 = 0xffffff;
    const DARK_INK: u32 = 0x111111;
    if contrast(preferred, fill) >= 2.5 {
        preferred
    } else if contrast(LIGHT_INK, fill) >= contrast(DARK_INK, fill) {
        LIGHT_INK
    } else {
        DARK_INK
    }
}

const DEFAULT_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xffffff,
    surface_1: 0xf8f8f9,
    surface_2: 0xf0f0f2,
    card: 0xffffff,
    popover: 0xffffff,
    border_rgba: 0x00000012,
    border_strong_rgba: 0x00000024,
    text_1: 0x17181a,
    text_2: 0x5c5f66,
    text_3: 0x9498a1,
    primary: 0x619eff,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x22c55e,
    warning: 0xf59e0b,
    danger: 0xef4444,
    seeding: 0xa78bfa,
    scheduled: 0x38bdf8,
    chart_download: 0x619eff,
    chart_upload: 0x5c5f66,
};

const DEFAULT_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x16161d,
    surface_1: 0x1c1c25,
    surface_2: 0x262631,
    card: 0x1c1c25,
    popover: 0x262631,
    border_rgba: 0xffffff14,
    border_strong_rgba: 0xffffff29,
    text_1: 0xececf3,
    text_2: 0xa6a6b5,
    text_3: 0x7a7a8c,
    primary: 0x619eff,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x22c55e,
    warning: 0xf59e0b,
    danger: 0xef4444,
    seeding: 0xa78bfa,
    scheduled: 0x38bdf8,
    chart_download: 0x619eff,
    chart_upload: 0xa6a6b5,
};

const OLED_DARK: PaletteSeed = PaletteSeed {
    bg: 0x000000,
    surface_1: 0x0b0b0b,
    surface_2: 0x161616,
    card: 0x0b0b0b,
    popover: 0x161616,
    text_1: 0xececec,
    text_2: 0xa3a3a3,
    text_3: 0x808080,
    chart_upload: 0xa3a3a3,
    ..DEFAULT_DARK
};

const CATPPUCCIN_LATTE: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xeff1f5,
    surface_1: 0xe6e9ef,
    surface_2: 0xccd0da,
    card: 0xeff1f5,
    popover: 0xeff1f5,
    border_rgba: 0xccd0daff,
    border_strong_rgba: 0xbcc0ccff,
    text_1: 0x4c4f69,
    text_2: 0x5c5f77,
    text_3: 0x8c8fa1,
    primary: 0x1e66f5,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x40a02b,
    warning: 0xdf8e1d,
    danger: 0xd20f39,
    seeding: 0x8839ef,
    scheduled: 0x04a5e5,
    chart_download: 0x179299,
    chart_upload: 0xfe640b,
};

const CATPPUCCIN_MOCHA: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x1e1e2e,
    surface_1: 0x181825,
    surface_2: 0x313244,
    card: 0x181825,
    popover: 0x313244,
    border_rgba: 0x313244ff,
    border_strong_rgba: 0x45475aff,
    text_1: 0xcdd6f4,
    text_2: 0xbac2de,
    text_3: 0x7f849c,
    primary: 0x89b4fa,
    on_accent: 0x11111b,
    danger_fg: 0x11111b,
    success: 0xa6e3a1,
    warning: 0xf9e2af,
    danger: 0xf38ba8,
    seeding: 0xcba6f7,
    scheduled: 0x89dceb,
    chart_download: 0x94e2d5,
    chart_upload: 0xfab387,
};

const CATPPUCCIN_MACCHIATO: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x24273a,
    surface_1: 0x1e2030,
    surface_2: 0x363a4f,
    card: 0x1e2030,
    popover: 0x363a4f,
    border_rgba: 0x363a4fff,
    border_strong_rgba: 0x494d64ff,
    text_1: 0xcad3f5,
    text_2: 0xb8c0e0,
    text_3: 0x8087a2,
    primary: 0x8aadf4,
    on_accent: 0x181926,
    danger_fg: 0x181926,
    success: 0xa6da95,
    warning: 0xeed49f,
    danger: 0xed8796,
    seeding: 0xc6a0f6,
    scheduled: 0x91d7e3,
    chart_download: 0x8bd5ca,
    chart_upload: 0xf5a97f,
};

const CATPPUCCIN_FRAPPE: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x303446,
    surface_1: 0x292c3c,
    surface_2: 0x414559,
    card: 0x292c3c,
    popover: 0x414559,
    border_rgba: 0x414559ff,
    border_strong_rgba: 0x51576dff,
    text_1: 0xc6d0f5,
    text_2: 0xb5bfe2,
    text_3: 0x838ba7,
    primary: 0x8caaee,
    on_accent: 0x232634,
    danger_fg: 0x232634,
    success: 0xa6d189,
    warning: 0xe5c890,
    danger: 0xe78284,
    seeding: 0xca9ee6,
    scheduled: 0x99d1db,
    chart_download: 0x81c8be,
    chart_upload: 0xef9f76,
};

const TOKYO_NIGHT_DAY: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xe1e2e7,
    surface_1: 0xd5d6db,
    surface_2: 0xc4c8da,
    card: 0xe9e9ed,
    popover: 0xe9e9ed,
    border_rgba: 0xc4c8daff,
    border_strong_rgba: 0x9aa5ceff,
    text_1: 0x343b58,
    text_2: 0x565a6e,
    text_3: 0x848cb5,
    primary: 0x34548a,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x587539,
    warning: 0x8c6c3e,
    danger: 0xc64343,
    seeding: 0x7847bd,
    scheduled: 0x007197,
    chart_download: 0x118c74,
    chart_upload: 0xb15c00,
};

const TOKYO_NIGHT_STORM: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x24283b,
    surface_1: 0x1f2335,
    surface_2: 0x292e42,
    card: 0x1f2335,
    popover: 0x292e42,
    border_rgba: 0x292e42ff,
    border_strong_rgba: 0x414868ff,
    text_1: 0xc0caf5,
    text_2: 0xa9b1d6,
    text_3: 0x565f89,
    primary: 0x7aa2f7,
    on_accent: 0x15161e,
    danger_fg: 0x15161e,
    success: 0x9ece6a,
    warning: 0xe0af68,
    danger: 0xf7768e,
    seeding: 0xbb9af7,
    scheduled: 0x7dcfff,
    chart_download: 0x1abc9c,
    chart_upload: 0xff9e64,
};

const NORD_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xeceff4,
    surface_1: 0xe5e9f0,
    surface_2: 0xd8dee9,
    card: 0xeceff4,
    popover: 0xeceff4,
    border_rgba: 0xd8dee9ff,
    border_strong_rgba: 0xc2cbd9ff,
    text_1: 0x2e3440,
    text_2: 0x434c5e,
    text_3: 0x4c566a,
    primary: 0x3b6ea5,
    on_accent: 0xffffff,
    danger_fg: 0xffffff,
    success: 0x62804a,
    warning: 0x9a7426,
    danger: 0xa9444e,
    seeding: 0x82597b,
    scheduled: 0x3b7a8c,
    chart_download: 0x4c7c7b,
    chart_upload: 0xb46246,
};

const NORD_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x2e3440,
    surface_1: 0x3b4252,
    surface_2: 0x434c5e,
    card: 0x3b4252,
    popover: 0x434c5e,
    border_rgba: 0x434c5eff,
    border_strong_rgba: 0x4c566aff,
    text_1: 0xeceff4,
    text_2: 0xd8dee9,
    text_3: 0x7b88a1,
    primary: 0x88c0d0,
    on_accent: 0x2e3440,
    danger_fg: 0x2e3440,
    success: 0xa3be8c,
    warning: 0xebcb8b,
    danger: 0xe2858e,
    seeding: 0xb48ead,
    scheduled: 0x81a1c1,
    chart_download: 0x8fbcbb,
    chart_upload: 0xd08770,
};

const GRUVBOX_LIGHT: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xfbf1c7,
    surface_1: 0xf2e5bc,
    surface_2: 0xebdbb2,
    card: 0xfbf1c7,
    popover: 0xfbf1c7,
    border_rgba: 0xd5c4a1ff,
    border_strong_rgba: 0xbdae93ff,
    text_1: 0x282828,
    text_2: 0x504945,
    text_3: 0x7c6f64,
    primary: 0x076678,
    on_accent: 0xfbf1c7,
    danger_fg: 0xfbf1c7,
    success: 0x79740e,
    warning: 0xb57614,
    danger: 0x9d0006,
    seeding: 0x8f3f71,
    scheduled: 0x427b58,
    chart_download: 0x427b58,
    chart_upload: 0xaf3a03,
};

const GRUVBOX_DARK: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x282828,
    surface_1: 0x1d2021,
    surface_2: 0x3c3836,
    card: 0x1d2021,
    popover: 0x3c3836,
    border_rgba: 0x3c3836ff,
    border_strong_rgba: 0x504945ff,
    text_1: 0xebdbb2,
    text_2: 0xd5c4a1,
    text_3: 0x928374,
    primary: 0x83a598,
    on_accent: 0x1d2021,
    danger_fg: 0x1d2021,
    success: 0xb8bb26,
    warning: 0xfabd2f,
    danger: 0xfb4934,
    seeding: 0xd3869b,
    scheduled: 0x8ec07c,
    chart_download: 0x8ec07c,
    chart_upload: 0xfe8019,
};

const ROSE_PINE_DAWN: PaletteSeed = PaletteSeed {
    is_dark: false,
    bg: 0xfaf4ed,
    surface_1: 0xf2e9e1,
    surface_2: 0xdfdad9,
    card: 0xfffaf3,
    popover: 0xfffaf3,
    border_rgba: 0xdfdad9ff,
    border_strong_rgba: 0xcecacdff,
    text_1: 0x575279,
    text_2: 0x686382,
    text_3: 0x9893a5,
    primary: 0x286983,
    on_accent: 0xfaf4ed,
    danger_fg: 0xfaf4ed,
    success: 0x56949f,
    warning: 0xea9d34,
    danger: 0xa64965,
    seeding: 0x907aa9,
    scheduled: 0x56949f,
    chart_download: 0x56949f,
    chart_upload: 0xd7827e,
};

const ROSE_PINE_MAIN: PaletteSeed = PaletteSeed {
    is_dark: true,
    bg: 0x191724,
    surface_1: 0x1f1d2e,
    surface_2: 0x26233a,
    card: 0x1f1d2e,
    popover: 0x26233a,
    border_rgba: 0x26233aff,
    border_strong_rgba: 0x403d52ff,
    text_1: 0xe0def4,
    text_2: 0x908caa,
    text_3: 0x6e6a86,
    primary: 0xebbcba,
    on_accent: 0x191724,
    danger_fg: 0x191724,
    success: 0x9ccfd8,
    warning: 0xf6c177,
    danger: 0xeb6f92,
    seeding: 0xc4a7e7,
    scheduled: 0x31748f,
    chart_download: 0x9ccfd8,
    chart_upload: 0xf6c177,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_fresh_copy_keeps_the_built_in_palette() {
        for scheme in LightColorScheme::ALL {
            let custom = ActiveColorScheme::Light(scheme).to_custom();
            assert_eq!(custom.seed(), scheme.seed());
            assert!(!custom.is_dark());
        }
        for scheme in DarkColorScheme::ALL {
            let custom = ActiveColorScheme::Dark(scheme).to_custom();
            assert_eq!(custom.seed(), scheme.seed());
            assert!(custom.is_dark());
        }
    }

    #[test]
    fn dark_is_eigengrau_and_oled_dark_is_true_black() {
        let active = |cfg| SchemePolarity::Dark.active_from_config(&cfg);
        let dark = active(json!({}));
        assert_eq!(dark, active(json!({ "color-scheme-dark": "default" })));
        assert_eq!(dark.seed().bg, 0x16161d);
        let oled = active(json!({ "color-scheme-dark": "oled-dark" }));
        assert_eq!(oled, ActiveColorScheme::Dark(DarkColorScheme::OledDark));
        assert_eq!(oled.seed().bg, 0x000000);
        for scheme in DarkColorScheme::ALL {
            assert_eq!(DarkColorScheme::parse(scheme.id()), scheme);
        }
    }

    #[test]
    fn without_a_saved_scheme_custom_copies_the_selected_one() {
        let cfg = json!({ "color-scheme-dark": "nord" });
        assert!(!SchemePolarity::Dark.has_saved_custom(&cfg));
        assert_eq!(
            SchemePolarity::Dark.custom_from_config(&cfg),
            CustomColorScheme::copy_of(BuiltInColorScheme::Dark(DarkColorScheme::Nord))
        );
        let cfg = json!({ "color-scheme-light": "custom" });
        assert_eq!(
            SchemePolarity::Light.active_from_config(&cfg),
            ActiveColorScheme::Custom(CustomColorScheme::copy_of(BuiltInColorScheme::Light(
                LightColorScheme::Default
            )))
        );
    }

    #[test]
    fn a_saved_scheme_round_trips_through_the_config() {
        let custom = CustomColorScheme::copy_of(BuiltInColorScheme::Light(
            LightColorScheme::CatppuccinLatte,
        ))
        .with_color(ColorRole::Accent, 0x8839ef);
        let cfg = json!({
            "color-scheme-light": "Custom",
            "color-scheme-custom-light": custom.to_value(),
        });
        assert_eq!(cfg["color-scheme-custom-light"]["accent"], "#8839ef");
        assert_eq!(cfg["color-scheme-custom-light"]["base"], "catppuccin-latte");
        assert_eq!(
            SchemePolarity::Light.active_from_config(&cfg),
            ActiveColorScheme::Custom(custom)
        );
        assert_eq!(
            SchemePolarity::Dark.active_from_config(&cfg),
            ActiveColorScheme::Dark(DarkColorScheme::Default)
        );
        assert_eq!(custom.reset().colors(), KeyColors::of(CATPPUCCIN_LATTE));
    }

    #[test]
    fn unreadable_saved_values_fall_back_to_the_base() {
        let cfg = json!({
            "color-scheme-dark": "custom",
            "color-scheme-custom-dark": {
                "base": "nope",
                "accent": "blue",
                "background": "#12345",
                "text": 7,
                "danger": "  #ABCDEF ",
            },
        });
        let custom = SchemePolarity::Dark.custom_from_config(&cfg);
        assert_eq!(
            custom.base(),
            BuiltInColorScheme::Dark(DarkColorScheme::Default)
        );
        let expected = KeyColors {
            danger: 0xabcdef,
            ..KeyColors::of(DEFAULT_DARK)
        };
        assert_eq!(custom.colors(), expected);
    }

    #[test]
    fn recoloring_keeps_a_base_from_a_newer_version() {
        let recolored = |base: &str| {
            let cfg = json!({ "color-scheme-custom-dark": { "base": base, "text": "#eeeeee" } });
            SchemePolarity::Dark.recolored_custom(&cfg, ColorRole::Accent, 0x123456)
        };
        let newer = recolored("midnight-2030");
        assert_eq!(newer["base"], "midnight-2030");
        assert_eq!(newer["accent"], "#123456");
        assert_eq!(newer["text"], "#eeeeee");
        assert_eq!(recolored("oled-dark")["base"], "oled-dark");
        assert_eq!(recolored("gruvbox")["base"], "gruvbox-dark");
        assert_eq!(recolored("default")["base"], "default");
    }

    #[test]
    fn changed_key_colors_derive_the_colors_around_them() {
        let base = BuiltInColorScheme::Dark(DarkColorScheme::Default);
        let seed = CustomColorScheme::copy_of(base)
            .with_color(ColorRole::Background, 0x000000)
            .with_color(ColorRole::Text, 0xffffff)
            .with_color(ColorRole::Accent, 0xffff66)
            .seed();
        assert_eq!(seed.bg, 0x000000);
        assert_eq!(seed.text_1, 0xffffff);
        assert_eq!(seed.surface_1, 0x060606);
        assert_eq!(seed.card, seed.surface_1);
        assert_eq!(seed.popover, seed.surface_2);
        assert_eq!(seed.border_rgba, 0xffffff14);
        assert_eq!(seed.primary, 0xffff66);
        assert_eq!(seed.on_accent, 0x111111);
        assert_eq!(seed.danger_fg, DEFAULT_DARK.danger_fg);
        assert_eq!(seed.seeding, DEFAULT_DARK.seeding);
        assert!(seed.text_3 < seed.text_2 && seed.text_2 < seed.text_1);
    }

    #[test]
    fn hex_colors_parse_and_format() {
        assert_eq!(parse_hex_rgb("#1e66f5"), Some(0x1e66f5));
        assert_eq!(parse_hex_rgb("1E66F5"), Some(0x1e66f5));
        assert_eq!(parse_hex_rgb("#1e66f5ff"), None);
        assert_eq!(parse_hex_rgb("#+e66f5"), None);
        assert_eq!(format_hex_rgb(0xff1e66f5), "#1e66f5");
    }
}
