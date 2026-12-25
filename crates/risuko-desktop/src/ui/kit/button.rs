use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, Selectable, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, transparent_black, App, ClickEvent, ElementId, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

use super::icon::{fold_mark, icon, spinner};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{focus_ring, sp, Palette};

pub type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

pub const TIP_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Look {
    Fill,
    Primary,
    Danger,
    Quiet,
    QuietDanger,
}

struct Paint {
    rest: Hsla,
    hover: Hsla,
    press: Hsla,
    text: Hsla,
    text_hover: Hsla,
}

impl Look {
    fn paint(self, p: &Palette) -> Paint {
        let (rest, hover, press, text, text_hover) = match self {
            Self::Fill => (p.fill, p.fill_hover, p.fill_press, p.text_1, p.text_1),
            Self::Primary => (
                p.primary,
                p.primary_hover,
                p.primary_active,
                p.primary_fg,
                p.primary_fg,
            ),
            Self::Danger => (
                p.danger,
                p.danger_hover,
                p.danger_active,
                p.danger_fg,
                p.danger_fg,
            ),
            Self::Quiet => (
                transparent_black(),
                p.fill_hover,
                p.fill_press,
                p.text_2,
                p.text_1,
            ),
            Self::QuietDanger => (
                transparent_black(),
                p.danger_soft,
                p.danger_soft,
                p.text_2,
                p.danger,
            ),
        };
        Paint {
            rest,
            hover,
            press,
            text,
            text_hover,
        }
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

#[derive(IntoElement)]
pub struct Btn {
    id: ElementId,
    label: SharedString,
    icon: Option<IconName>,
    shape: Shape,
    look: Look,
    state: State,
    selected: bool,
    hangs: bool,
    height: f32,
    on_click: Option<OnClick>,
}

impl Btn {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            icon: None,
            shape: Shape::Text,
            look: Look::Fill,
            state: State::Ready,
            selected: false,
            hangs: false,
            height: 30.,
            on_click: None,
        }
    }

    pub fn icon(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        Self {
            icon: Some(icon),
            shape: Shape::Icon,
            look: Look::Quiet,
            height: 28.,
            ..Self::new(id, label)
        }
    }

    // A quiet button in a column of fields: its content starts where they do
    pub fn text(id: impl Into<ElementId>, icon: IconName, label: impl Into<SharedString>) -> Self {
        Self {
            hangs: true,
            ..Self::new(id, label).with_icon(icon).quiet().small()
        }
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

// A press on a focused button must not also reach the dialog around it
pub fn keep_activation_key(event: &KeyDownEvent, _: &mut Window, cx: &mut App) {
    if matches!(event.keystroke.key.as_str(), "enter" | "space") {
        cx.stop_propagation();
    }
}

impl RenderOnce for Btn {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        let paint = self.look.paint(&p);
        let ready = self.state == State::Ready;
        let square = self.shape == Shape::Icon;
        let glyph = if self.height <= 24. { 13. } else { 15. };
        let spin = ElementId::from((self.id.clone(), "spin"));
        let tip = self.label.clone();
        let rest = if self.selected {
            p.fill_press
        } else {
            paint.rest
        };
        let text = if self.selected { p.text_1 } else { paint.text };

        h_flex()
            .id(self.id)
            .flex_row_dir(cx)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .h(px(self.height))
            .rounded(px(7.))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .gap(gap::BOUND)
            .bg(rest)
            .text_size(sp(if self.height <= 24. { 12. } else { 13. }))
            .font_medium()
            .text_color(text)
            .when(square, |el| {
                el.w(px(self.height))
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .tooltip_show_delay(TIP_DELAY)
            })
            .when(!square, |el| el.px(inset::WELL))
            .when(self.hangs, |el| el.ms(-inset::WELL, cx))
            .when(self.state == State::Off, |el| el.opacity(0.4))
            .when(self.state != State::Off, |el| {
                el.focusable()
                    .tab_stop(true)
                    .focus_visible(move |s| focus_ring(s, &p))
            })
            .when(ready, |el| {
                el.hover(move |s| s.bg(paint.hover).text_color(paint.text_hover))
                    .active(move |s| s.bg(paint.press))
                    .on_key_down(keep_activation_key)
                    .when_some(self.on_click, |el, f| {
                        el.on_click(move |event, window, cx| {
                            cx.stop_propagation();
                            f(event, window, cx);
                        })
                    })
            })
            .map(|el| match (self.state, self.icon) {
                (State::Busy, _) => el.child(spinner(spin, glyph, text, cx)),
                (State::Ready | State::Off, Some(name)) => el.child(icon(name, glyph, cx)),
                (State::Ready | State::Off, None) => el,
            })
            .when(!square, |el| {
                el.child(div().min_w_0().truncate().child(self.label))
            })
            .test_support()
    }
}
