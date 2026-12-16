use gpui_kit::{px, Pixels};

pub mod gap {
    use super::{px, Pixels};

    pub const BOUND: Pixels = px(4.0);
    pub const PEER: Pixels = px(8.0);
    pub const GROUP: Pixels = px(12.0);
    pub const SECTION: Pixels = px(16.0);
    pub const REGION: Pixels = px(24.0);
}

pub mod inset {
    use super::{px, Pixels};

    pub const CHIP: Pixels = px(4.0);
    pub const CONTROL: Pixels = px(8.0);
    pub const WELL: Pixels = px(12.0);
    pub const CARD: Pixels = px(16.0);
    pub const DIALOG: Pixels = px(20.0);
    pub const PAGE: Pixels = px(32.0);
    pub const EMPTY: Pixels = px(32.0);
}

pub const TITLEBAR_HEIGHT: Pixels = px(36.0);

pub fn page_inset(window_width: Pixels) -> Pixels {
    if window_width < px(568.0) {
        inset::CARD
    } else {
        inset::PAGE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_sit_on_the_four_pixel_grid_and_grow_with_distance() {
        let gaps = [gap::BOUND, gap::PEER, gap::GROUP, gap::SECTION, gap::REGION];
        let insets = [
            inset::CHIP,
            inset::CONTROL,
            inset::WELL,
            inset::CARD,
            inset::DIALOG,
            inset::PAGE,
        ];
        for scale in [gaps.as_slice(), insets.as_slice()] {
            assert!(scale.iter().all(|step| f32::from(*step) % 4.0 == 0.0));
            assert!(scale.windows(2).all(|pair| pair[0] < pair[1]));
        }
    }
}
