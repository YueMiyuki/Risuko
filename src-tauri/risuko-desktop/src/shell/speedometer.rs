use std::sync::{Arc, OnceLock};

use risuko_core::utils::format::bytes_to_size;
use tiny_skia::{Pixmap, Transform};
use usvg::{fontdb, Options, Tree};

pub const TRAY_ICON_WIDTH: u32 = 38;
pub const TRAY_HEIGHT: u32 = 36;

const SQUIRREL_GLYPH: &str = r##"<g transform="translate(0, 4)" fill="none"><path d="M22 8c3-2 6-1 7 2s0 6-2 8c-1.5 1.5-3 2-5 2" stroke="#ffffff" stroke-width="2.6" stroke-linecap="round"/><path d="M24 12c1.5 0 3 1 3 2.5S26 17 24.5 17" stroke="#ffffff" stroke-width="1.6" stroke-linecap="round" opacity=".6"/><circle cx="12" cy="14" r="8" stroke="#ffffff" stroke-width="2.6"/><path d="M6 8C5 6 6 4 8 4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><path d="M14 6c0-2 1-4 3-4s3 2 2 4" stroke="#ffffff" stroke-width="2.2" stroke-linecap="round"/><circle cx="9" cy="13" r="1.6" fill="#ffffff"/><circle cx="15" cy="13" r="1.6" fill="#ffffff"/><circle cx="12" cy="16" r="1.1" fill="#ffffff"/><path d="M6 16c-1 .5-2 .5-2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/><path d="M18 16c1 .5 2 .5 2 .5" stroke="#ffffff" stroke-linecap="round" opacity=".5"/></g>"##;

fn font_db() -> Arc<fontdb::Database> {
    static DB: OnceLock<Arc<fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = fontdb::Database::new();
        #[cfg(target_os = "macos")]
        let candidates = [
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Helvetica.ttc",
            "/System/Library/Fonts/SFNS.ttf",
        ];
        #[cfg(target_os = "windows")]
        let candidates = [
            r"C:\Windows\Fonts\arial.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
        ];
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
        ];
        for path in candidates {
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

fn measure_speed_text_width(ul: &str, dl: &str) -> u32 {
    let probe = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="{h}" viewBox="0 0 200 {h}"><text x="0" y="14.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{ul}</text><text x="0" y="31.5" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{dl}</text></svg>"##,
        h = TRAY_HEIGHT,
    );
    let measured = Tree::from_str(&probe, &text_svg_options())
        .ok()
        .map(|tree| tree.root().abs_bounding_box().width())
        .unwrap_or(42.0);
    let clamped = (measured.ceil() as u32).clamp(36, 96);
    clamped.div_ceil(6) * 6
}

pub fn render_tray_template_rgba(_active: bool) -> Result<(Vec<u8>, u32, u32), String> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><svg x="1" y="3" width="36" height="30" viewBox="2.4 4.6 28.6 23.0">{glyph}</svg></svg>"#,
        w = TRAY_ICON_WIDTH,
        h = TRAY_HEIGHT,
        glyph = SQUIRREL_GLYPH,
    );
    let rgba = render_svg_monochrome(&svg, TRAY_ICON_WIDTH, TRAY_HEIGHT, false)?;
    Ok((rgba, TRAY_ICON_WIDTH, TRAY_HEIGHT))
}

pub fn render_speedometer_rgba(
    download_speed: u64,
    upload_speed: u64,
    _active: bool,
) -> (Vec<u8>, u32, u32) {
    let ul = format!("{}/s", bytes_to_size(upload_speed));
    let dl = format!("{}/s", bytes_to_size(download_speed));
    let icon_w: u32 = 36;
    let gap: u32 = 4;
    let right_pad: u32 = 2;
    let text_w = measure_speed_text_width(&ul, &dl);
    let total_w = icon_w + gap + text_w + right_pad;
    let text_x = total_w - right_pad;
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><svg x="0" y="3" width="36" height="30" viewBox="2.4 4.6 28.6 23.0">{glyph}</svg><text x="{text_x}" y="14.5" text-anchor="end" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{ul}</text><text x="{text_x}" y="31.5" text-anchor="end" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="16" font-weight="400" fill="#ffffff">{dl}</text></svg>"##,
        w = total_w,
        h = TRAY_HEIGHT,
        glyph = SQUIRREL_GLYPH,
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
        for active in [false, true] {
            let (rgba, w, h) = render_tray_template_rgba(active).expect("render tray template");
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
    }

    #[test]
    fn renders_compact_speedometer_with_tight_gap() {
        let (idle_rgba, idle_w, idle_h) = render_speedometer_rgba(0, 0, false);
        assert_eq!(idle_h, TRAY_HEIGHT);
        assert_eq!(idle_rgba.len(), (idle_w * idle_h * 4) as usize);
        assert!(
            idle_w <= 90,
            "idle 0 B/s badge must stay compact, got width={idle_w}"
        );
        let mut icon_right = 0u32;
        let mut text_left = idle_w;
        for y in 0..idle_h {
            for x in 0..idle_w {
                let a = idle_rgba[(y * idle_w + x) as usize * 4 + 3];
                if a > 128 {
                    if x < 37 {
                        icon_right = icon_right.max(x);
                    } else {
                        text_left = text_left.min(x);
                    }
                }
            }
        }
        assert!(icon_right >= 30, "squirrel icon must be full-sized on left");
        assert!(text_left < idle_w, "speed text must render on right");
        assert!(
            text_left.saturating_sub(icon_right) <= 12,
            "gap between squirrel and speed text must be tight: icon_right={icon_right}, text_left={text_left}"
        );

        let (fast_rgba, fast_w, fast_h) =
            render_speedometer_rgba(52 * 1024 * 1024, 512 * 1024, true);
        assert_eq!(fast_h, TRAY_HEIGHT);
        assert_eq!(fast_rgba.len(), (fast_w * fast_h * 4) as usize);
        assert!(
            fast_w > 90,
            "active MB/s badge must expand to fit speed text, got width={fast_w}"
        );
        let has_left_icon = (0..fast_h)
            .any(|y| (0..36).any(|x| fast_rgba[(y * fast_w + x) as usize * 4 + 3] > 200));
        let has_right_text = (0..fast_h)
            .any(|y| (38..fast_w).any(|x| fast_rgba[(y * fast_w + x) as usize * 4 + 3] > 180));
        assert!(has_left_icon);
        assert!(has_right_text);
    }
}
