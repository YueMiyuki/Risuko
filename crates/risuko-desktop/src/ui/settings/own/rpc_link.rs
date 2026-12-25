use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{div, Context, IntoElement, ParentElement as _, Render, Styled as _, Window};
use risuko_core::i18n::ltr_value;
use risuko_core::settings::Setting;
use risuko_core::utils::format::build_rpc_url;
use risuko_engine::engine::rpc::is_loopback_host;

use super::parts::warning;
use crate::ui::kit::{Btn, Row, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, prefs, tr};
use crate::ui::spacing::gap;
use crate::ui::system::{copy, open_url};
use crate::ui::theme::Palette;

const MANUAL: &str = "https://risuko.app/docs/architecture/rpc";
const DEFAULT_PORT: u16 = 16800;

pub struct RpcLink {}

impl RpcLink {
    pub fn new(_: &'static Setting, _: &mut Window, _: &mut Context<Self>) -> Self {
        Self {}
    }
}

impl Render for RpcLink {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = prefs(cx);
        let port = prefs.number("rpc-listen-port");
        let port = port.and_then(|port| u16::try_from(port).ok());
        let port = port.unwrap_or(DEFAULT_PORT);
        let host = prefs.text("rpc-host");
        let secret = prefs.text("rpc-secret").trim().to_string();
        let is_exposed = !host.is_empty() && !is_loopback_host(host);
        let is_open_to_websites = prefs.on("rpc-allow-origin-all") && secret.is_empty();

        let docs = Btn::icon(
            "rpc-link-docs",
            IconName::ExternalLink,
            tr("preferences.rpc-secret-tips", cx),
        )
        .on_click(|_, window, cx| open_url(MANUAL, window, cx));
        let token = secret.clone();
        let copy_secret = Btn::icon(
            "rpc-link-copy-secret",
            IconName::KeyRound,
            tr("preferences.rpc-copy-secret", cx),
        )
        .disabled(secret.is_empty())
        .on_click(move |_, window, cx| copy(token.clone(), "share.copied", window, cx));
        let token = secret.clone();
        let copy_url = Btn::new("rpc-link-copy", tr("preferences.copy-rpc-url", cx))
            .with_icon(IconName::Copy)
            .on_click(move |_, window, cx| {
                let url = build_rpc_url("127.0.0.1", port, &token);
                copy(url, "share.copied", window, cx);
            });
        let buttons = h_flex()
            .flex_row_dir(cx)
            .gap(gap::BOUND)
            .child(docs)
            .child(copy_secret)
            .child(copy_url);

        // The secret stays out of what is on screen
        let shown = build_rpc_url("127.0.0.1", port, "");
        let locale = i18n(cx);
        let row = Row::new(ltr_value(locale.locale(), &shown));
        let p = Palette::current(cx);
        row.control(buttons)
            .when(is_exposed, |row| {
                row.below(warning(tr("preferences.rpc-host-exposed-tips", cx), cx))
            })
            // The core refuses to open the port to other devices without one
            .when(secret.is_empty(), |row| {
                let why = tr("preferences.rpc-secret-required", cx);
                row.below(div().note(&p).child(paragraph(why)))
            })
            .when(is_open_to_websites, |row| {
                row.below(warning(
                    tr("preferences.rpc-allow-origin-all-warning", cx),
                    cx,
                ))
            })
    }
}
