use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, uniform_list, AnyElement, ClickEvent, Context, Div, InteractiveElement as _, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement as _, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window,
};
use risuko_core::i18n::ltr_value;

use super::super::acts::Target;
use super::super::model::short_folder;
use super::super::row::{
    entry, numbered, on_hover, one_line, spaced, texts, tick, Chosen, Look, ROW_HEIGHT,
};
use super::super::SoulseekPage;
use super::{Open, Shared};
use crate::ui::kit::{empty, Btn, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{list_ring, Palette};

impl SoulseekPage {
    pub(super) fn file_pane(&self, open: &Open, cx: &mut Context<Self>) -> Div {
        let pane = v_flex().flex_1().min_w_0().min_h_0().gap(gap::GROUP);
        let Some(folder) = open.folder else {
            let text = tr("app.soulseek-library-pick", cx);
            return pane.child(empty(IconName::Folder, text, None, cx));
        };
        let header = self.folder_header(open, folder, cx);
        if open.files.is_empty() {
            let text = tr("app.soulseek-library-no-files", cx);
            return pane
                .child(header)
                .child(empty(IconName::SearchX, text, None, cx));
        }
        let list = uniform_list(
            "slsk-lib-files",
            open.files.len(),
            cx.processor(|page, range: Range<usize>, _, cx| {
                range.filter_map(|at| page.library_row(at, cx)).collect()
            }),
        )
        .track_scroll(&self.browse.file_cursor.scroll)
        .size_full();
        let p = Palette::current(cx);
        let has_cursor = self.browse.file_cursor.at.is_some();
        let list = div()
            .id("slsk-lib-area")
            .track_focus(&self.browse.file_cursor.focus)
            .focus_visible(move |style| list_ring(style, has_cursor, &p))
            .flex_1()
            .min_h_0()
            .on_key_down(cx.listener(Self::files_key))
            .child(list);
        pane.child(header).child(list)
    }

    pub(super) fn folder_header(&self, open: &Open, folder: usize, cx: &mut Context<Self>) -> Div {
        let t = i18n(cx);
        let p = Palette::current(cx);
        let path = open.library.folders[folder].path.clone();
        let user = open.library.user.clone();
        let below = open.below.to_string();
        let label = t.t_args("app.soulseek-download-subtree", &[("count", &below)]);
        let name = ltr_value(t.locale(), &short_folder(&path));
        let whole = Btn::new("slsk-lib-folder", label)
            .small()
            .with_icon(IconName::FolderDown)
            .on_click(cx.listener(move |page, _, window, cx| {
                page.download_folder(user.clone(), path.clone(), window, cx);
            }));
        let mut row = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::PEER)
            .items_center()
            .child(whole);
        let chosen = open.chosen.len();
        if chosen > 0 {
            let count = chosen.to_string();
            let label = t.t_args("app.soulseek-download-selected", &[("count", &count)]);
            let clear = t.t("app.soulseek-clear-selection");
            row = row
                .child(
                    Btn::new("slsk-lib-clear", clear)
                        .quiet()
                        .small()
                        .on_click(cx.listener(|page, _, _, cx| {
                            if let Some(open) = page.browse.open_library() {
                                open.chosen.clear();
                            }
                            cx.notify();
                        })),
                )
                .child(
                    Btn::new("slsk-lib-selected", label)
                        .primary()
                        .small()
                        .on_click(
                            cx.listener(|page, _, window, cx| page.download_chosen(window, cx)),
                        ),
                );
        } else if !open.files.is_empty() {
            let all = t.t("app.soulseek-select-all");
            row = row.child(
                Btn::new("slsk-lib-all", all)
                    .quiet()
                    .small()
                    .on_click(cx.listener(|page, _, _, cx| {
                        if let Some(open) = page.browse.open_library() {
                            open.choose_all();
                        }
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .px(inset::CONTROL)
            .gap(gap::PEER)
            .child(
                div()
                    .w_full()
                    .truncate()
                    .heading(&p)
                    .text_start(cx)
                    .child(one_line(name)),
            )
            .child(row)
    }

    pub(super) fn library_row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.browse.open()?;
        let &id = open.files.get(at)?;
        let file = &open.library.files[id];
        let t = i18n(cx);
        let name = file.name().to_string();
        let is_chosen = open.chosen.contains(&id);
        let look = Look {
            is_chosen,
            is_at: self.browse.file_cursor.at == Some(at),
            depth: 0,
        };
        let state = if is_chosen {
            Chosen::All
        } else {
            Chosen::Nothing
        };
        let (user, path, size) = (open.library.user.clone(), file.path.clone(), file.size);
        let label = t.t("app.soulseek-download");
        let from = (user.clone(), path.clone());
        let download = Btn::icon(numbered("slsk-lfd", id), IconName::Download, label).on_click(
            cx.listener(move |page, _, window, cx| {
                page.download_file(from.0.clone(), from.1.clone(), size, window, cx);
            }),
        );
        let row: Stateful<Div> = entry(numbered("slsk-lf", id), name.clone(), look, cx)
            .cursor_pointer()
            .child(tick(numbered("slsk-lfc", id), state, name.clone()))
            .child(texts(name, file.facts(&t), cx))
            .child(on_hover(cx).child(download))
            .on_click(cx.listener(move |page, event: &ClickEvent, window, cx| {
                page.clicked_file(at, event.click_count(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |page, event: &MouseDownEvent, window, cx| {
                    page.browse.file_cursor.press(at, window, cx);
                    let target = Target::File {
                        user: user.clone(),
                        path: path.clone(),
                        size,
                    };
                    page.show_menu(target, event.position, window, cx);
                }),
            );
        Some(spaced(row, ROW_HEIGHT))
    }

    pub(super) fn toggle_file(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(open) = self.browse.open_library() else {
            return;
        };
        if let Some(&id) = open.files.get(at) {
            if !open.chosen.remove(&id) {
                open.chosen.insert(id);
            }
        }
        cx.notify();
    }

    pub(super) fn file_at(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.browse.open() else {
            return;
        };
        let Some(&id) = open.files.get(at) else {
            return;
        };
        let file = &open.library.files[id];
        let (path, size) = (file.path.clone(), file.size);
        let user = open.library.user.clone();
        self.download_file(user, path, size, window, cx);
    }

    pub(super) fn clicked_file(
        &mut self,
        at: usize,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.browse.file_cursor.press(at, window, cx);
        // Also the second click of a double click, so that one leaves the choice as it was
        self.toggle_file(at, cx);
        if clicks == 2 {
            self.file_at(at, window, cx);
        }
    }

    pub(super) fn files_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let Shared::Ready(open) = &mut self.browse.shared else {
            return;
        };
        if event.keystroke.modifiers.modified() {
            return;
        }
        let cursor = &mut self.browse.file_cursor;
        if cursor.step(key, open.files.len()) {
            cx.notify();
        } else if key == "escape" && !open.chosen.is_empty() {
            open.chosen.clear();
            cx.notify();
        } else {
            let Some(at) = cursor.at else {
                return;
            };
            match key {
                "space" => self.toggle_file(at, cx),
                "enter" => self.file_at(at, window, cx),
                _ => return,
            }
        }
        cx.stop_propagation();
    }
}
