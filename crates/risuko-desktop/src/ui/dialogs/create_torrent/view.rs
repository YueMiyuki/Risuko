use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Context, ExternalPaths, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::ltr_value;
use risuko_core::utils::format::bytes_to_size;

use super::form::{Form, Format};
use super::{CreateTorrent, Hashing, Source};
use crate::ui::kit::{
    code_area, icon, labelled, picker, problem, switch, text_field, Btn, Group, Meter, Row,
    TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::system::Pick;
use crate::ui::theme::Palette;

const SOURCE_HEIGHT: f32 = 48.;

pub(super) fn summary(files: usize, bytes: u64, cx: &gpui_kit::App) -> String {
    let size = bytes_to_size(bytes);
    if files == 1 {
        return size;
    }
    i18n(cx).t_args(
        "task.create-torrent-summary",
        &[("count", &files.to_string()), ("size", &size)],
    )
}

impl CreateTorrent {
    fn source_box(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let locale = i18n(cx).locale();
        let shown = self.source.as_ref().map(|source| {
            let name = source.path.file_name().unwrap_or(source.path.as_os_str());
            let below = match &source.found {
                Some(Ok(info)) => summary(info.file_count, info.total_length, cx),
                Some(Err(_)) | None => ltr_value(locale, &source.path.to_string_lossy()),
            };
            let mark = if source.is_folder {
                IconName::Folder
            } else {
                IconName::File
            };
            (mark, name.to_string_lossy().into_owned(), below)
        });
        let button = |id: &'static str, key: &str, what: Pick, cx: &mut Context<Self>| {
            Btn::new(id, tr(key, cx))
                .small()
                .on_click(cx.listener(move |this, _, window, cx| this.browse(what, window, cx)))
        };
        h_flex()
            .id("ctor-source")
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .h(px(SOURCE_HEIGHT))
            .px(inset::WELL)
            .rounded(px(10.))
            .bg(p.surface_1)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.border_color(p.primary))
            .map(|row| match shown {
                Some((mark, name, below)) => row.child(icon(mark, 15., cx)).child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().body(&p).child(name))
                        .child(div().truncate().note(&p).child(below)),
                ),
                None => row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .note(&p)
                        .child(tr("task.create-torrent-no-source", cx)),
                ),
            })
            .child(button(
                "ctor-pick-file",
                "task.create-torrent-pick-file",
                Pick::File,
                cx,
            ))
            .child(button(
                "ctor-pick-dir",
                "task.create-torrent-pick-folder",
                Pick::Folder,
                cx,
            ))
            .test_support()
    }

    // Hybrid torrents pad every file to a whole piece
    fn padding_warning(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let Some(Source {
            found: Some(Ok(info)),
            ..
        }) = &self.source
        else {
            return None;
        };
        let size = self.form.piece_length(cx).unwrap_or(info.auto_piece_length);
        let padding = *info.hybrid_padding.get(&size)?;
        if self.form.format(cx) != Format::Hybrid || padding <= info.total_length {
            return None;
        }
        let p = Palette::current(cx);
        let text = i18n(cx).t_args(
            "task.create-torrent-padding-warning",
            &[
                ("padding", &bytes_to_size(padding)),
                ("size", &bytes_to_size(info.total_length)),
            ],
        );
        let use_v2 = Btn::new("ctor-use-v2", tr("task.create-torrent-use-v2", cx))
            .small()
            .on_click(cx.listener(|this, _, window, cx| {
                this.form.format.update(cx, |format, cx| {
                    format.set_selected_value(&Format::V2, window, cx);
                    cx.notify();
                });
            }));
        Some(
            h_flex()
                .flex_row_dir(cx)
                .items_start()
                .gap(gap::PEER)
                .child(icon(IconName::TriangleAlert, 14., cx).text_color(p.warning))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .note(&p)
                        .text_color(p.text_1)
                        .child(paragraph(text)),
                )
                .child(use_v2),
        )
    }

    fn switches(&self, cx: &mut Context<Self>) -> Group {
        let row = |id: &'static str,
                   key: &str,
                   on: bool,
                   set: fn(&mut Form, bool),
                   cx: &mut Context<Self>| {
            let label = SharedString::from(tr(key, cx));
            let this = cx.weak_entity();
            let control = switch(id, on, label.clone(), move |on, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    set(&mut this.form, on);
                    cx.notify();
                });
            });
            Row::new(label).control(control)
        };
        let seed = row(
            "ctor-seed",
            "task.create-torrent-seed",
            self.form.is_seeding,
            |form, on| form.is_seeding = on,
            cx,
        );
        let private = row(
            "ctor-private",
            "task.create-torrent-private",
            self.form.is_private,
            |form, on| form.is_private = on,
            cx,
        );
        Group::new()
            .child(seed)
            .child(private.hint(tr("task.create-torrent-private-hint", cx)))
    }

    fn more(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let form = &self.form;
        let chevron = if form.shows_more {
            IconName::ChevronDown
        } else if i18n(cx).is_rtl() {
            IconName::ChevronLeft
        } else {
            IconName::ChevronRight
        };
        let toggle = Btn::new("ctor-more", tr("task.create-torrent-more-options", cx))
            .with_icon(chevron)
            .quiet()
            .small()
            .on_click(cx.listener(|this, _, _, cx| {
                this.form.shows_more = !this.form.shows_more;
                cx.notify();
            }));
        v_flex()
            .gap(gap::GROUP)
            .child(h_flex().flex_row_dir(cx).child(toggle))
            .when(form.shows_more, |column| {
                column
                    .child(labelled(
                        tr("task.create-torrent-web-seeds", cx),
                        code_area(&form.web_seeds, cx),
                        cx,
                    ))
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_start()
                            .gap(gap::GROUP)
                            .child(
                                labelled(
                                    tr("task.task-bittorrent-comment", cx),
                                    text_field(&form.comment, cx).id("ctor-comment"),
                                    cx,
                                )
                                .flex_1(),
                            )
                            .child(
                                labelled(
                                    tr("task.create-torrent-source-tag", cx),
                                    text_field(&form.source_tag, cx).id("ctor-source-tag"),
                                    cx,
                                )
                                .flex_1(),
                            ),
                    )
            })
    }

    pub(super) fn editing(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let unreadable = match &self.source {
            Some(Source {
                found: Some(Err(error)),
                ..
            }) => Some(error.clone()),
            Some(_) | None => None,
        };
        let source = v_flex()
            .gap(gap::BOUND)
            .child(self.source_box(cx))
            .children(unreadable.map(|error| problem(error, cx)));
        v_flex()
            .gap(gap::SECTION)
            .child(labelled(tr("task.create-torrent-source", cx), source, cx))
            .child(labelled(
                tr("task.create-torrent-save-to", cx),
                self.form.output.clone(),
                cx,
            ))
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_start()
                    .gap(gap::GROUP)
                    .child(
                        labelled(
                            tr("task.create-torrent-format", cx),
                            picker(&self.form.format, cx).id("ctor-format"),
                            cx,
                        )
                        .flex_1(),
                    )
                    .child(
                        labelled(
                            tr("task.task-piece-length", cx),
                            picker(&self.form.piece, cx).id("ctor-piece"),
                            cx,
                        )
                        .flex_1(),
                    ),
            )
            .children(self.padding_warning(cx))
            .child(labelled(
                tr("task.create-torrent-trackers", cx),
                code_area(&self.form.trackers, cx),
                cx,
            ))
            .child(self.switches(cx))
            .child(self.more(cx))
    }

    pub(super) fn hashing(&self, hashing: &Hashing, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let fraction = if hashing.total == 0 {
            0.
        } else {
            hashing.done as f64 / hashing.total as f64
        };
        let line = i18n(cx).t_args(
            "task.create-torrent-hashing",
            &[
                ("percent", &((fraction * 100.) as u32).to_string()),
                ("done", &bytes_to_size(hashing.done)),
                ("total", &bytes_to_size(hashing.total)),
            ],
        );
        let name = self.source.as_ref().and_then(|source| {
            let name = source.path.file_name()?;
            Some(name.to_string_lossy().into_owned())
        });
        v_flex()
            .id("ctor-progress")
            .gap(gap::PEER)
            .child(div().truncate().body(&p).children(name))
            .child(Meter::new("ctor-meter", fraction as f32, p.primary, 4.))
            .child(div().note(&p).child(line))
    }
}
