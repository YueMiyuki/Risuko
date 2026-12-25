use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::Enter as InputEnter;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::{
    div, px, uniform_list, AnyElement, Context, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::utils::format::bytes_to_size;

use crate::ui::control_input;
use crate::ui::motion::directional_icon;
use crate::ui::soulseek_model::{
    format_duration, quality_label, short_folder, Flat, Format, SortKey,
};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, chip_btn, BtnSize, IconBtn, UiBtn};

use super::parts::{cell, checkbox, hint, row_shell, slice_rows, with_context_menu};
use super::{Phase, SoulseekView, Target};

pub(super) fn sort_label_key(sort: SortKey) -> &'static str {
    match sort {
        SortKey::Speed => "app.soulseek-sort-speed",
        SortKey::Queue => "app.soulseek-sort-queue",
        SortKey::Files => "app.soulseek-sort-files",
        SortKey::Name => "app.soulseek-sort-name",
    }
}

fn speed_text(locale: &str, speed: u32) -> String {
    ltr_value(locale, &format!("{}/s", bytes_to_size(u64::from(speed))))
}

impl SoulseekView {
    pub(super) fn render_search_tab(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(gap::GROUP)
            .child(self.render_search_bar(t, palette, cx))
            .child(self.render_filter_bar(t, palette, cx))
            .child(self.render_summary_bar(t, palette, cx))
            .child(self.render_results(t, palette, cx))
    }

    fn render_search_bar(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let running = matches!(self.phase, Phase::Starting | Phase::Running);
        let button = if running {
            UiBtn::new("slsk-stop-btn", t.t("app.soulseek-stop"))
                .size(BtnSize::Sm)
                .on_click(cx.listener(|this, _, window, cx| this.stop_search(window, cx)))
                .render(palette, cx)
        } else {
            UiBtn::new("slsk-search-btn", t.t("app.soulseek-search"))
                .primary()
                .size(BtnSize::Sm)
                .icon(IconName::Search)
                .on_click(cx.listener(|this, _, window, cx| this.start_search(window, cx)))
                .render(palette, cx)
        };
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .gap(gap::PEER)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                        if !ev.secondary && !ev.shift && !this.query.read(cx).is_composing() {
                            cx.stop_propagation();
                            this.start_search(window, cx);
                        }
                    }))
                    .child(control_input(&self.query, palette, cx)),
            )
            .child(button)
    }

    fn render_filter_bar(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let mut bar = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .flex_wrap()
            .items_center()
            .gap(gap::BOUND);
        for format in Format::ALL {
            bar = bar.child(chip_btn(
                SharedString::from(format!("slsk-fmt-{}", format.id())),
                format.label(t),
                self.filters.has_format(format),
                false,
                palette,
                cx.listener(move |this, _, _, cx| {
                    this.filters.toggle_format(format);
                    this.rebuild();
                    cx.notify();
                }),
            ));
        }
        let bitrate = if self.filters.min_bitrate == 0 {
            t.t("app.soulseek-bitrate-any")
        } else {
            t.t_args(
                "app.soulseek-bitrate-min",
                &[("kbps", &self.filters.min_bitrate.to_string())],
            )
        };
        bar = bar
            .child(chip_btn(
                "slsk-bitrate",
                bitrate,
                self.filters.min_bitrate > 0,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.filters.cycle_bitrate();
                    this.rebuild();
                    cx.notify();
                }),
            ))
            .child(chip_btn(
                "slsk-free-slot",
                t.t("app.soulseek-free-slots-only"),
                self.filters.free_slot_only,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.filters.free_slot_only = !this.filters.free_slot_only;
                    this.rebuild();
                    cx.notify();
                }),
            ));
        if self.filters.is_active() {
            bar = bar.child(
                IconBtn::new("slsk-filter-reset", IconName::X)
                    .tooltip(t.t("app.soulseek-filter-reset"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.filters = Default::default();
                        this.rebuild();
                        cx.notify();
                    }))
                    .render(palette),
            );
        }
        bar.child(div().flex_1())
            .child(self.render_sort_controls(t, palette, cx))
    }

    fn render_sort_controls(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (direction, dir_tip) = if self.ascending {
            (IconName::ArrowUpNarrowWide, t.t("task.sort-ascending"))
        } else {
            (IconName::ArrowDownNarrowWide, t.t("task.sort-descending"))
        };
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .child(chip_btn(
                "slsk-sort",
                t.t_args(
                    "app.soulseek-sort-by",
                    &[("key", &t.t(sort_label_key(self.sort)))],
                ),
                false,
                false,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.sort = this.sort.next();
                    this.ascending = this.sort.default_ascending();
                    this.rebuild();
                    cx.notify();
                }),
            ))
            .child(
                IconBtn::new("slsk-sort-dir", direction)
                    .tooltip(dir_tip)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ascending = !this.ascending;
                        this.rebuild();
                        cx.notify();
                    }))
                    .render(palette),
            )
            .child(
                IconBtn::new("slsk-expand", IconName::FolderOpen)
                    .tooltip(t.t("app.soulseek-expand-all"))
                    .on_click(cx.listener(|this, _, _, cx| this.expand_all(true, cx)))
                    .render(palette),
            )
            .child(
                IconBtn::new("slsk-collapse", IconName::Folder)
                    .tooltip(t.t("app.soulseek-collapse-all"))
                    .on_click(cx.listener(|this, _, _, cx| this.expand_all(false, cx)))
                    .render(palette),
            )
    }

    fn search_status_text(&self, t: &I18n) -> String {
        let args = [
            ("files", self.totals.files.to_string()),
            ("users", self.totals.users.to_string()),
        ];
        let args: Vec<(&str, &str)> = args.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match self.phase {
            Phase::Idle => String::new(),
            Phase::Starting | Phase::Running => t.t_args("app.soulseek-search-running", &args),
            Phase::Finished => t.t_args("app.soulseek-search-finished", &args),
            Phase::Stopped => t.t_args("app.soulseek-search-stopped", &args),
        }
    }

    fn render_summary_bar(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let selected = self.selected.len();
        let mut right = h_flex().flex_row_dir(cx).items_center().gap(gap::PEER);
        if selected > 0 {
            right = right
                .child(
                    div().text_size(sp(11.5)).text_color(palette.text_2).child(
                        t.t_args("app.soulseek-selected", &[("count", &selected.to_string())]),
                    ),
                )
                .child(
                    UiBtn::new("slsk-download-selected", t.t("app.soulseek-download"))
                        .primary()
                        .size(BtnSize::Sm)
                        .icon(IconName::Download)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.download_selected(window, cx)),
                        )
                        .render(palette, cx),
                )
                .child(
                    UiBtn::new("slsk-clear-selection", t.t("app.soulseek-clear-selection"))
                        .size(BtnSize::Sm)
                        .on_click(cx.listener(|this, _, _, cx| this.clear_selection(cx)))
                        .render(palette, cx),
                );
        } else if !self.flat.is_empty() {
            right = right.child(
                UiBtn::new("slsk-select-all", t.t("app.soulseek-select-all"))
                    .size(BtnSize::Sm)
                    .ghost()
                    .on_click(cx.listener(|this, _, _, cx| this.select_all_visible(cx)))
                    .render(palette, cx),
            );
        }
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .min_h(px(28.))
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(self.search_status_text(t)),
            )
            .child(right)
    }

    fn render_results(&mut self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let frame = card_box(palette)
            .p_0()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden();
        if self.flat.is_empty() {
            let key = match (self.phase, self.results.files) {
                (Phase::Starting | Phase::Running, _) => "app.soulseek-busy",
                (Phase::Idle, _) => "app.soulseek-no-results",
                (Phase::Finished | Phase::Stopped, 0) => "app.soulseek-no-results",
                (Phase::Finished | Phase::Stopped, _) => "app.soulseek-filtered-out",
            };
            return frame.child(hint(t.t(key), palette));
        }
        frame.child(
            div().size_full().p(inset::CHIP).child(
                uniform_list(
                    "slsk-results",
                    self.flat.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let palette = RisukoPalette::current(cx);
                        let t = this.core.i18n();
                        let rows = slice_rows(&this.flat, range);
                        rows.into_iter()
                            .map(|row| this.result_row(row, &t, palette, cx))
                            .collect::<Vec<AnyElement>>()
                    }),
                )
                .size_full(),
            ),
        )
    }

    fn result_row(
        &self,
        flat: Flat,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match flat {
            Flat::User(user) => self.user_row(user, t, palette, cx),
            Flat::Folder(user, folder) => self.folder_row(user, folder, t, palette, cx),
            Flat::File(user, folder, file) => self.file_row(user, folder, file, t, palette, cx),
        }
    }

    fn user_row(
        &self,
        at: usize,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group = &self.results.users[at];
        let open = self.open_users.contains(&at);
        let filtered_count = self.user_counts.get(at).copied().unwrap_or(group.files);
        let selected_count = self.selected.iter().filter(|(u, _, _)| *u == at).count();
        let all = filtered_count > 0 && selected_count >= filtered_count;
        let name = group.user.clone();
        let chevron = if open {
            IconName::ChevronDown
        } else {
            directional_icon(IconName::ChevronRight, t.is_rtl())
        };
        let availability = if group.slot_free {
            t.t("app.soulseek-free-slot")
        } else {
            t.t_args(
                "app.soulseek-user-queue",
                &[("count", &group.queue.to_string())],
            )
        };
        let browse_user = name.clone();
        let row = row_shell(format!("slsk-u-{at}"), false, palette, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_user(at, cx)))
            .child(Icon::new(chevron).size(px(13.)).text_color(palette.text_3))
            .child(
                div()
                    .id(SharedString::from(format!("slsk-uc-{at}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        let keys = this.user_keys(at);
                        this.set_keys(keys, !all, cx);
                    }))
                    .child(checkbox(all, palette)),
            )
            .child(
                Icon::new(IconName::CircleUser)
                    .size(px(14.))
                    .text_color(palette.text_2),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_semibold()
                    .child(name.clone()),
            )
            .child(cell(
                120.,
                speed_text(t.locale(), group.speed),
                true,
                palette,
                cx,
            ))
            .child(
                cell(90., availability, true, palette, cx).text_color(if group.slot_free {
                    palette.success
                } else {
                    palette.text_2
                }),
            )
            .child(cell(
                84.,
                t.t_args(
                    "app.soulseek-user-files",
                    &[("count", &filtered_count.to_string())],
                ),
                true,
                palette,
                cx,
            ))
            .child(
                IconBtn::new(
                    SharedString::from(format!("slsk-ub-{at}")),
                    IconName::FolderOpen,
                )
                .tooltip(t.t("app.soulseek-menu-browse"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.browse_user(browse_user.clone(), window, cx);
                }))
                .render(palette),
            );
        with_context_menu(row, Target::User(name), cx).into_any_element()
    }

    fn folder_row(
        &self,
        user: usize,
        folder: usize,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = &self.results.users[user];
        let group = &owner.folders[folder];
        let open = self.open_folders.contains(&(user, folder));
        let keys = self.folder_keys(user, folder);
        let count = keys.len();
        let all = !keys.is_empty() && keys.iter().all(|key| self.selected.contains(key));
        let total: u64 = keys
            .iter()
            .map(|(u, f, i)| self.results.users[*u].folders[*f].files[*i].size)
            .sum();
        let (name, path) = (owner.user.clone(), group.path.clone());
        let chevron = if open {
            IconName::ChevronDown
        } else {
            directional_icon(IconName::ChevronRight, t.is_rtl())
        };
        let download_user = name.clone();
        let download_path = path.clone();
        let row = row_shell(format!("slsk-f-{user}-{folder}"), false, palette, cx)
            .ps(inset::CONTROL + gap::SECTION, cx)
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(user, folder, cx)))
            .child(Icon::new(chevron).size(px(13.)).text_color(palette.text_3))
            .child(
                div()
                    .id(SharedString::from(format!("slsk-fc-{user}-{folder}")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.set_keys(keys.clone(), !all, cx);
                    }))
                    .child(checkbox(all, palette)),
            )
            .child(
                Icon::new(IconName::Folder)
                    .size(px(14.))
                    .text_color(palette.text_2),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(palette.text_1)
                    .child(short_folder(&path)),
            )
            .child(cell(
                84.,
                t.t_args("app.soulseek-user-files", &[("count", &count.to_string())]),
                true,
                palette,
                cx,
            ))
            .child(cell(
                84.,
                ltr_value(t.locale(), &bytes_to_size(total)),
                true,
                palette,
                cx,
            ))
            .child(
                IconBtn::new(
                    SharedString::from(format!("slsk-fd-{user}-{folder}")),
                    IconName::FolderDown,
                )
                .tooltip(t.t("app.soulseek-download-folder"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.download_folder(download_user.clone(), download_path.clone(), window, cx);
                }))
                .render(palette),
            );
        with_context_menu(
            row,
            Target::Folder {
                user: name,
                folder: path,
            },
            cx,
        )
        .into_any_element()
    }

    fn file_row(
        &self,
        user: usize,
        folder: usize,
        file: usize,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = &self.results.users[user];
        let item = &owner.folders[folder].files[file];
        let key = (user, folder, file);
        let picked = self.selected.contains(&key);
        let target = Target::File {
            user: owner.user.clone(),
            path: item.path.clone(),
            size: item.size,
        };
        let (name, path, size) = (owner.user.clone(), item.path.clone(), item.size);
        let duration = item
            .duration
            .map(|d| ltr_value(t.locale(), &format_duration(d)))
            .unwrap_or_default();
        let quality = quality_label(item);
        let quality_text = if quality.is_empty() {
            quality
        } else {
            ltr_value(t.locale(), &quality)
        };
        let row = row_shell(
            format!("slsk-r-{user}-{folder}-{file}"),
            picked,
            palette,
            cx,
        )
        .ps(inset::CONTROL + gap::SECTION + gap::SECTION, cx)
        .on_click(
            cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                if event.click_count() >= 2 {
                    this.download_files(name.clone(), vec![(path.clone(), size)], None, window, cx);
                } else {
                    this.toggle_file(key, cx);
                }
            }),
        )
        .child(checkbox(picked, palette))
        .child(div().flex_1().min_w_0().truncate().child(item.name.clone()))
        .child(cell(130., quality_text, true, palette, cx))
        .child(cell(56., duration, true, palette, cx))
        .child(cell(
            84.,
            ltr_value(t.locale(), &bytes_to_size(item.size)),
            true,
            palette,
            cx,
        ));
        with_context_menu(row, target, cx).into_any_element()
    }
}
