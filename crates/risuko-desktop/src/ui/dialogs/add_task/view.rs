use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::Enter;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AnyElement, ClipboardItem, Context, Div, ExternalPaths, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};

use super::item::{is_magnet, kind_of, Source};
use super::{AddTask, Switch};
use crate::ui::dialogs::create_torrent;
use crate::ui::dialogs::task_options::{pair, Field, Seeding};
use crate::ui::kit::modal::{Dialog, Leave};
use crate::ui::kit::{
    check, is_composing, labelled, problem, reveal_below, scrolling, text_area, text_field, Btn,
    Sheet, Tabs, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{core, i18n, tr};
use crate::ui::spacing::gap;
use crate::ui::theme::Palette;

// Title, buttons and the margins around the sheet
const AROUND_BODY: Pixels = px(208.);
const SHORT_BODY: Pixels = px(300.);

fn note(text: String, cx: &Context<AddTask>) -> Div {
    div().note(&Palette::current(cx)).child(paragraph(text))
}

impl AddTask {
    fn switch(
        &self,
        id: &'static str,
        switch: Switch,
        label: &str,
        cx: &mut Context<Self>,
    ) -> gpui_kit::component::checkbox::Checkbox {
        let flip = cx.listener(move |dialog, _: &bool, _, cx| dialog.flip(switch, cx));
        check(
            id,
            self.is_on(switch),
            tr(label, cx),
            move |on, window, cx| {
                flip(&on, window, cx);
            },
        )
    }

    fn enter_in_field(&mut self, enter: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if is_composing(window, cx) {
            return;
        }
        // One plain link needs no list first
        let is_plain = match self.typed.as_slice() {
            [] => true,
            [(source @ Source::Link { uri, .. }, _)] => {
                self.items.is_empty() && kind_of(source).is_some() && !is_magnet(uri)
            }
            _ => false,
        };
        if enter.secondary || is_plain {
            self.submit(window, cx);
        } else {
            self.commit_draft(window, cx);
        }
    }

    // What the lines of the field were recognised as
    fn typed_kinds(&self, cx: &Context<Self>) -> Option<Div> {
        let kinds: Vec<_> = self
            .typed
            .iter()
            .map(|(source, _)| kind_of(source))
            .collect();
        if kinds.contains(&None) {
            return Some(problem(tr("task.add-unknown-link", cx), cx));
        }
        let text = match kinds.as_slice() {
            [] => return None,
            [kind] => kind.unwrap_or_default().to_string(),
            many => {
                let count = many.len().to_string();
                i18n(cx).t_args("task.add-links-typed", &[("count", &count)])
            }
        };
        Some(note(text, cx))
    }

    fn sources(&mut self, room: Pixels, cx: &mut Context<Self>) -> Div {
        let paste = cx.weak_entity();
        let mut area = text_area(&self.draft, cx);
        if room < SHORT_BODY {
            area = area.h(px(64.));
        }
        let field = div()
            .id("add-task-urls")
            .w_full()
            .on_action(cx.listener(|dialog, enter: &Enter, window, cx| {
                dialog.enter_in_field(enter, window, cx);
            }))
            .child(area.on_paste(move |clip: &ClipboardItem, window, cx| {
                if clip.text().is_some_and(|text| !text.trim().is_empty()) {
                    let dialog = paste.clone();
                    window.defer(cx, move |window, cx| {
                        let _ = dialog.update(cx, |dialog, cx| {
                            dialog.commit_draft(window, cx);
                        });
                    });
                }
                false
            }))
            .test_support();
        let label = tr("task.add-files", cx);
        let pick = Btn::text("add-pick-files", IconName::FolderOpen, label)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.pick_files(window, cx)));
        let under = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .justify_between()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .min_w_0()
                    .gap(gap::PEER)
                    .child(pick)
                    .child(note(tr("task.add-drop-hint", cx), cx).min_w_0()),
            )
            .children(self.typed_kinds(cx));
        v_flex().gap(gap::BOUND).child(field).child(under)
    }

    fn saved_logins(&self, cx: &mut Context<Self>) -> Option<Div> {
        let links: Vec<String> = self.links().map(str::to_string).collect();
        let offers = risuko_core::utils::saved_login::saved_logins_for(&self.logins, &links);
        if offers.is_empty() {
            return None;
        }
        let chosen = self.login.as_ref();
        let chosen = chosen.and_then(|id| offers.iter().position(|offer| offer.id == *id));
        let ids: Vec<String> = offers.iter().map(|offer| offer.id.clone()).collect();
        let select = cx.listener(move |dialog, chosen: &usize, _, cx| {
            dialog.login = chosen.checked_sub(1).and_then(|at| ids.get(at).cloned());
            cx.notify();
        });
        let selected = chosen.map_or(0, |at| at + 1);
        let tabs = Tabs::new(selected, move |at, window, cx| select(&at, window, cx))
            .segments()
            .tab("add-slogin-none", tr("task.saved-login-none", cx), 0);
        let tabs = offers.iter().enumerate().fold(tabs, |tabs, (at, offer)| {
            let id = SharedString::from(format!("add-slogin-{}", offer.id));
            tabs.tab(id, format!("{} · {}", offer.label, offer.account), at + 1)
        });
        let row = div().id("add-logins").overflow_x_scroll().child(tabs);
        Some(v_flex().child(labelled(tr("task.saved-login", cx), row, cx)))
    }

    fn list(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if self.items.is_empty() {
            return None;
        }
        let rows: Vec<AnyElement> = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| self.row(index, item, cx))
            .collect();
        let list = v_flex()
            .id("add-queued-list")
            .gap(gap::BOUND)
            .children(rows)
            .test_support();
        Some(v_flex().child(list))
    }

    fn mirrored(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.can_mirror() {
            return None;
        }
        let one = self.switch(
            "add-tab-mirrors",
            Switch::Mirrored,
            "task.add-as-mirrors",
            cx,
        );
        let refused = self.not_mirrors();
        let refused = (!refused.is_empty()).then(|| {
            let told = format!(
                "{} {}",
                tr("task.mirror-list-rejected", cx),
                refused.join(", ")
            );
            problem(told, cx)
        });
        Some(v_flex().gap(gap::BOUND).child(one).children(refused))
    }

    // Torrents and NZB files name themselves and bring their own connections
    fn takes_name(&self, cx: &Context<Self>) -> bool {
        let is_plain =
            |source: &Source| matches!(source, Source::Link { uri, .. } if !is_magnet(uri));
        let listed = self.items.iter().map(|item| &item.source);
        let typed = self.typed.iter().map(|(source, _)| source);
        let is_named = !self.name.read(cx).value().trim().is_empty();
        is_named || !self.has_input() || listed.chain(typed).any(is_plain)
    }

    fn place(&mut self, cx: &mut Context<Self>) -> Div {
        let place = v_flex().gap(gap::GROUP).child(labelled(
            tr("task.task-dir", cx),
            self.folder.clone(),
            cx,
        ));
        if !self.takes_name(cx) {
            return place;
        }
        let name = div()
            .id("add-out")
            .child(text_field(&self.name, cx))
            .test_support();
        let name = labelled(tr("task.task-out", cx), name, cx);
        let connections = self
            .options
            .update(cx, |form, cx| form.field(Field::Connections, cx));
        place.child(pair(name, connections, cx))
    }

    fn script(&mut self, cx: &mut Context<Self>) -> Div {
        let own = self.switch(
            "add-script-override",
            Switch::OwnScript,
            "task.completion-script-override",
            cx,
        );
        let mut section = v_flex().gap(gap::GROUP).child(own);
        if !self.is_on(Switch::OwnScript) {
            return section;
        }
        let fields = [
            (
                "add-script-command",
                "preferences.completion-script-command",
                &self.script.command,
            ),
            (
                "add-script-args",
                "preferences.completion-script-args",
                &self.script.args,
            ),
            (
                "add-script-timeout",
                "preferences.completion-script-timeout",
                &self.script.timeout,
            ),
        ];
        for (id, label, input) in fields {
            let input = div().id(id).child(text_field(input, cx)).test_support();
            section = section.child(labelled(tr(label, cx), input, cx));
        }
        section
    }

    fn advanced(&mut self, cx: &mut Context<Self>) -> Div {
        let has_torrent = self.items.iter().any(|item| item.is_torrent());
        let shares = has_torrent || self.links().any(|link| link.starts_with("ed2k:"));
        let config = core(cx).get_config().unwrap_or_default();
        let seeding_title = tr("task.edit-tab-seeding", cx);
        let options = self.options.update(cx, |form, cx| {
            let down = form.field(Field::DownloadLimit, cx);
            let up = form.field(Field::UploadLimit, cx);
            let mut options = v_flex()
                .gap(gap::GROUP)
                .child(pair(down, up, cx))
                .child(form.field(Field::Checksum, cx))
                .child(form.network(cx));
            // A chosen rule must stay in sight after its torrent left the list
            if shares || form.values().seeding != Seeding::Global {
                let rules = form.seeding(&config, cx);
                options = options.child(labelled(seeding_title, rules, cx));
            }
            options
        });
        let has_torrent_file = self
            .items
            .iter()
            .any(|item| item.is_torrent() && !item.is_magnet());
        let mut start = v_flex().gap(gap::BOUND).child(labelled(
            tr("task.schedule-start-at", cx),
            self.start_at.clone(),
            cx,
        ));
        if self.is_start_past(cx) {
            start = start.child(problem(tr("task.schedule-pick-later", cx), cx));
        } else if has_torrent_file && self.start_at.read(cx).at().is_some() {
            start = start.child(note(tr("task.schedule-torrent-ignored", cx), cx));
        }
        let paused = self.switch("add-paused", Switch::Paused, "task.add-paused", cx);
        let shows = self.switch(
            "add-jump-dl",
            Switch::ShowDownloads,
            "task.navigate-to-downloading",
            cx,
        );
        v_flex()
            .gap(gap::GROUP)
            .child(options)
            .child(start)
            .child(paused)
            .child(self.script(cx))
            .child(shows)
    }

    fn footer(&self, sheet: Sheet, cx: &mut Context<Self>) -> Sheet {
        let create = Btn::text(
            "add-open-create-torrent",
            IconName::FilePlus,
            tr("task.create-torrent-menu", cx),
        )
        .disabled(self.is_busy)
        .on_click(cx.listener(|dialog, _, window, cx| {
            dialog.close(cx);
            create_torrent::open(window, cx);
        }));
        let cancel = Btn::new("add-cancel-btn", tr("app.cancel", cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.leave(Leave::Escape, window, cx)));
        let count = self.items.len() + self.typed.len();
        let label = if count > 1 {
            i18n(cx).t_args("task.batch-submit", &[("count", &count.to_string())])
        } else {
            tr("task.edit-mirror-add", cx)
        };
        let add = Btn::new("add-submit-btn", label)
            .primary()
            .busy(self.is_busy)
            // A value that cannot be read is told on the click, not by a dead button
            .disabled(!self.has_input())
            .on_click(cx.listener(|dialog, _, window, cx| dialog.submit(window, cx)));
        sheet.start(create).action(cancel).action(add)
    }
}

impl Render for AddTask {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The card has no height of its own for the body to shrink against
        let height = (window.viewport_size().height - AROUND_BODY).max(px(160.));
        let is_advanced = self.is_on(Switch::Advanced);
        let label = tr("task.show-advanced-options", cx);
        let toggle = Btn::disclosure("add-toggle-adv", label, is_advanced).on_click(cx.listener(
            |dialog, event, _, cx| {
                dialog.flip(Switch::Advanced, cx);
                if dialog.is_on(Switch::Advanced) {
                    reveal_below(event, &dialog.scroll);
                }
            },
        ));
        let has_torrent = self.items.iter().any(|item| item.is_torrent());
        let interference =
            has_torrent.then(|| note(tr("task.torrent-network-interference-warning", cx), cx));
        let advanced = is_advanced.then(|| self.advanced(cx));
        let body = scrolling("add-task-scroll")
            .handle(&self.scroll)
            .max_h(height)
            .gap(gap::SECTION)
            .child(self.sources(height, cx))
            .children(self.saved_logins(cx))
            .children(self.list(cx))
            .children(interference)
            .children(self.mirrored(cx))
            .child(self.place(cx))
            .child(h_flex().flex_row_dir(cx).child(toggle))
            .children(advanced);
        let sheet = Sheet::new("add-task-dialog", tr("task.new-task", cx))
            .width(560.)
            .child(body);
        div()
            .track_focus(&self.focus)
            .on_drop(cx.listener(|dialog, paths: &ExternalPaths, window, cx| {
                dialog.push_files(paths.paths().to_vec(), window, cx);
            }))
            .child(self.footer(sheet, cx))
    }
}
