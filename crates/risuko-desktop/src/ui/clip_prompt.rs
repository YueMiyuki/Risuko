use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Subscription, Window, WindowControlArea,
};

use super::kit::{Btn, TextStyle as _};
use super::shared::tr;
use super::spacing::{gap, inset, radius};
use super::theme::{self, sp, tabular_nums, Palette};
use crate::shell::{clipboard_watcher, Command};

pub struct ClipPrompt {
    link: String,
    focus: FocusHandle,
    was_active: bool,
    _watched: [Subscription; 2],
}

impl ClipPrompt {
    pub fn new(link: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let left = cx.observe_window_activation(window, |prompt, window, cx| {
            if window.is_window_active() {
                prompt.was_active = true;
            } else if prompt.was_active {
                clipboard_watcher::clear_prev_focus();
                Command::ForgetLink.send(cx);
            }
        });
        Self {
            link,
            focus,
            was_active: window.is_window_active(),
            _watched: [left, theme::follow_system(window, cx)],
        }
    }

    fn ignore(cx: &mut Context<Self>) {
        Command::ForgetLink.send(cx);
        clipboard_watcher::restore_prev_focus();
    }

    fn accept(&self, cx: &mut Context<Self>) {
        clipboard_watcher::clear_prev_focus();
        Command::ForgetLink.send(cx);
        Command::NewTask(Some(self.link.clone())).send(cx);
    }
}

impl Render for ClipPrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync_window_rem_size(window, cx);
        let p = Palette::current(cx);
        let text = v_flex()
            .window_control_area(WindowControlArea::Drag)
            .gap(gap::BOUND)
            .child(
                div()
                    .text_size(sp(15.))
                    .font_semibold()
                    .child(tr("task.clipboard-download-prompt", cx)),
            )
            .child(
                div()
                    .id("clip-prompt-uri")
                    .truncate()
                    .note(&p)
                    .child(self.link.clone()),
            );
        let ignore = Btn::new("clip-dismiss", tr("task.clipboard-download-ignore", cx))
            .on_click(cx.listener(|_, _, _, cx| Self::ignore(cx)));
        let accept = Btn::new(
            "clip-download-now",
            tr("task.clipboard-download-accept", cx),
        )
        .primary()
        .on_click(cx.listener(|prompt, _, _, cx| prompt.accept(cx)));
        v_flex()
            .id("clip-prompt-card")
            .track_focus(&self.focus)
            .size_full()
            .justify_between()
            .p(inset::CARD)
            .rounded(radius::CARD)
            .border_1()
            .border_color(p.border)
            .bg(p.popover)
            .text_color(p.text_1)
            .font_family(Theme::global(cx).font_family.clone())
            .font_features(tabular_nums())
            .on_key_down(cx.listener(|prompt, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => Self::ignore(cx),
                    "enter" => prompt.accept(cx),
                    _ => {}
                }
            }))
            .child(text)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .justify_flex_end()
                    .gap(gap::PEER)
                    .child(ignore)
                    .child(accept),
            )
    }
}
