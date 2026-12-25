use serde_json::{Map, Value};

use super::{BuiltInColorScheme, ColorRole, KeyColors, PaletteSeed, SchemePolarity};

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
