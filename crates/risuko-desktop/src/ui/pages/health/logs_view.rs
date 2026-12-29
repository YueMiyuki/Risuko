use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarAxis};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, font, px, uniform_list, AnyElement, App, Context, Font, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior, ParentElement as _, Pixels,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    TextRun, Window,
};

use super::lines::{Level, Line};
use super::logs::{Logs, State};
use crate::ui::kit::{empty, picker, search_field, spinner, Btn, TextStyle as _};
use crate::ui::shared::tr;
use crate::ui::spacing::{gap, inset, page_inset, radius};
use crate::ui::system;
use crate::ui::theme::{focus_ring, mono_font_family, sp, tabular_nums, Palette};

const FILE_WIDTH: f32 = 206.;
const LEVEL_WIDTH: f32 = 156.;
const SEARCH_WIDTH: f32 = 200.;
// The filters take a row of their own rather than squeeze in beside the tabs
const FILTERS_WIDTH: f32 = 520.;

fn color_of(level: Level, p: &Palette) -> Hsla {
    match level {
        Level::Error => p.danger,
        Level::Warn => p.warning,
        Level::Trace | Level::Debug | Level::Info | Level::Unknown => p.text_3,
    }
}

fn level_column(labels: &[SharedString], window: &mut Window) -> Pixels {
    let size = sp(11.).to_pixels(window.rem_size());
    let font = Font {
        weight: FontWeight::BOLD,
        ..font(mono_font_family())
    };
    labels.iter().fold(px(40.), |widest, label| {
        let run = TextRun {
            len: label.len(),
            font: font.clone(),
            color: Hsla::default(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(label.clone(), size, &[run], None);
        widest.max(line.width)
    })
}

struct Columns {
    labels: [SharedString; 6],
    level: Pixels,
}

fn row(
    line: &Line,
    at: usize,
    columns: &Columns,
    is_selected: bool,
    cx: &mut Context<Logs>,
) -> AnyElement {
    let p = Palette::current(cx);
    h_flex()
        .id(SharedString::from(format!("log-row-{}", line.number)))
        .role(Role::ListItem)
        .aria_label(line.raw.clone())
        .aria_selected(is_selected)
        .w_full()
        .px(inset::WELL)
        .py(inset::CHIP)
        .gap(gap::GROUP)
        .items_start()
        .cursor_pointer()
        .whitespace_nowrap()
        .text_size(sp(11.))
        .when(is_selected, |el| el.bg(p.fill_press))
        .when(!is_selected, |el| el.hover(move |s| s.bg(p.fill_hover)))
        .on_click(cx.listener(move |logs, _, window, cx| logs.copy(at, window, cx)))
        .child(
            div()
                .w(sp(34.))
                .flex_shrink_0()
                .text_right()
                .font_features(tabular_nums())
                .text_color(p.text_3)
                .child(line.number.to_string()),
        )
        .when_some(line.time.clone(), |el, time| {
            el.child(
                div()
                    .flex_shrink_0()
                    .font_features(tabular_nums())
                    .text_color(p.text_3)
                    .child(time),
            )
        })
        .child(
            div()
                .w(columns.level)
                .flex_shrink_0()
                .font_bold()
                .text_color(color_of(line.level, &p))
                .child(columns.labels[line.level as usize].clone()),
        )
        .child(div().text_color(p.text_1).child(line.message.clone()))
        .test_support()
        .into_any_element()
}

impl Logs {
    pub fn actions(&mut self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut actions = Vec::new();
        if !self.is_following() {
            let label = tr("health.logs-newest", cx);
            let jump = Btn::icon("log-newest", IconName::ArrowDown, label)
                .on_click(cx.listener(|logs, _, _, cx| logs.jump_to_end(cx)));
            actions.push(jump.into_any_element());
        }
        let label = tr("health.fixes.open-log-dir", cx);
        let open = Btn::icon("log-open-folder", IconName::FolderOpen, label)
            .on_click(|_, window, cx| system::open_log_folder(window, cx));
        let label = tr("health.logs-refresh", cx);
        let refresh = Btn::icon("log-refresh-btn", IconName::RefreshCw, label)
            .last()
            .busy(self.state == State::Loading)
            .on_click(cx.listener(|logs, _, window, cx| {
                logs.state = State::Loading;
                logs.reload(window, cx);
            }));
        actions.extend([open.into_any_element(), refresh.into_any_element()]);
        actions
    }

    pub fn filters(&mut self, cx: &mut Context<Self>) -> AnyElement {
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_flex_end()
            .flex_grow(1.)
            .flex_basis(px(FILTERS_WIDTH))
            .min_w_0()
            .gap(gap::PEER)
            .child(
                // Fills the line once the search has moved to one of its own
                div().flex_grow(1.).flex_basis(px(FILE_WIDTH)).child(
                    picker(&self.file_picker, cx)
                        .disabled(self.files.is_empty())
                        .placeholder(tr("health.logs-no-files", cx)),
                ),
            )
            .child(
                div()
                    .w(px(LEVEL_WIDTH))
                    .child(picker(&self.level_picker, cx)),
            )
            .child(
                div()
                    .flex_grow(1000.)
                    .flex_basis(px(0.))
                    .min_w(px(SEARCH_WIDTH))
                    .child(search_field(&self.query, cx).id("log-search")),
            )
            .into_any_element()
    }

    fn list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let labels =
            Level::ALL.map(|level| SharedString::from(tr(level.label(), cx).to_uppercase()));
        let columns = Columns {
            level: level_column(&labels, window),
            labels,
        };
        let rows = uniform_list(
            "log-lines",
            self.shown.rows.len(),
            cx.processor(move |logs, range: Range<usize>, _, cx| {
                let lines = logs.lines.clone();
                range
                    .filter_map(|shown| {
                        let at = *logs.shown.rows.get(shown)?;
                        let is_selected = logs.selected == Some(at);
                        Some(row(lines.get(at)?, at, &columns, is_selected, cx))
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.scroll)
        .with_width_from_item(Some(self.shown.widest))
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .size_full();
        div()
            .id("log-list")
            .role(Role::List)
            .aria_label(tr("health.logs-title", cx))
            .track_focus(&self.focus)
            .focus_visible(move |s| focus_ring(s, p.primary))
            .on_key_down(cx.listener(Self::key))
            // The button to the newest line comes and goes with the scrolling
            .on_scroll(cx.listener(|_, _, _, cx| cx.notify()))
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .rounded(radius::CARD)
            .bg(p.surface_1)
            .py(inset::CONTROL)
            .font_family(mono_font_family())
            .child(rows)
            .scrollbar(&self.scroll, ScrollbarAxis::Both)
            .into_any_element()
    }

    fn state(&self, cx: &App) -> Option<AnyElement> {
        let quiet = |icon, key| empty(icon, tr(key, cx), None, cx).into_any_element();
        match &self.state {
            State::Failed(error) => {
                Some(empty(IconName::CircleX, error.clone(), None, cx).into_any_element())
            }
            State::Loading if self.lines.is_empty() => {
                let p = Palette::current(cx);
                let wheel = h_flex()
                    .flex_1()
                    .size_full()
                    .justify_center()
                    .child(spinner("log-loading", 18., p.text_3, cx));
                Some(wheel.into_any_element())
            }
            State::Loading | State::Ready if self.files.is_empty() => {
                Some(quiet(IconName::FileText, "health.logs-no-files"))
            }
            State::Loading | State::Ready if self.shown.rows.is_empty() => {
                Some(quiet(IconName::SearchX, "health.logs-empty"))
            }
            State::Loading | State::Ready => None,
        }
    }
}

impl Render for Logs {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let body = match self.state(cx) {
            Some(state) => state,
            None => self.list(window, cx),
        };
        v_flex()
            .id("log-view")
            .size_full()
            .px(page_inset(window))
            .pb(inset::WELL)
            .gap(gap::PEER)
            .child(v_flex().flex_1().min_h_0().child(body))
            .when(self.is_truncated, |el| {
                let text = tr("health.logs-truncated", cx);
                el.child(div().note(&p).text_start(cx).child(text))
            })
            .test_support()
    }
}
