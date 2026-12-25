use gpui_kit::assets::IconName;
use gpui_kit::{
    div, AnyElement, ClickEvent, Context, Div, InteractiveElement as _, IntoElement, KeyDownEvent,
    MouseButton, MouseDownEvent, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::utils::format::bytes_to_size;

use super::super::acts::Target;
use super::super::model::short_folder;
use super::super::results::Row;
use super::super::row::{
    arrows, chevron, entry, mark, numbered, on_hover, texts, tick, Chosen, Look,
};
use super::super::SoulseekPage;
use crate::ui::kit::Btn;
use crate::ui::shared::i18n;

impl SoulseekPage {
    pub(super) fn results_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = &mut self.search;
        let key = event.keystroke.key.as_str();
        if event.keystroke.modifiers.modified() {
            return;
        }
        if search.cursor.step(key, search.listing.rows.len()) {
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if key == "escape" && !search.chosen.is_empty() {
            search.chosen.clear();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let row = search.cursor.at.and_then(|at| search.listing.rows.get(at));
        let Some(row) = row.cloned() else {
            return;
        };
        let (forward, back) = arrows(cx);
        match key {
            "space" => search.toggle(&row),
            "enter" => match row {
                Row::File { user, id } => {
                    let file = &search.results.files[id];
                    let (path, size) = (file.path.clone(), file.size);
                    let user = search.results.users[user].name.clone();
                    self.download_file(user, path, size, window, cx);
                }
                Row::User { .. } | Row::Folder { .. } => search.open(&row, None),
            },
            key if key == forward => search.open(&row, Some(true)),
            key if key == back => search.open(&row, Some(false)),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn result_row(&self, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = self.search.listing.rows.get(at)?.clone();
        Some(match row {
            Row::User { user, .. } => self.user_row(at, user, &row, cx),
            Row::Folder { user, folder, .. } => self.folder_row(at, user, folder, &row, cx),
            Row::File { user, id } => self.file_row(at, user, id, cx),
        })
    }

    pub(super) fn row_tick(
        &self,
        id: String,
        at: usize,
        name: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let row = self.search.listing.rows.get(at);
        let files = row.map_or(&[][..], |row| self.search.files_of(row));
        let state = Chosen::of(files, &self.search.chosen);
        let tick = tick(SharedString::from(id.clone()), state, name.to_string()).on_click(
            cx.listener(move |page, _, _, cx| {
                if let Some(row) = page.search.listing.rows.get(at).cloned() {
                    page.search.toggle(&row);
                    cx.notify();
                }
            }),
        );
        // The row under it must not open or toggle as well
        div()
            .id(SharedString::from(format!("{id}-area")))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(tick)
            .into_any_element()
    }

    pub(super) fn target_of(&self, row: &Row) -> Target {
        let results = &self.search.results;
        match row {
            Row::User { user, .. } => Target::User(results.users[*user].name.clone()),
            Row::Folder { user, folder, .. } => {
                let user = &results.users[*user];
                Target::Folder {
                    user: user.name.clone(),
                    folder: user.folders[*folder].path.clone(),
                }
            }
            Row::File { user, id } => {
                let file = &results.files[*id];
                Target::File {
                    user: results.users[*user].name.clone(),
                    path: file.path.clone(),
                    size: file.size,
                }
            }
        }
    }

    pub(super) fn clicked_result(
        &mut self,
        at: usize,
        clicks: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let search = &mut self.search;
        let Some(row) = search.listing.rows.get(at).cloned() else {
            return;
        };
        search.cursor.press(at, window, cx);
        if let Row::File { user, id } = row {
            // Also the second click of a double click, so that one leaves the choice as it was
            search.toggle(&row);
            if clicks == 2 {
                let file = &search.results.files[id];
                let (path, size) = (file.path.clone(), file.size);
                let user = search.results.users[user].name.clone();
                self.download_file(user, path, size, window, cx);
            }
        } else {
            search.open(&row, None);
        }
        cx.notify();
    }

    pub(super) fn wired(
        &self,
        row: Stateful<Div>,
        at: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        row.cursor_pointer()
            .on_click(cx.listener(move |page, event: &ClickEvent, window, cx| {
                page.clicked_result(at, event.click_count(), window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |page, event: &MouseDownEvent, window, cx| {
                    let Some(row) = page.search.listing.rows.get(at) else {
                        return;
                    };
                    let target = page.target_of(row);
                    page.search.cursor.press(at, window, cx);
                    page.show_menu(target, event.position, window, cx);
                }),
            )
    }

    pub(super) fn user_row(
        &self,
        at: usize,
        user: usize,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = i18n(cx);
        let group = &self.search.results.users[user];
        let name = group.name.clone();
        let speed = format!("{}/s", bytes_to_size(u64::from(group.speed)));
        let availability = if group.slot_free {
            t.t("app.soulseek-free-slot")
        } else {
            let queue = group.queue.to_string();
            t.t_args("app.soulseek-user-queue", &[("count", &queue)])
        };
        let count = self.search.files_of(row).len().to_string();
        let count = t.t_args("app.soulseek-user-files", &[("count", &count)]);
        let note = [availability, ltr_value(t.locale(), &speed), count].join(" · ");
        let look = Look::tall(0, false, self.search.cursor.at == Some(at));
        let browse = name.clone();
        let label = t.t("app.soulseek-menu-browse");
        let browse = Btn::icon(numbered("slsk-ub", user), IconName::FolderOpen, label)
            .on_click(cx.listener(move |page, _, window, cx| page.browse(&browse, window, cx)));
        let tick = self.row_tick(format!("slsk-uc-{user}"), at, &name, cx);
        self.wired(
            entry(numbered("slsk-u", user), name.clone(), look, cx),
            at,
            cx,
        )
        .child(chevron(group.is_open, cx))
        .child(tick)
        .child(mark(IconName::CircleUser, cx))
        .child(texts(name, note, cx))
        .child(on_hover(cx).child(browse))
        .test_support()
        .into_any_element()
    }

    pub(super) fn folder_row(
        &self,
        at: usize,
        user: usize,
        folder: usize,
        row: &Row,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = i18n(cx);
        let owner = &self.search.results.users[user];
        let group = &owner.folders[folder];
        let files = self.search.files_of(row);
        let size: u64 = files
            .iter()
            .map(|id| self.search.results.files[*id].size)
            .sum();
        let count = files.len().to_string();
        let count = t.t_args("app.soulseek-user-files", &[("count", &count)]);
        let size = ltr_value(t.locale(), &bytes_to_size(size));
        let note = [count, size].join(" · ");
        let name = ltr_value(t.locale(), &short_folder(&group.path));
        let look = Look::tall(1, false, self.search.cursor.at == Some(at));
        let (from, path) = (owner.name.clone(), group.path.clone());
        let label = t.t("app.soulseek-download-folder");
        let download = Btn::icon(
            SharedString::from(format!("slsk-fd-{user}-{folder}")),
            IconName::FolderDown,
            label,
        )
        .on_click(cx.listener(move |page, _, window, cx| {
            page.download_folder(from.clone(), path.clone(), window, cx);
        }));
        let tick = self.row_tick(format!("slsk-fc-{user}-{folder}"), at, &name, cx);
        let id = SharedString::from(format!("slsk-f-{user}-{folder}"));
        self.wired(entry(id, name.clone(), look, cx), at, cx)
            .child(chevron(group.is_open, cx))
            .child(tick)
            .child(mark(IconName::Folder, cx))
            .child(texts(name, note, cx))
            .child(on_hover(cx).child(download))
            .test_support()
            .into_any_element()
    }

    pub(super) fn file_row(
        &self,
        at: usize,
        user: usize,
        id: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = i18n(cx);
        let file = &self.search.results.files[id];
        let name = file.name().to_string();
        let is_chosen = self.search.chosen.contains(&id);
        let look = Look::tall(2, is_chosen, self.search.cursor.at == Some(at));
        let from = self.search.results.users[user].name.clone();
        let (path, size) = (file.path.clone(), file.size);
        let label = t.t("app.soulseek-download");
        let download = Btn::icon(numbered("slsk-rd", id), IconName::Download, label).on_click(
            cx.listener(move |page, _, window, cx| {
                page.download_file(from.clone(), path.clone(), size, window, cx);
            }),
        );
        let tick = self.row_tick(format!("slsk-rc-{id}"), at, &name, cx);
        self.wired(
            entry(numbered("slsk-r", id), name.clone(), look, cx),
            at,
            cx,
        )
        .child(tick)
        .child(texts(name, file.facts(t.locale()), cx))
        .child(on_hover(cx).child(download))
        .test_support()
        .into_any_element()
    }
}
