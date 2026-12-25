use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Task, TestSupportExt as _, Window,
};

use super::button::Btn;
use super::icon::{icon, spinner};
use super::motion::{fade_in, FADE};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{attach_to_window, part_of_window};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, Palette};

const MOST: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Info,
    Success,
    Warning,
    Error,
    Working,
}

impl Kind {
    fn lasts(self) -> Option<Duration> {
        match self {
            Self::Info | Self::Success => Some(Duration::from_secs(3)),
            Self::Warning | Self::Error => Some(Duration::from_secs(5)),
            Self::Working => None,
        }
    }

    fn mark(self, p: &Palette) -> (IconName, Hsla) {
        match self {
            Self::Info | Self::Working => (IconName::Info, p.text_3),
            Self::Success => (IconName::CircleCheck, p.success),
            Self::Warning => (IconName::TriangleAlert, p.warning),
            Self::Error => (IconName::CircleAlert, p.danger),
        }
    }
}

type OnAction = Rc<dyn Fn(&mut Window, &mut App)>;

pub struct Toast {
    kind: Kind,
    text: SharedString,
    lasts: Option<Duration>,
    key: Option<&'static str>,
    action: Option<(SharedString, OnAction)>,
}

impl Toast {
    pub fn new(kind: Kind, text: impl Into<SharedString>) -> Self {
        Self {
            kind,
            text: text.into(),
            lasts: kind.lasts(),
            key: None,
            action: None,
        }
    }

    pub fn lasting(mut self, seconds: u64) -> Self {
        self.lasts = Some(Duration::from_secs(seconds));
        self
    }

    pub fn replacing(mut self, key: &'static str) -> Self {
        self.key = Some(key);
        self
    }

    pub fn action(
        mut self,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        self.action = Some((label.into(), Rc::new(run)));
        self
    }

    pub fn show(self, window: &Window, cx: &mut App) {
        if self.text.trim().is_empty() {
            return;
        }
        if let Some(stack) = part_of_window::<ToastStack>(window, cx) {
            stack.update(cx, |stack, cx| stack.push(self, cx));
        }
    }
}

pub fn info(text: impl Into<SharedString>, window: &Window, cx: &mut App) {
    Toast::new(Kind::Info, text).show(window, cx);
}

pub fn success(text: impl Into<SharedString>, window: &Window, cx: &mut App) {
    Toast::new(Kind::Success, text).show(window, cx);
}

pub fn warning(text: impl Into<SharedString>, window: &Window, cx: &mut App) {
    Toast::new(Kind::Warning, text).show(window, cx);
}

pub fn error(text: impl Into<SharedString>, window: &Window, cx: &mut App) {
    Toast::new(Kind::Error, text).show(window, cx);
}

pub fn dismiss(key: &'static str, window: &Window, cx: &mut App) {
    if let Some(stack) = part_of_window::<ToastStack>(window, cx) {
        stack.update(cx, |stack, cx| {
            let shown = stack.shown.iter().find(|s| s.toast.key == Some(key));
            if let Some(id) = shown.map(|s| s.id) {
                stack.leave(id, cx);
            }
        });
    }
}

#[cfg(test)]
pub fn latest(window: &Window, cx: &App) -> Option<(Kind, SharedString)> {
    let stack = part_of_window::<ToastStack>(window, cx)?;
    let last = stack.read(cx).shown.last()?;
    Some((last.toast.kind, last.toast.text.clone()))
}

struct Shown {
    id: u64,
    toast: Toast,
    leaving: bool,
    timer: Option<Task<()>>,
}

pub struct ToastStack {
    shown: Vec<Shown>,
    last_id: u64,
}

impl ToastStack {
    pub fn attach(window: &Window, cx: &mut App) -> Entity<Self> {
        let stack = cx.new(|_| Self {
            shown: Vec::new(),
            last_id: 0,
        });
        attach_to_window(&stack, window, cx);
        stack
    }

    fn push(&mut self, toast: Toast, cx: &mut Context<Self>) {
        if toast.key.is_some() {
            self.shown.retain(|s| s.toast.key != toast.key);
        }
        while self.shown.len() >= MOST {
            let ranked = self.shown.iter().enumerate();
            let spare = ranked.min_by_key(|(_, shown)| match shown.toast.kind {
                Kind::Info | Kind::Success => 0,
                Kind::Warning => 1,
                Kind::Error => 2,
                Kind::Working => 3,
            });
            let spare = spare.map_or(0, |(place, _)| place);
            self.shown.remove(spare);
        }
        self.last_id += 1;
        self.shown.push(Shown {
            id: self.last_id,
            toast,
            leaving: false,
            timer: None,
        });
        self.start_timers(cx);
        cx.notify();
    }

    fn start_timers(&mut self, cx: &Context<Self>) {
        for shown in &mut self.shown {
            let (id, Some(lasts), None) = (shown.id, shown.toast.lasts, &shown.timer) else {
                continue;
            };
            shown.timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(lasts).await;
                let _ = this.update(cx, |stack, cx| stack.leave(id, cx));
            }));
        }
    }

    fn hold(&mut self, held: bool, cx: &Context<Self>) {
        if !held {
            self.start_timers(cx);
            return;
        }
        for shown in self.shown.iter_mut().filter(|s| !s.leaving) {
            shown.timer = None;
        }
    }

    fn leave(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.iter_mut().find(|s| s.id == id) else {
            return;
        };
        shown.leaving = true;
        shown.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FADE).await;
            let _ = this.update(cx, |stack, cx| {
                stack.shown.retain(|s| s.id != id);
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn card(&self, shown: &Shown, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let (mark, color) = shown.toast.kind.mark(&p);
        let id = shown.id;
        let action = shown.toast.action.clone().map(|(label, run)| {
            let stack = cx.weak_entity();
            Btn::new(("toast-action", id), label)
                .small()
                .on_click(move |_, window, cx| {
                    let _ = stack.update(cx, |stack, cx| stack.leave(id, cx));
                    run(window, cx);
                })
        });
        let card = h_flex()
            .id(("toast", id))
            .flex_row_dir(cx)
            .role(Role::Alert)
            .aria_label(shown.toast.text.clone())
            .w(px(340.))
            .max_w_full()
            .p(inset::WELL)
            .gap(gap::PEER)
            .items_start()
            .rounded(px(10.))
            .bg(p.popover)
            .border_1()
            .border_color(p.border)
            .shadow(p.shadow_2())
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.leave(id, cx)))
            .child(
                div()
                    .pt(px(2.))
                    .child(if shown.toast.kind == Kind::Working {
                        spinner("toast-working", 14., p.primary, cx)
                    } else {
                        icon(mark, 14., cx).text_color(color).into_any_element()
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .items_start()
                    .gap(gap::PEER)
                    .text_size(sp(13.))
                    .text_color(p.text_1)
                    .child(paragraph(shown.toast.text.clone()))
                    .children(action),
            )
            .test_support();
        fade_in(("toast-fade", id), shown.leaving, 8., card, cx)
    }
}

impl Render for ToastStack {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.shown.is_empty() {
            return div().into_any_element();
        }
        let cards: Vec<_> = self
            .shown
            .iter()
            .map(|shown| self.card(shown, cx).into_any_element())
            .collect();
        v_flex()
            .id("toasts")
            .absolute()
            .bottom(inset::CARD)
            .inset_e(inset::CARD, cx)
            .max_w_full()
            .gap(gap::PEER)
            .on_hover(cx.listener(|this, held, _, cx| this.hold(*held, cx)))
            .children(cards)
            .into_any_element()
    }
}
