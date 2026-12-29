mod fields;
mod profile;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AnyElement, App, Context, Global, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
};
use risuko_core::settings::Setting;
use risuko_http::NoProxy;

use self::fields::{Fields, Route, ROUTES};
use self::profile::{is_address, P2p, Profile, SCOPES};
use super::parts::{at_end, link};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{check, switch, Btn, Row, TextStyle as _};
use crate::ui::settings::change_one;
use crate::ui::shared::{prefs, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

const MANUAL: &str = "https://risuko.app/docs/guides/proxy";

// Changed P2P routes wait here to be saved, also while another tab is open
#[derive(Default)]
struct Draft(Option<P2p>);

impl Global for Draft {}

pub struct Proxy {
    fields: [Fields; 3],
}

fn stored(cx: &App) -> Profile {
    Profile::read(prefs(cx).all())
}

fn shown_p2p(profile: &Profile, cx: &App) -> P2p {
    let draft = cx.try_global::<Draft>().and_then(|draft| draft.0.clone());
    draft.unwrap_or_else(|| profile.p2p.clone())
}

fn save(profile: &Profile, is_p2p_changed: bool, cx: &mut App) {
    let value = profile.to_value(is_p2p_changed);
    cx.defer(move |cx| change_one("proxy", value, cx));
}

// Saved at once unless peer connections would have to restart
fn propose(p2p: P2p, cx: &mut App) {
    let mut profile = stored(cx);
    if p2p.route() == profile.p2p.route() {
        cx.set_global(Draft(None));
        if p2p != profile.p2p {
            profile.p2p = p2p;
            save(&profile, false, cx);
        }
    } else {
        cx.set_global(Draft(Some(p2p)));
    }
}

impl Proxy {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Another tab drops the fields before they can lose the focus
        cx.on_release(|view, cx| {
            for route in ROUTES {
                view.commit(route, cx);
            }
        })
        .detach();
        Self {
            fields: ROUTES.map(|route| Fields::new(route, window, cx)),
        }
    }

    fn commit(&mut self, route: Route, cx: &mut App) {
        let Some(fields) = self.fields.iter_mut().find(|fields| fields.route == route) else {
            return;
        };
        // A wrong entry stays in its field and must not hold back the other one
        let server = fields.server.edited(cx).map(|text| text.trim().to_string());
        let server = server.filter(|server| is_address(server));
        let bypass = fields.bypass.edited(cx);
        let bypass = bypass.filter(|list| NoProxy::refused(list).is_none());
        let bypass = bypass.map(NoProxy::normalize);
        if server.is_none() && bypass.is_none() {
            return;
        }
        let mut profile = stored(cx);
        let mut p2p = shown_p2p(&profile, cx);
        let (old_server, old_bypass) = match route {
            Route::Http => (&mut profile.http.server, &mut profile.http.bypass),
            Route::Tcp => (&mut p2p.server, &mut p2p.bypass),
            Route::Udp => (&mut p2p.udp_server, &mut p2p.udp_bypass),
        };
        let before = (old_server.clone(), old_bypass.clone());
        *old_server = server.unwrap_or_else(|| before.0.clone());
        *old_bypass = bypass.unwrap_or_else(|| before.1.clone());
        if (&*old_server, &*old_bypass) == (&before.0, &before.1) {
            return;
        }
        if route == Route::Http {
            save(&profile, false, cx);
        } else {
            propose(p2p, cx);
        }
    }

    fn turn_http(is_on: bool, cx: &mut Context<Self>) {
        let mut profile = stored(cx);
        profile.http.is_on = is_on;
        save(&profile, false, cx);
        cx.notify();
    }

    fn turn_scope(scope: &str, is_on: bool, cx: &mut Context<Self>) {
        let mut profile = stored(cx);
        let scopes = &profile.http.scopes;
        profile.http.scopes = SCOPES
            .into_iter()
            .filter(|known| {
                if *known == scope {
                    is_on
                } else {
                    scopes.iter().any(|s| s == known)
                }
            })
            .map(str::to_string)
            .collect();
        save(&profile, false, cx);
        cx.notify();
    }

    fn turn_p2p(is_on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut p2p = shown_p2p(&stored(cx), cx);
        p2p.is_on = is_on;
        propose(p2p, cx);
        cx.notify();
        if cx.global::<Draft>().0.is_some() {
            Self::ask(Some(!is_on), window, cx);
        }
    }

    // A refused switch goes back; refused typing stays to be changed or cancelled
    fn ask(switched_from: Option<bool>, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        Confirm::ask(
            "proxy-p2p-restart",
            tr("preferences.proxy-p2p-restart-title", cx),
            cx,
        )
        .text(tr("preferences.proxy-p2p-restart-confirm", cx))
        .no(tr("app.no", cx))
        .then(window, cx, move |answer, _, cx| {
            let _ = view.update(cx, |_, cx| {
                let Some(mut p2p) = cx.default_global::<Draft>().0.take() else {
                    return;
                };
                if matches!(answer, Answer::Yes { .. }) {
                    let mut profile = stored(cx);
                    profile.p2p = p2p;
                    save(&profile, true, cx);
                } else if let Some(was_on) = switched_from {
                    p2p.is_on = was_on;
                    propose(p2p, cx);
                } else {
                    cx.set_global(Draft(Some(p2p)));
                }
                cx.notify();
            });
        });
    }

    fn scopes(profile: &Profile, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let checks = SCOPES.map(|scope| {
            let view = cx.weak_entity();
            let label = tr(&format!("preferences.proxy-scope-{scope}"), cx);
            let is_on = profile.http.scopes.iter().any(|s| s == scope);
            check(
                gpui_kit::SharedString::from(format!("proxy-scope-{scope}")),
                is_on,
                label,
                move |on, _, cx| {
                    let _ = view.update(cx, |_, cx| Self::turn_scope(scope, on, cx));
                },
            )
        });
        v_flex()
            .gap(gap::BOUND)
            .child(
                div()
                    .note(&p)
                    .child(tr("preferences.proxy-scope-label", cx)),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_wrap()
                    .gap(gap::SECTION)
                    .children(checks),
            )
    }

    fn pending(cx: &mut Context<Self>) -> Option<AnyElement> {
        cx.try_global::<Draft>()?.0.as_ref()?;
        let cancel = Btn::new("proxy-p2p-cancel", tr("app.cancel", cx)).on_click(cx.listener(
            |_, _, _, cx| {
                cx.set_global(Draft(None));
                cx.notify();
            },
        ));
        let apply = Btn::new("proxy-p2p-save", tr("app.save", cx))
            .primary()
            .on_click(cx.listener(|_, _, window, cx| Self::ask(None, window, cx)));
        let both = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(cancel)
            .child(apply);
        Some(at_end(both, cx).into_any_element())
    }
}

impl Render for Proxy {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let profile = stored(cx);
        let p2p = shown_p2p(&profile, cx);
        for fields in &mut self.fields {
            fields.follow(&profile, &p2p, window, cx);
        }
        let [http_fields, tcp_fields, udp_fields] = &self.fields;

        let view = cx.weak_entity();
        let http = Row::new(tr("preferences.proxy-http-profile", cx)).control(switch(
            "proxy-http-enable",
            profile.http.is_on,
            tr("preferences.enable-proxy", cx),
            move |on, _, cx| {
                let _ = view.update(cx, |_, cx| Self::turn_http(on, cx));
            },
        ));
        let http_body = profile.http.is_on.then(|| {
            (
                http_fields.draw(window, cx),
                Self::scopes(&profile, cx),
                link("proxy-docs", tr("preferences.proxy-tips", cx), MANUAL),
            )
        });
        let http = match http_body {
            Some((fields, scopes, manual)) => http
                .below(fields)
                .below(scopes)
                .below(h_flex().flex_row_dir(cx).child(manual)),
            None => http,
        };

        let view = cx.weak_entity();
        let mut peers = Row::new(tr("preferences.proxy-p2p-profile", cx)).control(switch(
            "proxy-p2p-enable",
            p2p.is_on,
            tr("preferences.enable-p2p-proxy", cx),
            move |on, window, cx| {
                let _ = view.update(cx, |_, cx| Self::turn_p2p(on, window, cx));
            },
        ));
        if p2p.is_on {
            let note = |key: &str| {
                let p = Palette::current(cx);
                div()
                    .note(&p)
                    .child(crate::ui::paragraph::paragraph(tr(key, cx)))
            };
            peers = peers
                .hint(tr("preferences.proxy-p2p-tips", cx))
                .below(tcp_fields.draw(window, cx))
                .below(udp_fields.draw(window, cx))
                .below(note("preferences.proxy-p2p-udp-tips"));
        }
        if let Some(pending) = Self::pending(cx) {
            peers = peers.below(pending);
        }

        let p = Palette::current(cx);
        v_flex()
            .w_full()
            .child(http)
            .child(div().mx(inset::WELL).h(px(1.)).bg(p.border))
            .child(peers)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::ui::kit::toast;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn a_new_peer_route_is_saved_only_after_the_restart_is_confirmed(cx: &mut TestAppContext) {
        let prefs = json!({ "proxy": { "p2p": { "server": "socks5://127.0.0.1:1080" } } });
        let mut stage = Stage::new(&prefs, 1100., cx);
        stage.click("nav-preferences");
        stage.click("pref-tab-Network");
        stage.click("proxy-p2p-enable");
        stage.click("proxy-p2p-restart-no");
        assert_eq!(stage.setting("proxy")["p2p"]["enable"], json!(false));
        stage.until("closed question", |stage| {
            stage.find("proxy-p2p-restart-no").is_none()
        });

        stage.click("proxy-p2p-enable");
        stage.click("proxy-p2p-restart-yes");
        // Nothing listens there, so an engine that is up already refuses the route
        stage.until("answer to the new route", |stage| {
            stage.setting("p2p-proxy") == json!("socks5://127.0.0.1:1080")
                || matches!(stage.last_toast(), Some((toast::Kind::Error, _)))
        });
    }

    #[gpui_kit::test]
    fn an_address_typed_before_switching_the_tab_is_saved(cx: &mut TestAppContext) {
        let prefs = json!({ "proxy": { "http": { "enable": true } } });
        let mut stage = Stage::new(&prefs, 1100., cx);
        stage.click("nav-preferences");
        stage.click("pref-tab-Network");
        stage.click("proxy-http-server");
        stage.input("http://127.0.0.1:9");
        stage.click("pref-tab-Downloads");
        stage.until("saved address", |stage| {
            stage.setting("all-proxy") == json!("http://127.0.0.1:9")
        });
    }
}
