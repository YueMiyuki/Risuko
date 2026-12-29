mod checked;
mod dialog;
mod stored;

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, App, Context, DismissEvent, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, TestSupportExt as _, Window,
};
use risuko_core::engine::usenet::UsenetProviderProfile;
use risuko_core::settings::Setting;
use risuko_core::RisukoCore;
use serde_json::{json, Value};

use self::checked::Saved;
use self::dialog::ProfileDialog;
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::kit::{switch, toast, unbroken, Btn, Row};
use crate::ui::settings::change_one;
use crate::ui::shared::{ask_core, i18n, prefs, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

enum Login {
    Keep,
    Forget,
    Save { user: String, password: String },
}

// A profile must not stay saved when its login could not be stored or removed
async fn store(
    core: &std::sync::Arc<RisukoCore>,
    before: Vec<Value>,
    after: Vec<Value>,
    id: &str,
    login: Login,
) -> Result<(), String> {
    let list = |list| json!({ (stored::KEY): list });
    core.save_preference(list(after), false).await?;
    let done = match login {
        Login::Keep => Ok(()),
        Login::Forget => core.usenet_remove_credentials(id),
        Login::Save { user, password } => {
            core.usenet_save_credentials(id, Some(user), Some(password))
        }
    };
    if done.is_err() {
        core.save_preference(list(before), false).await?;
    }
    done
}

fn profiles(cx: &App) -> Vec<UsenetProviderProfile> {
    stored::visible(&stored::all(prefs(cx).all()))
}

fn saved_login(core: &RisukoCore, id: &str) -> Saved {
    match core.usenet_has_credentials(id) {
        Ok(true) => Saved::Yes,
        Ok(false) => Saved::No,
        Err(_) => Saved::Unknown,
    }
}

pub struct UsenetProfiles {
    // For the list only, missing while the question is on its way
    logins: HashMap<String, Saved>,
    asked: Vec<String>,
    round: u32,
    testing: Option<String>,
    _closed: Option<Subscription>,
}

impl UsenetProfiles {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {
            logins: HashMap::new(),
            asked: Vec::new(),
            round: 0,
            testing: None,
            _closed: None,
        }
    }

    // The keychain is not asked on the thread that draws
    fn learn_logins(&mut self, window: &Window, cx: &mut Context<Self>) {
        let ids: Vec<String> = profiles(cx)
            .into_iter()
            .map(|profile| profile.id)
            .filter(|id| !self.asked.contains(id))
            .collect();
        if ids.is_empty() {
            return;
        }
        self.asked.extend(ids.iter().cloned());
        let round = self.round;
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            let ask = |id: String| (saved_login(&core, &id), id);
            ids.into_iter().map(ask).collect::<Vec<_>>()
        };
        cx.ask(window, work, move |view, logins, _, cx| {
            if view.round == round {
                let logins = logins.into_iter().map(|(saved, id)| (id, saved));
                view.logins.extend(logins);
                cx.notify();
            }
        });
    }

    // Saving without a login deletes the stored one, so an older answer will not do here
    fn edit(profile: UsenetProviderProfile, window: &Window, cx: &mut Context<Self>) {
        let id = profile.id.clone();
        let work = async move |core: std::sync::Arc<RisukoCore>| saved_login(&core, &id);
        cx.ask(window, work, move |view, saved, window, cx| {
            view.open(Some((profile, saved)), window, cx);
        });
    }

    fn open(
        &mut self,
        kept: Option<(UsenetProviderProfile, Saved)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = ProfileDialog::open(kept, window, cx);
        self._closed = Some(cx.subscribe(&dialog, |view, _, _: &DismissEvent, cx| {
            view.asked.clear();
            view.round += 1;
            cx.notify();
        }));
    }

    fn switch(id: &str, is_on: bool, cx: &mut Context<Self>) {
        let list = stored::switch(stored::all(prefs(cx).all()), id, is_on, stored::now());
        cx.defer(move |cx| change_one(stored::KEY, list, cx));
        cx.notify();
    }

    fn test(
        &mut self,
        profile: UsenetProviderProfile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.testing.is_some() {
            return;
        }
        self.testing = Some(profile.id.clone());
        let name = profile.name.clone();
        let view = cx.weak_entity();
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            core.usenet_test_profile(profile, None).await
        };
        ask_core(work, window, cx, move |answer, window, cx| {
            let _ = view.update(cx, |view, cx| {
                view.testing = None;
                cx.notify();
            });
            let locale = i18n(cx);
            match answer {
                Ok(_) => {
                    let text = locale.t_args("preferences.usenet-test-success", &[("name", &name)]);
                    toast::success(text, window, cx);
                }
                Err(error) => {
                    let key = "preferences.usenet-test-failed";
                    toast::error(locale.t_args(key, &[("message", &error)]), window, cx);
                }
            }
        });
        cx.notify();
    }

    fn ask_to_remove(profile: UsenetProviderProfile, window: &mut Window, cx: &mut Context<Self>) {
        let name = profile.name;
        let locale = i18n(cx);
        let text = locale.t_args("preferences.usenet-remove-confirm", &[("name", &name)]);
        let id = profile.id;
        Confirm::ask(
            "usenet-remove",
            tr("preferences.usenet-remove-title", cx),
            cx,
        )
        .text(text)
        .yes(tr("preferences.usenet-remove", cx))
        .danger()
        .then(window, cx, move |answer, window, cx| {
            if matches!(answer, Answer::Yes { .. }) {
                Self::remove(id, name, window, cx);
            }
        });
    }

    fn remove(id: String, name: String, window: &mut Window, cx: &mut App) {
        let before = stored::all(prefs(cx).all());
        let after = stored::remove(before.clone(), &id, stored::now());
        let work = move |core| async move { store(&core, before, after, &id, Login::Forget).await };
        ask_core(work, window, cx, move |answer, window, cx| match answer {
            Ok(()) => {
                let locale = i18n(cx);
                let text = locale.t_args("preferences.usenet-profile-removed", &[("name", &name)]);
                toast::success(text, window, cx);
            }
            Err(error) => toast::error(error, window, cx),
        });
    }

    fn details(&self, profile: &UsenetProviderProfile, cx: &App) -> String {
        let locale = i18n(cx);
        let place = if profile.host.contains(':') {
            format!("[{}]:{}", profile.host, profile.port)
        } else {
            format!("{}:{}", profile.host, profile.port)
        };
        let security = match profile.security_mode.as_str() {
            "starttls" => "preferences.usenet-starttls",
            "plain" => "preferences.usenet-plain",
            _ => "preferences.usenet-tls-short",
        };
        let login = self.logins.get(&profile.id).map(|saved| match saved {
            Saved::Yes => "preferences.usenet-credentials-saved",
            Saved::No => "preferences.usenet-auth-anonymous",
            Saved::Unknown => "preferences.usenet-credentials-unavailable",
        });
        let priority = profile.priority.to_string();
        let connections = profile.max_connections.to_string();
        let mut parts = vec![
            place,
            locale.t(security),
            locale.t_args("preferences.usenet-priority-value", &[("value", &priority)]),
            locale.t_args(
                "preferences.usenet-connections-value",
                &[("value", &connections)],
            ),
        ];
        parts.extend(login.map(|key| locale.t(key)));
        locale.line(parts.iter().map(|part| unbroken(part)))
    }

    fn row(&self, index: usize, profile: UsenetProviderProfile, cx: &mut Context<Self>) -> Row {
        let id = |part: &str| SharedString::from(format!("usenet-{index}-{part}"));
        let view = cx.weak_entity();
        let key = profile.id.clone();
        let enable = switch(
            id("enable"),
            profile.enabled,
            tr("preferences.usenet-enabled", cx),
            move |on, _, cx| {
                let _ = view.update(cx, |_, cx| Self::switch(&key, on, cx));
            },
        );
        let is_testing = self.testing.as_ref() == Some(&profile.id);
        let tested = profile.clone();
        let test = Btn::icon(
            id("test"),
            IconName::Plug,
            tr("preferences.usenet-test", cx),
        )
        .busy(is_testing)
        .disabled(self.testing.is_some() && !is_testing)
        .on_click(cx.listener(move |view, _, window, cx| {
            view.test(tested.clone(), window, cx);
        }));
        let edited = profile.clone();
        let edit = Btn::icon(
            id("edit"),
            IconName::Pencil,
            tr("preferences.usenet-edit", cx),
        )
        .on_click(cx.listener(move |_, _, window, cx| {
            Self::edit(edited.clone(), window, cx);
        }));
        let removed = profile.clone();
        let remove = Btn::icon(
            id("remove"),
            IconName::Trash,
            tr("preferences.usenet-remove", cx),
        )
        .danger()
        .last()
        .on_click(cx.listener(move |_, _, window, cx| {
            Self::ask_to_remove(removed.clone(), window, cx);
        }));
        let actions = h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(enable)
            .child(test)
            .child(edit)
            .child(remove);
        Row::new(profile.name.clone())
            .hint(self.details(&profile, cx))
            .control(actions)
    }
}

impl Render for UsenetProfiles {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.learn_logins(window, cx);
        let p = Palette::current(cx);
        let profiles = profiles(cx);
        let is_empty = profiles.is_empty();
        let rows = profiles.into_iter().enumerate().map(|(index, profile)| {
            let host = SharedString::from(format!("usenet-{index}-host"));
            div()
                .id(host)
                .child(self.row(index, profile, cx))
                .child(div().mx(inset::WELL).h(px(1.)).bg(p.border))
                .test_support()
        });
        let rows: Vec<_> = rows.collect();
        let add = Btn::new("usenet-add", tr("preferences.usenet-add-profile", cx))
            .with_icon(IconName::Plus)
            .on_click(cx.listener(|view, _, window, cx| view.open(None, window, cx)));
        let label = if is_empty {
            tr("preferences.usenet-no-profiles", cx)
        } else {
            String::new()
        };
        v_flex()
            .w_full()
            .children(rows)
            .child(Row::new(label).control(add))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn a_server_is_added_and_its_removal_leaves_a_mark(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("nav-preferences");
        stage.click("pref-tab-Usenet");
        stage.click("usenet-add");
        stage.input("Primary");
        stage.click("usenet-host");
        stage.input("news.invalid");
        stage.click("usenet-auth-anonymous");
        stage.click("usenet-save");
        stage.until("saved profile", |stage| {
            stage.setting("usenet-profiles")[0]["host"] == json!("news.invalid")
        });

        stage.click("usenet-0-remove");
        stage.click("usenet-remove-yes");
        stage.until("tombstone", |stage| {
            stage.setting("usenet-profiles")[0]["deletedAt"].is_u64()
        });
        stage.until("empty list", |stage| {
            stage.find("usenet-0-remove").is_none()
        });
    }
}
