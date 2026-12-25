use std::sync::{Arc, OnceLock};

use tiny_skia::{Pixmap, Transform};
use usvg::{fontdb, Options, Tree};

const STILL_WIDTH: u32 = 38;
const HEIGHT: u32 = 36;
const ICON_WIDTH: u32 = 36;
const GAP: u32 = 8;
const RIGHT_PAD: u32 = 4;
const TEXT_MAX_WIDTH: u32 = 114;

const SQUIRREL_GLYPH: &str = r##"<g transform="translate(0, 4)" fill="none"><path d="M22 8c3-2 6-1 7 2s0 6-2 8c-1.5 1.5-3 2-5 2" stroke="#ffffff" stroke-width="2.6" stroke-linecap="round"/><path d="M24 12c1.5 0 3 1 3 2.5S26 17 24.5 17" stroke="#ffffff" stroke-width="1.6" stroke-linecap="round" opacity=".6"/><circle cx="12" cy="14" r="8" stroke="#ffffff" stroke-width="2.6"/><path d="M6 8C5 6 6 4 8 4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><path d="M14 6c0-2 1-4 3-4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><circle cx="9" cy="13" r="1.6" fill="#ffffff"/><circle cx="15" cy="13" r="1.6" fill="#ffffff"/><circle cx="12" cy="16" r="1.1" fill="#ffffff"/><path d="M6 16c-1 .5-2 .5-2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/><path d="M18 16c1 .5 2 .5 2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/></g>"##;

// White on transparent, as a menu bar template wants it
pub struct Drawn {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    // Hand it back with the next speeds so that the item does not shrink
    pub text_width: u32,
}

fn options() -> Options<'static> {
    static FONTS: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut fonts = fontdb::Database::new();
        for path in [
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/System/Library/Fonts/SFNS.ttf",
        ] {
            let _ = fonts.load_font_file(path);
        }
        if fonts.faces().next().is_none() {
            fonts.load_system_fonts();
        }
        Arc::new(fonts)
    });
    Options {
        fontdb: fonts.clone(),
        font_family: "Arial".to_string(),
        ..Options::default()
    }
}

fn svg(width: u32, icon_x: u32, is_active: bool, dot: (f32, f32), text: &str) -> String {
    let dot = if is_active {
        let (x, r) = dot;
        format!(r##"<circle cx="{x}" cy="7.5" r="{r}" fill="#ffffff"/>"##)
    } else {
        String::new()
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{HEIGHT}" viewBox="0 0 {width} {HEIGHT}"><svg x="{icon_x}" y="3" width="36" height="30" viewBox="2.4 4.6 28.6 23.0">{SQUIRREL_GLYPH}</svg>{dot}{text}</svg>"#
    )
}

fn draw(tree: &Tree, width: u32, text_width: u32) -> Result<Drawn, String> {
    let mut pixmap = Pixmap::new(width, HEIGHT).ok_or("invalid pixmap size")?;
    resvg::render(tree, Transform::identity(), &mut pixmap.as_mut());
    let mut rgba = pixmap.take();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        let alpha = pixel[3];
        *pixel = if alpha > 0 {
            [255, 255, 255, alpha]
        } else {
            [0; 4]
        };
    }
    Ok(Drawn {
        rgba,
        width,
        height: HEIGHT,
        text_width,
    })
}

pub fn still(is_active: bool) -> Result<Drawn, String> {
    let svg = svg(STILL_WIDTH, 1, is_active, (33.5, 3.2), "");
    let tree = Tree::from_str(&svg, &Options::default()).map_err(|e| e.to_string())?;
    draw(&tree, STILL_WIDTH, 0)
}

// Upload above download, at least as wide as `held`
pub fn with_speeds(down: &str, up: &str, is_active: bool, held: u32) -> Result<Drawn, String> {
    let x = ICON_WIDTH + GAP;
    let line = |y: f32, speed: &str| {
        format!(
            r##"<text x="{x}" y="{y}" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{speed}</text>"##
        )
    };
    let text = format!(
        r#"<g id="speeds">{}{}</g>"#,
        line(14.5, up),
        line(31.5, down)
    );
    let widest = x + TEXT_MAX_WIDTH + RIGHT_PAD;
    let svg = svg(widest, 0, is_active, (32.5, 3.0), &text);
    let tree = Tree::from_str(&svg, &options()).map_err(|e| e.to_string())?;
    let measured = tree
        .node_by_id("speeds")
        .map_or(TEXT_MAX_WIDTH as f32, |text| {
            text.abs_bounding_box().width()
        });
    let fitted = (measured.ceil() as u32)
        .min(TEXT_MAX_WIDTH)
        .next_multiple_of(2);
    let text_width = fitted.max(held);
    draw(&tree, x + text_width + RIGHT_PAD, text_width)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(drawn: &Drawn, x: u32, y: u32) -> u8 {
        drawn.rgba[(y * drawn.width + x) as usize * 4 + 3]
    }

    #[test]
    fn the_still_icon_fills_the_menu_bar_and_shows_activity() {
        let idle = still(false).expect("idle");
        let active = still(true).expect("active");
        assert_ne!(idle.rgba, active.rgba);
        assert_eq!((idle.width, idle.height), (STILL_WIDTH, HEIGHT));
        assert_eq!(alpha(&idle, 0, 0), 0);
        let inked: Vec<u32> = (0..HEIGHT)
            .filter(|y| (0..STILL_WIDTH).any(|x| alpha(&idle, x, *y) > 128))
            .collect();
        assert!(inked.len() >= 26, "rows with ink: {inked:?}");
    }

    #[test]
    fn the_item_hugs_the_speed_text_and_only_grows() {
        for (down, up) in [("0 B", "0 B"), ("312 KB", "4 KB"), ("1023.0 MB", "1.0 MB")] {
            let drawn = with_speeds(down, up, false, 0).expect("drawn");
            let is_inked = |x: &u32| (0..HEIGHT).any(|y| alpha(&drawn, *x, y) > 128);
            let logo_end = (30..drawn.width).find(|x| !is_inked(x)).expect("gap");
            let text_start = (logo_end..drawn.width).find(is_inked).expect("text");
            let text_end = (text_start..drawn.width).rev().find(is_inked).expect("end");
            let (between, right) = (text_start - logo_end, drawn.width - 1 - text_end);
            assert!(
                (6..=11).contains(&between) && (4..=8).contains(&right),
                "between={between} right={right} for {down}/{up}"
            );
        }
        let narrow = with_speeds("0 B", "0 B", false, 0).expect("narrow");
        let wide = with_speeds("312.5 KB", "0 B", false, narrow.text_width).expect("wide");
        assert!(wide.width > narrow.width);
        let held = with_speeds("4 KB", "0 B", false, wide.text_width).expect("held");
        assert_eq!(held.width, wide.width);
    }
}
