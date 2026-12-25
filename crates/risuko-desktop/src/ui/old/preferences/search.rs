use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::{
    div, px, Context, Div, InteractiveElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::search_index::{PreferenceSearchEntry, PreferenceTab};

use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, pill_badge};

use super::PreferencesView;

pub fn tab_icon(tab: PreferenceTab) -> IconName {
    match tab {
        PreferenceTab::Basic => IconName::SlidersHorizontal,
        PreferenceTab::Appearance => IconName::Palette,
        PreferenceTab::Advanced => IconName::Wrench,
        PreferenceTab::Usenet => IconName::Radio,
        PreferenceTab::CloudSinks => IconName::Cloud,
        PreferenceTab::Sync => IconName::RefreshCw,
    }
}

pub fn tab_label(tab: PreferenceTab, t: &I18n) -> String {
    match tab {
        PreferenceTab::Basic => t.t("preferences.basic"),
        PreferenceTab::Appearance => t.t("preferences.appearance"),
        PreferenceTab::Advanced => t.t("preferences.advanced"),
        PreferenceTab::Usenet => t.t("preferences.usenet"),
        PreferenceTab::CloudSinks => t.t("preferences.cloudSinks"),
        PreferenceTab::Sync => t.t("subnav.sync"),
    }
}

pub fn section_index_for_target(
    tab: PreferenceTab,
    target: &str,
    show_auto_update: bool,
    show_protocols: bool,
) -> usize {
    match tab {
        PreferenceTab::Basic => match target {
            "preferences.language"
            | "preferences.run-mode"
            | "preferences.open-at-login"
            | "preferences.auto-resume-all"
            | "preferences.purge-record-on-start" => 0,
            "preferences.default-dir" => 1,
            "preferences.file-category-dirs" => 2,
            "preferences.task-routing-rules" => 3,
            "preferences.speed-limit-enabled"
            | "preferences.transfer-speed-upload"
            | "preferences.transfer-speed-download" => 4,
            "preferences.bt-save-metadata"
            | "preferences.bt-force-encryption"
            | "preferences.enable-seeding"
            | "preferences.bt-upload-rate-limit" => 5,
            _ => 6,
        },
        PreferenceTab::Appearance => match target {
            "preferences.appearance-theme" => 0,
            "preferences.font-family" | "preferences.font-size" => 1,
            "preferences.task-list-style" => 2,
            _ => 3,
        },
        PreferenceTab::Advanced => advanced_section_index(target, show_auto_update, show_protocols),
        PreferenceTab::Usenet => match target {
            "preferences.usenet-profiles" => 0,
            "preferences.usenet-cleanup" => 1,
            _ => 2,
        },
        PreferenceTab::CloudSinks => match target {
            "cloudSinks.sinks" => 0,
            "cloudSinks.rules" => 1,
            _ => 2,
        },
        PreferenceTab::Sync => match target {
            "sync.cloud-sync-server-url" => 0,
            "sync.login" => 1,
            _ => 2,
        },
    }
}

fn advanced_section_index(target: &str, show_auto_update: bool, show_protocols: bool) -> usize {
    let u = usize::from(show_auto_update);
    let p = u + usize::from(show_protocols);
    match target {
        "preferences.completion-script" | "preferences.completion-script-enabled" => 0,
        t if t.starts_with("preferences.proxy")
            || t == "preferences.enable-proxy"
            || t == "preferences.enable-p2p-proxy" =>
        {
            1
        }
        "preferences.doh" | "preferences.doh-enable" | "preferences.doh-provider" => 2,
        "preferences.port"
        | "preferences.bt-port"
        | "preferences.dht-port"
        | "preferences.ed2k-port" => 13 + u,
        t if t.starts_with("preferences.bt-") || t == "preferences.auto-sync-tracker" => 3,
        "preferences.http-reliability"
        | "preferences.connect-timeout"
        | "preferences.nzb-body-timeout"
        | "preferences.lowest-speed-limit"
        | "preferences.lowest-speed-limit-timeout"
        | "preferences.uri-selector"
        | "preferences.send-auth-to-all-mirrors" => 4,
        "preferences.storage" | "preferences.file-allocation" => 5,
        t if t.starts_with("preferences.ed2k-") => 6,
        "preferences.ftp-sftp-settings" => 7,
        "preferences.saved-credentials" => 8,
        "preferences.auto-update" | "preferences.auto-check-update" => 9,
        "preferences.m3u8-output-format" => 9 + u,
        "preferences.media-settings" | "preferences.media-format" => 10 + u,
        t if t.starts_with("preferences.rpc") => 11 + u,
        t if t.starts_with("preferences.pbh") => 12 + u,
        "preferences.download-protocol" => 14 + u,
        "preferences.user-agent" => 14 + p,
        "preferences.cookies" => 15 + p,
        t if t.starts_with("preferences.saved-cookies") => 16 + p,
        "preferences.netrc" => 17 + p,
        t if t.starts_with("preferences.slsk") => 18 + p,
        _ => 19 + p,
    }
}

impl PreferencesView {
    pub(super) fn render_search_results(
        &self,
        query: &str,
        t: &I18n,
        palette: RisukoPalette,
        rtl: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let hits: Vec<PreferenceSearchEntry> = self.core.search_preferences(query, true);
        let count_str = hits.len().to_string();
        let header = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .items_center()
            .justify_between()
            .pb(gap::PEER)
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .text_size(sp(11.5))
                    .font_semibold()
                    .text_color(palette.text_2)
                    .child(t.t("preferences.search-all-tabs")),
            )
            .child(
                div()
                    .text_size(sp(11.))
                    .text_color(palette.text_3)
                    .child(t.t_args("preferences.search-results", &[("count", &count_str)])),
            );
        if hits.is_empty() {
            return card_box(palette)
                .p(inset::CARD)
                .gap(gap::GROUP)
                .child(header)
                .child(
                    v_flex()
                        .w_full()
                        .py(inset::EMPTY)
                        .items_center()
                        .gap(gap::PEER)
                        .child(
                            Icon::new(IconName::SearchX)
                                .size(px(28.))
                                .text_color(palette.text_3),
                        )
                        .child(
                            div()
                                .text_size(sp(13.))
                                .text_color(palette.text_3)
                                .child(t.t("preferences.search-no-results")),
                        ),
                );
        }
        let arrow = if rtl {
            IconName::ArrowLeft
        } else {
            IconName::ArrowRight
        };
        let mut list = v_flex().w_full().gap(gap::BOUND);
        for (idx, hit) in hits.into_iter().enumerate() {
            let tab = hit.tab;
            let target = hit.target.clone();
            let badge = tab_label(tab, t);
            list = list.child(
                h_flex()
                    .flex_row_dir(cx)
                    .id(SharedString::from(format!("pref-hit-{idx}")))
                    .test_support()
                    .w_full()
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(cx.listener(move |v, _, w: &mut Window, cx| {
                        v.jump_to_search_target(tab, target.clone(), w, cx);
                    }))
                    .child(
                        Icon::new(tab_icon(tab))
                            .size(px(14.))
                            .text_color(palette.text_2),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(sp(12.5))
                            .text_color(palette.text_1)
                            .child(hit.label),
                    )
                    .child(pill_badge(badge, palette.text_2, palette.surface_2))
                    .child(Icon::new(arrow).size(px(13.)).text_color(palette.text_3)),
            );
        }
        card_box(palette)
            .p(inset::CARD)
            .gap(gap::GROUP)
            .child(header)
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use risuko_core::search_index::PreferenceTab;

    use super::section_index_for_target;

    #[test]
    fn advanced_section_indices_track_conditional_cards_and_ports() {
        assert_eq!(
            section_index_for_target(PreferenceTab::Advanced, "preferences.bt-port", true, true),
            14
        );
        assert_eq!(
            section_index_for_target(PreferenceTab::Advanced, "preferences.ed2k-port", true, true),
            14
        );
        assert_eq!(
            section_index_for_target(
                PreferenceTab::Advanced,
                "preferences.bt-tracker",
                true,
                true
            ),
            3
        );
        assert_eq!(
            section_index_for_target(
                PreferenceTab::Advanced,
                "preferences.saved-cookies",
                true,
                true
            ),
            18
        );
        assert_eq!(
            section_index_for_target(PreferenceTab::Advanced, "preferences.netrc", true, true),
            19
        );
        assert_eq!(
            section_index_for_target(PreferenceTab::Advanced, "preferences.developer", true, true),
            21
        );
        assert_eq!(
            section_index_for_target(
                PreferenceTab::Advanced,
                "preferences.developer",
                false,
                false
            ),
            19
        );
        assert_eq!(
            section_index_for_target(
                PreferenceTab::Advanced,
                "preferences.proxy-p2p-udp-tips",
                true,
                true
            ),
            1
        );
    }
}
