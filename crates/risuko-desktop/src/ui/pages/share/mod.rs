mod qr;
mod receive;
mod send;
mod transfers;

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Axis, Context, Entity, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window,
};
use risuko_core::policies::CoreEvent;
use risuko_core::share_service::{QrMatrix, ShareDirection, ShareStatus, ShareTransfer};

use self::receive::Receive;
use crate::ui::dialogs::login;
use crate::ui::frame::Page;
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{empty, Btn, Header, Tabs};
use crate::ui::shared::{core, core_events, tr};
use crate::ui::spacing::{gap, inset, page_inset};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Send,
    Receive,
}

pub struct SharePage {
    tab: Tab,
    transfers: Vec<ShareTransfer>,
    qr: Option<(String, Rc<QrMatrix>)>,
    staged: Vec<send::Staged>,
    // How many of the staged paths the send on its way took
    sending: usize,
    cancelling: BTreeSet<String>,
    code: Entity<InputState>,
    receive: Receive,
    asked: u64,
    waiting_link: Option<String>,
    is_shown: bool,
    _watched: [Subscription; 2],
}

impl SharePage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = tr("share.code-placeholder", cx);
        let code = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let events = core_events(cx);
        let watched = [
            cx.subscribe_in(&events, window, |page, _, event, window, cx| {
                page.told(event, window, cx);
            }),
            cx.subscribe_in(&code, window, |page, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => page.look_up(window, cx),
                InputEvent::Change => page.forget_problem(cx),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
        ];
        let mut page = Self {
            tab: Tab::Send,
            transfers: Vec::new(),
            qr: None,
            staged: Vec::new(),
            sending: 0,
            cancelling: BTreeSet::new(),
            code,
            receive: Receive::Idle,
            asked: 0,
            waiting_link: None,
            is_shown: true,
            _watched: watched,
        };
        page.refresh(cx);
        page
    }

    pub fn open_link(&mut self, link: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(Tab::Receive, cx);
        let Some(id) = share_id(link) else {
            return;
        };
        if core(cx).auth_snapshot().is_logged_in {
            self.open_share(id, window, cx);
        } else {
            self.waiting_link = Some(id);
            login::open(window, cx);
        }
    }

    fn told(&mut self, event: &CoreEvent, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(event, CoreEvent::ShareUpdated) {
            if self.is_shown {
                self.refresh(cx);
            }
        } else if matches!(event, CoreEvent::AuthChanged) {
            if core(cx).auth_snapshot().is_logged_in {
                if let Some(id) = self.waiting_link.take() {
                    self.show_tab(Tab::Receive, cx);
                    self.open_share(id, window, cx);
                }
            }
            cx.notify();
        } else if matches!(event, CoreEvent::PreferencesChanged) {
            let hint = tr("share.code-placeholder", cx);
            self.code
                .update(cx, |code, cx| code.set_placeholder(hint, window, cx));
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.transfers = core(cx).share_list();
        let url = self.active_send().and_then(|send| send.url.clone());
        if url.as_ref() != self.qr.as_ref().map(|(url, _)| url) {
            self.qr = url.and_then(|url| qr::matrix(&url).map(|qr| (url, qr)));
        }
        cx.notify();
    }

    fn active_send(&self) -> Option<&ShareTransfer> {
        self.transfers
            .iter()
            .find(|t| t.direction == ShareDirection::Send && is_active(t.status))
    }

    fn show_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    fn drop_paths(&mut self, dropped: &ExternalPaths, _: &mut Window, cx: &mut Context<Self>) {
        self.show_tab(Tab::Send, cx);
        self.stage(dropped.paths().to_vec(), cx);
    }

    fn header(&self, is_signed_in: bool, cx: &mut Context<Self>) -> Header {
        let mut header = Header::new(tr("share.title", cx));
        if is_signed_in {
            let page = cx.weak_entity();
            let tabs = Tabs::new(self.tab, move |tab, _, cx| {
                let _ = page.update(cx, |page, cx| page.show_tab(tab, cx));
            })
            .segments()
            .tab("share-tab-send", tr("share.send", cx), Tab::Send)
            .tab("share-tab-receive", tr("share.receive", cx), Tab::Receive);
            header = header.child(div().w(px(180.)).child(tabs));
        }
        header
    }
}

impl Page for SharePage {
    fn shown(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.is_shown = true;
        self.refresh(cx);
    }

    fn hidden(&mut self, _: &mut Context<Self>) {
        self.is_shown = false;
    }
}

impl Render for SharePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_signed_in = core(cx).auth_snapshot().is_logged_in;
        let body = if is_signed_in {
            let tab = match self.tab {
                Tab::Send => self.send_tab(cx).into_any_element(),
                Tab::Receive => self.receive_tab(cx).into_any_element(),
            };
            let at = self.tab as usize;
            let slot = page_slot("share-slot", at, Axis::Horizontal, window, cx);
            div()
                .id("share-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(
                    v_flex()
                        .w_full()
                        .max_w(px(560.))
                        .mx_auto()
                        .px(page_inset(window))
                        .py(inset::CARD)
                        .gap(gap::REGION)
                        .child(slot.child(tab))
                        .children(self.history(cx)),
                )
                .into_any_element()
        } else {
            let sign_in = Btn::new("share-login-btn", tr("sync.login", cx))
                .primary()
                .on_click(|_, window, cx| login::open(window, cx));
            let title = tr("share.login-required-title", cx);
            empty(IconName::LogIn, title, Some(sign_in), cx).into_any_element()
        };
        v_flex()
            .id("share-view")
            .size_full()
            // Signed out, a dropped file is a task for the frame to add
            .when(is_signed_in, |el| el.on_drop(cx.listener(Self::drop_paths)))
            .child(self.header(is_signed_in, cx))
            .child(body)
            .test_support()
    }
}

fn is_active(status: ShareStatus) -> bool {
    matches!(
        status,
        ShareStatus::Preparing
            | ShareStatus::Waiting
            | ShareStatus::Connecting
            | ShareStatus::Transferring
    )
}

// The id in risuko://share/<id>, as written: ids tell upper and lower case apart
fn share_id(link: &str) -> Option<String> {
    const PREFIX: &str = "risuko://share/";
    let link = link.trim();
    let start = link.to_ascii_lowercase().find(PREFIX)? + PREFIX.len();
    let id = link[start..].split(['/', '?', '#']).next()?.trim();
    (!id.is_empty()).then(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use super::share_id;
    use crate::shell::{Command, Place};
    use crate::ui::stage::Stage;

    #[test]
    fn a_share_link_gives_its_id_as_written() {
        assert_eq!(
            share_id("risuko://share/abC123?foo=bar").as_deref(),
            Some("abC123")
        );
        assert_eq!(
            share_id(" RISUKO://SHARE/XYZ-99#frag").as_deref(),
            Some("XYZ-99")
        );
        assert_eq!(share_id("risuko://share/"), None);
    }

    #[gpui_kit::test]
    fn a_code_that_cannot_be_looked_up_says_why(cx: &mut TestAppContext) {
        let server = json!({ "cloud-sync-server-url": "http://127.0.0.1:9" });
        let mut stage = Stage::new(&server, 1000., cx);
        // Saved after the server, a new server signs the old account out
        let token = json!({ "cloud-sync-token": "token" });
        let saved = stage.core.save_preference(token, true);
        stage.core.runtime_handle().block_on(saved).expect("saved");
        stage.app(|cx| Command::Go(Place::Share).send(cx));
        stage.click("share-tab-receive");
        stage.click("share-code-input");
        stage.input("ABC123");
        stage.press("enter");
        stage.wait_for("share-problem");
        stage.input("4");
        assert!(stage.find("share-problem").is_none());
    }
}
