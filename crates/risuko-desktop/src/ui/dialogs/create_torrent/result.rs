use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, App, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _,
};
use risuko_core::i18n::ltr_value;
use risuko_core::torrent_create::CreateTorrentResult;

use super::view::summary;
use crate::ui::kit::{labelled, problem, Btn, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system::{copy, reveal};
use crate::ui::theme::{mono_font_family, sp, Palette};

fn value(label: &str, text: &str, action: Option<Btn>, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let text = ltr_value(i18n(cx).locale(), text);
    let row = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::BOUND)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .px(inset::CONTROL)
                .py(inset::CHIP)
                .rounded(radius::CONTROL)
                .bg(p.fill)
                .font_family(mono_font_family())
                .text_size(sp(12.))
                .text_color(p.text_1)
                .child(text),
        )
        .children(action);
    labelled(tr(label, cx), row, cx)
}

pub(super) fn view(result: &CreateTorrentResult, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let t = i18n(cx);
    let mut summary = summary(result.file_count, result.total_length, cx);
    if result.gid.is_some() {
        summary = t.line([summary, t.t("task.create-torrent-seeding")]);
    }
    let failed = result.seed_error.as_ref().map(|error| {
        let text = t.t_args("task.create-torrent-seed-failed", &[("error", error)]);
        problem(text, cx)
    });
    let output = result.output.clone();
    let show = Btn::icon(
        "ctor-reveal",
        IconName::Folder,
        tr("task.show-in-folder", cx),
    )
    .last()
    .on_click(move |_, window, cx| reveal(&output, "", window, cx));
    let magnet = result.magnet.clone();
    let copy_magnet = Btn::icon("ctor-copy-magnet", IconName::Copy, tr("edit.copy", cx))
        .last()
        .on_click(move |_, window, cx| {
            copy(magnet.clone(), "task.create-torrent-copied", window, cx);
        });
    let v1 = result.info_hash.as_ref();
    let v2 = result.info_hash_v2.as_ref();
    v_flex()
        .id("ctor-result")
        .gap(gap::SECTION)
        .child(
            v_flex()
                .child(div().body(&p).child(paragraph(result.name.clone())))
                .child(div().note(&p).child(paragraph(summary)))
                .children(failed),
        )
        .child(value(
            "task.create-torrent-saved-to",
            &result.output,
            Some(show),
            cx,
        ))
        .children(v1.map(|hash| value("task.create-torrent-info-hash-v1", hash, None, cx)))
        .children(v2.map(|hash| value("task.create-torrent-info-hash-v2", hash, None, cx)))
        .child(value(
            "task.create-torrent-magnet",
            &result.magnet,
            Some(copy_magnet),
            cx,
        ))
        .test_support()
}
