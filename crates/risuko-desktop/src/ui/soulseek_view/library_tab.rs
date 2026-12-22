use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::Enter as InputEnter;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::{
    div, px, relative, uniform_list, AnyElement, Context, Div, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, SharedString, StatefulInteractiveElement as _,
    Styled as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_engine::engine::slsk::BrowseStage;

use crate::ui::control_input;
use crate::ui::soulseek_model::{base_name, format_duration, quality_label};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};
use crate::ui::widgets::{card_box, BtnSize, UiBtn};

use super::parts::{cell, checkbox, hint, row_shell, slice_rows, with_context_menu};
use super::{LibraryState, SoulseekView, Target};

#[derive(Debug, Clone, Copy)]
enum Panes {
    Beside,
    Stacked,
}

const TREE_WIDTH: f32 = 340.0;
const STACK_BELOW: f32 = 900.0;
const INDENT: f32 = 14.0;

impl SoulseekView {
    pub(super) fn refresh_tree(&mut self, cx: &mut Context<Self>) {
        let filter = self.filter.read(cx).value().to_string();
        if self.tree_key.0 == self.library_rev && self.tree_key.1 == filter {
            return;
        }
        self.tree_rows = self
            .library
            .ready()
            .map(|library| library.visible_folders(&filter, &self.library_open))
            .unwrap_or_default();
        self.tree_key = (self.library_rev, filter);
    }

    pub(super) fn render_library_tab(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        width: Pixels,
        cx: &mut Context<Self>,
    ) -> Div {
        self.refresh_tree(cx);
        let panes = if width < px(STACK_BELOW) {
            Panes::Stacked
        } else {
            Panes::Beside
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(gap::GROUP)
            .child(self.render_user_bar(t, palette, cx))
            .child(self.render_library_body(t, palette, panes, cx))
    }

    fn render_user_bar(&self, t: &I18n, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let busy = self.library.loading_user().is_some();
        h_flex()
            .flex_row_dir(cx)
            .w_full()
            .gap(gap::PEER)
            .child(
                div()
                    .w(px(TREE_WIDTH))
                    .min_w_0()
                    .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                        if !ev.secondary && !ev.shift && !this.user.read(cx).is_composing() {
                            cx.stop_propagation();
                            let user = this.user.read(cx).value().to_string();
                            this.browse_user(user, window, cx);
                        }
                    }))
                    .child(control_input(&self.user, palette)),
            )
            .child(
                UiBtn::new("slsk-browse-btn", t.t("app.soulseek-browse"))
                    .primary()
                    .size(BtnSize::Sm)
                    .loading(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        let user = this.user.read(cx).value().to_string();
                        this.browse_user(user, window, cx);
                    }))
                    .render(palette, cx),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(control_input(&self.filter, palette)),
            )
    }

    fn render_library_body(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        panes: Panes,
        cx: &mut Context<Self>,
    ) -> Div {
        let frame = || card_box(palette).p(px(0.)).min_h_0().overflow_hidden();
        let library = match &self.library {
            LibraryState::Ready(library) => library,
            LibraryState::Loading { user, stage, .. } => {
                let text = loading_text(t, user, *stage);
                let button = UiBtn::new("slsk-browse-cancel", t.t("app.cancel"))
                    .size(BtnSize::Sm)
                    .on_click(cx.listener(|this, _, window, cx| this.cancel_browse(window, cx)))
                    .render(palette, cx);
                return frame().flex_1().child(notice(text, None, button, palette));
            }
            LibraryState::Failed { user, reason } => {
                let text = t.t_args("app.soulseek-library-failed", &[("user", user)]);
                let again = user.clone();
                let button = UiBtn::new("slsk-browse-retry", t.t("app.soulseek-retry"))
                    .size(BtnSize::Sm)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.browse_user(again.clone(), window, cx);
                    }))
                    .render(palette, cx);
                return frame()
                    .flex_1()
                    .child(notice(text, Some(reason.clone()), button, palette));
            }
            LibraryState::Empty => {
                return frame()
                    .flex_1()
                    .child(hint(t.t("app.soulseek-library-empty"), palette));
            }
        };
        if library.folders.is_empty() {
            return frame().flex_1().child(hint(
                t.t_args("app.soulseek-library-none", &[("user", &library.user)]),
                palette,
            ));
        }
        let totals = t.t_args(
            "app.soulseek-library-files",
            &[
                ("user", &library.user),
                ("count", &library.files.to_string()),
                ("folders", &library.folders.len().to_string()),
            ],
        );
        let tree = match panes {
            Panes::Stacked => frame().w_full().h(relative(0.4)),
            Panes::Beside => frame().w(px(TREE_WIDTH)),
        }
        .flex_shrink_0()
        .child(
            div().flex_1().min_h_0().w_full().p(inset::CHIP).child(
                uniform_list(
                    "slsk-tree",
                    self.tree_rows.len(),
                    cx.processor(move |this, range: Range<usize>, _, cx| {
                        let palette = RisukoPalette::current(cx);
                        let rows = slice_rows(&this.tree_rows, range);
                        rows.into_iter()
                            .map(|folder| this.tree_row(folder, palette, cx))
                            .collect::<Vec<AnyElement>>()
                    }),
                )
                .size_full(),
            ),
        );
        let files = self.render_library_files(t, palette, cx);
        v_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .gap(gap::PEER)
            .child(
                div()
                    .text_size(sp(11.5))
                    .text_color(palette.text_3)
                    .child(totals),
            )
            .child(
                // Not h_flex: it centres its children, which collapses both lists to no height
                match panes {
                    Panes::Stacked => div().flex().flex_col(),
                    Panes::Beside => div().flex().flex_row_dir(cx),
                }
                .flex_1()
                .min_h_0()
                .w_full()
                .gap(gap::PEER)
                .child(tree)
                .child(files),
            )
    }

    fn tree_row(&self, at: usize, palette: RisukoPalette, cx: &mut Context<Self>) -> AnyElement {
        let Some(library) = self.library.ready() else {
            return div().into_any_element();
        };
        let folder = &library.folders[at];
        let filtered = !self.tree_key.1.trim().is_empty();
        let depth = if filtered { 0 } else { library.depth(at) };
        let has_children = !filtered && library.has_children(at);
        let open = self.library_open.contains(&folder.path);
        let chosen = self.library_folder == Some(at);
        let (path, user) = (folder.path.clone(), library.user.clone());
        let toggle_path = path.clone();
        let label = if filtered {
            crate::ui::soulseek_model::short_folder(&path)
        } else {
            base_name(&path).to_string()
        };
        let chevron = match (has_children, open) {
            (true, true) => Some(IconName::ChevronDown),
            (true, false) => Some(IconName::ChevronRight),
            (false, _) => None,
        };
        let row = row_shell(format!("slsk-t-{at}"), chosen, palette, cx)
            .pl(px(8. + INDENT * depth as f32))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.library_folder = Some(at);
                this.library_selected.clear();
                cx.notify();
            }))
            .child(
                div()
                    .id(SharedString::from(format!("slsk-tc-{at}")))
                    .size(px(16.))
                    .flex_shrink_0()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_library_folder(&toggle_path, cx);
                    }))
                    .children(
                        chevron
                            .map(|icon| Icon::new(icon).size(px(13.)).text_color(palette.text_3)),
                    ),
            )
            .child(
                Icon::new(IconName::Folder)
                    .size(px(14.))
                    .text_color(palette.text_2),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(cell(44., folder.files.len().to_string(), true, palette));
        with_context_menu(row, Target::Folder { user, folder: path }, cx).into_any_element()
    }

    fn library_file_indices(&self) -> Vec<usize> {
        let (Some(library), Some(folder)) = (self.library.ready(), self.library_folder) else {
            return Vec::new();
        };
        library.matching_files(folder, &self.tree_key.1)
    }

    fn render_library_files(
        &mut self,
        t: &I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let frame = card_box(palette)
            .p(px(0.))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .overflow_hidden();
        let (Some(library), Some(folder)) = (self.library.ready(), self.library_folder) else {
            return frame.child(hint(t.t("app.soulseek-library-pick"), palette));
        };
        let path = library.folders[folder].path.clone();
        let user = library.user.clone();
        let subtree = library.subtree(&path).len();
        let indices = self.library_file_indices();
        let count = indices.len();
        let selected = self.library_selected.len();
        let download_path = path.clone();
        let mut actions = h_flex().items_center().gap(gap::PEER).child(
            UiBtn::new(
                "slsk-lib-folder",
                t.t_args(
                    "app.soulseek-download-subtree",
                    &[("count", &subtree.to_string())],
                ),
            )
            .size(BtnSize::Sm)
            .icon(IconName::FolderDown)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.download_folder(user.clone(), download_path.clone(), window, cx);
            }))
            .render(palette, cx),
        );
        if selected > 0 {
            actions = actions.child(
                UiBtn::new(
                    "slsk-lib-selected",
                    t.t_args(
                        "app.soulseek-download-selected",
                        &[("count", &selected.to_string())],
                    ),
                )
                .primary()
                .size(BtnSize::Sm)
                .icon(IconName::Download)
                .on_click(cx.listener(|this, _, window, cx| this.download_selected(window, cx)))
                .render(palette, cx),
            );
        } else if count > 0 {
            actions = actions.child(
                UiBtn::new("slsk-lib-all", t.t("app.soulseek-select-all"))
                    .size(BtnSize::Sm)
                    .ghost()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.library_selected =
                            indices_to_keys(this.library_folder, &this.library_file_indices());
                        cx.notify();
                    }))
                    .render(palette, cx),
            );
        }
        let header = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::PEER)
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(palette.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(sp(12.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child(path),
            )
            .child(actions);
        let list = if count == 0 {
            hint(t.t("app.soulseek-library-no-files"), palette).into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .p(inset::CHIP)
                .child(
                    uniform_list(
                        "slsk-lib-files",
                        count,
                        cx.processor(move |this, range: Range<usize>, _, cx| {
                            let palette = RisukoPalette::current(cx);
                            let all = this.library_file_indices();
                            let rows = slice_rows(&all, range);
                            rows.into_iter()
                                .map(|file| this.library_file_row(file, palette, cx))
                                .collect::<Vec<AnyElement>>()
                        }),
                    )
                    .size_full(),
                )
                .into_any_element()
        };
        frame.child(v_flex().size_full().child(header).child(list))
    }

    fn library_file_row(
        &self,
        file: usize,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (Some(library), Some(folder)) = (self.library.ready(), self.library_folder) else {
            return div().into_any_element();
        };
        let item = &library.folders[folder].files[file];
        let key = (folder, file);
        let picked = self.library_selected.contains(&key);
        let (user, path, size) = (library.user.clone(), item.path.clone(), item.size);
        let target = Target::File {
            user: user.clone(),
            path: path.clone(),
            size,
        };
        let duration = item.duration.map(format_duration).unwrap_or_default();
        let row = row_shell(format!("slsk-lf-{file}"), picked, palette, cx)
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    if event.click_count() >= 2 {
                        this.download_files(
                            user.clone(),
                            vec![(path.clone(), size)],
                            None,
                            window,
                            cx,
                        );
                    } else {
                        this.toggle_library_file(key, cx);
                    }
                }),
            )
            .child(checkbox(picked, palette))
            .child(div().flex_1().min_w_0().truncate().child(item.name.clone()))
            .child(cell(130., quality_label(item), true, palette))
            .child(cell(56., duration, true, palette))
            .child(cell(84., bytes_to_size(item.size), true, palette));
        with_context_menu(row, target, cx).into_any_element()
    }
}

fn indices_to_keys(
    folder: Option<usize>,
    indices: &[usize],
) -> std::collections::HashSet<(usize, usize)> {
    folder
        .map(|folder| indices.iter().map(|file| (folder, *file)).collect())
        .unwrap_or_default()
}

fn loading_text(t: &I18n, user: &str, stage: Option<BrowseStage>) -> String {
    let user = ("user", user);
    match stage {
        None | Some(BrowseStage::Connecting) => {
            t.t_args("app.soulseek-library-connecting", &[user])
        }
        Some(BrowseStage::Waiting) => t.t_args("app.soulseek-library-waiting", &[user]),
        Some(BrowseStage::Receiving { received, total }) => t.t_args(
            "app.soulseek-library-receiving",
            &[
                user,
                ("received", &bytes_to_size(received)),
                ("total", &bytes_to_size(total)),
            ],
        ),
        Some(BrowseStage::Reading) => t.t_args("app.soulseek-library-reading", &[user]),
    }
}

fn notice(
    title: String,
    detail: Option<String>,
    action: impl IntoElement,
    palette: RisukoPalette,
) -> Div {
    v_flex()
        .w_full()
        .items_center()
        .gap(gap::PEER)
        .p(inset::EMPTY)
        .text_size(sp(12.))
        .text_color(palette.text_2)
        .child(title)
        .children(detail.map(|detail| div().text_color(palette.text_3).child(detail)))
        .child(action)
}
