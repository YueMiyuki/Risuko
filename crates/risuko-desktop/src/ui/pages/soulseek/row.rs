use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, Div, ElementId, FocusHandle, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Role, ScrollStrategy, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, UniformListScrollHandle,
    Window,
};

use crate::ui::kit::{fold_mark, icon, TextStyle as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::Palette;

pub const ROW_HEIGHT: f32 = 44.;
pub const TREE_ROW_HEIGHT: f32 = 30.;
pub const MARK: f32 = 15.;
const INDENT: f32 = 20.;

pub struct Cursor {
    pub at: Option<usize>,
    pub scroll: UniformListScrollHandle,
    pub focus: FocusHandle,
}

impl Cursor {
    pub fn new(cx: &mut App) -> Self {
        Self {
            at: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_stop(true),
        }
    }

    pub fn start_over(&mut self) {
        self.at = None;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
    }

    pub fn step(&mut self, key: &str, len: usize) -> bool {
        let Some(end) = len.checked_sub(1) else {
            return false;
        };
        let place = match (key, self.at) {
            ("home", _) | ("down" | "up", None) => 0,
            ("end", _) => end,
            ("up", Some(at)) => at.saturating_sub(1).min(end),
            ("down", Some(at)) => (at + 1).min(end),
            _ => return false,
        };
        self.go(place);
        true
    }

    pub fn go(&mut self, place: usize) {
        self.at = Some(place);
        self.scroll.scroll_to_item(place, ScrollStrategy::Nearest);
    }

    pub fn press(&mut self, place: usize, window: &mut Window, cx: &mut App) {
        self.at = Some(place);
        self.focus.focus(window, cx);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chosen {
    Nothing,
    Part,
    All,
}

impl Chosen {
    pub fn of(files: &[usize], chosen: &HashSet<usize>) -> Self {
        if chosen.is_empty() || files.is_empty() {
            Chosen::Nothing
        } else if files.iter().all(|id| chosen.contains(id)) {
            Chosen::All
        } else if files.iter().any(|id| chosen.contains(id)) {
            Chosen::Part
        } else {
            Chosen::Nothing
        }
    }
}

pub fn tick(id: impl Into<ElementId>, state: Chosen, label: impl Into<SharedString>) -> Checkbox {
    Checkbox::new(id)
        .checked(state == Chosen::All)
        .indeterminate(state == Chosen::Part)
        .accessibility_label(label)
        .tab_stop(false)
}

#[derive(Default)]
pub struct Look {
    pub is_chosen: bool,
    pub is_at: bool,
    pub depth: usize,
}

// Chosen neighbours stay apart, and a list keeps rows of one height
pub fn spaced(row: Stateful<Div>, height: f32) -> AnyElement {
    div()
        .w_full()
        .h(px(height))
        .py(gap::BOUND / 2.)
        .child(row.test_support())
        .into_any_element()
}

pub fn entry(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    look: Look,
    cx: &App,
) -> Stateful<Div> {
    let p = Palette::current(cx);
    let start = inset::CONTROL + px(INDENT * look.depth as f32);
    h_flex()
        .id(id)
        .flex_row_dir(cx)
        .role(Role::ListItem)
        .aria_label(label.into())
        .aria_selected(look.is_chosen)
        .group("slsk-row")
        .size_full()
        .ps(start, cx)
        .pe(inset::CONTROL, cx)
        .gap(gap::PEER)
        .items_center()
        .rounded(radius::CONTROL)
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .when(look.is_at, |el| el.border_color(p.border_strong))
        .map(|el| {
            if look.is_chosen {
                el.bg(p.primary_soft)
            } else {
                el.hover(move |s| s.bg(p.fill))
            }
        })
}

// Names come from peers, a line break in one would run into the rows around it
pub fn one_line(text: impl Into<SharedString>) -> SharedString {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    let text = text.into();
    if text.contains(breaks) {
        text.replace(breaks, " ").into()
    } else {
        text
    }
}

pub fn texts(name: impl Into<SharedString>, note: impl Into<SharedString>, cx: &App) -> Div {
    let p = Palette::current(cx);
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().body(&p).child(one_line(name)))
        .child(div().truncate().note(&p).child(one_line(note)))
}

pub fn mark(name: IconName, cx: &App) -> Icon {
    icon(name, MARK, cx).text_color(Palette::current(cx).text_3)
}

pub fn chevron(is_open: bool, cx: &App) -> Icon {
    mark(fold_mark(is_open), cx)
}

pub fn numbered(prefix: &str, number: usize) -> SharedString {
    format!("{prefix}-{number}").into()
}

pub fn arrows(cx: &App) -> (&'static str, &'static str) {
    if LayoutDirection::global(cx).is_rtl() {
        ("left", "right")
    } else {
        ("right", "left")
    }
}

pub fn on_hover(cx: &App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .flex_shrink_0()
        .opacity(0.)
        .group_hover("slsk-row", |s| s.opacity(1.))
}
