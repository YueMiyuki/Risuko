use std::sync::{Arc, OnceLock};

use risuko_core::utils::format::format_speed_precision;
use tiny_skia::{Pixmap, Transform};
use usvg::{fontdb, Options, Tree};

pub const TRAY_ICON_WIDTH: u32 = 38;
pub const TRAY_HEIGHT: u32 = 36;
const SPEED_TEXT_MAX_WIDTH: u32 = 114;

const SQUIRREL_GLYPH: &str = r##"<g transform="translate(0, 4)" fill="none"><path d="M22 8c3-2 6-1 7 2s0 6-2 8c-1.5 1.5-3 2-5 2" stroke="#ffffff" stroke-width="2.6" stroke-linecap="round"/><path d="M24 12c1.5 0 3 1 3 2.5S26 17 24.5 17" stroke="#ffffff" stroke-width="1.6" stroke-linecap="round" opacity=".6"/><circle cx="12" cy="14" r="8" stroke="#ffffff" stroke-width="2.6"/><path d="M6 8C5 6 6 4 8 4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><path d="M14 6c0-2 1-4 3-4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><circle cx="9" cy="13" r="1.6" fill="#ffffff"/><circle cx="15" cy="13" r="1.6" fill="#ffffff"/><circle cx="12" cy="16" r="1.1" fill="#ffffff"/><path d="M6 16c-1 .5-2 .5-2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/><path d="M18 16c1 .5 2 .5 2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/></g>"##;

fn font_db() -> Arc<fontdb::Database> {
    static DB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        for path in [
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/System/Library/Fonts/SFNS.ttf",
        ] {
            let _ = db.load_font_file(path);
        }
        if db.faces().next().is_none() {
            db.load_system_fonts();
        }
        Arc::new(db)
    })
    .clone()
}

fn text_svg_options() -> Options<'static> {
    Options {
        fontdb: font_db(),
        font_family: "Arial".to_string(),
        ..Default::default()
    }
}

fn render_svg_monochrome(
    svg: &str,
    width: u32,
    height: u32,
    with_fonts: bool,
) -> Result<Vec<u8>, String> {
    let opts = if with_fonts {
        text_svg_options()
    } else {
        Options::default()
    };
    let tree = Tree::from_str(svg, &opts).map_err(|e| e.to_string())?;
    let mut pixmap = Pixmap::new(width, height).ok_or_else(|| "invalid pixmap size".to_string())?;
    resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
    let mut out = vec![0u8; (width * height * 4) as usize];
    for (src, dst) in pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let a = src[3];
        if a > 0 {
            dst[0] = 255;
            dst[1] = 255;
            dst[2] = 255;
            dst[3] = a;
        }
    }
    Ok(out)
}

pub fn speed_text_width(download_speed: u64, upload_speed: u64, held: u32) -> u32 {
    let ul = format_speed_precision(upload_speed, 1);
    let dl = format_speed_precision(download_speed, 1);
    let probe = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="{h}" viewBox="0 0 200 {h}"><text x="0" y="14.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{ul}</text><text x="0" y="31.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{dl}</text></svg>"##,
        h = TRAY_HEIGHT,
    );
    let measured = Tree::from_str(&probe, &text_svg_options())
        .ok()
        .map(|tree| tree.root().abs_bounding_box().width())
        .unwrap_or(SPEED_TEXT_MAX_WIDTH as f32);
    let fitted = (measured.ceil() as u32)
        .min(SPEED_TEXT_MAX_WIDTH)
        .next_multiple_of(2);
    // Only grows during a transfer, so neighbouring menu bar items stay put
    if download_speed == 0 && upload_speed == 0 {
        fitted
    } else {
        fitted.max(held)
    }
}

pub fn render_tray_template_rgba(active: bool) -> Result<(Vec<u8>, u32, u32), String> {
    let dot = if active {
        r##"<circle cx="33.5" cy="7.5" r="3.2" fill="#ffffff"/>"##
    } else {
        ""
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><svg x="1" y="3" width="36" height="30" viewBox="2.4 4.6 28.6 23.0">{glyph}</svg>{dot}</svg>"#,
        w = TRAY_ICON_WIDTH,
        h = TRAY_HEIGHT,
        glyph = SQUIRREL_GLYPH,
        dot = dot,
    );
    let rgba = render_svg_monochrome(&svg, TRAY_ICON_WIDTH, TRAY_HEIGHT, false)?;
    Ok((rgba, TRAY_ICON_WIDTH, TRAY_HEIGHT))
}

pub fn render_speedometer_rgba(
    download_speed: u64,
    upload_speed: u64,
    active: bool,
    text_w: u32,
) -> (Vec<u8>, u32, u32) {
    let ul = format_speed_precision(upload_speed, 1);
    let dl = format_speed_precision(download_speed, 1);
    let icon_w: u32 = 36;
    let gap: u32 = 8;
    let right_pad: u32 = 4;
    let total_w = icon_w + gap + text_w + right_pad;
    let text_x = icon_w + gap;
    let dot = if active {
        r##"<circle cx="32.5" cy="7.5" r="3.0" fill="#ffffff"/>"##
    } else {
        ""
    };
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><svg x="0" y="3" width="36" height="30" viewBox="2.4 4.6 28.6 23.0">{glyph}</svg>{dot}<text x="{text_x}" y="14.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{ul}</text><text x="{text_x}" y="31.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{dl}</text></svg>"##,
        w = total_w,
        h = TRAY_HEIGHT,
        glyph = SQUIRREL_GLYPH,
        dot = dot,
    );
    let rgba = render_svg_monochrome(&svg, total_w, TRAY_HEIGHT, true)
        .unwrap_or_else(|_| vec![0u8; (total_w * TRAY_HEIGHT * 4) as usize]);
    (rgba, total_w, TRAY_HEIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_transparent_corner_tray_template() {
        let (rgba, w, h) = render_tray_template_rgba(false).expect("render tray template");
        let (active_rgba, aw, ah) = render_tray_template_rgba(true).expect("render active tray");
        assert_eq!((aw, ah), (w, h));
        assert_ne!(rgba, active_rgba, "active tray icon must differ from idle");
        assert_eq!((w, h), (TRAY_ICON_WIDTH, TRAY_HEIGHT));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        assert_eq!(rgba[3], 0, "top-left corner must be transparent");
        let br_alpha = rgba[((h - 1) * w + (w - 1)) as usize * 4 + 3];
        assert_eq!(br_alpha, 0, "bottom-right corner must be transparent");
        let mut min_y = h;
        let mut max_y = 0;
        let mut opaque_count = 0usize;
        let mut aa_count = 0usize;
        for y in 0..h {
            for x in 0..w {
                let a = rgba[(y * w + x) as usize * 4 + 3];
                if a > 200 {
                    opaque_count += 1;
                }
                if a > 0 && a < 255 {
                    aa_count += 1;
                }
                if a > 128 {
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        assert!(opaque_count > 60, "squirrel silhouette must be visible");
        assert!(aa_count > 20, "squirrel silhouette must be anti-aliased");
        assert!(
            max_y >= min_y && (max_y - min_y + 1) >= 26,
            "squirrel icon height must fill menu bar cleanly: {}..={}",
            min_y,
            max_y
        );
    }

    struct Blanks {
        between: u32,
        right: u32,
    }

    fn blanks(rgba: &[u8], w: u32, h: u32) -> Blanks {
        let inked = |x: &u32| (0..h).any(|y| rgba[(y * w + x) as usize * 4 + 3] > 128);
        let logo_end = (30..w).find(|x| !inked(x)).unwrap_or(w);
        let text_start = (logo_end..w).find(inked).unwrap_or(w);
        let text_end = (text_start..w).rev().find(inked).unwrap_or(text_start);
        Blanks {
            between: text_start - logo_end,
            right: w - 1 - text_end,
        }
    }

    #[test]
    fn item_hugs_the_speed_text() {
        const KB: u64 = 1024;
        const MB: u64 = 1024 * KB;
        for (download, upload) in [(0, 0), (312 * KB, 4 * KB), (52 * MB, 0), (1023 * MB, MB)] {
            let text_w = speed_text_width(download, upload, 0);
            let (rgba, w, h) = render_speedometer_rgba(download, upload, false, text_w);
            assert_eq!(h, TRAY_HEIGHT);
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            let Blanks { between, right } = blanks(&rgba, w, h);
            assert!(
                (6..=11).contains(&between) && (4..=8).contains(&right),
                "between={between} right={right} for {download}/{upload}"
            );
        }
    }

    #[test]
    fn width_only_grows_until_transfers_stop() {
        let idle = speed_text_width(0, 0, 0);
        let fast = speed_text_width(312 * 1024, 0, idle);
        assert!(fast > idle);
        assert_eq!(speed_text_width(4 * 1024, 0, fast), fast);
        assert_eq!(speed_text_width(0, 0, fast), idle);
    }
}
