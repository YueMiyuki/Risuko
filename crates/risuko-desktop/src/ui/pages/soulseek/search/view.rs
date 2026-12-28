use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, uniform_list, AnyElement, ClickEvent, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;

use super::super::acts::Act;
use super::super::model::Format;
use super::super::results::{Filters, SortKey};
use super::super::SoulseekPage;
use super::{direction_button, Phase};
use crate::ui::kit::{empty, menu_button, Btn, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, page_inset};
use crate::ui::theme::{list_ring, Palette};

impl SoulseekPage {
    pub(in super::super) fn search_tools(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if self.search.results.files.is_empty() {
            return Vec::new();
        }
        let t = i18n(cx);
        let sort = self.search.sort;
        let key = t.t(sort.label());
        let label = t.t_args("app.soulseek-sort-by", &[("key", &key)]);
        let focus = self.focus.clone();
        let by = menu_button(
            Btn::new("slsk-sort", label).quiet().small(),
            move |window, cx| {
                focus.focus(window, cx);
                let t = i18n(cx);
                SortKey::ALL.iter().fold(NativeMenu::new(), |menu, &key| {
                    menu.menu_with_check(
                        t.t(key.label()),
                        key == sort,
                        Box::new(Act::SortResults(key)),
                    )
                })
            },
        );
        let direction = direction_button("slsk-sort-dir", self.search.is_ascending, cx).on_click(
            cx.listener(|page, _, _, cx| {
                page.search.is_ascending = !page.search.is_ascending;
                page.search.list_again();
                cx.notify();
            }),
        );
        let open_all = |id, icon, key: &str, is_open| {
            Btn::icon(id, icon, t.t(key)).small().on_click(cx.listener(
                move |page: &mut Self, _: &ClickEvent, _, cx| {
                    page.search.results.open_all(is_open);
                    page.search.list_again();
                    cx.notify();
                },
            ))
        };
        let open = open_all(
            "slsk-expand",
            IconName::ChevronsUpDown,
            "app.soulseek-expand-all",
            true,
        );
        let close = open_all(
            "slsk-collapse",
            IconName::ChevronsDownUp,
            "app.soulseek-collapse-all",
            false,
        )
        .last();
        vec![
            by.into_any_element(),
            direction.into_any_element(),
            open.into_any_element(),
            close.into_any_element(),
        ]
    }

    pub(super) fn filter_bar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = i18n(cx);
        let filters = self.search.filters.clone();
        let chip = |id: SharedString, label: String, is_on: bool| {
            let chip = Btn::new(id, label).small();
            if is_on {
                chip.primary()
            } else {
                chip.quiet()
            }
        };
        let formats = Format::ALL.map(|format| {
            let label = match format {
                Format::Other => t.t("app.soulseek-format-other"),
                Format::Mp3 | Format::Flac | Format::Ogg | Format::Aac | Format::Wav => {
                    format.name().to_string()
                }
            };
            let id = format!("slsk-fmt-{}", format.name()).into();
            chip(id, label, filters.has(format)).on_click(cx.listener(move |page, _, _, cx| {
                page.filter(|filters| filters.toggle(format), cx);
            }))
        });
        let rate = filters.min_bitrate;
        let bitrate = if rate == 0 {
            t.t("app.soulseek-bitrate-any")
        } else {
            let text = t.t_args("app.soulseek-bitrate-min", &[("kbps", &rate.to_string())]);
            ltr_value(t.locale(), &text)
        };
        let bitrate = chip("slsk-bitrate".into(), bitrate, rate > 0)
            .on_click(cx.listener(|page, _, _, cx| page.filter(Filters::next_bitrate, cx)));
        let free = t.t("app.soulseek-free-slots-only");
        let free = chip("slsk-free-slot".into(), free, filters.free_slot_only).on_click(
            cx.listener(|page, _, _, cx| {
                page.filter(|f| f.free_slot_only = !f.free_slot_only, cx);
            }),
        );
        let reset = filters.is_active().then(|| {
            let label = t.t("app.soulseek-filter-reset");
            Btn::icon("slsk-filter-reset", IconName::X, label)
                .small()
                .on_click(cx.listener(|page, _, _, cx| {
                    page.filter(|filters| *filters = Filters::default(), cx);
                }))
        });
        h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::BOUND)
            .px(page_inset(window) - inset::WELL)
            .children(formats)
            .child(bitrate)
            .child(free)
            .children(reset)
    }

    pub(super) fn summary(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = i18n(cx);
        let p = Palette::current(cx);
        let search = &self.search;
        let files = search.listing.shown.len().to_string();
        let users = search.listing.users.len().to_string();
        let counts = [("files", files.as_str()), ("users", users.as_str())];
        let key = match search.phase {
            Phase::Idle => None,
            Phase::Starting | Phase::Running { .. } => Some("app.soulseek-search-running"),
            Phase::Finished { .. } => Some("app.soulseek-search-finished"),
            Phase::Stopped { .. } => Some("app.soulseek-search-stopped"),
        };
        let mut text = key.map(|key| t.t_args(key, &counts)).unwrap_or_default();
        let count = search.chosen.len();
        let chosen = t.t_args("app.soulseek-selected", &[("count", &count.to_string())]);
        // Both do not fit in a narrow window, the choice is what is being worked on
        let is_narrow = window.viewport_size().width < px(600.);
        let is_replaced = count > 0 && is_narrow;
        if is_replaced {
            text.clone_from(&chosen);
        }
        let row = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .min_h(px(24.))
            .px(page_inset(window))
            .gap(gap::PEER)
            .items_center()
            .child(div().flex_1().min_w_0().truncate().note(&p).child(text));
        if count == 0 {
            let all = (!search.listing.shown.is_empty()).then(|| {
                Btn::new("slsk-select-all", t.t("app.soulseek-select-all"))
                    .quiet()
                    .small()
                    .last()
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.search.choose_all();
                        cx.notify();
                    }))
            });
            return row.children(all);
        }
        let chosen = (!is_replaced).then(|| div().note(&p).text_color(p.text_2).child(chosen));
        row.children(chosen)
            .child(
                Btn::new("slsk-clear-selection", t.t("app.soulseek-clear-selection"))
                    .quiet()
                    .small()
                    .on_click(cx.listener(|page, _, _, cx| {
                        page.search.chosen.clear();
                        cx.notify();
                    })),
            )
            .child(
                Btn::new("slsk-download-selected", t.t("app.soulseek-download"))
                    .primary()
                    .small()
                    .with_icon(IconName::Download)
                    .on_click(cx.listener(|page, _, window, cx| page.download_chosen(window, cx))),
            )
    }

    pub(in super::super) fn search_tab(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let search = &self.search;
        let summary = (!matches!(search.phase, Phase::Idle)).then(|| self.summary(window, cx));
        let body = if search.listing.rows.is_empty() {
            let (icon, key) = match (&search.phase, search.results.files.is_empty()) {
                (Phase::Starting | Phase::Running { .. }, true) => {
                    (IconName::Search, "app.soulseek-busy")
                }
                (Phase::Idle, _) => (IconName::Search, "app.soulseek-no-results"),
                (_, true) => (IconName::SearchX, "app.soulseek-no-results"),
                (_, false) => (IconName::SearchX, "app.soulseek-filtered-out"),
            };
            empty(icon, tr(key, cx), None, cx).into_any_element()
        } else {
            let list = uniform_list(
                "slsk-results",
                search.listing.rows.len(),
                cx.processor(|page, range: Range<usize>, _, cx| {
                    range.filter_map(|at| page.result_row(at, cx)).collect()
                }),
            )
            .track_scroll(&search.cursor.scroll)
            .size_full();
            let p = Palette::current(cx);
            let has_cursor = search.cursor.at.is_some();
            div()
                .id("slsk-results-area")
                .track_focus(&search.cursor.focus)
                .focus_visible(move |style| list_ring(style, has_cursor, &p))
                .flex_1()
                .min_h_0()
                .px(page_inset(window) - inset::CONTROL)
                .on_key_down(cx.listener(Self::results_key))
                .child(list)
                .test_support()
                .into_any_element()
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .gap(gap::PEER)
            .children((!search.results.files.is_empty()).then(|| self.filter_bar(window, cx)))
            .children(summary)
            .child(body)
            .into_any_element()
    }
}
