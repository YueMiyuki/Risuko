// What WCAG asks of text and of shapes
pub const TEXT: f32 = 4.5;
pub const SHAPE: f32 = 3.;

const WHITE: u32 = 0xff_ffff;
const DARK: u32 = 0x11_1111;

fn channels(rgb: u32) -> [f32; 3] {
    [16, 8, 0].map(|shift| ((rgb >> shift) & 0xff) as f32)
}

fn packed(channels: [f32; 3]) -> u32 {
    let bytes = channels.map(|c| c.round().clamp(0., 255.) as u32);
    bytes.into_iter().fold(0, |rgb, byte| (rgb << 8) | byte)
}

pub(super) fn mix(from: u32, to: u32, share: f32) -> u32 {
    let (a, b) = (channels(from), channels(to));
    packed([0, 1, 2].map(|i| a[i] + (b[i] - a[i]) * share))
}

fn luminance(rgb: u32) -> f32 {
    let [r, g, b] = channels(rgb).map(|c| {
        let c = c / 255.;
        if c <= 0.040_45 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    });
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

pub fn contrast(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

// The ink a scheme prefers unless it is too faint
pub fn ink_on(fill: u32, preferred: u32, least: f32) -> u32 {
    if contrast(preferred, fill) >= least {
        preferred
    } else if contrast(WHITE, fill) >= contrast(DARK, fill) {
        WHITE
    } else {
        DARK
    }
}

// The nearest shade of a colour that stands out from the ground behind it
pub fn legible(color: u32, ground: u32, least: f32) -> u32 {
    let is_light = contrast(ground, 0) > contrast(ground, WHITE);
    let toward = if is_light { -1. } else { 1. };
    let shade = |by: u16| packed(channels(color).map(|c| c + toward * f32::from(by)));
    let mut shades = (0..=255).map(shade);
    let found = shades.find(|shade| contrast(*shade, ground) >= least);
    found.unwrap_or(color)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_faint_colour_moves_just_far_enough() {
        for (color, ground) in [(0x619eff, WHITE), (0x565f89, 0x1f2335), (0xf59e0b, WHITE)] {
            let shade = legible(color, ground, TEXT);
            let reached = contrast(shade, ground);
            assert!(
                (TEXT..TEXT + 0.2).contains(&reached),
                "{shade:06x} {reached}"
            );
        }
        assert_eq!(legible(0x17181a, WHITE, TEXT), 0x17181a);
        assert_eq!(ink_on(0x619eff, WHITE, 2.5), WHITE);
        assert_eq!(ink_on(0x619eff, WHITE, TEXT), DARK);
    }
}
