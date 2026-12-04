use std::sync::Arc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{div, Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use risuko_core::RisukoCore;

use crate::shell::{clipboard_watcher, ShellBus, ShellCommand};

use super::spawn_on_core;
use super::theme::RisukoPalette;

pub struct ClipPromptView {
    core: Arc<RisukoCore>,
    uri: String,
}

impl ClipPromptView {
    pub fn new(
        core: Arc<RisukoCore>,
        uri: String,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Self {
        Self { core, uri }
    }
}

impl Render for ClipPromptView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let uri_now = self.uri.clone();
        let uri_opts = self.uri.clone();

        v_flex()
            .size_full()
            .p_4()
            .justify_between()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.primary)
            .rounded_lg()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Download link detected in clipboard"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(palette.text_2)
                            .overflow_hidden()
                            .child(self.uri.clone()),
                    ),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("clip-dismiss")
                            .ghost()
                            .small()
                            .label("Dismiss")
                            .on_click(|_, _, cx| {
                                if let Some(bus) = cx.try_global::<ShellBus>() {
                                    bus.send(ShellCommand::HideClipPrompt);
                                }
                                clipboard_watcher::restore_prev_focus();
                            }),
                    )
                    .child(
                        Button::new("clip-options")
                            .small()
                            .label("Options...")
                            .on_click(move |_, _, cx| {
                                if let Some(bus) = cx.try_global::<ShellBus>() {
                                    bus.send(ShellCommand::HideClipPrompt);
                                    bus.send(ShellCommand::ClipPromptAccept(uri_opts.clone()));
                                }
                            }),
                    )
                    .child(
                        Button::new("clip-download-now")
                            .primary()
                            .small()
                            .label("Download Now")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let u = uri_now.clone();
                                spawn_on_core(&this.core, |c| async move {
                                    let _ = c.add_uri(vec![u], None, None).await;
                                });
                                if let Some(bus) = cx.try_global::<ShellBus>() {
                                    bus.send(ShellCommand::HideClipPrompt);
                                }
                                clipboard_watcher::restore_prev_focus();
                            })),
                    ),
            )
    }
}
