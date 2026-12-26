use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AnyElement, App, Context, Div, Entity, IntoElement, ParentElement as _, Styled as _,
};

use super::{Options, Protocol, SinkForm};
use crate::ui::kit::{check, code_area, labelled, picker, text_field, TextStyle as _};
use crate::ui::shared::tr;
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

fn field(id: &'static str, label: &str, state: &Entity<InputState>, cx: &App) -> Div {
    labelled(tr(label, cx), text_field(state, cx).id(id), cx).flex_1()
}

fn pair(a: Div, b: Div, cx: &App) -> AnyElement {
    h_flex()
        .flex_row_dir(cx)
        .items_start()
        .gap(gap::PEER)
        .child(a)
        .child(b)
        .into_any_element()
}

fn note(key: &str, cx: &App) -> Div {
    div().note(&Palette::current(cx)).child(tr(key, cx))
}

impl SinkForm {
    fn option(
        &self,
        id: &'static str,
        label: &str,
        of: fn(&mut Options) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut options = self.options;
        let is_on = *of(&mut options);
        let form = cx.weak_entity();
        check(id, is_on, tr(label, cx), move |on, _, cx| {
            let _ = form.update(cx, |form, cx| {
                *of(&mut form.options) = on;
                cx.notify();
            });
        })
        .into_any_element()
    }

    fn insecure(&self, cx: &mut Context<Self>) -> AnyElement {
        let of: fn(&mut Options) -> &mut bool = |options| &mut options.is_insecure;
        let allow = self.option("sink-insecure", "cloudSinks.allowInsecure", of, cx);
        let warning = note("cloudSinks.allowInsecureHint", cx);
        v_flex()
            .gap(gap::BOUND)
            .child(allow)
            .child(warning)
            .into_any_element()
    }

    fn secret(&self, label: &str, cx: &App) -> Div {
        let input = text_field(&self.fields.secret, cx).mask_toggle();
        labelled(tr(label, cx), input.id("sink-secret"), cx).flex_1()
    }

    pub(super) fn connection(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        match self.protocol {
            Protocol::Webdav => self.webdav(cx),
            Protocol::S3 => self.s3(cx),
            Protocol::Sftp | Protocol::Ftp => self.server(cx),
        }
    }

    fn webdav(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let at = &self.fields;
        let endpoint = field("sink-endpoint", "cloudSinks.endpoint", &at.endpoint, cx);
        let user = field("sink-user", "cloudSinks.username", &at.user, cx);
        let user = pair(user, self.secret("cloudSinks.password", cx), cx);
        let path = field("sink-path", "cloudSinks.basePath", &at.path, cx);
        vec![
            endpoint.into_any_element(),
            user,
            path.into_any_element(),
            self.insecure(cx),
        ]
    }

    fn s3(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let at = &self.fields;
        let endpoint = field("sink-endpoint", "cloudSinks.s3Endpoint", &at.endpoint, cx);
        let bucket = field("sink-bucket", "cloudSinks.s3Bucket", &at.bucket, cx);
        let region = field("sink-region", "cloudSinks.s3Region", &at.region, cx);
        let bucket = pair(bucket, region, cx);
        let user = field("sink-user", "cloudSinks.s3AccessKey", &at.user, cx);
        let user = pair(user, self.secret("cloudSinks.s3SecretKey", cx), cx);
        let path = field("sink-path", "cloudSinks.s3Prefix", &at.path, cx);
        let style = self.option(
            "sink-path-style",
            "cloudSinks.s3PathStyle",
            |options| &mut options.is_path_style,
            cx,
        );
        let why = note("cloudSinks.s3PathStyleHint", cx);
        let style = v_flex().gap(gap::BOUND).child(style).child(why);
        vec![
            endpoint.into_any_element(),
            bucket,
            user,
            path.into_any_element(),
            style.into_any_element(),
        ]
    }

    fn saved_login(&self, cx: &App) -> Option<AnyElement> {
        let (state, _) = self.login.as_ref()?;
        let choice = picker(state, cx).id("sink-login");
        let saved = labelled(tr("cloudSinks.savedLogin", cx), choice, cx);
        let used = self
            .login_id(cx)
            .map(|_| note("cloudSinks.savedLoginHint", cx));
        Some(saved.children(used).into_any_element())
    }

    // SFTP and FTP
    fn server(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let at = &self.fields;
        let is_sftp = self.protocol == Protocol::Sftp;
        let host = field("sink-host", "cloudSinks.host", &at.host, cx);
        let port = field("sink-port", "cloudSinks.port", &at.port, cx);
        let host = pair(host, port.flex_none().w(px(88.)), cx);
        let user = field("sink-user", "cloudSinks.username", &at.user, cx);
        let user = pair(user, self.secret("cloudSinks.password", cx), cx);
        let base = if is_sftp {
            "cloudSinks.sftpBasePath"
        } else {
            "cloudSinks.basePath"
        };
        let base = field("sink-path", base, &at.path, cx);
        let mut parts: Vec<_> = self.saved_login(cx).into_iter().collect();
        parts.extend([host, user]);
        if is_sftp {
            let key = code_area(&at.key, cx);
            let key = labelled(tr("cloudSinks.privateKey", cx), key, cx);
            let why = note("cloudSinks.privateKeyHint", cx);
            parts.push(base.into_any_element());
            parts.push(key.child(why).into_any_element());
        } else {
            let why = note("cloudSinks.ftpBasePathHint", cx);
            parts.push(base.child(why).into_any_element());
            let secure: fn(&mut Options) -> &mut bool = |options| &mut options.is_ftps;
            parts.push(self.option("sink-ftps", "cloudSinks.ftpSecure", secure, cx));
            if self.options.is_ftps {
                parts.push(self.insecure(cx));
            }
        }
        parts
    }
}
