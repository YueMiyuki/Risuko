use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{bytes_to_size, format_eta};
use serde_json::Value;

use super::motion::{inline_presence, pulsing_dot, smooth_f32};
use super::theme::RisukoPalette;
use super::{
    status_bar_color, status_dot_color, task_copy_uri, task_gid, task_is_bt, task_is_seeding,
    task_name, task_primary_path, task_progress, task_status, task_tag, task_u64, TaskDensity,
    UiActionArg, UiActionArg2,
};

pub struct TaskRowCallbacks {
    pub on_select: UiActionArg2<String, bool>,
    pub on_open_detail: UiActionArg<String>,
    pub on_toggle_pause: UiActionArg2<String, String>,
    pub on_stop_seeding: UiActionArg<String>,
    pub on_delete: UiActionArg2<String, bool>,
    pub on_restart: UiActionArg<String>,
    pub on_open_file: UiActionArg<String>,
    pub on_reveal_folder: UiActionArg<String>,
    pub on_copy_link: UiActionArg<String>,
    pub on_edit: UiActionArg<String>,
    pub on_schedule: UiActionArg<String>,
    pub on_toggle_files: UiActionArg<String>,
    pub on_move_up: UiActionArg<String>,
    pub on_move_down: UiActionArg<String>,
}

fn action_icon_btn(
    id: SharedString,
    icon: IconName,
    palette: RisukoPalette,
    danger: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .w(px(24.))
        .h(px(24.))
        .rounded(px(6.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(palette.text_2)
        .hover(move |s| {
            s.bg(palette.surface_2).text_color(if danger {
                palette.danger
            } else {
                palette.text_1
            })
        })
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(Icon::new(icon).size(px(13.5)))
}

#[allow(clippy::too_many_arguments)]
pub fn render_task_row(
    task: &Value,
    selected: bool,
    files_collapsed: bool,
    can_reorder: bool,
    density: TaskDensity,
    t: &I18n,
    palette: RisukoPalette,
    cb: &TaskRowCallbacks,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let gid = task_gid(task).to_string();
    let status = task_status(task).to_string();
    let name = task_name(task);
    let total = task_u64(task, "totalLength");
    let completed = task_u64(task, "completedLength");
    let dl_speed = task_u64(task, "downloadSpeed");
    let ul_speed = task_u64(task, "uploadSpeed");
    let connections = task_u64(task, "connections");
    let seeders = task_u64(task, "numSeeders");
    let is_bt = task_is_bt(task);
    let is_seeding = task_is_seeding(task);
    let progress = task_progress(task);
    let anim_progress = smooth_f32(
        SharedString::from(format!("prog-{gid}")),
        progress,
        200,
        window,
        cx,
    )
    .clamp(0.0, 1.0);

    let dot_color = status_dot_color(task, &palette);
    let bar_color = status_bar_color(task, &palette);
    let tag = task_tag(task).map(str::to_string);
    let has_path = task_primary_path(task).is_some();
    let copy_uri = task_copy_uri(task);
    let files = task
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mirrors = files
        .first()
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let error_msg = task
        .get("errorMessage")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let scheduled_at = format_scheduled_start(task, now_secs);

    let eta = if status == "active" && dl_speed > 0 && total > completed {
        format_eta(total - completed, dl_speed)
    } else {
        String::new()
    };

    let group_name = SharedString::from(format!("task-grp-{gid}"));
    let gid_sel = gid.clone();
    let on_sel = cb.on_select.clone();
    let gid_dbl = gid.clone();
    let status_dbl = status.clone();
    let on_open_dbl = cb.on_open_file.clone();
    let on_toggle_dbl = cb.on_toggle_pause.clone();
    let gid_det = gid.clone();
    let on_det = cb.on_open_detail.clone();
    let gid_pause = gid.clone();
    let status_pause = status.clone();
    let on_pause = cb.on_toggle_pause.clone();
    let gid_seed = gid.clone();
    let on_stop_seed = cb.on_stop_seeding.clone();
    let gid_del = gid.clone();
    let on_del = cb.on_delete.clone();
    let gid_rst = gid.clone();
    let on_rst = cb.on_restart.clone();
    let gid_rev = gid.clone();
    let on_rev = cb.on_reveal_folder.clone();
    let gid_copy = copy_uri.clone();
    let on_copy = cb.on_copy_link.clone();
    let gid_edit = gid.clone();
    let on_edit = cb.on_edit.clone();
    let gid_sched = gid.clone();
    let on_sched = cb.on_schedule.clone();
    let gid_files = gid.clone();
    let on_files = cb.on_toggle_files.clone();
    let gid_up = gid.clone();
    let on_up = cb.on_move_up.clone();
    let gid_dn = gid.clone();
    let on_dn = cb.on_move_down.clone();

    let is_active = status == "active";
    let is_waiting_or_paused = status == "waiting" || status == "paused";
    let is_scheduled = status == "scheduled";
    let is_finished = status == "complete" || status == "error" || status == "removed";
    let pct_text = if total == 0 && status != "complete" {
        "0%".to_string()
    } else {
        format!("{:.1}%", (progress * 100.0).clamp(0.0, 100.0))
    };

    let dot = pulsing_dot(
        div()
            .w(px(8.))
            .h(px(8.))
            .rounded_full()
            .bg(dot_color)
            .flex_shrink_0(),
        SharedString::from(format!("dot-{gid}")),
        is_active && (dl_speed > 0 || ul_speed > 0),
        cx,
    );

    let mut actions = h_flex()
        .h(px(18.))
        .items_center()
        .gap(px(1.))
        .flex_shrink_0()
        .opacity(0.0)
        .group_hover(group_name.clone(), |s| s.opacity(1.0));

    if is_seeding {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("stop-seed-{gid}")),
            IconName::Square,
            palette,
            false,
            move |_, window, cx| on_stop_seed(gid_seed.clone(), window, cx),
        ));
    } else if is_active {
        let g = gid_pause.clone();
        let st = status_pause.clone();
        let cb_p = on_pause.clone();
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("pause-{gid}")),
            IconName::Pause,
            palette,
            false,
            move |_, window, cx| cb_p(g.clone(), st.clone(), window, cx),
        ));
    } else if is_waiting_or_paused || is_scheduled {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("resume-{gid}")),
            IconName::Play,
            palette,
            false,
            move |_, window, cx| on_pause(gid_pause.clone(), status_pause.clone(), window, cx),
        ));
    } else if is_finished {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("restart-{gid}")),
            IconName::RotateCcw,
            palette,
            false,
            move |_, window, cx| on_rst(gid_rst.clone(), window, cx),
        ));
    }

    if is_active || is_waiting_or_paused {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("edit-{gid}")),
            IconName::Pencil,
            palette,
            false,
            move |_, window, cx| on_edit(gid_edit.clone(), window, cx),
        ));
    }

    if (is_waiting_or_paused || is_scheduled) && !is_bt {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("sched-{gid}")),
            IconName::Clock,
            palette,
            false,
            move |_, window, cx| on_sched(gid_sched.clone(), window, cx),
        ));
    }

    actions = actions.child(action_icon_btn(
        SharedString::from(format!("delete-{gid}")),
        IconName::Trash,
        palette,
        true,
        move |ev, window, cx| on_del(gid_del.clone(), ev.modifiers().shift, window, cx),
    ));

    if has_path {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("folder-{gid}")),
            IconName::Folder,
            palette,
            false,
            move |_, window, cx| on_rev(gid_rev.clone(), window, cx),
        ));
    }

    if let Some(uri) = gid_copy {
        actions = actions.child(action_icon_btn(
            SharedString::from(format!("copy-{gid}")),
            IconName::Link,
            palette,
            false,
            move |_, window, cx| on_copy(uri.clone(), window, cx),
        ));
    }

    actions = actions.child(action_icon_btn(
        SharedString::from(format!("detail-{gid}")),
        IconName::Info,
        palette,
        false,
        move |_, window, cx| on_det(gid_det.clone(), window, cx),
    ));

    let progress_indent = if can_reorder { px(24.) } else { px(18.) };

    let mut row = v_flex()
        .id(SharedString::from(format!("task-row-{gid}")))
        .group(group_name.clone())
        .w_full()
        .flex_shrink_0()
        .cursor_pointer()
        .on_click(move |ev, window, cx| {
            if ev.click_count() >= 2 {
                if status_dbl == "complete" {
                    on_open_dbl(gid_dbl.clone(), window, cx);
                } else {
                    on_toggle_dbl(gid_dbl.clone(), status_dbl.clone(), window, cx);
                }
            } else {
                on_sel(
                    gid_sel.clone(),
                    ev.modifiers().shift || ev.modifiers().platform || ev.modifiers().control,
                    window,
                    cx,
                );
            }
        });

    row = match density {
        TaskDensity::Compact => row
            .py(px(10.))
            .px(px(8.))
            .mx(px(-8.))
            .mb(px(8.))
            .border_b_1()
            .border_color(palette.border)
            .bg(if selected {
                palette.primary_soft
            } else {
                gpui_kit::transparent_black()
            })
            .when(selected, |el| el.rounded(px(6.)))
            .when(!selected, |el| {
                el.hover(|s| s.bg(palette.surface_1).rounded(px(6.)))
            }),
        TaskDensity::Card => row
            .px(px(14.))
            .py(px(12.))
            .mb(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(if selected {
                palette.primary_selected_border
            } else {
                palette.border
            })
            .bg(if selected {
                palette.primary_soft
            } else {
                palette.surface_1
            })
            .when(!selected, |el| {
                el.hover(|s| s.border_color(palette.border_strong))
            }),
    };

    row = row
        .child(
            h_flex()
                .h(px(18.))
                .items_center()
                .gap(px(10.))
                .when(can_reorder, |el| {
                    el.child(
                        h_flex()
                            .id(SharedString::from(format!("drag-{gid}")))
                            .w(px(14.))
                            .items_center()
                            .justify_center()
                            .text_color(palette.text_3)
                            .opacity(0.0)
                            .group_hover(group_name.clone(), |s| s.opacity(0.55))
                            .on_click(move |ev, window, cx| {
                                cx.stop_propagation();
                                if ev.modifiers().shift {
                                    on_dn(gid_dn.clone(), window, cx);
                                } else {
                                    on_up(gid_up.clone(), window, cx);
                                }
                            })
                            .child(Icon::new(IconName::GripVertical).size(px(14.))),
                    )
                })
                .child(dot)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .truncate()
                        .child(name),
                )
                .when_some(tag, |el, tag_label| {
                    el.child(
                        div()
                            .h(px(18.))
                            .px(px(6.))
                            .rounded(px(4.))
                            .bg(palette.primary_soft)
                            .flex()
                            .items_center()
                            .text_size(px(10.5))
                            .text_color(palette.primary)
                            .child(tag_label),
                    )
                })
                .child(actions),
        )
        .child(
            v_flex()
                .pl(progress_indent)
                .mt(px(7.))
                .gap(px(7.))
                .child(
                    div()
                        .w_full()
                        .h(px(4.))
                        .rounded_full()
                        .bg(palette.surface_2)
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .rounded_full()
                                .w(gpui_kit::relative(anim_progress))
                                .bg(bar_color),
                        ),
                )
                .child(
                    h_flex()
                        .h(px(16.))
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .text_size(px(11.5))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(palette.text_2)
                                        .child(pct_text),
                                )
                                .child(div().text_color(palette.text_3).child(format!(
                                    "{} / {}",
                                    bytes_to_size(completed),
                                    if total > 0 {
                                        bytes_to_size(total)
                                    } else {
                                        "—".to_string()
                                    }
                                )))
                                .when_some(scheduled_at, |el, when| {
                                    el.when(is_scheduled, |el| {
                                        el.child(
                                            div().text_color(palette.status_scheduled).child(when),
                                        )
                                    })
                                })
                                .when_some(error_msg, |el, msg| {
                                    el.child(div().text_color(palette.danger).truncate().child(msg))
                                }),
                        )
                        .when(is_active, |el| {
                            el.child(
                                h_flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .text_color(palette.text_2)
                                    .flex_shrink_0()
                                    .when(ul_speed > 0 || is_bt, |r| {
                                        r.child(format!("↑ {}/s", bytes_to_size(ul_speed)))
                                    })
                                    .child(format!("↓ {}/s", bytes_to_size(dl_speed)))
                                    .when(!eta.is_empty(), |r| {
                                        r.child(format!("{} {eta}", t.t("task.remaining-prefix")))
                                    })
                                    .when(is_bt, |r| {
                                        r.child(
                                            h_flex()
                                                .items_center()
                                                .gap(px(3.))
                                                .child(
                                                    Icon::new(IconName::Magnet)
                                                        .size(px(11.))
                                                        .text_color(palette.text_3),
                                                )
                                                .child(seeders.to_string()),
                                        )
                                    })
                                    .child(
                                        h_flex()
                                            .items_center()
                                            .gap(px(3.))
                                            .child(
                                                Icon::new(IconName::Network)
                                                    .size(px(11.))
                                                    .text_color(palette.text_3),
                                            )
                                            .child(connections.to_string()),
                                    ),
                            )
                        }),
                ),
        );

    if files.len() > 1 {
        let mut sub = v_flex()
            .pl(progress_indent)
            .mt(px(8.))
            .pt(px(6.))
            .border_t_1()
            .border_color(palette.border)
            .gap(px(4.))
            .child(
                h_flex()
                    .id(SharedString::from(format!("bt-files-toggle-{gid}")))
                    .items_center()
                    .gap(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.))
                    .text_color(palette.text_3)
                    .hover(|s| s.text_color(palette.text_2))
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        on_files(gid_files.clone(), window, cx);
                    })
                    .child(
                        Icon::new(if files_collapsed {
                            IconName::ChevronRight
                        } else {
                            IconName::ChevronDown
                        })
                        .size(px(12.)),
                    )
                    .child(t.t_args(
                        "task.bt-files-count",
                        &[("count", &files.len().to_string())],
                    )),
            );
        let files_sample = inline_presence(
            SharedString::from(format!("bt-files-{gid}")),
            !files_collapsed,
            150,
            110,
            window,
            cx,
        );
        if files_sample.should_render() {
            let p = files_sample.progress.clamp(0.0, 1.0);
            let mut list_col = v_flex()
                .relative()
                .top(px((1.0 - p) * -2.0))
                .opacity(p)
                .gap(px(4.));
            for f in files.iter().take(12) {
                let fp = f.get("path").and_then(Value::as_str).unwrap_or("");
                let len = task_u64(f, "length");
                let done = task_u64(f, "completedLength");
                let f_pct = if len > 0 {
                    (done as f32 / len as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                list_col = list_col.child(
                    v_flex()
                        .gap(px(2.))
                        .child(
                            h_flex()
                                .justify_between()
                                .gap(px(8.))
                                .text_size(px(11.))
                                .text_color(palette.text_2)
                                .child(
                                    div().flex_1().min_w_0().truncate().child(
                                        std::path::Path::new(fp)
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or(fp)
                                            .to_string(),
                                    ),
                                )
                                .child(div().text_color(palette.text_3).flex_shrink_0().child(
                                    format!("{} / {}", bytes_to_size(done), bytes_to_size(len)),
                                )),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(2.))
                                .rounded_full()
                                .bg(palette.surface_2)
                                .overflow_hidden()
                                .child(div().h_full().w(gpui_kit::relative(f_pct)).bg(bar_color)),
                        ),
                );
            }
            sub = sub.child(list_col);
        }
        row = row.child(sub);
    } else if selected && mirrors.len() > 1 {
        let mut sub = v_flex()
            .pl(progress_indent)
            .mt(px(8.))
            .pt(px(6.))
            .border_t_1()
            .border_color(palette.border)
            .gap(px(3.))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_3)
                    .child(t.t_args(
                        "task.mirror-sources",
                        &[("count", &mirrors.len().to_string())],
                    )),
            );
        for u in mirrors.iter().take(6) {
            let uri = u.get("uri").and_then(Value::as_str).unwrap_or("");
            let st = u.get("status").and_then(Value::as_str).unwrap_or("waiting");
            sub = sub.child(
                h_flex()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(palette.text_2)
                    .child(div().flex_1().min_w_0().truncate().child(uri.to_string()))
                    .child(div().text_color(palette.text_3).child(st.to_string())),
            );
        }
        row = row.child(sub);
    }

    row
}

fn format_epoch_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02} UTC")
}

fn format_scheduled_start(task: &Value, now_secs: u64) -> Option<String> {
    let start_at = task_u64(task, "startAt");
    if start_at > 0 {
        let formatted = format_epoch_utc(start_at);
        if start_at > now_secs {
            return Some(format!(
                "{formatted} ({})",
                format_eta(start_at - now_secs, 1)
            ));
        }
        return Some(formatted);
    }
    task.get("scheduledAt")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_start_at_epoch_seconds() {
        assert_eq!(format_epoch_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_epoch_utc(1_709_251_200), "2024-03-01 00:00 UTC");
        assert_eq!(format_epoch_utc(1_709_164_800), "2024-02-29 00:00 UTC");
        let task = json!({ "startAt": "1709251200" });
        assert_eq!(
            format_scheduled_start(&task, 1_709_247_600).as_deref(),
            Some("2024-03-01 00:00 UTC (1h 0m)")
        );
        assert_eq!(
            format_scheduled_start(&task, 1_709_251_200).as_deref(),
            Some("2024-03-01 00:00 UTC")
        );
    }
}
