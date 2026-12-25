use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::{
    div, App, Context, Entity, EventEmitter, FocusHandle, Focusable as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, Subscription, Window,
};

use crate::ui::kit::Btn;
use crate::ui::paragraph::paragraph;
use crate::ui::system::open_url;
use crate::ui::theme::{sp, Palette};

pub trait Editable: EventEmitter<InputEvent> + 'static + Sized {
    fn text(&self) -> SharedString;
    fn put(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>);
    fn handle(state: &Entity<Self>, cx: &App) -> FocusHandle;
}

impl Editable for InputState {
    fn text(&self) -> SharedString {
        self.value()
    }

    fn put(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_value(text, window, cx);
    }

    fn handle(state: &Entity<Self>, cx: &App) -> FocusHandle {
        state.focus_handle(cx)
    }
}

impl Editable for TextareaState {
    fn text(&self) -> SharedString {
        self.value()
    }

    fn put(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_value(text, window, cx);
    }

    fn handle(state: &Entity<Self>, cx: &App) -> FocusHandle {
        state.focus_handle(cx)
    }
}

// A field that follows its preference and reports what the user changed once it is left
pub struct Synced<S: Editable> {
    pub state: Entity<S>,
    stored: String,
    shown: String,
    _left: Subscription,
}

impl<S: Editable> Synced<S> {
    pub fn new<V: 'static>(
        state: Entity<S>,
        stored: String,
        window: &mut Window,
        cx: &mut Context<V>,
        on_leave: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
    ) -> Self {
        state.update(cx, |state, cx| state.put(stored.clone(), window, cx));
        let left = cx.subscribe_in(&state, window, move |view, _, event, window, cx| {
            // Enter in a text area starts a new line
            if matches!(event, InputEvent::Blur) {
                on_leave(view, window, cx);
            }
        });
        Self {
            state,
            shown: stored.clone(),
            stored,
            _left: left,
        }
    }

    pub fn is_focused(&self, window: &Window, cx: &App) -> bool {
        S::handle(&self.state, cx).is_focused(window)
    }

    // True when the field shows something new; never while the user types in it
    pub fn follow<V>(&mut self, stored: &str, window: &mut Window, cx: &mut Context<V>) -> bool {
        if stored == self.stored || self.is_focused(window, cx) {
            return false;
        }
        self.stored = stored.to_string();
        self.shown = stored.to_string();
        let text = stored.to_string();
        self.state
            .update(cx, |state, cx| state.put(text, window, cx));
        true
    }

    pub fn edited(&mut self, cx: &App) -> Option<String> {
        let typed = self.state.read(cx).text();
        if typed == self.shown.as_str() {
            return None;
        }
        self.shown = typed.to_string();
        Some(self.shown.clone())
    }

    pub fn revert<V>(&mut self, window: &mut Window, cx: &mut Context<V>) {
        self.shown = self.stored.clone();
        let text = self.stored.clone();
        self.state
            .update(cx, |state, cx| state.put(text, window, cx));
    }
}

// justify_end would stay on the right in a mirrored window
pub fn at_end(controls: gpui_kit::Div, cx: &App) -> gpui_kit::Div {
    h_flex()
        .flex_row_dir(cx)
        .child(div().flex_1())
        .child(controls)
}

pub fn warning(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .text_size(sp(12.))
        .text_color(Palette::current(cx).warning)
        .child(paragraph(text))
}

pub fn link(
    id: &'static str,
    label: impl Into<SharedString>,
    url: &'static str,
) -> impl IntoElement {
    Btn::new(id, label)
        .quiet()
        .small()
        .with_icon(gpui_kit::assets::IconName::ExternalLink)
        .on_click(move |_, window, cx| open_url(url, window, cx))
}
