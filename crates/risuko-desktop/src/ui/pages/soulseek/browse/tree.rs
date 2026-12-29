use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::v_flex;
use gpui_kit::{
    div, px, relative, uniform_list, AnyElement, Context, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::utils::format::bytes_to_size;
use risuko_engine::engine::slsk::BrowseStage;

use super::super::acts::Target;
use super::super::model::{base_name, short_folder};
use super::super::row::{
    arrows, chevron, entry, mark, numbered, one_line, spaced, Look, TREE_ROW_HEIGHT,
};
use super::super::SoulseekPage;
use super::{Open, Shared, MAX_INDENT, STACK_BELOW, TREE_WIDTH};
use crate::ui::kit::{empty, Btn, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, page_inset};
use crate::ui::theme::{list_ring, Palette};

impl SoulseekPage {
    pub(in super::super) fn library_tab(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let body = match &self.browse.shared {
            Shared::Ready(open) => return self.library_panes(open, window, cx),
            Shared::Nothing => {
                let text = tr("app.soulseek-library-empty", cx);
                empty(IconName::Users, text, None, cx)
            }
            Shared::Loading { user, stage, .. } => {
                let text = loading_text(&i18n(cx), user, *stage);
                let cancel = Btn::new("slsk-browse-cancel", tr("app.cancel", cx)).on_click(
                    cx.listener(|page, _, _, cx| {
                        page.browse.abandon(cx);
                        cx.notify();
                    }),
                );
                empty(IconName::Users, text, Some(cancel), cx)
            }
            Shared::Failed { user, reason } => {
                let t = i18n(cx);
                let failed = t.t_args("app.soulseek-library-failed", &[("user", user)]);
                let again = user.clone();
                let retry = Btn::new("slsk-browse-retry", t.t("app.soulseek-retry")).on_click(
                    cx.listener(move |page, _, window, cx| page.browse(&again, window, cx)),
                );
                empty(
                    IconName::CircleAlert,
                    format!("{failed}\n{reason}"),
                    Some(retry),
                    cx,
                )
            }
        };
        body.into_any_element()
    }

    pub(super) fn library_panes(
        &self,
        open: &Open,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = i18n(cx);
        let library = &open.library;
        if library.folders.is_empty() {
            let text = t.t_args("app.soulseek-library-none", &[("user", &library.user)]);
            return empty(IconName::Folder, text, None, cx).into_any_element();
        }
        let p = Palette::current(cx);
        let count = library.files.len().to_string();
        let folders = library.folders.len().to_string();
        let totals = t.t_args(
            "app.soulseek-library-files",
            &[
                ("user", &library.user),
                ("count", &count),
                ("folders", &folders),
            ],
        );
        let tree = uniform_list(
            "slsk-tree",
            open.tree.len(),
            cx.processor(|page, range: Range<usize>, _, cx| {
                range.filter_map(|at| page.tree_row(at, cx)).collect()
            }),
        )
        .track_scroll(&self.browse.tree_cursor.scroll)
        .size_full();
        let has_cursor = self.browse.tree_cursor.at.is_some();
        let tree = div()
            .id("slsk-tree-area")
            .track_focus(&self.browse.tree_cursor.focus)
            .focus_visible(move |style| list_ring(style, has_cursor, &p))
            .flex_shrink_0()
            .min_h_0()
            .on_key_down(cx.listener(Self::tree_key))
            .child(tree);
        let tree = tree.border_color(p.border);
        let is_stacked = window.viewport_size().width < px(STACK_BELOW);
        let panes = if is_stacked {
            div()
                .flex()
                .flex_col()
                .child(tree.w_full().h(relative(0.4)).border_b_1())
        } else {
            div().flex().flex_row_dir(cx).child(
                tree.w(px(TREE_WIDTH))
                    .pe(gap::PEER, cx)
                    .border_e(px(1.), cx),
            )
        };
        let panes = panes
            .flex_1()
            .min_h_0()
            .gap(gap::PEER)
            .child(self.file_pane(open, cx));
        v_flex()
            .flex_1()
            .min_h_0()
            .gap(gap::PEER)
            .px(page_inset(window) - inset::CONTROL)
            .child(div().px(inset::CONTROL).truncate().note(&p).child(totals))
            .child(panes)
            .into_any_element()
    }

    pub(super) fn tree_row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.browse.open()?;
        let &(index, count) = open.tree.get(at)?;
        let folder = &open.library.folders[index];
        let t = i18n(cx);
        let is_filtered = !self.browse.filter.read(cx).value().trim().is_empty();
        let (name, depth) = if is_filtered {
            (short_folder(&folder.path), 0)
        } else {
            let name = base_name(&folder.path).to_string();
            (name, folder.depth.min(MAX_INDENT))
        };
        let name = ltr_value(t.locale(), &name);
        let p = Palette::current(cx);
        let look = Look {
            is_chosen: open.folder == Some(index),
            is_at: self.browse.tree_cursor.at == Some(at),
            depth,
        };
        let turn = div()
            .id(numbered("slsk-tc", index))
            .w(px(16.))
            .flex_shrink_0()
            .children((folder.has_children && !is_filtered).then(|| chevron(folder.is_open, cx)))
            .on_click(cx.listener(move |page, _, _, cx| {
                cx.stop_propagation();
                page.turn_folder(index, None, cx);
            }))
            .test_support();
        let row = entry(numbered("slsk-t", index), name.clone(), look, cx)
            .cursor_pointer()
            .child(turn)
            .child(mark(IconName::Folder, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .body(&p)
                    .child(one_line(name)),
            )
            .child(div().note(&p).child(count.to_string()))
            .on_click(cx.listener(move |page, _, window, cx| {
                page.browse.tree_cursor.press(at, window, cx);
                page.pick_folder(index, cx);
            }));
        let (user, path) = (open.library.user.clone(), folder.path.clone());
        let row = row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |page, event: &MouseDownEvent, window, cx| {
                page.browse.tree_cursor.press(at, window, cx);
                let target = Target::Folder {
                    user: user.clone(),
                    folder: path.clone(),
                };
                page.show_menu(target, event.position, window, cx);
            }),
        );
        Some(spaced(row, TREE_ROW_HEIGHT))
    }

    pub(super) fn pick_folder(&mut self, folder: usize, cx: &mut Context<Self>) {
        let filter = self.browse.filter.read(cx).value().to_string();
        self.browse.file_cursor.start_over();
        if let Some(open) = self.browse.open_library() {
            open.pick_folder(folder, &filter);
        }
        cx.notify();
    }

    pub(super) fn turn_folder(
        &mut self,
        folder: usize,
        is_open: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let filter = self.browse.filter.read(cx).value().to_string();
        let cursor = &mut self.browse.tree_cursor;
        let Shared::Ready(open) = &mut self.browse.shared else {
            return;
        };
        let Some(entry) = open.library.folders.get_mut(folder) else {
            return;
        };
        entry.is_open = is_open.unwrap_or(!entry.is_open);
        let at = cursor.at.and_then(|at| open.tree.get(at)).map(|row| row.0);
        open.list_again(&filter);
        // Rows above the keyboard's one may have come or gone
        cursor.at = at.and_then(|at| open.tree.iter().position(|row| row.0 == at));
        cx.notify();
    }

    pub(super) fn tree_key(
        &mut self,
        event: &KeyDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = event.keystroke.key.as_str();
        let (forward, back) = arrows(cx);
        let cursor = &mut self.browse.tree_cursor;
        let Shared::Ready(open) = &self.browse.shared else {
            return;
        };
        if event.keystroke.modifiers.modified() {
            return;
        }
        let at = cursor.at.and_then(|at| open.tree.get(at)).map(|row| row.0);
        if cursor.step(key, open.tree.len()) {
            let folder = cursor.at.and_then(|at| open.tree.get(at)).map(|row| row.0);
            if let Some(folder) = folder {
                self.pick_folder(folder, cx);
            }
        } else if let Some(folder) = at {
            match key {
                "enter" | "space" => self.turn_folder(folder, None, cx),
                key if key == forward => self.turn_folder(folder, Some(true), cx),
                key if key == back => self.turn_folder(folder, Some(false), cx),
                _ => return,
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }
}

fn loading_text(t: &I18n, user: &str, stage: Option<BrowseStage>) -> String {
    let user = ("user", user);
    match stage {
        None | Some(BrowseStage::Connecting) => {
            t.t_args("app.soulseek-library-connecting", &[user])
        }
        Some(BrowseStage::Waiting) => t.t_args("app.soulseek-library-waiting", &[user]),
        Some(BrowseStage::Receiving { received, total }) => {
            let received = ltr_value(t.locale(), &bytes_to_size(received));
            let total = ltr_value(t.locale(), &bytes_to_size(total));
            let args = [user, ("received", &received), ("total", &total)];
            t.t_args("app.soulseek-library-receiving", &args)
        }
        Some(BrowseStage::Reading) => t.t_args("app.soulseek-library-reading", &[user]),
    }
}
