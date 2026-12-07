use std::sync::Arc;

use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Styled as _, Window,
};
use risuko_core::RisukoCore;

use crate::shell::{clipboard_watcher, ShellBus, ShellCommand};

use super::motion::{mo_enter, EnterPreset};
use super::theme::RisukoPalette;
use super::widgets::{BtnSize, UiBtn};

pub struct ClipPromptView {
    core: Arc<RisukoCore>,
    uri: String,
    focus_handle: FocusHandle,
}

impl ClipPromptView {
    pub fn new(
        core: Arc<RisukoCore>,
        uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        Self {
            core,
            uri,
            focus_handle,
        }
    }

    fn dismiss(&self, cx: &mut Context<Self>) {
        if let Some(bus) = cx.try_global::<ShellBus>() {
            bus.send(ShellCommand::HideClipPrompt);
        }
        clipboard_watcher::restore_prev_focus();
    }

    fn accept(&self, cx: &mut Context<Self>) {
        clipboard_watcher::clear_prev_focus();
        if let Some(bus) = cx.try_global::<ShellBus>() {
            bus.send(ShellCommand::HideClipPrompt);
            bus.send(ShellCommand::ClipPromptAccept(self.uri.clone()));
        }
    }
}

impl Focusable for ClipPromptView {
    fn focus_handle(&self, _cx: &gpui_kit::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ClipPromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let card = v_flex()
            .id("clip-prompt-card")
            .track_focus(&self.focus_handle)
            .size_full()
            .p(px(16.))
            .justify_between()
            .bg(palette.bg)
            .when(!cfg!(target_os = "macos"), |el| {
                el.border_1()
                    .border_color(palette.border_strong)
                    .rounded(px(8.))
            })
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                    this.dismiss(cx);
                } else if ev.keystroke.key.eq_ignore_ascii_case("enter") {
                    this.accept(cx);
                }
            }))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.clipboard-download-prompt")),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.text_2)
                            .truncate()
                            .child(self.uri.clone()),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        UiBtn::new("clip-dismiss", t.t("task.clipboard-download-ignore"))
                            .size(BtnSize::Md)
                            .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("clip-download-now", t.t("task.clipboard-download-accept"))
                            .primary()
                            .size(BtnSize::Md)
                            .on_click(cx.listener(|this, _, _, cx| this.accept(cx)))
                            .render(palette, cx),
                    ),
            );

        mo_enter(card, "clip-prompt-in", EnterPreset::PromptIn, cx)
    }
}
