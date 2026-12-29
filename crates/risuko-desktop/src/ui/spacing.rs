use gpui_kit::{px, Pixels, Window};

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
    pub const DIALOG: Pixels = px(24.0);
    pub const PAGE: Pixels = px(32.0);
    pub const EMPTY: Pixels = px(32.0);
}

pub mod radius {
    use super::{px, Pixels};

    pub const MARK: Pixels = px(4.0);
    pub const INNER: Pixels = px(6.0);
    pub const CONTROL: Pixels = px(8.0);
    pub const CARD: Pixels = px(12.0);
    pub const DIALOG: Pixels = px(16.0);

    // Corners this far inside a rounded frame run parallel to it
    pub fn inside(outer: Pixels, gap: Pixels) -> Pixels {
        (outer - gap).max(MARK)
    }
}

pub fn page_inset(window: &Window) -> Pixels {
    if window.viewport_size().width < px(568.0) {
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

    #[test]
    fn a_corner_inside_a_frame_is_smaller_by_the_gap_but_never_sharp() {
        assert_eq!(radius::inside(radius::CARD, inset::CHIP), radius::CONTROL);
        assert_eq!(radius::inside(radius::CARD, inset::CARD), radius::MARK);
    }
}
