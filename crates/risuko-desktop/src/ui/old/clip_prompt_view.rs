use std::sync::Arc;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, Context, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, WindowControlArea,
};
use risuko_core::RisukoCore;
use serde_json::Value;
use std::time::Duration;

use crate::shell::{clipboard_watcher, ShellBus, ShellCommand};
use crate::ui::spacing::{gap, inset};

use super::motion::{mo_enter, EnterPreset};
use super::theme::{apply_risuko_theme, sp, sync_window_rem_size, tabular_nums, RisukoPalette};
use super::widgets::{BtnSize, UiBtn};

pub struct ClipPromptView {
    core: Arc<RisukoCore>,
    uri: String,
    focus_handle: FocusHandle,
    ignore_focus: FocusHandle,
    was_active: bool,
    _subs: Vec<Subscription>,
}

impl ClipPromptView {
    pub fn new(
        core: Arc<RisukoCore>,
        uri: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        let ignore_focus = cx.focus_handle().tab_stop(true);
        let sub_active = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                this.dismiss_on_blur(cx);
            }
        });
        let appearance_core = core.clone();
        let sub_appearance = cx.observe_window_appearance(window, move |_, window, cx| {
            let cfg = appearance_core.get_config().unwrap_or(Value::Null);
            apply_risuko_theme(&cfg, window.appearance(), cx);
            cx.notify();
        });
        focus_handle.focus(window, cx);
        Self {
            core,
            uri,
            focus_handle,
            ignore_focus,
            was_active: window.is_window_active(),
            _subs: vec![sub_active, sub_appearance],
        }
    }

    fn dismiss(&self, cx: &mut Context<Self>) {
        if let Some(bus) = cx.try_global::<ShellBus>() {
            bus.send(ShellCommand::HideClipPrompt);
        }
        clipboard_watcher::restore_prev_focus();
    }

    fn dismiss_on_blur(&self, cx: &mut Context<Self>) {
        clipboard_watcher::clear_prev_focus();
        if let Some(bus) = cx.try_global::<ShellBus>() {
            bus.send(ShellCommand::HideClipPrompt);
        }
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_window_rem_size(window, cx);
        let palette = RisukoPalette::current(cx);
        let font_family = Theme::global(cx).font_family.clone();
        let t = self.core.i18n();

        let uri_tip = SharedString::from(self.uri.clone());
        let card = v_flex()
            .id("clip-prompt-card")
            .font_family(font_family)
            .font_features(tabular_nums())
            .track_focus(&self.focus_handle)
            .size_full()
            .p(inset::CARD)
            .justify_between()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .rounded(px(8.))
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                    this.dismiss(cx);
                } else if ev.keystroke.key.eq_ignore_ascii_case("enter") {
                    if this.ignore_focus.is_focused(window) {
                        this.dismiss(cx);
                    } else {
                        this.accept(cx);
                    }
                }
            }))
            .child(
                v_flex()
                    .window_control_area(WindowControlArea::Drag)
                    .gap(gap::PEER)
                    .child(
                        div()
                            .text_size(sp(15.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.clipboard-download-prompt")),
                    )
                    .child(
                        div()
                            .id("clip-prompt-uri")
                            .text_size(sp(12.))
                            .text_color(palette.text_2)
                            .truncate()
                            .tooltip(move |w, cx| Tooltip::new(uri_tip.clone()).build(w, cx))
                            .tooltip_show_delay(Duration::from_millis(300))
                            .child(self.uri.clone()),
                    ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .justify_flex_end()
                    .gap(gap::PEER)
                    .child(
                        div().track_focus(&self.ignore_focus).child(
                            UiBtn::new("clip-dismiss", t.t("task.clipboard-download-ignore"))
                                .size(BtnSize::Md)
                                .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx)))
                                .render(palette, cx),
                        ),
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
