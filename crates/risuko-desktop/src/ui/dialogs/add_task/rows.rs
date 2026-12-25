use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, px, AnyElement, Context, Div, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::ltr_value;
use risuko_core::utils::format::bytes_to_size;

use super::item::{kind_of, Item, Lookup};
use super::lookup::magnet_problem;
use super::{AddTask, Switch};
use crate::ui::kit::{
    check, code_area, labelled, picker, problem, spinner, text_field, Btn, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, Palette};

const FILES_HEIGHT: f32 = 200.;

fn id(name: &str, number: u64) -> SharedString {
    SharedString::from(format!("add-{name}-{number}"))
}

impl AddTask {
    fn files_line(&self, item: &Item, cx: &mut Context<Self>) -> Option<Div> {
        let p = Palette::current(cx);
        let note = |text: String| div().note(&p).child(paragraph(text));
        let line = || h_flex().flex_row_dir(cx).gap(gap::PEER);
        let number = item.id;
        match &item.lookup {
            Lookup::Running { .. } => {
                let text = if item.is_magnet() {
                    "task.loading-resolve-magnet"
                } else if item.is_torrent() {
                    "task.loading-resolve-torrent"
                } else {
                    "task.media-format-loading"
                };
                let cancel = Btn::new(id("cancel-lookup", number), tr("app.cancel", cx))
                    .quiet()
                    .small()
                    .on_click(cx.listener(move |dialog, _, window, cx| {
                        dialog.cancel_lookup(number, window, cx);
                    }));
                Some(
                    line()
                        .child(spinner(id("looking", number), 12., p.text_3, cx))
                        .child(note(tr(text, cx)))
                        .child(cancel),
                )
            }
            Lookup::Failed(error) => {
                let text = if item.is_magnet() {
                    tr(magnet_problem(error), cx)
                } else if item.is_torrent() {
                    error.clone()
                } else {
                    format!("{}: {error}", tr("task.media-format-error", cx))
                };
                let retry = item.is_magnet().then(|| {
                    Btn::new(
                        id("resolve-magnet", number),
                        tr("task.resolve-magnet-retry", cx),
                    )
                    .quiet()
                    .small()
                    .on_click(cx.listener(move |dialog, _, window, cx| {
                        dialog.resolve_again(number, window, cx);
                    }))
                });
                let told = div().flex_1().min_w_0().child(problem(text, cx));
                Some(line().child(told).children(retry))
            }
            Lookup::Files(files) => {
                let files = files.read(cx);
                let t = i18n(cx);
                let count = files.chosen().len().to_string();
                let total = files.len().to_string();
                let parts = [("count", count.as_str()), ("total", total.as_str())];
                Some(line().child(note(t.t_args("task.add-files-chosen", &parts))))
            }
            Lookup::Off | Lookup::Pending | Lookup::Formats(_) => None,
        }
    }

    fn details(&self, item: &Item, cx: &mut Context<Self>) -> Div {
        let p = Palette::current(cx);
        let number = item.id;
        let name = div()
            .id(id("name", number))
            .child(text_field(&self.item_name, cx))
            .test_support();
        let mut body = v_flex().gap(gap::GROUP).pt(gap::PEER).child(labelled(
            tr("task.task-out", cx),
            name,
            cx,
        ));
        if let Lookup::Files(files) = &item.lookup {
            // The tree has its own inset; its boxes line up with the fields
            let tree = div().h(px(FILES_HEIGHT)).mx(-inset::WELL);
            body = body.child(tree.child(files.clone()));
        }
        if item.is_magnet() && matches!(item.lookup, Lookup::Off) {
            let resolve = Btn::new(id("resolve-magnet", number), tr("task.add-read-files", cx))
                .small()
                .on_click(cx.listener(move |dialog, _, window, cx| {
                    dialog.resolve_again(number, window, cx);
                }));
            body = body.child(h_flex().flex_row_dir(cx).child(resolve));
        }
        if item.can_force_ytdlp() {
            let force = check(
                id("ytdlp", number),
                item.force_ytdlp,
                tr("task.media-force-ytdlp", cx),
                {
                    let listener = cx.listener(move |dialog, on: &bool, _, cx| {
                        dialog.edit_open(cx, |item| {
                            item.force_ytdlp = *on;
                            item.lookup = Lookup::Off;
                        });
                    });
                    move |on, window, cx| listener(&on, window, cx)
                },
            );
            let hint = div()
                .note(&p)
                .child(paragraph(tr("task.media-force-ytdlp-tips", cx)));
            body = body.child(v_flex().gap(gap::BOUND).child(force).child(hint));
        }
        if item.is_media() || item.force_ytdlp {
            let has_formats = matches!(item.lookup, Lookup::Formats(_));
            let label = if has_formats {
                "task.media-format-refresh"
            } else {
                "task.media-format-fetch"
            };
            let fetch = Btn::new(id("media-fetch", number), tr(label, cx))
                .small()
                .busy(matches!(item.lookup, Lookup::Running { .. }))
                .on_click(cx.listener(move |dialog, _, window, cx| {
                    dialog.fetch_formats(number, window, cx);
                }));
            if let Lookup::Formats(formats) = &item.lookup {
                let select = div().w_full().child(picker(formats, cx));
                body = body.child(labelled(tr("task.media-format-picker", cx), select, cx));
            }
            body = body.child(h_flex().flex_row_dir(cx).child(fetch));
        }
        if item.takes_mirrors() && !(self.is_on(Switch::Mirrored) && self.can_mirror()) {
            let links = div()
                .id(id("mirrors", number))
                .child(code_area(&self.item_mirrors, cx))
                .test_support();
            body = body.child(labelled(tr("task.edit-mirrors", cx), links, cx));
        }
        body
    }

    pub(super) fn row(&self, index: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let p = Palette::current(cx);
        let number = item.id;
        let is_open = self.open_item == Some(number);
        let kind = kind_of(&item.source);
        let size = match &item.lookup {
            Lookup::Files(files) => {
                let files = files.read(cx);
                Some(bytes_to_size(files.chosen_size()))
            }
            Lookup::Off
            | Lookup::Pending
            | Lookup::Running { .. }
            | Lookup::Formats(_)
            | Lookup::Failed(_) => None,
        };
        let t = i18n(cx);
        let label = ltr_value(t.locale(), &item.label());
        let chip = div()
            .flex_shrink_0()
            .px(inset::CHIP)
            .rounded(px(4.))
            .bg(p.surface_1)
            .text_size(sp(11.))
            .text_color(if kind.is_some() { p.text_2 } else { p.warning })
            .child(kind.unwrap_or("?"));
        let details = Btn::icon(
            SharedString::from(format!("add-toggle-item-{index}")),
            if is_open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            },
            tr("task.add-item-details", cx),
        )
        .small()
        .on_click(cx.listener(move |dialog, _, window, cx| {
            dialog.show_item(number, window, cx);
        }));
        let remove = Btn::icon(
            SharedString::from(format!("add-rm-item-{index}")),
            IconName::X,
            tr("task.batch-remove-item", cx),
        )
        .small()
        .disabled(self.is_busy)
        .on_click(cx.listener(move |dialog, _, window, cx| {
            dialog.remove(number, window, cx);
        }));
        let head = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(chip)
            .child(div().flex_1().min_w_0().truncate().body(&p).child(label))
            .children(size.map(|size| {
                div()
                    .flex_shrink_0()
                    .note(&p)
                    .child(ltr_value(t.locale(), &size))
            }))
            .child(details)
            .child(remove);
        // The open tree counts its files itself
        let has_tree = is_open && matches!(item.lookup, Lookup::Files(_));
        let line = self.files_line(item, cx).filter(|_| !has_tree);
        let rejected = item.mirror_list().rejected.into_iter().next();
        let rejected = rejected.map(|line| {
            let told = format!("{} {line}", tr("task.mirror-list-rejected", cx));
            problem(told, cx)
        });
        let error = item.error.clone().map(|error| problem(error, cx));
        let body = is_open.then(|| self.details(item, cx));
        v_flex()
            .id(id("queued-item", number))
            .w_full()
            .px(inset::CONTROL)
            .py(inset::CHIP)
            .rounded(px(10.))
            .bg(p.fill)
            .child(head)
            .children(line)
            .children(error)
            .children(body)
            .children(rejected)
            .test_support()
            .into_any_element()
    }
}
