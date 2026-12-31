use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectItem, SelectState};
use gpui_kit::component::IndexPath;
use gpui_kit::{
    div, AnyElement, App, AppContext as _, Context, Entity, FocusHandle, IntoElement, KeyDownEvent,
    ParentElement as _, Pixels, ScrollStrategy, SharedString, Styled as _, Subscription, Task,
    UniformListScrollHandle, Window,
};
use risuko_core::policies::CoreEvent;

use super::lines::{filter, Filtered, Level, Line};
use super::source::{read, FileName, Fresh, Reading, Stamp};
use crate::ui::kit::motion::PAGE_OUT;
use crate::ui::kit::Choice;
use crate::ui::shared::{core_events, i18n, tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::system;
use crate::ui::tasks::may_follow;
use crate::ui::theme::{sp, tabular_nums, Palette};

const POLL_EVERY: Duration = Duration::from_secs(1);
const PAGE_ROWS: isize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum State {
    Loading,
    Ready,
    Failed(String),
}

#[derive(Clone)]
pub(super) struct FileChoice {
    pub name: String,
    pub size: String,
    pub value: Option<String>,
}

impl SelectItem for FileChoice {
    type Value = Option<String>;

    fn title(&self) -> SharedString {
        format!("{} · {}", self.name, self.size).into()
    }

    fn display_title(&self) -> Option<AnyElement> {
        Some(
            h_flex()
                .min_w_0()
                .items_center()
                .gap(gap::BOUND)
                .font_features(tabular_nums())
                .child(div().min_w_0().truncate().child(self.name.clone()))
                .child(div().flex_shrink_0().child(format!("· {}", self.size)))
                .into_any_element(),
        )
    }

    fn render(&self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let p = Palette::current(cx);
        h_flex()
            .min_w_0()
            .items_center()
            .gap(gap::BOUND)
            .text_size(sp(13.))
            .font_features(tabular_nums())
            .child(div().min_w_0().truncate().child(self.name.clone()))
            .child(
                div()
                    .flex_shrink_0()
                    .text_color(p.text_2)
                    .child(format!("· {}", self.size)),
            )
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

type FilePicker = Entity<SelectState<Vec<FileChoice>>>;
type LevelPicker = Entity<SelectState<Vec<Choice<Option<Level>>>>>;

pub(super) struct Logs {
    pub(super) files: Vec<FileName>,
    // None follows the newest file
    file: Option<String>,
    picked: Option<String>,
    level: Option<Level>,
    pub(super) query: Entity<InputState>,
    pub(super) file_picker: FilePicker,
    pub(super) level_picker: LevelPicker,
    pub(super) file_trigger_width: Rc<Cell<Pixels>>,
    pub(super) level_trigger_width: Rc<Cell<Pixels>>,
    pub(super) lines: Arc<Vec<Line>>,
    pub(super) shown: Filtered,
    pub(super) state: State,
    pub(super) is_truncated: bool,
    pub(super) is_reading: bool,
    // A place in `lines`, so that a filter does not move it to another line
    pub(super) selected: Option<usize>,
    pub(super) scroll: UniformListScrollHandle,
    pub(super) focus: FocusHandle,
    stamp: Option<Stamp>,
    asked: u32,
    locale: String,
    timer: Option<Task<()>>,
    clearing: Option<Task<()>>,
    _watched: [Subscription; 4],
}

pub(super) fn level_choices(cx: &gpui_kit::App) -> Vec<Choice<Option<Level>>> {
    let t = i18n(cx);
    let mut choices = vec![Choice(t.t("health.logs-all-levels"), None)];
    let levels = Level::ALL.into_iter().filter(|l| *l != Level::Unknown);
    choices.extend(levels.map(|level| Choice(t.t(level.label()), Some(level))));
    choices
}

impl Logs {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = tr("health.logs-search-placeholder", cx);
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let file_picker = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let choices = level_choices(cx);
        let first = Some(IndexPath::default());
        let level_picker = cx.new(|cx| SelectState::new(choices, first, window, cx));
        let events = core_events(cx);
        let watched = [
            cx.subscribe(&query, |logs, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    logs.refilter(cx);
                }
            }),
            cx.subscribe_in(
                &file_picker,
                window,
                |logs, _, event: &SelectEvent<Vec<FileChoice>>, window, cx| {
                    let SelectEvent::Confirm(Some(file)) = event else {
                        return;
                    };
                    logs.file.clone_from(file);
                    logs.picked.clone_from(file);
                    logs.scroll = UniformListScrollHandle::new();
                    logs.reload(window, cx);
                },
            ),
            cx.subscribe(
                &level_picker,
                |logs, _, event: &SelectEvent<Vec<Choice<Option<Level>>>>, cx| {
                    let SelectEvent::Confirm(Some(level)) = event else {
                        return;
                    };
                    logs.level = *level;
                    logs.refilter(cx);
                },
            ),
            cx.subscribe_in(&events, window, |logs, _, event, window, cx| {
                if matches!(event, CoreEvent::PreferencesChanged) {
                    logs.relabel(window, cx);
                }
            }),
        ];
        Self {
            files: Vec::new(),
            file: None,
            picked: None,
            level: None,
            query,
            file_picker,
            level_picker,
            file_trigger_width: Rc::default(),
            level_trigger_width: Rc::default(),
            lines: Arc::default(),
            shown: Filtered::default(),
            state: State::Loading,
            is_truncated: false,
            is_reading: false,
            selected: None,
            scroll: UniformListScrollHandle::new(),
            focus: cx.focus_handle().tab_stop(true),
            stamp: None,
            asked: 0,
            locale: i18n(cx).locale().to_string(),
            timer: None,
            clearing: None,
            _watched: watched,
        }
    }

    fn relabel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let locale = i18n(cx).locale().to_string();
        if locale == self.locale {
            return;
        }
        self.locale = locale;
        let (choices, level) = (level_choices(cx), self.level);
        self.level_picker.update(cx, |picker, cx| {
            picker.set_items(choices, window, cx);
            picker.set_selected_value(&level, window, cx);
        });
        let hint = tr("health.logs-search-placeholder", cx);
        self.query
            .update(cx, |query, cx| query.set_placeholder(hint, window, cx));
    }

    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.timer.is_some() {
            return;
        }
        self.clearing = None;
        self.clear();
        self.state = State::Loading;
        self.reload(window, cx);
        self.timer = Some(cx.spawn_in(window, async move |logs, cx| loop {
            cx.background_executor().timer(POLL_EVERY).await;
            let alive = logs.update_in(cx, |logs, window, cx| {
                if !logs.is_reading && may_follow(window, cx) {
                    logs.ask_for_lines(window, cx);
                }
            });
            if alive.is_err() {
                break;
            }
        }));
    }

    // The lines go once the page has faded out
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.timer.take().is_none() {
            return;
        }
        self.asked += 1;
        self.is_reading = false;
        self.clearing = Some(cx.spawn(async move |logs, cx| {
            cx.background_executor().timer(PAGE_OUT * 2).await;
            let _ = logs.update(cx, |logs, _| logs.clear());
        }));
    }

    fn clear(&mut self) {
        self.drop_lines();
        self.scroll = UniformListScrollHandle::new();
    }

    pub(super) fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stamp = None;
        self.selected = None;
        self.ask_for_lines(window, cx);
        cx.notify();
    }

    // Following holds while the list is at its end, or about to be drawn there
    pub(super) fn is_following(&self) -> bool {
        let state = self.scroll.0.borrow();
        let handle = &state.base_handle;
        state.deferred_scroll_to_item.is_some()
            || handle.offset().y <= gpui_kit::px(4.) - handle.max_offset().y
    }

    pub(super) fn jump_to_end(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        let last = self.shown.rows.len().saturating_sub(1);
        self.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
        cx.notify();
    }

    fn ask_for_lines(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.asked += 1;
        self.is_reading = true;
        let asked = self.asked;
        let (wanted, known) = (self.file.clone(), self.stamp.clone());
        let is_following = known.is_none() || self.is_following();
        cx.ask(
            window,
            move |core| async move {
                let done =
                    tokio::task::spawn_blocking(move || read(&core, wanted, known, is_following));
                done.await.map_err(|error| error.to_string())?
            },
            move |logs, reading, window, cx| {
                if logs.asked == asked {
                    logs.answered(reading, window, cx);
                }
            },
        );
    }

    fn answered(
        &mut self,
        reading: Result<Reading, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.is_reading = false;
        let is_asked = self.state == State::Loading;
        let (files, fresh) = match reading {
            Ok(reading) => (Some(reading.files), reading.fresh),
            Err(error) => (None, Err(error)),
        };
        match fresh {
            Ok(Some(fresh)) => self.show(fresh, cx),
            // Nothing is drawn again for a poll that found nothing
            Ok(None) => {}
            Err(error) => self.fail(&error, cx),
        }
        if let Some(files) = files {
            self.list_files(files, is_asked, window, cx);
        }
    }

    fn show(&mut self, fresh: Fresh, cx: &mut Context<Self>) {
        let name = |stamp: &Option<Stamp>| stamp.as_ref().map(|stamp| stamp.0.clone());
        // The lines of a cut-off file move up as it grows
        if fresh.is_truncated || name(&fresh.stamp) != name(&self.stamp) {
            self.selected = None;
        }
        self.stamp = fresh.stamp;
        self.lines = Arc::new(fresh.lines);
        self.is_truncated = fresh.is_truncated;
        self.state = State::Ready;
        self.refilter(cx);
    }

    fn fail(&mut self, error: &str, cx: &mut Context<Self>) {
        let text = i18n(cx).t_args("health.logs-error", &[("error", error)]);
        self.state = State::Failed(text);
        self.drop_lines();
        cx.notify();
    }

    fn drop_lines(&mut self) {
        self.lines = Arc::default();
        self.shown = Filtered::default();
        self.selected = None;
        self.stamp = None;
        self.is_truncated = false;
    }

    // Listing anew moves the highlight of an open menu, so the sizes wait until asked for
    fn list_files(
        &mut self,
        files: Vec<FileName>,
        is_asked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_listed = |name: &String| files.iter().any(|file| file.name == *name);
        self.file = self.file.take().filter(is_listed);
        // Scrolled up, the lines can stay those of a file that is no longer the newest
        let held = self.stamp.as_ref().map(|stamp| stamp.0.clone());
        let newest = files.first().map(|file| &file.name);
        let picked = self.file.clone().or(held);
        let picked = picked.filter(|name| newest != Some(name));
        let names = files.iter().map(|file| &file.name);
        if !is_asked && picked == self.picked && names.eq(self.files.iter().map(|f| &f.name)) {
            return;
        }
        let choices: Vec<FileChoice> = files
            .iter()
            .enumerate()
            .map(|(index, file)| FileChoice {
                name: file.name.clone(),
                size: file.size.clone(),
                value: (index > 0).then(|| file.name.clone()),
            })
            .collect();
        self.file_picker.update(cx, |picker, cx| {
            picker.set_items(choices, window, cx);
            picker.set_selected_value(&picked, window, cx);
        });
        self.files = files;
        self.picked = picked;
        cx.notify();
    }

    fn refilter(&mut self, cx: &mut Context<Self>) {
        let is_following = self.is_following();
        let query = self.query.read(cx).value();
        self.shown = filter(&self.lines, self.level, &query);
        let shown = &self.shown.rows;
        self.selected = self.selected.filter(|at| shown.binary_search(at).is_ok());
        if is_following {
            let last = self.shown.rows.len().saturating_sub(1);
            self.scroll.scroll_to_item(last, ScrollStrategy::Bottom);
        }
        cx.notify();
    }

    pub(super) fn copy(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(line) = self.lines.get(at) {
            self.selected = Some(at);
            system::copy(line.raw.to_string(), "share.copied", window, cx);
            cx.notify();
        }
    }

    pub(super) fn key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(last) = self.shown.rows.len().checked_sub(1) else {
            return;
        };
        let keystroke = &event.keystroke;
        let step = match keystroke.key.as_str() {
            "up" => -1,
            "down" => 1,
            "pageup" => -PAGE_ROWS,
            "pagedown" => PAGE_ROWS,
            "home" => isize::MIN,
            "end" => return self.jump_to_end(cx),
            "enter" => return self.selected.map_or((), |at| self.copy(at, window, cx)),
            "c" if keystroke.modifiers.secondary(cx) => {
                return self.selected.map_or((), |at| self.copy(at, window, cx));
            }
            _ => return,
        };
        cx.stop_propagation();
        let from = self
            .selected
            .and_then(|at| self.shown.rows.binary_search(&at).ok());
        let row = match from {
            Some(row) => row.saturating_add_signed(step).min(last),
            None if step == isize::MIN => 0,
            None => last,
        };
        self.selected = Some(self.shown.rows[row]);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
        // Only the next frame knows whether this left the end
        cx.on_next_frame(window, |_, _, cx| cx.notify());
    }
}
