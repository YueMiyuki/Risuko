use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use risuko_core::settings::Setting;

use crate::shell::Command;
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{toast, Btn, Row};
use crate::ui::shared::{tr, AskCore as _};
use crate::ui::spacing::gap;

#[derive(Clone, Copy)]
enum Wipe {
    Session,
    Everything,
}

pub struct Reset {}

impl Reset {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }

    fn ask(what: Wipe, window: &mut Window, cx: &mut Context<Self>) {
        let (id, title, text) = match what {
            Wipe::Session => (
                "reset-session",
                "preferences.session-reset",
                "preferences.session-reset-confirm",
            ),
            Wipe::Everything => (
                "factory-reset",
                "preferences.factory-reset",
                "preferences.factory-reset-confirm",
            ),
        };
        let view = cx.weak_entity();
        let (title, text) = (tr(title, cx), tr(text, cx));
        Confirm::ask(id, title.clone(), cx)
            .text(text)
            .yes(title)
            .danger()
            .then(window, cx, move |answer, window, cx| {
                if matches!(answer, Answer::Yes { .. }) {
                    let _ = view.update(cx, |_, cx| Self::wipe(what, window, cx));
                }
            });
    }

    fn wipe(what: Wipe, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| match what {
            Wipe::Session => core.reset_session().await,
            Wipe::Everything => core.factory_reset().await,
        };
        cx.try_ask(window, work, move |_, (), window, cx| match what {
            Wipe::Session => toast::success(tr("preferences.save-success-message", cx), window, cx),
            Wipe::Everything => Command::Restart.send(cx),
        });
    }
}

impl Render for Reset {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let session = Btn::new("pref-reset-session", tr("preferences.session-reset", cx))
            .on_click(cx.listener(|_, _, window, cx| Self::ask(Wipe::Session, window, cx)));
        let everything = Btn::new("pref-factory-reset", tr("preferences.factory-reset", cx))
            .danger()
            .on_click(cx.listener(|_, _, window, cx| Self::ask(Wipe::Everything, window, cx)));
        let both = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(session)
            .child(everything);
        Row::new("").control(both)
    }
}
