mod add;
mod links;
mod rows;
mod tabs;

use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::{LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Selectable as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, App, AppContext as _, Axis, Context, Div, Entity,
    FocusHandle, Focusable as _, Global, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, UniformListScrollHandle, Window, WindowControlArea,
};
use risuko_core::tasks::{TaskFilter, TaskList, TaskQuery};
use risuko_core::utils::speed_limit::EngineMode;

use self::tabs::place_in_row;
use crate::shell::{popup, Command, Place};
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::toast::ToastStack;
use crate::ui::kit::{empty, is_composing, search_field, Btn, TextStyle as _, TIP_DELAY};
use crate::ui::shared::{prefs, speed_limit, speed_text, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::tasks::{run_batch, Answer, Batch, TaskFeed};
use crate::ui::theme::{self, tabular_nums, Palette};

// The filter and search of the last time the panel was open
#[derive(Default)]
struct LastView(TaskQuery);

impl Global for LastView {}

pub struct Flyout {
    feed: Entity<TaskFeed>,
    toasts: Entity<ToastStack>,
    search: Entity<InputState>,
    adding: Option<add::Adding>,
    scroll: UniformListScrollHandle,
    drawn: Rc<Answer>,
    focus: FocusHandle,
    was_active: bool,
    _watched: [Subscription; 4],
}

impl Flyout {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.default_global::<LastView>().0.clone();
        let hint = tr("task.filter-placeholder", cx);
        let text = query.text.clone();
        let search = cx.new(|cx| {
            let input = InputState::new(window, cx).placeholder(hint);
            input.default_value(text)
        });
        let feed = cx.new(|cx| TaskFeed::new(query, window, cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let watched = [
            cx.observe(&feed, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |flyout, search, event, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = search.read(cx).value().to_string();
                    flyout.ask(|query| query.text = text, cx);
                }
            }),
            cx.observe_window_activation(window, |flyout, window, cx| {
                if window.is_window_active() {
                    flyout.was_active = true;
                } else if flyout.was_active {
                    // The window cannot be closed while it is being updated
                    cx.defer(popup::flyout_lost_focus);
                }
            }),
            theme::follow_system(window, cx),
        ];
        let drawn = feed.read(cx).answer().clone();
        Self {
            feed,
            drawn,
            toasts: ToastStack::attach(window, cx),
            search,
            adding: None,
            scroll: UniformListScrollHandle::new(),
            focus,
            was_active: window.is_window_active(),
            _watched: watched,
        }
    }

    fn ask(&mut self, change: impl FnOnce(&mut TaskQuery), cx: &mut Context<Self>) {
        self.feed.update(cx, |feed, cx| feed.ask(change, cx));
        cx.default_global::<LastView>().0 = self.feed.read(cx).query().clone();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let adding = self.adding.as_ref();
        let in_links = adding.is_some_and(|adding| adding.is_focused(window, cx));
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            if is_composing(window, cx) {
                return;
            }
            if in_links {
                self.close_adding(window, cx);
            } else {
                Command::CloseFlyout.send(cx);
            }
        } else if in_links || self.search.focus_handle(cx).is_focused(window) {
            return;
        } else {
            let forward = if LayoutDirection::global(cx).is_rtl() {
                -1
            } else {
                1
            };
            match key {
                "right" => self.step_filter(forward, cx),
                "left" => self.step_filter(-forward, cx),
                "down" => self.step_filter(1, cx),
                "up" => self.step_filter(-1, cx),
                "home" => self.show_filter(TaskFilter::All, cx),
                "end" => self.show_filter(TaskFilter::Stopped, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
    }

    fn speeds(list: &TaskList, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let speed = |id: &'static str, arrow, label: &str, speed| {
            let tip = SharedString::from(tr(label, cx));
            div()
                .id(id)
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .tooltip_show_delay(TIP_DELAY)
                .child(speed_text(arrow, speed, cx))
        };
        h_flex()
            .id("flyout-speeds")
            .aria_label(SharedString::from(tr("app.total-transfer-speed", cx)))
            .flex_row_dir(cx)
            .flex_1()
            .min_w_0()
            .gap(gap::GROUP)
            .window_control_area(WindowControlArea::Drag)
            .h_full()
            .note(&p)
            .text_color(p.text_2)
            .child(speed(
                "flyout-dl-speed",
                "↓",
                "task.task-download-speed",
                list.download_speed,
            ))
            .child(speed(
                "flyout-ul-speed",
                "↑",
                "task.task-upload-speed",
                list.upload_speed,
            ))
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_limited = prefs(cx).engine_mode() == EngineMode::Limit;
        let button = |id, mark, label: &str, cx: &App| Btn::icon(id, mark, tr(label, cx));
        let name = tr("preferences.speed-limit-enabled", cx);
        let name = match speed_limit(cx).filter(|_| is_limited) {
            Some(limit) => format!("{name}: {limit}"),
            None => name,
        };
        let limit = Btn::icon("flyout-speed-limit", IconName::Gauge, name)
            .selected(is_limited)
            .on_click(cx.listener(|_, _, window, cx| {
                cx.try_ask(
                    window,
                    |core| async move { core.toggle_engine_mode().await },
                    |_, _, _, cx| cx.notify(),
                );
            }));
        let batch = |batch| {
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                run_batch(batch, None, window, cx);
            }
        };
        let add = button("flyout-toggle-add", IconName::Plus, "task.new-task", cx)
            .last()
            .selected(self.adding.is_some())
            .on_click(cx.listener(|flyout, _, window, cx| flyout.toggle_adding(window, cx)));
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .h(px(44.))
            .px(inset::WELL)
            .gap(gap::BOUND)
            .child(Self::speeds(self.feed.read(cx).list(), cx))
            .child(limit)
            .child(
                button("flyout-resume", IconName::Play, "task.resume-all-task", cx)
                    .on_click(batch(Batch::Resume)),
            )
            .child(
                button("flyout-pause", IconName::Pause, "task.pause-all-task", cx)
                    .on_click(batch(Batch::Pause)),
            )
            .child(add)
    }

    // The rows of the last tab stay until they have faded out
    fn slot(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let answer = self.feed.read(cx).answer().clone();
        let filter = answer.query.view;
        let next = place_in_row(filter);
        let (at, slot) = page_slot("flyout-slot", next, Axis::Horizontal, window, cx);
        if at == next {
            if filter != self.drawn.query.view {
                self.scroll = UniformListScrollHandle::new();
            }
            self.drawn = answer;
        }
        slot
    }

    fn list(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.drawn.list.tasks.len();
        if count == 0 {
            if !self.feed.read(cx).is_loaded() {
                return div().into_any_element();
            }
            let key = if self.drawn.query.text.is_empty() {
                "app.flyout-empty"
            } else {
                "app.flyout-no-match"
            };
            return empty(IconName::Inbox, tr(key, cx), None, cx).into_any_element();
        }
        let rows = cx.processor(|flyout, range, _, cx| flyout.rows(range, cx));
        uniform_list("flyout-tasks", count, rows)
            .track_scroll(&self.scroll)
            .size_full()
            // The rows bring the rest, which their highlight fills
            .px(inset::CHIP)
            .into_any_element()
    }

    fn footer(cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let leave_for = |command: Command| {
            move |_: &gpui_kit::ClickEvent, _: &mut Window, cx: &mut App| {
                Command::CloseFlyout.send(cx);
                command.clone().send(cx);
            }
        };
        h_flex()
            .flex_row_dir(cx)
            .flex_shrink_0()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::BOUND)
            .border_t_1()
            .border_color(p.border)
            .child(
                Btn::text(
                    "flyout-open-main",
                    IconName::ExternalLink,
                    tr("app.show", cx),
                )
                .height(28.)
                .on_click(leave_for(Command::ShowMain)),
            )
            .child(div().flex_1())
            .child(
                Btn::icon(
                    "flyout-settings",
                    IconName::Settings,
                    tr("app.preferences", cx),
                )
                .on_click(leave_for(Command::Go(Place::Settings))),
            )
            .child(
                Btn::icon("flyout-quit", IconName::Power, tr("app.quit", cx))
                    .last()
                    .danger()
                    .on_click(leave_for(Command::Quit)),
            )
    }
}

impl Render for Flyout {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync_window_rem_size(window, cx);
        let p = Palette::current(cx);
        let slot = self.slot(window, cx);
        v_flex()
            .id("flyout-root")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .relative()
            .size_full()
            .overflow_hidden()
            .rounded(radius::CARD)
            .border_1()
            .border_color(p.border)
            .bg(p.bg)
            .text_color(p.text_1)
            .font_family(Theme::global(cx).font_family.clone())
            .font_features(tabular_nums())
            .child(self.header(cx))
            .child(self.tabs(cx))
            .child(
                div()
                    .flex_shrink_0()
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .child(search_field(&self.search, cx).id("flyout-search")),
            )
            .children(self.adding_bar(cx))
            .child(slot.flex_1().min_h_0().child(self.list(cx)))
            .child(Self::footer(cx))
            .child(self.toasts.clone())
            .test_support()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, App, TestAppContext, Window};
    use serde_json::json;

    use crate::shell::Command;
    use crate::ui::stage::Stage;

    fn in_window<T>(
        stage: &mut Stage<'_>,
        window: AnyWindowHandle,
        act: impl FnOnce(&mut Window, &mut App) -> T,
    ) -> T {
        stage.draw(|_, _| {});
        let done = stage.app(|cx| {
            use gpui_kit::AppContext as _;
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                act(window, cx)
            })
        });
        done.expect("the panel")
    }

    #[gpui_kit::test]
    fn deleting_in_the_panel_asks_nothing(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1000., cx);
        let gid = stage.add_paused(&["a.zip"]).remove(0);
        let main = stage.app(|cx| cx.windows());
        stage.app(|cx| Command::ToggleFlyout.send(cx));
        stage.draw(|_, _| {});
        let panel = stage.app(|cx| cx.windows().into_iter().find(|w| !main.contains(w)));
        let panel = panel.expect("the panel");
        let delete = format!("fly-del-{gid}");
        stage.until("the row", |stage| {
            in_window(stage, panel, |window, _| {
                window.try_find(delete.clone()).is_some()
            })
        });
        in_window(&mut stage, panel, |window, cx| {
            window.hover(format!("fly-item-{gid}"), cx);
            window.click(delete.clone(), cx);
        });
        stage.until("the task to go", |stage| {
            in_window(stage, panel, |window, _| {
                window.try_find(delete.clone()).is_none()
            })
        });
    }
}
