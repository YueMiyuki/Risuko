pub mod contrast;
mod custom;
mod palettes;

use serde_json::Value;

pub use custom::{format_hex_rgb, parse_hex_rgb, CustomColorScheme};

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

impl PaletteSeed {
    // Small text reads on cards and in dialogs too
    pub fn faint_text(self) -> u32 {
        let ground = if self.is_dark {
            self.popover
        } else {
            self.surface_1
        };
        contrast::legible(self.text_3, ground, contrast::TEXT)
    }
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

    fn record(self) -> &'static palettes::Record {
        &palettes::LIGHT[self as usize]
    }

    pub fn id(self) -> &'static str {
        self.record().id
    }

    // An unknown name, perhaps from a newer version, reads as the default
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|scheme| {
                let record = scheme.record();
                record.id == raw || record.aliases.contains(&raw.as_str())
            })
            .unwrap_or_default()
    }

    pub fn name(self) -> SchemeName {
        self.record().name
    }

    pub fn seed(self) -> PaletteSeed {
        self.record().seed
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

    fn record(self) -> &'static palettes::Record {
        &palettes::DARK[self as usize]
    }

    pub fn id(self) -> &'static str {
        self.record().id
    }

    // An unknown name, perhaps from a newer version, reads as the default
    pub fn parse(raw: &str) -> Self {
        let raw = raw.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|scheme| {
                let record = scheme.record();
                record.id == raw || record.aliases.contains(&raw.as_str())
            })
            .unwrap_or_default()
    }

    pub fn name(self) -> SchemeName {
        self.record().name
    }

    pub fn seed(self) -> PaletteSeed {
        self.record().seed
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

#[cfg(test)]
mod tests;
