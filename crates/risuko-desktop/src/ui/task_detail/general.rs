use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, Context, Div, InteractiveElement as _, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{
    bytes_to_size, format_duration_localized, format_eta_localized, format_progress_percent,
};

use super::TaskDetailPanel;
use crate::ui::model::{format_epoch_local, TaskItem, TaskStatus};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, tabular_nums, RisukoPalette};
use crate::ui::toast;
use crate::ui::widgets::{card_box, items_flex_end, pill_badge, BtnSize, IconBtn, UiBtn};

pub(super) fn stat_tile(label: String, value: String, palette: RisukoPalette) -> Div {
    v_flex()
        .flex_1()
        .min_w(px(120.))
        .p(inset::WELL)
        .rounded(px(6.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(11.))
                .text_color(palette.text_3)
                .child(label),
        )
        .child(
            div()
                .text_size(sp(13.))
                .font_semibold()
                .font_features(tabular_nums())
                .text_color(palette.text_1)
                .truncate()
                .child(value),
        )
}

pub(super) fn kv_row(
    label: String,
    value: String,
    mono: bool,
    extra: Option<AnyElement>,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_start()
        .justify_between()
        .gap(gap::GROUP)
        .text_size(sp(12.))
        .child(
            div()
                .text_color(palette.text_3)
                .flex_shrink_0()
                .child(label),
        )
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_start()
                .justify_flex_end()
                .flex_1()
                .gap(gap::BOUND)
                .min_w_0()
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_end(cx)
                        .text_color(palette.text_1)
                        .when(mono, |el| el.font_family(mono_font_family()))
                        .child(paragraph(value)),
                )
                .when_some(extra, |el, x| el.child(x)),
        )
}

fn kv_row_trunc(
    id: &'static str,
    label: String,
    value: String,
    extra: Option<AnyElement>,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let tip = SharedString::from(value.clone());
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::GROUP)
        .text_size(sp(12.))
        .child(
            div()
                .text_color(palette.text_3)
                .flex_shrink_0()
                .child(label),
        )
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .min_w_0()
                .child(
                    div()
                        .id(id)
                        .min_w_0()
                        .text_color(palette.text_1)
                        .truncate()
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .child(value),
                )
                .when_some(extra, |el, x| el.child(x)),
        )
}

fn size_text(task: &TaskItem) -> String {
    let total = bytes_to_size(task.total_length);
    if matches!(task.status, TaskStatus::Checking { .. }) {
        total
    } else {
        format!("{} / {total}", bytes_to_size(task.completed_length))
    }
}

fn render_stats_grid(task: &TaskItem, t: &I18n, palette: RisukoPalette, cx: &App) -> Div {
    let is_seeder = matches!(task.status, TaskStatus::Active { seeding: true });
    let is_active = matches!(task.status, TaskStatus::Active { .. });
    let remaining = if is_active
        && !is_seeder
        && task.download_speed > 0
        && task.total_length > task.completed_length
    {
        let eta = format_eta_localized(
            task.total_length - task.completed_length,
            task.download_speed,
            t,
        );
        if eta.is_empty() {
            "—".to_string()
        } else {
            eta
        }
    } else {
        "—".to_string()
    };
    let mut tiles = Vec::new();
    if matches!(task.status, TaskStatus::Checking { .. }) {
        tiles.push((
            t.t("task.checking-files"),
            format_progress_percent(task.total_length, task.shown_length()),
        ));
    } else {
        if !is_seeder {
            tiles.push((
                t.t("task.task-download-speed"),
                format!("{}/s", bytes_to_size(task.download_speed)),
            ));
        }
        if task.uploads {
            tiles.push((
                t.t("task.task-upload-speed"),
                format!("{}/s", bytes_to_size(task.upload_speed)),
            ));
        }
        tiles.push((t.t("task.remaining-prefix"), remaining));
    }
    tiles.push((t.t("task.task-connections"), task.connections.to_string()));
    if task.is_bt {
        tiles.push((t.t("task.task-num-seeders"), task.num_seeders.to_string()));
    }
    tiles.push((t.t("task.task-file-size"), size_text(task)));
    let mut rows = v_flex().gap(gap::PEER);
    for pair in tiles.chunks(2) {
        let mut row = h_flex().flex_row_dir(cx).gap(gap::PEER);
        for (lbl, val) in pair {
            row = row.child(stat_tile(lbl.clone(), val.clone(), palette));
        }
        rows = rows.child(row);
    }
    rows
}

fn render_bt_card(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    let mut card = card_box(palette).gap(gap::PEER);
    let hash = task.info_hash.clone().unwrap_or_default();
    let copy_uri = task.copy_uri.clone();
    card = card.child(kv_row(
        t.t("task.task-info-hash"),
        hash,
        true,
        copy_uri.map(|uri| {
            IconBtn::new("detail-copy-hash", IconName::Link)
                .size_px(24., 12.)
                .tooltip(t.t("task.copy-link"))
                .on_click(cx.listener(move |this, _, w, cx| {
                    let ok = this.core.i18n().t("task.copy-link-success");
                    toast::copy_text(&this.core, uri.clone(), ok, w, cx);
                }))
                .render(palette)
        }),
        palette,
        cx,
    ));
    if let Some(h2) = task.info_hash_v2.clone() {
        card = card.child(kv_row(
            t.t("task.task-info-hash-v2"),
            h2,
            true,
            None,
            palette,
            cx,
        ));
    }
    if let Some(mv) = task.meta_version.clone() {
        card = card.child(kv_row(
            t.t("task.task-meta-version"),
            mv,
            false,
            None,
            palette,
            cx,
        ));
    }
    card = card
        .child(kv_row(
            t.t("task.task-piece-length"),
            bytes_to_size(task.piece_length),
            false,
            None,
            palette,
            cx,
        ))
        .child(kv_row(
            t.t("task.task-num-pieces"),
            task.num_pieces.to_string(),
            false,
            None,
            palette,
            cx,
        ))
        .child(kv_row(
            t.t("task.task-bittorrent-creation-date"),
            format_epoch_local(task.creation_date).unwrap_or_else(|| "—".to_string()),
            false,
            None,
            palette,
            cx,
        ))
        .child(kv_row(
            t.t("task.task-bittorrent-comment"),
            task.comment.clone().unwrap_or_else(|| "—".to_string()),
            false,
            None,
            palette,
            cx,
        ));
    v_flex()
        .gap(gap::PEER)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_size(sp(12.5))
                .font_semibold()
                .text_color(palette.text_1)
                .child(
                    Icon::new(IconName::Magnet)
                        .size(px(14.))
                        .text_color(palette.primary),
                )
                .child(t.t("task.task-bittorrent-info")),
        )
        .child(card)
}

fn render_error_row(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Option<Div> {
    let msg = task.display_error_message(t);
    let code = task.error_code.as_deref().unwrap_or("");
    if code.is_empty() && msg.is_none() {
        return None;
    }
    let text = match (code.is_empty(), msg) {
        (false, Some(m)) => format!("{code} {m}"),
        (false, None) => code.to_string(),
        (true, Some(m)) => m,
        (true, None) => String::new(),
    };
    let doc_url = (code.len() == 3 && code != "000" && code.bytes().all(|b| b.is_ascii_digit()))
        .then(|| format!("https://risuko.app/docs/reference/error-codes#{code}"));
    Some(
        h_flex()
            .flex_row_dir(cx)
            .items_start()
            .justify_between()
            .gap(gap::GROUP)
            .text_size(sp(12.))
            .child(
                div()
                    .text_color(palette.text_3)
                    .flex_shrink_0()
                    .child(t.t("task.task-error-info")),
            )
            .child(
                items_flex_end(v_flex(), cx)
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .w_full()
                            .text_end(cx)
                            .text_color(palette.danger)
                            .child(paragraph(text)),
                    )
                    .when_some(doc_url, |el, url| {
                        el.child(
                            UiBtn::new("detail-error-ref", t.t("task.open-error-code-reference"))
                                .size(BtnSize::Xs)
                                .icon(IconName::ExternalLink)
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    toast::open_url(&url, &this.core.i18n(), w, cx);
                                }))
                                .render(palette, cx),
                        )
                    }),
            ),
    )
}

fn render_schedule_countdown(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Option<Div> {
    let start_at = task.status.scheduled_start()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let remain = start_at.checked_sub(now).filter(|&r| r > 0)?;
    let dur = format_duration_localized(remain, t);
    Some(
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .bg(palette.status_scheduled.opacity(0.12))
            .text_size(sp(12.))
            .font_medium()
            .text_color(palette.status_scheduled)
            .child(Icon::new(IconName::Clock).size(px(13.)))
            .child(t.t_args("task.starting-after", &[("duration", &dur)])),
    )
}

fn append_optional_general_rows(
    mut info: Div,
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    if let Some(kad) = &task.ed2k_kad {
        let key = format!("task.ed2k-kad-state-{}", kad.state);
        let label = t.t(&key);
        let mut text = if label == key {
            kad.state.clone()
        } else {
            label
        };
        if let Some(src) = kad.discovered_sources {
            text.push_str(&format!(
                " · {}",
                t.t_args("task.ed2k-kad-sources", &[("count", &src.to_string())])
            ));
        }
        if let Some(nodes) = kad.queried_nodes {
            text.push_str(&format!(
                " · {}",
                t.t_args("task.ed2k-kad-nodes", &[("count", &nodes.to_string())])
            ));
        }
        info = info.child(kv_row(
            t.t("task.ed2k-kad-status"),
            text,
            false,
            None,
            palette,
            cx,
        ));
    }
    if let Some(when) = format_epoch_local(task.status.scheduled_start()) {
        info = info.child(kv_row(
            t.t("task.schedule-start-at"),
            when,
            false,
            None,
            palette,
            cx,
        ));
    }
    if let Some(warning) = &task.warning {
        info = info.child(kv_row(
            t.t("task.task-warning"),
            warning.details(t),
            false,
            None,
            palette,
            cx,
        ));
    }
    if let Some(err_row) = render_error_row(task, t, palette, cx) {
        info = info.child(err_row);
    }
    info
}

pub(super) fn render_general(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<TaskDetailPanel>,
) -> Div {
    let reveal_path = task
        .primary_path
        .clone()
        .unwrap_or_else(|| task.dir.clone());
    let reveal_click = reveal_path.clone();
    let fallback_dir = (!task.dir.is_empty()).then(|| task.dir.clone());
    let base_info = card_box(palette)
        .gap(gap::PEER)
        .child(kv_row(
            t.t("task.task-gid"),
            task.gid.clone(),
            true,
            None,
            palette,
            cx,
        ))
        .child(kv_row(
            t.t("task.task-name"),
            if task.name.is_empty() {
                t.t("task.get-task-name")
            } else {
                task.name.clone()
            },
            false,
            None,
            palette,
            cx,
        ))
        .child(kv_row_trunc(
            "detail-dir-path",
            t.t("task.task-dir"),
            reveal_path.clone(),
            (!reveal_path.is_empty()).then(|| {
                IconBtn::new("detail-reveal-dir", IconName::Folder)
                    .size_px(24., 12.)
                    .tooltip(t.t("task.show-in-folder"))
                    .on_click(cx.listener(move |this, _, w, cx| {
                        toast::reveal_folder_with_fallback(
                            &reveal_click,
                            fallback_dir.as_deref(),
                            &this.core.i18n(),
                            w,
                            cx,
                        );
                    }))
                    .render(palette)
            }),
            palette,
            cx,
        ))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .text_size(sp(12.))
                .child(
                    div()
                        .text_color(palette.text_3)
                        .child(t.t("task.task-status")),
                )
                .child(pill_badge(
                    task.status.badge_text(),
                    task.status.dot_color(&palette),
                    task.status.dot_color(&palette).opacity(0.12),
                )),
        );
    let info = append_optional_general_rows(base_info, task, t, palette, cx);

    let mut col = v_flex()
        .gap(gap::GROUP)
        .child(render_stats_grid(task, t, palette, cx))
        .child(info);
    if let Some(banner) = render_schedule_countdown(task, t, palette, cx) {
        col = col.child(banner);
    }
    if task.is_bt {
        col = col.child(render_bt_card(task, t, palette, cx));
    }
    col
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_check_does_not_make_a_download_look_smaller() {
        let mut task = json!({
            "gid": "g",
            "status": "active",
            "totalLength": "200",
            "completedLength": "50"
        });
        assert_eq!(size_text(&TaskItem::from_value(&task)), "50 B / 200 B");
        task["verifiedLength"] = json!("10");
        assert_eq!(size_text(&TaskItem::from_value(&task)), "200 B");
    }
}
