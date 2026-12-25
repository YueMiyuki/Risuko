use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    div, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Subscription, Window,
};
use risuko_core::settings::Setting;
use risuko_core::slsk_ops::PasswordStore;
use risuko_core::RisukoCore;

use crate::ui::kit::{text_field, toast, Btn, Row};
use crate::ui::shared::{ask_core, tr, AskCore as _};
use crate::ui::spacing::gap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stored {
    Unknown,
    Saved,
    Unset,
}

pub struct SlskPassword {
    setting: &'static Setting,
    field: Entity<InputState>,
    stored: Stored,
    is_busy: bool,
    _entered: Subscription,
}

enum Change {
    Save(String),
    Forget,
}

impl SlskPassword {
    pub fn new(setting: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| InputState::new(window, cx).masked(true));
        let entered = cx.subscribe_in(&field, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.save(window, cx);
            }
        });
        cx.ask(
            window,
            async |core| core.slsk_has_password_async().await,
            |view, is_saved, window, cx| {
                if view.stored == Stored::Unknown {
                    let stored = if is_saved {
                        Stored::Saved
                    } else {
                        Stored::Unset
                    };
                    view.show(stored, window, cx);
                }
            },
        );
        Self {
            setting,
            field,
            stored: Stored::Unknown,
            is_busy: false,
            _entered: entered,
        }
    }

    // The empty field says whether a password is kept
    fn show(&mut self, stored: Stored, window: &mut Window, cx: &mut Context<Self>) {
        self.stored = stored;
        let status = match stored {
            Stored::Unknown => String::new(),
            Stored::Saved => tr("preferences.slsk-password-status-saved", cx),
            Stored::Unset => tr("preferences.slsk-password-status-unset", cx),
        };
        self.field
            .update(cx, |field, cx| field.set_placeholder(status, window, cx));
        cx.notify();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let password = self.field.read(cx).value().to_string();
        if password.is_empty() {
            let text = tr("preferences.slsk-password-empty", cx);
            return toast::warning(text, window, cx);
        }
        self.send(Change::Save(password), window, cx);
    }

    // The keychain can take long: the answer is told even if this row is gone by then
    fn send(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        let typed = self.field.read(cx).value().to_string();
        let view = cx.weak_entity();
        let work = async move |core: std::sync::Arc<RisukoCore>| match change {
            Change::Save(password) => core.slsk_save_password(&password).await.map(Some),
            Change::Forget => core.slsk_forget_password().await.map(|()| None),
        };
        ask_core(work, window, cx, move |answer, window, cx| {
            let done = answer.as_ref().ok().copied();
            let _ = view.update(cx, |view, cx| {
                view.is_busy = false;
                if let Some(store) = done {
                    let stored = store.map_or(Stored::Unset, |_| Stored::Saved);
                    view.show(stored, window, cx);
                    // Anything typed while the keychain was busy is kept
                    if view.field.read(cx).value() == typed {
                        view.field
                            .update(cx, |field, cx| field.set_value("", window, cx));
                    }
                }
                cx.notify();
            });
            match answer {
                Ok(Some(PasswordStore::Keychain)) => {
                    toast::success(tr("preferences.slsk-password-saved", cx), window, cx)
                }
                Ok(Some(PasswordStore::File)) => {
                    toast::warning(tr("preferences.slsk-password-saved-file", cx), window, cx)
                }
                Ok(None) => {
                    toast::success(tr("preferences.slsk-password-forgotten", cx), window, cx)
                }
                Err(error) => toast::error(error, window, cx),
            }
        });
        cx.notify();
    }
}

impl Render for SlskPassword {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let field = text_field(&self.field, cx)
            .id("pref-slsk-password")
            .aria_label(tr(self.setting.label, cx))
            .mask_toggle();
        let save = Btn::new(
            "slsk-password-save",
            tr("preferences.slsk-password-save", cx),
        )
        .busy(self.is_busy)
        .on_click(cx.listener(|view, _, window, cx| view.save(window, cx)));
        let forget = (self.stored == Stored::Saved).then(|| {
            Btn::new(
                "slsk-password-forget",
                tr("preferences.slsk-password-forget", cx),
            )
            .quiet()
            .disabled(self.is_busy)
            .on_click(cx.listener(|view, _, window, cx| view.send(Change::Forget, window, cx)))
        });
        let line = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .child(div().flex_1().min_w_32().child(field))
            .child(save)
            .children(forget);
        Row::new(tr(self.setting.label, cx))
            .hint(tr(self.setting.hint, cx))
            .below(line)
    }
}
