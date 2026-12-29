use gpui_kit::component::v_flex;
use gpui_kit::{
    App, AppContext as _, Context, DismissEvent, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _, Window,
};
use serde_json::json;

use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{toast, Btn, Sheet, TextStyle as _};
use crate::ui::shared::{tr, AskCore as _};
use crate::ui::system::open_url;
use crate::ui::theme::Palette;

pub struct Terms {
    focus: FocusHandle,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let dialog = cx.new(|cx| Terms {
        focus: cx.focus_handle(),
    });
    modal::open(&dialog, window, cx);
}

impl EventEmitter<DismissEvent> for Terms {}

impl Focusable for Terms {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for Terms {
    fn leave(&mut self, _: Leave, _: &mut Window, _: &mut Context<Self>) {}
}

impl Terms {
    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let patch = json!({ "legal-accepted": true });
        cx.ask(
            window,
            |core| async move { core.save_preference(patch, true).await },
            |_, saved, window, cx| match saved {
                Ok(_) => cx.emit(DismissEvent),
                Err(_) => toast::error(tr("app.legal-save-failed", cx), window, cx),
            },
        );
    }
}

impl Render for Terms {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let link = |id: &'static str, label: &str, url: &'static str| {
            Btn::new(id, tr(label, cx))
                .quiet()
                .on_click(move |_, window, cx| open_url(url, window, cx))
        };
        let terms = link(
            "legal-terms-link",
            "app.legal-terms",
            "https://risuko.app/legal/terms",
        );
        let privacy = link(
            "legal-privacy-link",
            "app.legal-privacy",
            "https://risuko.app/legal/privacy",
        );
        let accept = Btn::new("legal-accept", tr("app.legal-agree", cx))
            .primary()
            .on_click(cx.listener(|terms, _, window, cx| terms.accept(window, cx)));
        v_flex().min_h_0().track_focus(&self.focus).child(
            Sheet::new("legal-gate-card", tr("app.legal-title", cx))
                .text(tr("app.legal-body", cx))
                .width(440.)
                .child(
                    gpui_kit::div()
                        .note(&p)
                        .child(tr("app.legal-agree-note", cx)),
                )
                .start(terms.first())
                .start(privacy)
                .action(accept),
        )
    }
}
