use super::palettes::{CATPPUCCIN_LATTE, DEFAULT_DARK};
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
    for scheme in LightColorScheme::ALL {
        assert_eq!(LightColorScheme::parse(scheme.id()), scheme);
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
    let custom =
        CustomColorScheme::copy_of(BuiltInColorScheme::Light(LightColorScheme::CatppuccinLatte))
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
