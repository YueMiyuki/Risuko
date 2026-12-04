use std::sync::{Arc, OnceLock};

use risuko_core::utils::format::bytes_to_size;
use tiny_skia::{Pixmap, Transform};
use usvg::{fontdb, Options, Tree};

pub const TRAY_ICON_SIZE: u32 = 32;
pub const BADGE_WIDTH: u32 = 112;
pub const BADGE_HEIGHT: u32 = 32;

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

fn render_svg_monochrome(
    svg: &str,
    width: u32,
    height: u32,
    with_fonts: bool,
) -> Result<Vec<u8>, String> {
    let mut opts = Options::default();
    if with_fonts {
        opts.fontdb = font_db();
        opts.font_family = "Arial".to_string();
    }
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

pub fn render_tray_template_rgba(_active: bool) -> Result<(Vec<u8>, u32, u32), String> {
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 {size} {size}"><svg x="2" y="2" width="28" height="28" viewBox="2 3 30 25">{glyph}</svg></svg>"#,
        size = TRAY_ICON_SIZE,
        glyph = SQUIRREL_GLYPH,
    );
    let rgba = render_svg_monochrome(&svg, TRAY_ICON_SIZE, TRAY_ICON_SIZE, false)?;
    Ok((rgba, TRAY_ICON_SIZE, TRAY_ICON_SIZE))
}

pub fn render_speedometer_rgba(download_speed: u64, upload_speed: u64, _active: bool) -> Vec<u8> {
    let ul = format!("{}/s", bytes_to_size(upload_speed));
    let dl = format!("{}/s", bytes_to_size(download_speed));
    let svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><svg x="0" y="2" width="28" height="28" viewBox="2 3 30 25">{glyph}</svg><text x="110" y="13" text-anchor="end" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="14.5" font-weight="400" fill="#ffffff">{ul}</text><text x="110" y="29" text-anchor="end" font-family="Arial, Helvetica, DejaVu Sans, sans-serif" font-size="14.5" font-weight="400" fill="#ffffff">{dl}</text></svg>"##,
        w = BADGE_WIDTH,
        h = BADGE_HEIGHT,
        glyph = SQUIRREL_GLYPH,
    );
    render_svg_monochrome(&svg, BADGE_WIDTH, BADGE_HEIGHT, true)
        .unwrap_or_else(|_| vec![0u8; (BADGE_WIDTH * BADGE_HEIGHT * 4) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_transparent_corner_tray_template() {
        for active in [false, true] {
            let (rgba, w, h) = render_tray_template_rgba(active).expect("render tray template");
            assert_eq!((w, h), (TRAY_ICON_SIZE, TRAY_ICON_SIZE));
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert_eq!(rgba[3], 0, "top-left corner must be transparent");
            let br_alpha = rgba[((h - 1) * w + (w - 1)) as usize * 4 + 3];
            assert_eq!(br_alpha, 0, "bottom-right corner must be transparent");
            let opaque_count = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 200)
                .count();
            let aa_count = rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0 && px[3] < 255)
                .count();
            assert!(opaque_count > 40, "squirrel silhouette must be visible");
            assert!(aa_count > 20, "squirrel silhouette must be anti-aliased");
        }
    }

    #[test]
    fn renders_non_empty_speedometer_rgba() {
        let rgba = render_speedometer_rgba(12 * 1024 * 1024, 512 * 1024, true);
        assert_eq!(rgba.len(), (BADGE_WIDTH * BADGE_HEIGHT * 4) as usize);
        let w = BADGE_WIDTH as usize;
        let has_left_icon =
            (0..BADGE_HEIGHT as usize).any(|y| (0..28).any(|x| rgba[(y * w + x) * 4 + 3] > 200));
        let has_right_text =
            (0..BADGE_HEIGHT as usize).any(|y| (32..w).any(|x| rgba[(y * w + x) * 4 + 3] > 180));
        assert!(
            has_left_icon,
            "speedometer must render squirrel icon on left"
        );
        assert!(
            has_right_text,
            "speedometer must render anti-aliased speed text on right"
        );
    }
}
