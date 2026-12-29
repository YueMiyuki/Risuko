use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    div, px, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::slsk_view::{Connection, Phase as DownloadPhase, Status};

use super::browse::Shared;
use super::{SoulseekPage, Tab};
use crate::shell::Command;
use crate::ui::kit::{remark, search_field, text_field, Btn, Header, Tabs, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, page_inset};
use crate::ui::theme::Palette;

impl SoulseekPage {
    fn connection(&self, window: &Window, t: &I18n) -> Option<String> {
        let status = self.status.as_ref().filter(|status| status.enabled)?;
        // A narrow header has no room for it beside the field, being online is the normal case
        let is_narrow = window.viewport_size().width < px(600.);
        Some(match status.state {
            Connection::Online if is_narrow => return None,
            Connection::Online => t.t_args("app.soulseek-online", &[("user", &status.username)]),
            Connection::Connecting => t.t("app.soulseek-signing-in"),
            Connection::Idle | Connection::Disabled => t.t("app.soulseek-connecting"),
            Connection::Error => return None,
        })
    }

    pub(super) fn header(&self, window: &Window, cx: &mut Context<Self>) -> Header {
        let t = i18n(cx);
        let header = Header::new(t.t("app.nav-soulseek")).caption(self.connection(window, &t));
        if self.is_off() {
            return header;
        }
        let field = div().flex_1().max_w(px(220.)).min_w(px(96.));
        match self.tab {
            Tab::Search => {
                let button = if self.search.phase.is_busy() {
                    Btn::new("slsk-stop-btn", t.t("app.soulseek-stop"))
                        .on_click(cx.listener(|page, _, _, cx| page.stop_search(cx)))
                } else {
                    Btn::new("slsk-search-btn", t.t("app.soulseek-search"))
                        .primary()
                        .on_click(cx.listener(|page, _, window, cx| {
                            page.start_search(window, cx);
                        }))
                };
                header
                    .child(
                        field
                            .id("slsk-query")
                            .child(search_field(&self.search.query, cx))
                            .test_support(),
                    )
                    .child(button)
            }
            Tab::Library => {
                let is_loading = matches!(self.browse.shared, Shared::Loading { .. });
                let button = Btn::new("slsk-browse-btn", t.t("app.soulseek-browse"))
                    .primary()
                    .busy(is_loading)
                    .on_click(cx.listener(|page, _, window, cx| {
                        let user = page.browse.user.read(cx).value().to_string();
                        page.browse(&user, window, cx);
                    }));
                header
                    .child(field.child(text_field(&self.browse.user, cx)))
                    .child(button)
            }
            Tab::Transfers => header,
        }
    }

    pub(super) fn is_off(&self) -> bool {
        self.status.as_ref().is_some_and(|status| !status.enabled)
    }

    pub(super) fn toolbar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let page = cx.weak_entity();
        let tabs = Tabs::new(self.tab, move |tab, _, cx| {
            let _ = page.update(cx, |page, cx| page.set_tab(tab, cx));
        })
        .segments()
        .tab(
            "slsk-tab-search",
            tr("app.soulseek-tab-search", cx),
            Tab::Search,
        )
        .tab(
            "slsk-tab-library",
            tr("app.soulseek-tab-library", cx),
            Tab::Library,
        )
        .tab(
            "slsk-tab-uploads",
            tr("app.soulseek-tab-uploads", cx),
            Tab::Transfers,
        );
        let tools: Vec<AnyElement> = match self.tab {
            Tab::Search => self.search_tools(cx),
            Tab::Library if self.browse.open().is_some() => {
                let filter = div()
                    .w(px(200.))
                    .child(search_field(&self.browse.filter, cx));
                vec![filter.into_any_element()]
            }
            Tab::Library => Vec::new(),
            Tab::Transfers => self.transfer_tools(cx),
        };
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .flex_shrink_0()
            .min_h(px(30.))
            .px(page_inset(window))
            .gap(gap::PEER)
            .items_center()
            .child(div().w(px(300.)).max_w_full().child(tabs))
            .child(div().flex_1())
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .items_center()
                    .children(tools),
            )
    }

    pub(super) fn sign_in_problem(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let status = self.status.as_ref()?;
        if status.state != Connection::Error || !status.enabled {
            return None;
        }
        let p = Palette::current(cx);
        let reason = Some(status.error.trim()).filter(|reason| !reason.is_empty());
        let reason = reason.map_or_else(|| tr("app.soulseek-connection-error", cx), str::to_string);
        Some(
            h_flex()
                .id("slsk-problem")
                .flex_row_dir(cx)
                .flex_shrink_0()
                .px(page_inset(window))
                .py(inset::CONTROL)
                .gap(gap::GROUP)
                .items_center()
                .bg(p.danger_soft)
                .child(div().flex_1().min_w_0().body(&p).truncate().child(reason))
                .child(settings_button("app.nav-settings", cx).small()),
        )
    }

    pub(super) fn footer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let status = self.status.as_ref()?;
        let p = Palette::current(cx);
        let needs_care = status.listen_error.is_some() || status.unreadable_shares > 0;
        // A short window leaves the line out, so the lists keep their rows
        if window.viewport_size().height < px(520.) && !needs_care {
            return None;
        }
        let text = summary_of(status, &i18n(cx));
        let line = if needs_care {
            remark(IconName::TriangleAlert, p.warning, text, cx)
        } else {
            div().truncate().note(&p).text_start(cx).child(text)
        };
        let rescan = status.sharing.then(|| {
            let label = tr("app.soulseek-rescan", cx);
            Btn::icon("slsk-rescan", IconName::RefreshCw, label)
                .small()
                .busy(self.is_scanning)
                .on_click(cx.listener(|page, _, window, cx| page.rescan(window, cx)))
        });
        Some(
            h_flex()
                .flex_row_dir(cx)
                .flex_shrink_0()
                .items_center()
                .gap(gap::BOUND)
                .px(page_inset(window))
                .py(inset::CHIP)
                .border_t_1()
                .border_color(p.border)
                .child(line.min_w_0().py(inset::CHIP))
                .children(rescan),
        )
    }
}

pub(super) fn settings_button(label: &str, cx: &gpui_kit::App) -> Btn {
    Btn::new("slsk-settings", tr(label, cx))
        .on_click(|_, _, cx| Command::FindSetting(tr("preferences.slsk", cx)).send(cx))
}

fn summary_of(status: &Status, t: &I18n) -> String {
    let mut parts = vec![status.shared_line(t)];
    if status.unreadable_shares > 0 {
        let unreadable = status.unreadable_shares.to_string();
        parts.push(t.t_args("app.soulseek-unreadable", &[("count", &unreadable)]));
    }
    if let Some(port) = status.listen_port {
        let port = port.to_string();
        parts.push(t.t_args("app.soulseek-listening", &[("port", &port)]));
    } else if let Some(reason) = &status.listen_error {
        parts.push(t.t_args("app.soulseek-not-listening", &[("reason", reason)]));
    }
    if !status.downloads.is_empty() {
        let of = |wanted: &[DownloadPhase]| {
            let downloads = status.downloads.iter();
            let found = downloads.filter(|download| wanted.contains(&download.phase));
            found.count().to_string()
        };
        let active = of(&[DownloadPhase::Transferring]);
        let queued = of(&[DownloadPhase::Queued, DownloadPhase::Connecting]);
        let waiting = of(&[
            DownloadPhase::Unreachable,
            DownloadPhase::Offline,
            DownloadPhase::Retrying,
        ]);
        let args = [
            ("active", active.as_str()),
            ("queued", &queued),
            ("waiting", &waiting),
        ];
        parts.push(t.t_args("app.soulseek-downloads-line", &args));
    }
    t.line(parts)
}
