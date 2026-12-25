use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::settings::Setting;
use risuko_core::utils::saved_login::{saved_logins, SavedLogin};

use crate::ui::kit::{icon, Group, Row, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::Palette;

struct Known {
    logins: Vec<SavedLogin>,
    is_vault_on: bool,
}

// The logins of the FTP and SFTP cloud sinks, which are edited with the sinks
pub struct SavedLogins {
    // None until the keychain has answered
    known: Option<Known>,
}

impl SavedLogins {
    pub fn new(_: &'static Setting, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let work = async |core: std::sync::Arc<risuko_core::RisukoCore>| {
            let logins = saved_logins(&core.list_upload_sinks().await);
            let vault = core.vault.clone();
            let is_vault_on = tokio::task::spawn_blocking(move || vault.enabled()).await;
            Known {
                logins,
                is_vault_on: is_vault_on.unwrap_or(false),
            }
        };
        cx.ask(window, work, |view, known, _, cx| {
            view.known = Some(known);
            cx.notify();
        });
        Self { known: None }
    }
}

fn login_row(index: usize, login: &SavedLogin, cx: &Context<SavedLogins>) -> impl IntoElement {
    let p = Palette::current(cx);
    let account = ltr_value(i18n(cx).locale(), &login.account);
    let account = format!("{} \u{b7} {account}", login.protocol.to_ascii_uppercase());
    v_flex()
        .id(SharedString::from(format!("login-{index}")))
        .w_full()
        .px(inset::WELL)
        .py(inset::CONTROL)
        .text_start(cx)
        .child(div().truncate().body(&p).child(login.label.clone()))
        .child(div().truncate().note(&p).child(account))
        .test_support()
}

impl Render for SavedLogins {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        // The section already carries the setting's own name
        let mut header = Row::new(tr("cloudSinks.savedLogin", cx))
            .hint(tr("preferences.saved-logins-description", cx));
        let Some(known) = &self.known else {
            return Group::new().child(header);
        };
        let (mark, color, text) = if known.is_vault_on {
            (
                IconName::ShieldCheck,
                p.success,
                "preferences.vault-enabled",
            )
        } else {
            (IconName::ShieldOff, p.warning, "preferences.vault-disabled")
        };
        let vault = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(icon(mark, 14., cx).text_color(color))
            .child(div().min_w_0().note(&p).child(paragraph(tr(text, cx))));
        header = header.below(vault);
        if known.logins.is_empty() {
            let none = paragraph(tr("preferences.saved-logins-empty", cx));
            header = header.below(div().note(&p).child(none));
        }
        let rows = known.logins.iter().enumerate();
        let rows: Vec<_> = rows
            .map(|(index, login)| login_row(index, login, cx).into_any_element())
            .collect();
        Group::new().child(header).children(rows)
    }
}
