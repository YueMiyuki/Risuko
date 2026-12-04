use image::imageops::FilterType;

pub const TRAY_ICON_SIZE: u32 = 32;
pub const BADGE_WIDTH: u32 = 112;
pub const BADGE_HEIGHT: u32 = 32;

const TRAY_TEMPLATE_NORMAL_PNG: &[u8] =
    include_bytes!("../../../../static/tray-dark-normal@2x.png");
const TRAY_TEMPLATE_ACTIVE_PNG: &[u8] =
    include_bytes!("../../../../static/tray-dark-active@2x.png");

fn decode_template_glyph(active: bool, target_size: u32) -> Result<image::RgbaImage, String> {
    let bytes = if active {
        TRAY_TEMPLATE_ACTIVE_PNG
    } else {
        TRAY_TEMPLATE_NORMAL_PNG
    };
    let img = image::load_from_memory(bytes)
        .map_err(|e| e.to_string())?
        .resize_exact(target_size, target_size, FilterType::Lanczos3)
        .into_rgba8();
    Ok(img)
}

fn blit_template_glyph(
    buf: &mut [u8],
    buf_w: usize,
    buf_h: usize,
    glyph: &image::RgbaImage,
    offset_x: usize,
    offset_y: usize,
) {
    let (gw, gh) = glyph.dimensions();
    for y in 0..gh as usize {
        let dy = offset_y + y;
        if dy >= buf_h {
            continue;
        }
        for x in 0..gw as usize {
            let dx = offset_x + x;
            if dx >= buf_w {
                continue;
            }
            let px = glyph.get_pixel(x as u32, y as u32);
            let alpha = px[3];
            if alpha > 0 {
                let idx = (dy * buf_w + dx) * 4;
                buf[idx] = 255;
                buf[idx + 1] = 255;
                buf[idx + 2] = 255;
                buf[idx + 3] = alpha;
            }
        }
    }
}

pub fn render_tray_template_rgba(active: bool) -> Result<(Vec<u8>, u32, u32), String> {
    let w = TRAY_ICON_SIZE as usize;
    let h = TRAY_ICON_SIZE as usize;
    let glyph = decode_template_glyph(active, 28)?;
    let mut buf = vec![0u8; w * h * 4];
    blit_template_glyph(&mut buf, w, h, &glyph, 2, 2);
    Ok((buf, TRAY_ICON_SIZE, TRAY_ICON_SIZE))
}

pub fn format_compact_speed(bytes_per_sec: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes_per_sec as f64;
    if b >= GB {
        format!("{:.1}G", b / GB)
    } else if b >= MB {
        if b >= 100.0 * MB {
            format!("{:.0}M", b / MB)
        } else {
            format!("{:.1}M", b / MB)
        }
    } else if b >= KB {
        format!("{:.0}K", b / KB)
    } else {
        format!("{}B", bytes_per_sec)
    }
}

pub fn render_speedometer_rgba(download_speed: u64, upload_speed: u64, active: bool) -> Vec<u8> {
    let w = BADGE_WIDTH as usize;
    let h = BADGE_HEIGHT as usize;
    let mut buf = vec![0u8; w * h * 4];

    if let Ok(glyph) = decode_template_glyph(active, 28) {
        blit_template_glyph(&mut buf, w, h, &glyph, 0, 2);
    }

    let ul = format!("^{}", format_compact_speed(upload_speed));
    let dl = format!("v{}", format_compact_speed(download_speed));

    draw_text_right_aligned(&mut buf, w, h, &ul, w.saturating_sub(2), 1, 2);
    draw_text_right_aligned(&mut buf, w, h, &dl, w.saturating_sub(2), 17, 2);
    buf
}

fn draw_text_right_aligned(
    buf: &mut [u8],
    width: usize,
    height: usize,
    text: &str,
    right_x: usize,
    start_y: usize,
    scale: usize,
) {
    let char_count = text.chars().count();
    let text_w = if char_count == 0 {
        0
    } else {
        char_count * 6 * scale - scale
    };
    let start_x = right_x.saturating_sub(text_w).max(32);
    draw_text(buf, width, height, text, start_x, start_y, scale);
}

fn draw_text(
    buf: &mut [u8],
    width: usize,
    height: usize,
    text: &str,
    start_x: usize,
    start_y: usize,
    scale: usize,
) {
    let mut cursor_x = start_x;
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 == 1 {
                    for sy in 0..scale {
                        for sx in 0..scale {
                            let px = cursor_x + col * scale + sx;
                            let py = start_y + row * scale + sy;
                            if px < width && py < height {
                                let idx = (py * width + px) * 4;
                                buf[idx] = 255;
                                buf[idx + 1] = 255;
                                buf[idx + 2] = 255;
                                buf[idx + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
        cursor_x += 6 * scale;
    }
}

fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
        '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
        '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
        '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
        '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
        '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
        '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
        '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
        '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
        '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
        '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x0C, 0x0C],
        'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
        'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
        'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
        'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
        '^' => [0x04, 0x0E, 0x15, 0x04, 0x04, 0x04, 0x04],
        'v' => [0x04, 0x04, 0x04, 0x04, 0x15, 0x0E, 0x04],
        _ => [0x00; 7],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_transparent_corner_tray_template() {
        for active in [false, true] {
            let (rgba, w, h) = render_tray_template_rgba(active).expect("decode tray template");
            assert_eq!((w, h), (TRAY_ICON_SIZE, TRAY_ICON_SIZE));
            assert_eq!(rgba.len(), (w * h * 4) as usize);
            assert_eq!(rgba[3], 0, "top-left corner must be transparent");
            let br_alpha = rgba[((h - 1) * w + (w - 1)) as usize * 4 + 3];
            assert_eq!(br_alpha, 0, "bottom-right corner must be transparent");
            assert!(
                rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 200),
                "interior silhouette must contain opaque pixels"
            );
            let row18_gap_alpha = rgba[(18 * w + 4) as usize * 4 + 3];
            assert_eq!(
                row18_gap_alpha, 0,
                "middle tray slot cutout must remain transparent"
            );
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
            (0..BADGE_HEIGHT as usize).any(|y| (32..w).any(|x| rgba[(y * w + x) * 4 + 3] > 200));
        assert!(has_left_icon, "speedometer must render tray icon on left");
        assert!(
            has_right_text,
            "speedometer must render speed text on right"
        );
    }
}
