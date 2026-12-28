use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::{div, px, App, Div, Hsla, ParentElement as _, SharedString, Styled};

use super::icon::icon;
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::gap;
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

// A fact in a longer line: the line breaks between the facts and not in one
pub fn unbroken(fact: &str) -> String {
    fact.replace(' ', "\u{a0}")
}

// The colour stays on the mark, words in it are hard to read
pub fn remark(mark: IconName, color: Hsla, text: impl Into<SharedString>, cx: &App) -> Div {
    let p = Palette::current(cx);
    h_flex()
        .flex_row_dir(cx)
        .items_start()
        .gap(gap::PEER)
        .child(icon(mark, 14., cx).mt(px(2.)).text_color(color))
        .child(
            div()
                .min_w_0()
                .note(&p)
                .text_color(p.text_2)
                .child(paragraph(text)),
        )
}
