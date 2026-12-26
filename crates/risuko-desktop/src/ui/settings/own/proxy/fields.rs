use gpui_kit::component::input::{InputEvent, InputState, TextareaState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, App, AppContext as _, Context, InteractiveElement as _, ParentElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_http::NoProxy;

use super::profile::{covered, is_address, P2p, Profile};
use super::{shown_p2p, Proxy};
use crate::ui::kit::{labelled, problem, text_area, text_field, TextStyle as _};
use crate::ui::settings::own::parts::Synced;
use crate::ui::shared::{i18n, prefs, tr};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Http,
    Tcp,
    Udp,
}

pub const ROUTES: [Route; 3] = [Route::Http, Route::Tcp, Route::Udp];

impl Route {
    const fn server_id(self) -> &'static str {
        match self {
            Self::Http => "proxy-http-server",
            Self::Tcp => "proxy-p2p-server",
            Self::Udp => "proxy-udp-server",
        }
    }

    const fn bypass_id(self) -> &'static str {
        match self {
            Self::Http => "proxy-http-bypass",
            Self::Tcp => "proxy-p2p-bypass",
            Self::Udp => "proxy-udp-bypass",
        }
    }

    const fn server_label(self) -> &'static str {
        match self {
            Self::Http => "preferences.proxy-http-profile",
            Self::Tcp => "preferences.proxy-p2p-tcp-server",
            Self::Udp => "preferences.proxy-p2p-udp-server",
        }
    }

    const fn bypass_label(self) -> &'static str {
        match self {
            Self::Http => "preferences.proxy-bypass-input-tips",
            Self::Tcp => "preferences.proxy-p2p-tcp-bypass",
            Self::Udp => "preferences.proxy-p2p-udp-bypass",
        }
    }

    fn texts<'a>(self, profile: &'a Profile, p2p: &'a P2p) -> (&'a str, &'a str) {
        match self {
            Self::Http => (&profile.http.server, &profile.http.bypass),
            Self::Tcp => (&p2p.server, &p2p.bypass),
            Self::Udp => (&p2p.udp_server, &p2p.udp_bypass),
        }
    }
}

fn one_per_line(bypass: &str) -> String {
    bypass.replace(',', "\n")
}

pub struct Fields {
    pub route: Route,
    pub server: Synced<InputState>,
    pub bypass: Synced<TextareaState>,
    _covering: Subscription,
}

impl Fields {
    pub fn new(route: Route, window: &mut Window, cx: &mut Context<Proxy>) -> Self {
        let profile = Profile::read(prefs(cx).all());
        let p2p = shown_p2p(&profile, cx);
        let (server, bypass) = route.texts(&profile, &p2p);
        let (server, bypass) = (server.to_string(), one_per_line(bypass));
        let hint = if route == Route::Udp {
            "preferences.proxy-p2p-udp-server-placeholder"
        } else {
            "task.task-proxy-placeholder"
        };
        let hint = tr(hint, cx);
        let is_covered = covered(&server).is_some();
        let line = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .masked(is_covered)
        });
        // The HTTP label already says how to write the list, the others show it
        let hint = match route {
            Route::Http => "",
            Route::Tcp | Route::Udp => "localhost\nexample.com",
        };
        let area = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(2, 6)
                .placeholder(hint)
        });
        // A password is readable only while its field has the focus
        let covering = cx.subscribe_in(&line, window, |_, line, event, window, cx| {
            let is_covered = match event {
                InputEvent::Focus => false,
                InputEvent::Blur => covered(&line.read(cx).value()).is_some(),
                InputEvent::Change | InputEvent::PressEnter { .. } => return,
            };
            line.update(cx, |line, cx| line.set_masked(is_covered, window, cx));
        });
        let commit = move |view: &mut Proxy, _: &mut Window, cx: &mut Context<Proxy>| {
            view.commit(route, cx);
            cx.notify();
        };
        let server = Synced::new(line, server, window, cx, commit);
        let entered = cx.subscribe_in(&server.state, window, move |view, _, event, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.commit(route, cx);
                cx.notify();
            }
        });
        Self {
            route,
            server,
            bypass: Synced::new(area, bypass, window, cx, commit),
            _covering: Subscription::join(covering, entered),
        }
    }

    pub fn follow(
        &mut self,
        profile: &Profile,
        p2p: &P2p,
        window: &mut Window,
        cx: &mut Context<Proxy>,
    ) {
        let (server, bypass) = self.route.texts(profile, p2p);
        if self.server.follow(server, window, cx) {
            let is_covered = covered(server).is_some();
            self.server
                .state
                .update(cx, |line, cx| line.set_masked(is_covered, window, cx));
        }
        self.bypass.follow(&one_per_line(bypass), window, cx);
    }

    pub fn draw(&self, window: &Window, cx: &App) -> gpui_kit::Div {
        let label = tr(self.route.server_label(), cx);
        let typed = self.server.state.read(cx).value();
        let typed = typed.trim();
        let is_typing = self.server.is_focused(window, cx);
        let is_wrong = !is_address(typed) && (!is_typing || typed.contains("://"));
        let covered = covered(typed).filter(|_| !is_typing);
        let line = text_field(&self.server.state, cx)
            .id(self.route.server_id())
            .aria_label(label.clone())
            .when(covered.is_some(), |line| line.mask_toggle());
        let locale = i18n(cx);
        let p = Palette::current(cx);
        let server = v_flex()
            .gap(gap::BOUND)
            .child(line)
            .children(
                covered.map(|address| div().note(&p).child(ltr_value(locale.locale(), &address))),
            )
            .when(is_wrong, |el| {
                el.child(problem(tr("preferences.proxy-address-invalid", cx), cx))
            });
        let server = if self.route == Route::Http {
            server
        } else {
            labelled(label, server, cx)
        };
        let area = text_area(&self.bypass.state, cx).aria_label(tr(self.route.bypass_label(), cx));
        let area = div().id(self.route.bypass_id()).child(area).test_support();
        let list = self.bypass.state.read(cx).value();
        let is_typing = self.bypass.is_focused(window, cx);
        let refused = NoProxy::refused(&list).filter(|_| !is_typing).map(|entry| {
            let args = [("entry", entry)];
            problem(locale.t_args("preferences.proxy-bypass-invalid", &args), cx)
        });
        let area = v_flex().gap(gap::BOUND).child(area).children(refused);
        let bypass = labelled(tr(self.route.bypass_label(), cx), area, cx);
        v_flex().gap(gap::PEER).child(server).child(bypass)
    }
}
