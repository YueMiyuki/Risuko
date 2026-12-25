use std::sync::Arc;

use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement as _, Render, Styled as _, Window,
};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::preferences::new_uuid_v4;
use risuko_core::RisukoCore;

use super::checked::{checked, Auth, Plain, Saved, Security, Typed};
use super::stored;
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{
    check, labelled, problem, scrolling, text_field, toast, Btn, Sheet, Tabs, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{ask_core, core, prefs, tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

struct Lines {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    user: Entity<InputState>,
    password: Entity<InputState>,
    priority: Entity<InputState>,
    connections: Entity<InputState>,
}

pub struct ProfileDialog {
    id: String,
    is_enabled: bool,
    lines: Lines,
    security: Security,
    plain: Plain,
    auth: Auth,
    saved: Saved,
    is_new: bool,
    is_busy: bool,
    error: Option<String>,
}

impl EventEmitter<DismissEvent> for ProfileDialog {}

fn line(value: String, hint: String, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(hint)
            .default_value(value)
    })
}

impl ProfileDialog {
    pub fn open(
        kept: Option<(UsenetProviderProfile, Saved)>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<Self> {
        let is_new = kept.is_none();
        let (profile, saved) = match kept {
            Some(kept) => kept,
            None => (
                UsenetProviderProfile {
                    id: new_uuid_v4(),
                    name: String::new(),
                    host: String::new(),
                    port: Security::Tls.port(),
                    security_mode: Security::Tls.stored().to_string(),
                    enabled: true,
                    priority: 0,
                    max_connections: 4,
                    allow_plain: false,
                    deleted_at: None,
                    updated_at: None,
                },
                Saved::No,
            ),
        };
        let security = Security::ALL
            .into_iter()
            .find(|mode| mode.stored() == profile.security_mode)
            .unwrap_or(Security::Tls);
        let name_hint = tr("preferences.usenet-profile-name-placeholder", cx);
        let lines = Lines {
            name: line(profile.name, name_hint, window, cx),
            host: line(profile.host, "news.example.com".into(), window, cx),
            port: line(profile.port.to_string(), String::new(), window, cx),
            user: line(String::new(), String::new(), window, cx),
            password: line(String::new(), String::new(), window, cx),
            priority: line(profile.priority.to_string(), String::new(), window, cx),
            connections: line(
                profile.max_connections.to_string(),
                String::new(),
                window,
                cx,
            ),
        };
        lines
            .password
            .update(cx, |password, cx| password.set_masked(true, window, cx));
        let dialog = cx.new(|_| Self {
            id: profile.id,
            is_enabled: profile.enabled,
            lines,
            security,
            plain: if profile.allow_plain {
                Plain::Allowed
            } else {
                Plain::Refused
            },
            auth: if saved == Saved::No && !is_new {
                Auth::Anonymous
            } else {
                Auth::Password
            },
            saved,
            is_new,
            is_busy: false,
            error: None,
        });
        modal::open(&dialog, window, cx);
        dialog.update(cx, |_, cx| {
            let ask = |core: Arc<RisukoCore>| async move { core.vault.ask_enabled().await };
            cx.ask(window, ask, |_, _, _, cx| cx.notify());
        });
        dialog
    }

    fn secure(&mut self, security: Security, window: &mut Window, cx: &mut Context<Self>) {
        // A port the user never changed follows the kind of connection
        if self.lines.port.read(cx).value().trim() == self.security.port().to_string() {
            let port = security.port().to_string();
            self.lines
                .port
                .update(cx, |line, cx| line.set_value(port, window, cx));
        }
        self.security = security;
        cx.notify();
    }

    fn typed(&self, cx: &App) -> Typed {
        let text = |line: &Entity<InputState>| line.read(cx).value().trim().to_string();
        Typed {
            name: text(&self.lines.name),
            host: text(&self.lines.host),
            port: text(&self.lines.port),
            user: text(&self.lines.user),
            password: self.lines.password.read(cx).value().to_string(),
            priority: text(&self.lines.priority),
            connections: text(&self.lines.connections),
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        let typed = self.typed(cx);
        let checked = checked(&typed, self.security, &self.plain, self.auth, self.saved);
        let (port, priority, max_connections, login) = match checked {
            Ok(checked) => checked,
            Err(key) => {
                self.error = Some(tr(key, cx));
                return cx.notify();
            }
        };
        let profile = UsenetProviderProfile {
            id: self.id.clone(),
            name: typed.name,
            host: typed.host,
            port,
            security_mode: self.security.stored().to_string(),
            enabled: self.is_enabled,
            priority,
            max_connections,
            allow_plain: self.security == Security::Plain,
            deleted_at: None,
            updated_at: Some(stored::now()),
        };
        self.is_busy = true;
        self.error = None;
        let before = stored::all(prefs(cx).all());
        let after = stored::upsert(before.clone(), &profile);
        let view = cx.weak_entity();
        let id = profile.id;
        let work = move |core| async move { super::store(&core, before, after, &id, login).await };
        ask_core(work, window, cx, move |answer, window, cx| {
            if answer.is_ok() {
                toast::success(tr("preferences.usenet-profile-saved", cx), window, cx);
            }
            let _ = view.update(cx, |view, cx| {
                view.is_busy = false;
                match answer {
                    Ok(()) => cx.emit(DismissEvent),
                    Err(error) => view.error = Some(error),
                }
                cx.notify();
            });
        });
        cx.notify();
    }

    fn login_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let user = labelled(
            tr("preferences.usenet-username", cx),
            text_field(&self.lines.user, cx).id("usenet-username"),
            cx,
        );
        let password = labelled(
            tr("preferences.usenet-password", cx),
            text_field(&self.lines.password, cx)
                .id("usenet-password")
                .mask_toggle(),
            cx,
        );
        let in_vault = core(cx).vault.enabled_if_ready().unwrap_or(false);
        let where_kept = if in_vault {
            "preferences.usenet-profile-dialog-tips-vault"
        } else {
            "preferences.usenet-profile-dialog-tips"
        };
        let note = if self.saved == Saved::Yes {
            "preferences.usenet-credentials-saved-tips"
        } else {
            where_kept
        };
        v_flex()
            .gap(gap::PEER)
            .child(user)
            .child(password)
            .child(div().note(&p).child(paragraph(tr(note, cx))))
    }

    fn security_fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let security = Tabs::new(self.security, move |security, window, cx| {
            let _ = view.update(cx, |view, cx| view.secure(security, window, cx));
        });
        let security = Security::ALL
            .into_iter()
            .fold(security.segments(), |tabs, mode| {
                let id = format!("usenet-security-{}", mode.stored());
                tabs.tab(gpui_kit::SharedString::from(id), tr(mode.label(), cx), mode)
            });
        let view = cx.weak_entity();
        let allow_plain = check(
            "usenet-allow-plain",
            matches!(self.plain, Plain::Allowed),
            tr("preferences.usenet-plain-opt-in", cx),
            move |on, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.plain = if on { Plain::Allowed } else { Plain::Refused };
                    cx.notify();
                });
            },
        );
        let warning = (self.security == Security::Plain).then(|| {
            v_flex()
                .gap(gap::BOUND)
                .child(problem(tr("preferences.usenet-plain-warning", cx), cx))
                .child(allow_plain)
        });
        v_flex()
            .gap(gap::PEER)
            .child(labelled(
                tr("preferences.usenet-security", cx),
                security,
                cx,
            ))
            .children(warning)
    }

    fn auth_choice(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        Tabs::new(self.auth, move |auth, _, cx| {
            let _ = view.update(cx, |view, cx| {
                view.auth = auth;
                cx.notify();
            });
        })
        .segments()
        .tab(
            "usenet-auth-credentials",
            tr("preferences.usenet-auth-credentials", cx),
            Auth::Password,
        )
        .tab(
            "usenet-auth-anonymous",
            tr("preferences.usenet-auth-anonymous", cx),
            Auth::Anonymous,
        )
    }

    fn fields(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let field = |key: &str, line: &Entity<InputState>, id: &'static str, cx: &App| {
            labelled(tr(key, cx), text_field(line, cx).id(id), cx)
        };
        v_flex()
            .gap(gap::GROUP)
            .child(field(
                "preferences.usenet-profile-name",
                &self.lines.name,
                "usenet-name",
                cx,
            ))
            .child(
                gpui_kit::component::h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .items_start()
                    .child(div().flex_1().min_w_0().child(field(
                        "preferences.usenet-profile-host",
                        &self.lines.host,
                        "usenet-host",
                        cx,
                    )))
                    .child(div().w(px(88.)).child(field(
                        "preferences.usenet-profile-port",
                        &self.lines.port,
                        "usenet-port",
                        cx,
                    ))),
            )
            .child(self.security_fields(cx))
            .child(labelled(
                tr("preferences.usenet-authentication", cx),
                self.auth_choice(cx),
                cx,
            ))
            .when(self.auth == Auth::Password, |el| {
                el.child(self.login_fields(cx))
            })
            .child(
                v_flex()
                    .gap(gap::BOUND)
                    .child(
                        gpui_kit::component::h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .items_start()
                            .child(div().flex_1().min_w_0().child(field(
                                "preferences.usenet-priority",
                                &self.lines.priority,
                                "usenet-priority",
                                cx,
                            )))
                            .child(div().flex_1().min_w_0().child(field(
                                "preferences.usenet-max-connections",
                                &self.lines.connections,
                                "usenet-connections",
                                cx,
                            ))),
                    )
                    .child(
                        div()
                            .note(&p)
                            .child(paragraph(tr("preferences.usenet-priority-tips", cx))),
                    ),
            )
    }
}

impl Focusable for ProfileDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.lines.name.focus_handle(cx)
    }
}

impl Dialog for ProfileDialog {
    // A click beside the dialog must not lose what was typed
    fn leave(&mut self, how: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if how == Leave::Escape && !self.is_busy {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.save(window, cx);
    }
}

impl Render for ProfileDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = if self.is_new {
            "preferences.usenet-add-profile"
        } else {
            "preferences.usenet-edit-profile"
        };
        let cancel = Btn::new("usenet-cancel", tr("app.cancel", cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.leave(Leave::Escape, window, cx)));
        let save = Btn::new("usenet-save", tr("app.save", cx))
            .primary()
            .busy(self.is_busy)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx)));
        let body = scrolling("usenet-dialog-body").child(self.fields(cx));
        Sheet::new("usenet-dialog", tr(title, cx))
            .width(440.)
            .child(body)
            .when_some(self.error.clone(), |sheet, error| {
                sheet.child(problem(error, cx))
            })
            .action(cancel)
            .action(save)
    }
}
