use gpui_kit::component::v_flex;
use gpui_kit::{
    div, px, App, AppContext as _, Context, DismissEvent, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};

use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{check, Btn, Sheet};
use crate::ui::shared::tr;
use crate::ui::spacing::{inset, radius};
use crate::ui::theme::{mono_font_family, sp, Palette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes { option: bool },
    No,
}

type OnAnswer = Box<dyn FnOnce(Answer, &mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Weight {
    Normal,
    Danger,
    // Only a click may approve it
    Careful,
}

pub struct Confirm {
    id: &'static str,
    title: SharedString,
    text: Option<SharedString>,
    code: Option<SharedString>,
    option: Option<(SharedString, bool)>,
    yes: SharedString,
    no: SharedString,
    weight: Weight,
    focus: FocusHandle,
    on_answer: Option<OnAnswer>,
}

impl EventEmitter<DismissEvent> for Confirm {}

pub struct Ask {
    dialog: Confirm,
    is_over_dialog: bool,
}

impl Confirm {
    pub fn ask(id: &'static str, title: impl Into<SharedString>, cx: &App) -> Ask {
        Ask {
            is_over_dialog: false,
            dialog: Self {
                id,
                title: title.into(),
                text: None,
                code: None,
                option: None,
                yes: tr("app.yes", cx).into(),
                no: tr("app.cancel", cx).into(),
                weight: Weight::Normal,
                focus: cx.focus_handle(),
                on_answer: None,
            },
        }
    }

    pub fn id(&self) -> &'static str {
        self.id
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        if let Some(on_answer) = self.on_answer.take() {
            window.defer(cx, move |window, cx| on_answer(answer, window, cx));
        }
    }

    fn yes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let option = self.option.as_ref().is_some_and(|(_, on)| *on);
        self.answer(Answer::Yes { option }, window, cx);
    }
}

impl Ask {
    pub fn text(mut self, text: impl Into<SharedString>) -> Self {
        self.dialog.text = Some(text.into());
        self
    }

    pub fn code(mut self, code: impl Into<SharedString>) -> Self {
        self.dialog.code = Some(code.into());
        self
    }

    pub fn option(mut self, label: impl Into<SharedString>, on: bool) -> Self {
        self.dialog.option = Some((label.into(), on));
        self
    }

    pub fn yes(mut self, label: impl Into<SharedString>) -> Self {
        self.dialog.yes = label.into();
        self
    }

    pub fn no(mut self, label: impl Into<SharedString>) -> Self {
        self.dialog.no = label.into();
        self
    }

    pub fn danger(mut self) -> Self {
        self.dialog.weight = Weight::Danger;
        self
    }

    pub fn careful(mut self) -> Self {
        self.dialog.weight = Weight::Careful;
        self
    }

    // Asked by a dialog that stays open underneath, so it cannot wait for a free screen
    pub fn over_dialog(mut self) -> Self {
        self.is_over_dialog = true;
        self
    }

    pub fn then(
        mut self,
        window: &mut Window,
        cx: &mut App,
        on_answer: impl FnOnce(Answer, &mut Window, &mut App) + 'static,
    ) {
        self.dialog.on_answer = Some(Box::new(on_answer));
        let careful = self.dialog.weight == Weight::Careful;
        let dialog = cx.new(|_| self.dialog);
        if careful && !self.is_over_dialog {
            modal::open_when_free(&dialog, window, cx);
        } else {
            modal::open(&dialog, window, cx);
        }
    }
}

impl Focusable for Confirm {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for Confirm {
    fn leave(&mut self, how: Leave, window: &mut Window, cx: &mut Context<Self>) {
        if self.weight != Weight::Careful || how == Leave::Escape {
            self.answer(Answer::No, window, cx);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.weight != Weight::Careful {
            self.yes(window, cx);
        }
    }
}

impl Render for Confirm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let id = |part: &str| SharedString::from(format!("{}-{part}", self.id));
        let this = cx.weak_entity();
        let option = self.option.clone().map(|(label, on)| {
            check(id("option"), on, label, move |on, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.option = this.option.take().map(|(label, _)| (label, on));
                    cx.notify();
                });
            })
        });
        let code = self.code.clone().map(|code| {
            div()
                .id(id("code"))
                .max_h(px(160.))
                .overflow_y_scroll()
                .p(inset::WELL)
                .rounded(radius::CONTROL)
                .bg(p.fill)
                .font_family(mono_font_family())
                .text_size(sp(12.))
                .text_color(p.text_1)
                .child(code)
        });
        let yes = Btn::new(id("yes"), self.yes.clone())
            .on_click(cx.listener(|this, _, window, cx| this.yes(window, cx)));
        let no = Btn::new(id("no"), self.no.clone())
            .on_click(cx.listener(|this, _, window, cx| this.answer(Answer::No, window, cx)));
        let sheet = Sheet::new(id("card"), self.title.clone());
        let sheet = match self.text.clone() {
            Some(text) => sheet.text(text),
            None => sheet,
        };
        let yes = if self.weight == Weight::Danger {
            yes.danger()
        } else {
            yes.primary()
        };
        v_flex()
            .min_h_0()
            .track_focus(&self.focus)
            .child(sheet.children(code).children(option).action(no).action(yes))
    }
}
