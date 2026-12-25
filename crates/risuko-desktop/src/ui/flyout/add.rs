use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, EntityId, Focusable as _, IntoElement, ParentElement as _,
    Styled as _, Subscription, Window,
};
use risuko_core::tasks::TaskFilter;
use serde_json::Map;

use super::links::split_links;
use super::Flyout;
use crate::ui::kit::{problem, text_field, toast, Btn};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};

// The line that takes new links
pub(super) struct Adding {
    links: Entity<InputState>,
    error: Option<String>,
    is_busy: bool,
    _typed: Subscription,
}

impl Adding {
    pub(super) fn is_focused(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.links.focus_handle(cx).is_focused(window)
    }
}

impl Flyout {
    pub(super) fn close_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.adding = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_adding(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding.is_some() {
            return self.close_adding(window, cx);
        }
        let hint = tr("task.uri-task-tips", cx);
        let links = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let typed = cx.subscribe_in(&links, window, |flyout, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => flyout.add(window, cx),
            InputEvent::Change => {
                if let Some(adding) = &mut flyout.adding {
                    adding.error = None;
                    cx.notify();
                }
            }
            InputEvent::Focus | InputEvent::Blur => {}
        });
        links.focus_handle(cx).focus(window, cx);
        self.adding = Some(Adding {
            links,
            error: None,
            is_busy: false,
            _typed: typed,
        });
        cx.notify();
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(adding) = self.adding.as_mut().filter(|adding| !adding.is_busy) else {
            return;
        };
        let links = split_links(&adding.links.read(cx).value());
        if links.is_empty() {
            let text = tr("task.new-task-uris-required", cx);
            return toast::warning(text, window, cx);
        }
        adding.is_busy = true;
        // The line may be closed and opened again before the answer
        let asked = adding.links.entity_id();
        let count = links.len().to_string();
        cx.ask(
            window,
            |core| async move {
                let mut failed = Vec::new();
                for link in links {
                    if let Err(error) = core.add_links(vec![link.clone()], &[], Map::new()).await {
                        failed.push((link, error));
                    }
                }
                failed
            },
            move |flyout, failed, window, cx| {
                if failed.is_empty() {
                    let text = i18n(cx).t_args("task.batch-all-success", &[("count", &count)]);
                    toast::success(text, window, cx);
                    if flyout.line(asked).is_some() {
                        flyout.close_adding(window, cx);
                        flyout.show_filter(TaskFilter::Active, cx);
                    }
                    return;
                }
                let why: Vec<String> = failed
                    .iter()
                    .map(|(link, error)| format!("{link}: {error}"))
                    .collect();
                let why = why.join("; ");
                let Some(adding) = flyout.line(asked) else {
                    return toast::error(why, window, cx);
                };
                let left: Vec<&str> = failed.iter().map(|(link, _)| link.as_str()).collect();
                adding
                    .links
                    .update(cx, |links, cx| links.set_value(left.join(" "), window, cx));
                adding.error = Some(why);
                adding.is_busy = false;
                cx.notify();
            },
        );
        cx.notify();
    }

    fn line(&mut self, id: EntityId) -> Option<&mut Adding> {
        let adding = self.adding.as_mut();
        adding.filter(|adding| adding.links.entity_id() == id)
    }

    pub(super) fn adding_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let adding = self.adding.as_ref()?;
        let is_empty = adding.links.read(cx).value().trim().is_empty();
        let submit = Btn::new("flyout-add-submit", tr("task.edit-mirror-add", cx))
            .primary()
            .busy(adding.is_busy)
            .disabled(is_empty)
            .on_click(cx.listener(|flyout, _, window, cx| flyout.add(window, cx)));
        let line = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                text_field(&adding.links, cx)
                    .id("flyout-add-links")
                    .disabled(adding.is_busy),
            )
            .child(submit);
        Some(
            v_flex()
                .flex_shrink_0()
                .px(inset::WELL)
                .pb(inset::CONTROL)
                .gap(gap::BOUND)
                .child(line)
                .children(adding.error.clone().map(|error| problem(error, cx))),
        )
    }
}
