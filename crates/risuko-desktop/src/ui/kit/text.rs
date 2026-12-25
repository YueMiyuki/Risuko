use gpui_kit::component::StyledExt as _;
use gpui_kit::Styled;

use crate::ui::theme::{sp, tabular_nums, Palette};

pub trait TextStyle: Styled + Sized {
    fn title(self, p: &Palette) -> Self {
        self.text_size(sp(20.)).font_semibold().text_color(p.text_1)
    }

    fn heading(self, p: &Palette) -> Self {
        self.text_size(sp(13.)).font_semibold().text_color(p.text_1)
    }

    fn body(self, p: &Palette) -> Self {
        self.text_size(sp(13.)).text_color(p.text_1)
    }

    fn note(self, p: &Palette) -> Self {
        self.text_size(sp(11.5))
            .font_features(tabular_nums())
            .text_color(p.text_3)
    }
}

impl<T: Styled> TextStyle for T {}
