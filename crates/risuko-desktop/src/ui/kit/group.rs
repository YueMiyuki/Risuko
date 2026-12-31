use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, IntoElement, ParentElement, Pixels, RenderOnce, SharedString,
    Styled as _, Window,
};

use super::text::TextStyle as _;
use crate::ui::paragraph::paragraph;
use crate::ui::shared::prefs;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

const LEAST_LABEL: f32 = 180.;

const LEVEL: Pixels = inset::CARD;

#[derive(IntoElement, Default)]
pub struct Group {
    title: Option<SharedString>,
    framed: bool,
    rows: Vec<(usize, AnyElement)>,
}

impl Group {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn framed(mut self) -> Self {
        self.framed = true;
        self
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = Some(title.into());
        self
    }

    // A row that depends on one above it stands further in
    pub fn at_level(mut self, level: usize, row: impl IntoElement) -> Self {
        self.rows.push((level, row.into_any_element()));
        self
    }

    pub fn under<E: IntoElement>(self, rows: impl IntoIterator<Item = E>) -> Self {
        rows.into_iter()
            .fold(self, |group, row| group.at_level(1, row))
    }
}

impl ParentElement for Group {
    fn extend(&mut self, rows: impl IntoIterator<Item = AnyElement>) {
        self.rows.extend(rows.into_iter().map(|row| (0, row)));
    }
}

impl RenderOnce for Group {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let bordered = self.framed && prefs(cx).ui_layout().chrome_borders;
        let mut card = v_flex()
            .w_full()
            .rounded(radius::CARD)
            .bg(p.surface_1)
            .when(bordered, |el| el.border_1().border_color(p.border));
        for (index, (level, row)) in self.rows.into_iter().enumerate() {
            let further_in = LEVEL * level as f32;
            card = card
                .when(index > 0, |el| {
                    let line = div().h(px(1.)).bg(p.border).me(inset::WELL, cx);
                    el.child(line.ms(inset::WELL + further_in, cx))
                })
                .child(div().w_full().ps(further_in, cx).child(row));
        }
        v_flex()
            .w_full()
            .gap(gap::PEER)
            .when_some(self.title, |el, title| {
                el.child(
                    div()
                        .ps(inset::WELL, cx)
                        .heading(&p)
                        .child(paragraph(title)),
                )
            })
            .child(card)
    }
}

#[derive(IntoElement)]
pub struct Row {
    label: SharedString,
    hint: Option<SharedString>,
    control: Option<AnyElement>,
    below: Vec<AnyElement>,
    one_line: bool,
    is_off: bool,
}

impl Row {
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: label.into(),
            hint: None,
            control: None,
            below: Vec::new(),
            one_line: false,
            is_off: false,
        }
    }

    pub fn one_line(mut self) -> Self {
        self.one_line = true;
        self
    }

    // Greys the label along with a disabled control
    pub fn off(mut self, is_off: bool) -> Self {
        self.is_off = is_off;
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn control(mut self, control: impl IntoElement) -> Self {
        self.control = Some(control.into_any_element());
        self
    }

    pub fn below(mut self, el: impl IntoElement) -> Self {
        self.below.push(el.into_any_element());
        self
    }
}

impl RenderOnce for Row {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_named = !self.label.is_empty() || self.hint.is_some();
        let one_line = self.one_line;
        let ink = if self.is_off { p.text_3 } else { p.text_1 };
        let text = move |text: SharedString| {
            if one_line {
                div().truncate().child(text)
            } else {
                div().child(paragraph(text))
            }
        };
        v_flex()
            .w_full()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_wrap()
                    .min_h(px(28.))
                    .items_center()
                    .gap_x(gap::SECTION)
                    .gap_y(gap::PEER)
                    .when(is_named, |head| {
                        head.child(
                            v_flex()
                                // Takes nearly all the room, and moves a wide control to its own line
                                .flex_grow(1000.)
                                .flex_basis(px(LEAST_LABEL))
                                .min_w_0()
                                .child(text(self.label).text_size(sp(13.)).text_color(ink))
                                .when_some(self.hint, |el, hint| el.child(text(hint).note(&p))),
                        )
                    })
                    .when_some(self.control, |head, control| {
                        head.child(
                            h_flex()
                                .flex_row_dir(cx)
                                .flex_grow(1.)
                                // On a line of its own it starts under its label
                                .when(!is_named, |el| el.justify_flex_end())
                                .child(control),
                        )
                    }),
            )
            .children(self.below)
    }
}
