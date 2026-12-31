use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, LogicalStyledExt as _};
use gpui_kit::component::scroll::{ScrollableElement as _, ScrollbarAxis};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, font, px, uniform_list, AnyElement, App, Context, Font, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ListHorizontalSizingBehavior, ParentElement as _, Pixels,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    TextRun, Window,
};

use super::lines::{Level, Line};
use super::logs::{level_choices, Logs, State};
use crate::ui::kit::{empty, picker, search_field, spinner, Btn, TextStyle as _};
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::{gap, inset, page_inset, radius};
use crate::ui::system;
use crate::ui::theme::{focus_ring, mono_font_family, sp, tabular_nums, Palette};

const FILE_MIN_WIDTH: f32 = 180.;
const FILE_MAX_TRIGGER: f32 = 320.;
const LEVEL_MIN_WIDTH: f32 = 104.;
const LEVEL_MAX_TRIGGER: f32 = 180.;
const SEARCH_MIN_WIDTH: f32 = 160.;
const SEARCH_WIDTH: f32 = 200.;
// Horizontal chrome around picker text: trigger (border + inset + caret) and dropdown (+ check + scrollbar)
const TRIGGER_CHROME: Pixels = px(46.);
const MENU_CHROME: Pixels = px(64.);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FilterLayout {
    Inline { search: Pixels },
    Stacked,
    Compact,
}

pub(super) struct FilterBar {
    pub inline: bool,
    pub element: AnyElement,
}

pub(super) fn choose_filter_layout(
    avail: Pixels,
    tabs_w: Pixels,
    file_w: Pixels,
    level_w: Pixels,
) -> FilterLayout {
    let pickers = file_w + gap::PEER + level_w;
    let min_filters = pickers + gap::PEER + px(SEARCH_MIN_WIDTH);
    let inline_room = avail - tabs_w - gap::REGION - pickers - gap::PEER;
    if inline_room >= px(SEARCH_MIN_WIDTH) {
        return FilterLayout::Inline {
            search: inline_room.min(px(SEARCH_WIDTH)),
        };
    }
    if avail >= min_filters {
        FilterLayout::Stacked
    } else {
        FilterLayout::Compact
    }
}

fn color_of(level: Level, p: &Palette) -> Hsla {
    match level {
        Level::Error => p.danger,
        Level::Warn => p.warning,
        Level::Trace | Level::Debug | Level::Info | Level::Unknown => p.text_3,
    }
}

fn measure_text(text: &str, font: &Font, size: Pixels, window: &mut Window) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color: Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(text.to_string().into(), size, &[run], None)
        .width
}

fn ui_text_font(window: &Window, cx: &App) -> Font {
    let mut style = window.text_style();
    style.font_family = Theme::global(cx).font_family.clone();
    style.font_features = tabular_nums();
    style.font()
}

fn level_column(labels: &[SharedString], window: &mut Window) -> Pixels {
    let size = sp(11.).to_pixels(window.rem_size());
    let font = Font {
        weight: FontWeight::BOLD,
        ..font(mono_font_family())
    };
    labels.iter().fold(px(40.), |widest, label| {
        widest.max(measure_text(label, &font, size, window))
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

    fn file_picker_widths(&self, window: &mut Window, cx: &App) -> (Pixels, Pixels) {
        let font = ui_text_font(window, cx);
        let size = sp(13.).to_pixels(window.rem_size());
        let widest = if self.files.is_empty() {
            measure_text(&tr("health.logs-no-files", cx), &font, size, window)
        } else {
            self.files.iter().fold(px(0.), |widest, file| {
                let name = measure_text(&file.name, &font, size, window);
                let bytes = measure_text(&format!("· {}", file.size), &font, size, window);
                widest.max(name + gap::BOUND + bytes)
            })
        };
        let max_menu = (window.viewport_size().width - inset::CARD).max(px(FILE_MIN_WIDTH));
        let trigger = (widest + TRIGGER_CHROME).clamp(px(FILE_MIN_WIDTH), px(FILE_MAX_TRIGGER));
        let menu = (widest + MENU_CHROME).max(trigger).min(max_menu);
        (trigger, menu)
    }

    fn level_picker_widths(&self, window: &mut Window, cx: &App) -> (Pixels, Pixels) {
        let font = ui_text_font(window, cx);
        let size = sp(13.).to_pixels(window.rem_size());
        let widest = level_choices(cx)
            .into_iter()
            .fold(px(0.), |widest, choice| {
                widest.max(measure_text(&choice.0, &font, size, window))
            });
        let max_menu = (window.viewport_size().width - inset::CARD).max(px(LEVEL_MIN_WIDTH));
        let trigger = (widest + TRIGGER_CHROME).clamp(px(LEVEL_MIN_WIDTH), px(LEVEL_MAX_TRIGGER));
        let menu = (widest + MENU_CHROME).max(trigger).min(max_menu);
        (trigger, menu)
    }

    pub fn filters(
        &mut self,
        avail: Pixels,
        tabs_w: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> FilterBar {
        let (file_trigger, file_menu) = self.file_picker_widths(window, cx);
        let (level_trigger, level_menu) = self.level_picker_widths(window, cx);
        let layout = choose_filter_layout(avail, tabs_w, file_trigger, level_trigger);
        let seen_file = self.file_trigger_width.clone();
        let seen_level = self.level_trigger_width.clone();
        let file_select = picker(&self.file_picker, cx)
            .id("log-file-picker")
            .disabled(self.files.is_empty())
            .placeholder(tr("health.logs-no-files", cx))
            .when(file_menu > self.file_trigger_width.get(), |el| {
                el.menu_width(file_menu)
            });
        let level_select = picker(&self.level_picker, cx)
            .id("log-level-picker")
            .when(level_menu > self.level_trigger_width.get(), |el| {
                el.menu_width(level_menu)
            });
        let file_box = div()
            .on_prepaint(move |bounds, _, _| seen_file.set(bounds.size.width))
            .child(file_select);
        let level_box = div()
            .flex_shrink_0()
            .w(level_trigger)
            .on_prepaint(move |bounds, _, _| seen_level.set(bounds.size.width))
            .child(level_select);
        let search_box = search_field(&self.query, cx).id("log-search");
        match layout {
            FilterLayout::Inline { search } => FilterBar {
                inline: true,
                element: h_flex()
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .items_center()
                    .gap(gap::PEER)
                    .child(file_box.w(file_trigger))
                    .child(level_box)
                    .child(div().w(search).child(search_box))
                    .into_any_element(),
            },
            FilterLayout::Stacked => FilterBar {
                inline: false,
                element: h_flex()
                    .flex_row_dir(cx)
                    .w_full()
                    .items_center()
                    .gap(gap::PEER)
                    .child(file_box.flex_shrink_0().w(file_trigger))
                    .child(level_box)
                    .child(div().flex_1().min_w(px(SEARCH_MIN_WIDTH)).child(search_box))
                    .into_any_element(),
            },
            FilterLayout::Compact => FilterBar {
                inline: false,
                element: v_flex()
                    .w_full()
                    .gap(gap::PEER)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .w_full()
                            .items_center()
                            .gap(gap::PEER)
                            .child(file_box.flex_1().min_w_0())
                            .child(level_box),
                    )
                    .child(div().w_full().child(search_box))
                    .into_any_element(),
            },
        }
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
        let bordered = prefs(cx).ui_layout().chrome_borders;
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
            .when(bordered, |el| el.border_1().border_color(p.border))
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
