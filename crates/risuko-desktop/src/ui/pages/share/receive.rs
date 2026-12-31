use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::share_service::ResolvedShareSession;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use super::transfers::file_list;
use super::SharePage;
use crate::ui::folder::FolderField;
use crate::ui::kit::{problem, text_field, Btn, TextStyle as _};
use crate::ui::shared::{core, prefs, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{mono_font_family, Palette};

pub(super) enum Receive {
    Idle,
    Looking,
    Found(Box<Found>),
    Failed(String),
}

pub(super) struct Found {
    session: ResolvedShareSession,
    folder: Entity<FolderField>,
    // Asked to receive, the sender may take a while
    is_waiting: bool,
    error: Option<String>,
}

impl SharePage {
    // Whatever is still on its way no longer counts
    fn drop_receive(&mut self, cx: &mut Context<Self>) {
        self.asked += 1;
        if let Receive::Found(found) = std::mem::replace(&mut self.receive, Receive::Idle) {
            if found.is_waiting {
                core(cx).share_cancel_pending_receive(&found.session.share_id);
            }
        }
        cx.notify();
    }

    pub(super) fn forget_problem(&mut self, cx: &mut Context<Self>) {
        if matches!(self.receive, Receive::Failed(_)) {
            self.receive = Receive::Idle;
        }
        cx.notify();
    }

    pub(super) fn look_up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.code.read(cx).value().to_string();
        if code.trim().is_empty() || self.is_waiting() {
            return;
        }
        let ask = async move |core: Arc<RisukoCore>| core.share_lookup_code(&code).await;
        self.find(ask, window, cx);
    }

    pub(super) fn open_share(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let ask = async move |core: Arc<RisukoCore>| core.share_resolve_id(&id).await;
        self.find(ask, window, cx);
    }

    fn find<Fut>(
        &mut self,
        ask: impl FnOnce(Arc<RisukoCore>) -> Fut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        Fut: std::future::Future<Output = Result<ResolvedShareSession, String>> + Send + 'static,
    {
        // A link must not end a receive that waits for its sender
        if self.is_waiting() {
            return;
        }
        self.drop_receive(cx);
        self.receive = Receive::Looking;
        let asked = self.asked;
        cx.ask(window, ask, move |page, answer, window, cx| {
            if page.asked != asked {
                return;
            }
            page.receive = match answer {
                Ok(session) => {
                    let dir = prefs(cx).text("dir").to_string();
                    let folder = cx.new(|cx| FolderField::new("share-folder", &dir, window, cx));
                    Receive::Found(Box::new(Found {
                        session,
                        folder,
                        is_waiting: false,
                        error: None,
                    }))
                }
                Err(error) => Receive::Failed(error),
            };
            cx.notify();
        });
    }

    fn is_waiting(&self) -> bool {
        matches!(&self.receive, Receive::Found(found) if found.is_waiting)
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Receive::Found(found) = &mut self.receive else {
            return;
        };
        let field = found.folder.read(cx);
        let (folder, is_usable) = (field.path(cx), field.is_usable(cx));
        if found.is_waiting || !is_usable {
            return;
        }
        if folder.is_empty() {
            found.error = Some(tr("share.folder-not-full", cx));
            return cx.notify();
        }
        found.is_waiting = true;
        found.error = None;
        let session = found.session.clone();
        let asked = self.asked;
        let work = async move |core: Arc<RisukoCore>| {
            core.share_start_receive(session, folder.into()).await
        };
        cx.ask(window, work, move |page, answer, window, cx| {
            if page.asked != asked {
                return;
            }
            match answer {
                Ok(_) => {
                    page.receive = Receive::Idle;
                    page.code
                        .update(cx, |code, cx| code.set_value("", window, cx));
                    page.refresh(cx);
                }
                Err(error) => {
                    if let Receive::Found(found) = &mut page.receive {
                        found.is_waiting = false;
                        found.error = Some(error);
                    }
                    cx.notify();
                }
            }
        });
        cx.notify();
    }

    pub(super) fn receive_tab(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let is_empty = self.code.read(cx).value().trim().is_empty();
        let look_up = Btn::new("share-lookup-btn", tr("share.look-up", cx))
            .primary()
            .busy(matches!(self.receive, Receive::Looking))
            .disabled(is_empty || self.is_waiting())
            .on_click(cx.listener(|page, _, window, cx| page.look_up(window, cx)));
        let line = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .font_family(mono_font_family())
                    .child(text_field(&self.code, cx).id("share-code-input")),
            )
            .child(look_up);
        let below = match &self.receive {
            Receive::Idle | Receive::Looking => None,
            Receive::Failed(error) => Some(
                div()
                    .id("share-problem")
                    .child(problem(error.clone(), cx))
                    .test_support()
                    .into_any_element(),
            ),
            Receive::Found(_) => Some(self.found_card(cx).into_any_element()),
        };
        v_flex().gap(gap::SECTION).child(line).children(below)
    }

    fn found_card(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = Palette::current(cx);
        let Receive::Found(found) = &self.receive else {
            return div().id("share-resolved-card");
        };
        let count = found.session.files.len();
        let files = (count > 0).then(|| {
            file_list("share-incoming", count, cx, |page: &mut Self, index, cx| {
                let Receive::Found(found) = &page.receive else {
                    return (IconName::File, String::new(), div().into_any_element());
                };
                let file = &found.session.files[index];
                let note = div().note(&Palette::current(cx));
                let size = note.child(bytes_to_size(file.size)).into_any_element();
                (IconName::File, file.name.clone(), size)
            })
        });
        let cancel = Btn::new("share-incoming-cancel", tr("share.cancel", cx))
            .on_click(cx.listener(|page, _, _, cx| page.drop_receive(cx)));
        let accept = Btn::new("share-accept-btn", tr("share.receive", cx))
            .primary()
            .busy(found.is_waiting)
            .on_click(cx.listener(|page, _, window, cx| page.accept(window, cx)));
        let bordered = prefs(cx).ui_layout().chrome_borders;
        v_flex()
            .id("share-resolved-card")
            .gap(gap::GROUP)
            .py(inset::WELL)
            .rounded(radius::CARD)
            .bg(p.surface_1)
            .when(bordered, |el| el.border_1().border_color(p.border))
            .child(
                div()
                    .px(inset::WELL)
                    .heading(&p)
                    .child(tr("share.incoming-files", cx)),
            )
            .when(count == 0, |el| {
                let text = tr("share.incoming-pending", cx);
                el.child(div().px(inset::WELL).note(&p).child(text))
            })
            .children(files)
            .child(div().px(inset::WELL).child(found.folder.clone()))
            .children(
                found
                    .error
                    .clone()
                    .map(|error| div().px(inset::WELL).child(problem(error, cx))),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .justify_flex_end()
                    .gap(gap::PEER)
                    .px(inset::WELL)
                    .child(cancel)
                    .child(accept),
            )
    }
}
