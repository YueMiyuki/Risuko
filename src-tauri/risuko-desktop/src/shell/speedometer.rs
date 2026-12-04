pub const BADGE_WIDTH: u32 = 88;
pub const BADGE_HEIGHT: u32 = 44;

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

pub fn render_speedometer_rgba(download_speed: u64, upload_speed: u64) -> Vec<u8> {
    let w = BADGE_WIDTH as usize;
    let h = BADGE_HEIGHT as usize;
    let mut buf = vec![0u8; w * h * 4];

    let ul = format!("^{}", format_compact_speed(upload_speed));
    let dl = format!("v{}", format_compact_speed(download_speed));

    draw_text(&mut buf, w, h, &ul, 4, 4, 2);
    draw_text(&mut buf, w, h, &dl, 4, 24, 2);
    buf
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
    fn renders_non_empty_speedometer_rgba() {
        let rgba = render_speedometer_rgba(12 * 1024 * 1024, 512 * 1024);
        assert_eq!(rgba.len(), (BADGE_WIDTH * BADGE_HEIGHT * 4) as usize);
        assert!(rgba.iter().any(|&b| b > 0));
    }
}
