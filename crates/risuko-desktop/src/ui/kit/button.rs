use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, Selectable, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, transparent_black, App, ClickEvent, ElementId, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement, Styled as _, TestSupportExt as _, Window,
};

use super::field::field_color;
use super::icon::{fold_mark, icon, spinner};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{focus_ring, sp, Fill, Palette};

pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub const TIP_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Fill,
    Primary,
    Danger,
    Quiet,
    QuietDanger,
    Field,
}

impl Look {
    // The colours at rest and the label under the pointer
    fn paint(self, p: &Palette) -> (Fill, Hsla) {
        let plain = |rest, hover, press, label| Fill {
            rest,
            hover,
            press,
            label,
        };
        let none = transparent_black();
        match self {
            Self::Fill => (
                plain(p.fill, p.fill_hover, p.fill_press, p.text_1),
                p.text_1,
            ),
            Self::Primary => (p.primary_fill, p.primary_fill.label),
            Self::Danger => (p.danger_fill, p.danger_fill.label),
            Self::Quiet => (plain(none, p.fill_hover, p.fill_press, p.text_2), p.text_1),
            Self::QuietDanger => (
                plain(none, p.danger_soft, p.danger_soft, p.text_2),
                p.danger,
            ),
            Self::Field => {
                let paper = field_color(p);
                (plain(paper, paper, p.fill, p.text_1), p.text_1)
            }
        }
    }

    fn is_bare(self) -> bool {
        matches!(self, Self::Quiet | Self::QuietDanger)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ready,
    Off,
    Busy,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    Icon,
}

// The side a quiet button sticks out on, so that its content ends where the fields do
#[derive(Clone, Copy, PartialEq, Eq)]
enum Hang {
    None,
    Start,
    End,
}

#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: SharedString,
    tip: Option<SharedString>,
    icon: Option<IconName>,
    shape: Shape,
    look: Look,
    state: State,
    selected: bool,
    hang: Hang,
    height: f32,
    on_click: Option<OnClick>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            tip: None,
            icon: None,
            shape: Shape::Text,
            look: Look::Fill,
            state: State::Ready,
            selected: false,
            hang: Hang::None,
            height: 30.,
            on_click: None,
        }
    }

    pub fn icon(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        Self {
            tip: Some(label.clone()),
            icon: Some(icon),
            shape: Shape::Icon,
            look: Look::Quiet,
            height: 28.,
            ..Self::new(id, label)
        }
    }

    // A button that stands among the fields of a form and opens something to choose from
    pub fn field(id: impl Into<ElementId>, label: impl Into<SharedString>, icon: IconName) -> Self {
        Self {
            look: Look::Field,
            ..Self::new(id, label).with_icon(icon)
        }
    }

    // Says what a button does whose text only shows a value
    pub fn tip(mut self, tip: impl Into<SharedString>) -> Self {
        self.tip = Some(tip.into());
        self
    }

    pub fn first(mut self) -> Self {
        self.hang = Hang::Start;
        self
    }

    pub fn last(mut self) -> Self {
        self.hang = Hang::End;
        self
    }

    pub fn text(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        Self::new(id, label).with_icon(icon).quiet().small().first()
    }

    pub fn disclosure(
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        is_open: bool,
    ) -> Self {
        Self::text(id, fold_mark(is_open), label)
    }

    pub fn with_icon(mut self, icon: IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn primary(mut self) -> Self {
        self.look = Look::Primary;
        self
    }

    pub fn quiet(mut self) -> Self {
        self.look = Look::Quiet;
        self
    }

    pub fn danger(mut self) -> Self {
        self.look = match self.shape {
            Shape::Text => Look::Danger,
            Shape::Icon => Look::QuietDanger,
        };
        self
    }

    pub fn small(mut self) -> Self {
        self.height = 24.;
        self
    }

    pub fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        if disabled {
            self.state = State::Off;
        }
        self
    }

    pub fn busy(mut self, busy: bool) -> Self {
        if busy {
            self.state = State::Busy;
        }
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl Selectable for Btn {
    fn selected(self, selected: bool) -> Self {
        Self { selected, ..self }
    }

    fn is_selected(&self) -> bool {
        self.selected
    }
}

// What a line with a click needs to work without a mouse
pub trait KeyPress: StatefulInteractiveElement + Sized {
    fn key_press(self, p: &Palette) -> Self {
        let color = p.primary;
        self.focusable()
            .tab_stop(true)
            .focus_visible(move |s| focus_ring(s, color))
            .on_key_down(keep_activation_key)
    }
}

impl<T: StatefulInteractiveElement> KeyPress for T {}

// A press on a focused button must not also reach what is around it
fn keep_activation_key(event: &KeyDownEvent, _: &mut Window, cx: &mut App) {
    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
        cx.stop_propagation();
    }
}

impl RenderOnce for Btn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let (paint, text_hover) = self.look.paint(&p);
        let ready = self.state == State::Ready;
        let square = self.shape == Shape::Icon;
        let glyph = if self.height <= 24. { 13. } else { 15. };
        let is_field = self.look == Look::Field;
        let side = if self.hang == Hang::None && !is_field {
            inset::WELL
        } else {
            inset::CONTROL
        };
        let out = if square {
            px((self.height - glyph) / 2.)
        } else {
            side
        };
        let ring = match self.look {
            Look::Primary | Look::Danger => paint.label,
            Look::Fill | Look::Quiet | Look::QuietDanger | Look::Field => p.primary,
        };
        let spin = ElementId::from((self.id.clone(), "spin"));
        let name = match &self.tip {
            Some(tip) if !square => format!("{tip}: {}", self.label).into(),
            Some(_) | None => self.label.clone(),
        };
        let (rest, text) = match self.state {
            State::Off if self.look.is_bare() => (paint.rest, p.text_3.opacity(0.6)),
            State::Off => (p.fill, p.text_3.opacity(0.8)),
            State::Ready | State::Busy if self.selected => (p.fill_press, p.text_1),
            State::Ready | State::Busy => (paint.rest, paint.label),
        };

        let mark = match (self.state, self.icon) {
            (State::Busy, _) => Some(spinner(spin, glyph, text, cx)),
            (State::Ready | State::Off, Some(name)) => {
                let mark = icon(name, glyph, cx).when(is_field, |mark| mark.text_color(p.text_3));
                Some(mark.into_any_element())
            }
            (State::Ready | State::Off, None) => None,
        };
        let words = (!square).then(|| div().min_w_0().truncate().child(self.label));

        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .role(Role::Button)
            .aria_label(name)
            .h(px(self.height))
            .rounded(if self.height <= 24. {
                radius::INNER
            } else {
                radius::CONTROL
            })
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(gap::BOUND)
            .bg(rest)
            .text_size(sp(if self.height <= 24. { 12. } else { 13. }))
            .when(!is_field, |el| el.font_medium())
            .text_color(text)
            .when(is_field, |el| {
                let el = el.w_full().justify_between();
                el.border_1().border_color(p.border)
            })
            .when(square, |el| el.w(px(self.height)))
            // An open popover or menu needs no tip over it
            .when_some(self.tip.filter(|_| !self.selected), |el, tip| {
                el.tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .tooltip_show_delay(TIP_DELAY)
            })
            .when(!square, |el| el.px(side))
            .map(|el| match self.hang {
                Hang::None => el,
                Hang::Start => el.ms(-out, cx),
                Hang::End => el.me(-out, cx),
            })
            .when(self.state != State::Off, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| focus_ring(s, ring))
            })
            .hover(move |s| {
                if ready {
                    s.bg(paint.hover).text_color(text_hover)
                } else {
                    s
                }
            })
            .when(ready, |el| {
                el.active(move |s| s.bg(paint.press))
                    .on_key_down(keep_activation_key)
                    .when_some(self.on_click, |el, f| {
                        el.on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            f(event, window, cx);
                        })
                    })
            })
            .map(|el| {
                if is_field {
                    el.children(words).children(mark)
                } else {
                    el.children(mark).children(words)
                }
            })
            .test_support()
    }
}
