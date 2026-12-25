use serde_json::{Map, Value};

use super::contrast::{ink_on, mix};
use super::{BuiltInColorScheme, ColorRole, KeyColors, PaletteSeed, SchemePolarity};

// White stays on a mid-tone of the user's choice, whoever draws it picks a shade that carries it
const FAINT: f32 = 2.5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CustomColorScheme {
    base: BuiltInColorScheme,
    colors: KeyColors,
}

impl CustomColorScheme {
    pub fn copy_of(base: BuiltInColorScheme) -> Self {
        Self {
            base,
            colors: KeyColors::of(base.seed()),
        }
    }

    pub(super) fn from_map(polarity: SchemePolarity, saved: &Map<String, Value>) -> Self {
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
            seed.surface_1 = mix(c.background, c.text, s1);
            seed.surface_2 = mix(c.background, c.text, s2);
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
            seed.text_2 = mix(c.text, c.background, 0.31);
            seed.text_3 = mix(c.text, c.background, 0.55);
        }
        if c.accent != base.primary {
            seed.primary = c.accent;
            if base.chart_download == base.primary {
                seed.chart_download = c.accent;
            }
            seed.on_accent = ink_on(c.accent, base.on_accent, FAINT);
        }
        if c.danger != base.danger {
            seed.danger = c.danger;
            seed.danger_fg = ink_on(c.danger, base.danger_fg, FAINT);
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
