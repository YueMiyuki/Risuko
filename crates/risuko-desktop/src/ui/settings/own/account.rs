use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, Disableable as _};
use gpui_kit::{
    div, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window,
};
use risuko_core::cloud_auth::{normalize_sync_server_url, sends_token_unencrypted};
use risuko_core::i18n::ltr_value;
use risuko_core::policies::CoreEvent;
use risuko_core::settings::Setting;
use risuko_core::utils::format::format_local_datetime_with_secs;
use risuko_core::RisukoCore;
use serde_json::json;

use crate::shell::follow_prefs;
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::dialogs::login;
use crate::ui::kit::{problem, switch, text_field, toast, Btn, Group, Row, TextStyle as _};
use crate::ui::settings::change_one;
use crate::ui::shared::{ask_core, core, core_events, i18n, prefs, reload_prefs, tr, AskCore as _};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

const URL_KEY: &str = "cloud-sync-server-url";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Server {
    Asking,
    Reached,
    Unreachable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Syncing {
    Both,
    Restore,
}

fn saved_url(cx: &gpui_kit::App) -> String {
    normalize_sync_server_url(Some(prefs(cx).text(URL_KEY)))
}

pub struct Account {
    url: Entity<InputState>,
    known_url: String,
    server: Server,
    syncing: Option<Syncing>,
    failure: Option<String>,
    _events: [Subscription; 2],
}

impl Account {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let known_url = saved_url(cx);
        let hint = tr("sync.cloud-sync-server-url-placeholder", cx);
        let url = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(hint)
                .default_value(known_url.clone())
        });
        let typed = cx.subscribe_in(&url, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.save_url(window, cx);
            }
            cx.notify();
        });
        let events = core_events(cx);
        let events = cx.subscribe_in(&events, window, |view, _, event, window, cx| {
            if matches!(
                event,
                CoreEvent::AuthChanged | CoreEvent::PreferencesChanged
            ) {
                view.follow(window, cx);
            }
        });
        let mut view = Self {
            url,
            known_url,
            server: Server::Asking,
            syncing: None,
            failure: None,
            _events: [typed, events],
        };
        view.ask_server(window, cx);
        view
    }

    fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = saved_url(cx);
        if url != self.known_url && !self.url.focus_handle(cx).is_focused(window) {
            self.known_url = url.clone();
            self.url
                .update(cx, |field, cx| field.set_value(url, window, cx));
            self.failure = None;
            self.ask_server(window, cx);
        }
        if !core(cx).auth_snapshot().is_logged_in {
            self.failure = None;
        }
        cx.notify();
    }

    fn ask_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.server = Server::Asking;
        let asked = self.known_url.clone();
        let work = async move |core: std::sync::Arc<RisukoCore>| core.fetch_server_config().await;
        cx.ask(window, work, move |view, config, _, cx| {
            // A slow answer of the previous server must not be shown for this one
            if view.known_url != asked {
                return;
            }
            view.server = match config {
                Ok(_) => Server::Reached,
                Err(_) => Server::Unreachable,
            };
            cx.notify();
        });
    }

    fn save_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.url.read(cx).value().to_string();
        let next = normalize_sync_server_url(Some(&typed));
        let is_new = next != saved_url(cx);
        let url = next.clone();
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            if is_new {
                // Signs out of the old server while its address is still set
                let _ = core.logout().await;
            }
            core.save_preference(json!({ URL_KEY: url }), false).await
        };
        cx.try_ask(window, work, move |view, _, window, cx| {
            view.url
                .update(cx, |field, cx| field.set_value(next.clone(), window, cx));
            view.known_url = next;
            view.failure = None;
            toast::success(tr("preferences.save-success-message", cx), window, cx);
            view.ask_server(window, cx);
        });
    }

    fn sign_out(window: &mut Window, cx: &mut Context<Self>) {
        let done = tr("sync.logged-out", cx);
        let work = async move |core: std::sync::Arc<RisukoCore>| core.logout().await;
        ask_core(work, window, cx, move |answer, window, cx| match answer {
            Ok(()) => toast::info(done, window, cx),
            Err(error) => toast::error(error, window, cx),
        });
    }

    fn sync(&mut self, how: Syncing, window: &mut Window, cx: &mut Context<Self>) {
        if self.syncing.is_some() {
            return;
        }
        self.syncing = Some(how);
        self.failure = None;
        let is_restore = how == Syncing::Restore;
        let work = async move |core: std::sync::Arc<RisukoCore>| core.sync_now(is_restore).await;
        let view = cx.weak_entity();
        ask_core(work, window, cx, move |answer, window, cx| {
            let failure = answer.err();
            // Core announces nothing for what a sync wrote, even one that failed half way
            follow_prefs(reload_prefs, cx);
            core_events(cx).update(cx, |_, cx| cx.emit(CoreEvent::PreferencesChanged));
            match &failure {
                Some(error) => toast::error(error.clone(), window, cx),
                None => {
                    let done = if is_restore {
                        "sync.cloud-sync-restore-success"
                    } else {
                        "sync.cloud-sync-success"
                    };
                    toast::success(tr(done, cx), window, cx);
                }
            }
            let _ = view.update(cx, |view, cx| {
                view.syncing = None;
                view.failure = failure;
                cx.notify();
            });
        });
        cx.notify();
    }

    fn ask_restore(window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let title = tr("sync.cloud-sync-pull", cx);
        Confirm::ask("account-restore-ask", title.clone(), cx)
            .text(tr("sync.cloud-sync-pull-confirm", cx))
            .yes(title)
            .danger()
            .then(window, cx, move |answer, window, cx| {
                if answer != Answer::No {
                    let _ = view.update(cx, |view, cx| view.sync(Syncing::Restore, window, cx));
                }
            });
    }

    fn server_row(&self, cx: &mut Context<Self>) -> Row {
        let typed = self.url.read(cx).value().to_string();
        let is_unsaved = normalize_sync_server_url(Some(&typed)) != self.known_url;
        let save = Btn::new("account-server-save", tr("app.save", cx))
            .disabled(!is_unsaved)
            .on_click(cx.listener(|view, _, window, cx| view.save_url(window, cx)));
        let field = text_field(&self.url, cx).id("pref-cloud-sync-server-url");
        let line = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(div().flex_1().min_w_0().child(field))
            .child(save);
        let row = Row::new(tr("sync.cloud-sync-server-url", cx)).below(line);
        let row = match self.server {
            Server::Asking => row,
            Server::Reached => row.hint(tr("sync.server-connected", cx)),
            Server::Unreachable => row.hint(tr("sync.server-unreachable", cx)),
        };
        if !sends_token_unencrypted(&typed) {
            return row;
        }
        let p = Palette::current(cx);
        let warning = tr("sync.cloud-sync-server-url-unencrypted", cx);
        row.below(div().note(&p).text_color(p.warning).child(warning))
    }

    fn account_row(cx: &mut Context<Self>) -> Row {
        let auth = core(cx).auth_snapshot();
        if !auth.is_logged_in {
            let sign_in = Btn::new("account-login", tr("sync.login", cx))
                .with_icon(IconName::LogIn)
                .primary()
                .on_click(|_, window, cx| login::open(window, cx));
            return Row::new(tr("sync.login-required", cx)).control(sign_in);
        }
        let name = auth.user.as_ref().map_or("", login::name_of);
        let name = ltr_value(i18n(cx).locale(), name);
        let sign_out = Btn::new("account-logout", tr("sync.logout", cx))
            .on_click(cx.listener(|_, _, window, cx| Self::sign_out(window, cx)));
        Row::new(format!("{} {name}", tr("sync.login-logged-in-as", cx))).control(sign_out)
    }

    fn sync_row(&self, cx: &mut Context<Self>) -> Row {
        let prefs = prefs(cx);
        let last = prefs.number("cloud-sync-last-at").unwrap_or(0);
        let last = match u64::try_from(last) {
            Ok(at) if at > 0 => format_local_datetime_with_secs(at),
            _ => tr("sync.cloud-sync-never", cx),
        };
        let last = ltr_value(i18n(cx).locale(), &last);
        let is_empty = prefs.list("cloud-sync-categories").is_empty();
        let button = |id: &'static str, label: &str, how: Syncing| {
            Btn::new(id, tr(label, cx))
                .busy(self.syncing == Some(how))
                .disabled(is_empty || self.syncing.is_some_and(|busy| busy != how))
        };
        let now = button("account-sync", "sync.cloud-sync-now", Syncing::Both)
            .primary()
            .on_click(cx.listener(|view, _, window, cx| view.sync(Syncing::Both, window, cx)));
        let restore = button("account-restore", "sync.cloud-sync-pull", Syncing::Restore)
            .on_click(cx.listener(|_, _, window, cx| Self::ask_restore(window, cx)));
        let both = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .child(now)
            .child(restore);
        let mut row = Row::new(format!("{} {last}", tr("sync.cloud-sync-last-at", cx))).below(both);
        if is_empty {
            row = row.hint(tr("sync.cloud-sync-no-categories-description", cx));
        }
        match &self.failure {
            Some(error) => row.below(problem(error.clone(), cx)),
            None => row,
        }
    }
}

impl Render for Account {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_signed_in = core(cx).auth_snapshot().is_logged_in;
        let auto = switch(
            "pref-cloud-sync-auto",
            prefs(cx).on("cloud-sync-auto"),
            tr("sync.cloud-sync-auto", cx),
            |on, _, cx| change_one("cloud-sync-auto", on, cx),
        );
        let auto = Row::new(tr("sync.cloud-sync-auto", cx))
            .hint(tr("sync.cloud-sync-auto-description", cx))
            .control(auto.disabled(!is_signed_in));
        Group::new()
            .child(self.server_row(cx))
            .child(Self::account_row(cx))
            .child(auto)
            .children(is_signed_in.then(|| self.sync_row(cx)))
    }
}
