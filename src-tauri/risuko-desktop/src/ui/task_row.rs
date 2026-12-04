use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{bytes_to_size, format_eta};
use serde_json::Value;

use super::theme::RisukoPalette;
use super::{
    status_accent, task_gid, task_name, task_progress, task_protocol_label, task_status, task_u64,
    TaskDensity, UiActionArg, UiActionArg2,
};

pub struct TaskRowCallbacks {
    pub on_select: UiActionArg2<String, bool>,
    pub on_open_detail: UiActionArg<String>,
    pub on_toggle_pause: UiActionArg2<String, String>,
    pub on_delete: UiActionArg2<String, bool>,
    pub on_restart: UiActionArg<String>,
    pub on_open_file: UiActionArg<String>,
    pub on_reveal_folder: UiActionArg<String>,
    pub on_edit: UiActionArg<String>,
    pub on_toggle_expand: UiActionArg<String>,
    pub on_move_up: UiActionArg<String>,
    pub on_move_down: UiActionArg<String>,
}

pub fn render_task_row(
    task: &Value,
    selected: bool,
    expanded: bool,
    density: TaskDensity,
    t: &I18n,
    palette: RisukoPalette,
    cb: &TaskRowCallbacks,
) -> impl IntoElement {
    let gid = task_gid(task).to_string();
    let status = task_status(task).to_string();
    let name = task_name(task);
    let total = task_u64(task, "totalLength");
    let completed = task_u64(task, "completedLength");
    let dl_speed = task_u64(task, "downloadSpeed");
    let ul_speed = task_u64(task, "uploadSpeed");
    let progress = task_progress(task);
    let proto = task_protocol_label(task);
    let accent = status_accent(&status, palette.is_dark);
    let files = task
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mirrors_count = files
        .first()
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let expandable = files.len() > 1 || mirrors_count > 1;
    let error_msg = task
        .get("errorMessage")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let eta = if status == "active" && dl_speed > 0 && total > completed {
        format_eta(total - completed, dl_speed)
    } else {
        String::new()
    };

    let row_bg = if selected {
        palette.surface_2
    } else {
        palette.bg
    };
    let border_col = if selected {
        palette.primary
    } else {
        palette.border
    };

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
    let gid_del = gid.clone();
    let on_del = cb.on_delete.clone();
    let gid_rst = gid.clone();
    let on_rst = cb.on_restart.clone();
    let gid_rev = gid.clone();
    let on_rev = cb.on_reveal_folder.clone();
    let gid_edit = gid.clone();
    let on_edit = cb.on_edit.clone();
    let gid_exp = gid.clone();
    let on_exp = cb.on_toggle_expand.clone();
    let gid_up = gid.clone();
    let on_up = cb.on_move_up.clone();
    let gid_dn = gid.clone();
    let on_dn = cb.on_move_down.clone();

    let is_active = status == "active" || status == "waiting";
    let is_complete = status == "complete";
    let is_error = status == "error";
    let pad_y = match density {
        TaskDensity::Compact => px(8.),
        TaskDensity::Card => px(12.),
    };

    let pct_width = (progress * 100.0).clamp(0.0, 100.0);

    let mut card = v_flex()
        .id(SharedString::from(format!("task-row-{gid}")))
        .w_full()
        .px_3()
        .py(pad_y)
        .rounded_lg()
        .bg(row_bg)
        .border_1()
        .border_color(border_col)
        .hover(|s| s.bg(palette.surface_1))
        .gap_1p5()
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
        })
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .when(expandable, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("exp-{gid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .on_click(move |_, window, cx| {
                                        on_exp(gid_exp.clone(), window, cx)
                                    }),
                            )
                        })
                        .child(
                            div()
                                .px_1p5()
                                .py_0p5()
                                .rounded_sm()
                                .bg(palette.surface_2)
                                .text_xs()
                                .font_medium()
                                .text_color(accent)
                                .child(proto),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .text_sm()
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(name),
                        ),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .when(status == "waiting" || status == "paused", |row| {
                            row.child(
                                Button::new(SharedString::from(format!("up-{gid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ArrowUp)
                                    .on_click(move |_, window, cx| {
                                        on_up(gid_up.clone(), window, cx)
                                    }),
                            )
                            .child(
                                Button::new(SharedString::from(format!("dn-{gid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::ArrowDown)
                                    .on_click(move |_, window, cx| {
                                        on_dn(gid_dn.clone(), window, cx)
                                    }),
                            )
                        })
                        .when(!is_complete && !is_error, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("toggle-{gid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(if is_active {
                                        IconName::Pause
                                    } else {
                                        IconName::Play
                                    })
                                    .on_click(move |_, window, cx| {
                                        on_pause(
                                            gid_pause.clone(),
                                            status_pause.clone(),
                                            window,
                                            cx,
                                        );
                                    }),
                            )
                        })
                        .when(is_error || is_complete, |row| {
                            row.child(
                                Button::new(SharedString::from(format!("restart-{gid}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::RotateCw)
                                    .on_click(move |_, window, cx| {
                                        on_rst(gid_rst.clone(), window, cx)
                                    }),
                            )
                        })
                        .child(
                            Button::new(SharedString::from(format!("folder-{gid}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::FolderOpen)
                                .on_click(move |_, window, cx| on_rev(gid_rev.clone(), window, cx)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("edit-{gid}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Pencil)
                                .on_click(move |_, window, cx| {
                                    on_edit(gid_edit.clone(), window, cx)
                                }),
                        )
                        .child(
                            Button::new(SharedString::from(format!("detail-{gid}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Info)
                                .on_click(move |_, window, cx| on_det(gid_det.clone(), window, cx)),
                        )
                        .child(
                            Button::new(SharedString::from(format!("delete-{gid}")))
                                .ghost()
                                .xsmall()
                                .icon(IconName::Trash)
                                .on_click(move |ev, window, cx| {
                                    on_del(gid_del.clone(), ev.modifiers().shift, window, cx);
                                }),
                        ),
                ),
        )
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
                        .w(gpui_kit::relative(pct_width / 100.0))
                        .bg(accent),
                ),
        )
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .text_xs()
                .text_color(palette.text_2)
                .child(
                    h_flex()
                        .gap_3()
                        .child(format!(
                            "{} / {}",
                            bytes_to_size(completed),
                            if total > 0 {
                                bytes_to_size(total)
                            } else {
                                "—".to_string()
                            }
                        ))
                        .child(format!("{:.1}%", pct_width))
                        .when(!eta.is_empty(), |el| el.child(format!("ETA {eta}")))
                        .when_some(error_msg, |el, msg| {
                            el.child(div().text_color(palette.danger).child(msg))
                        }),
                )
                .child(
                    h_flex()
                        .gap_3()
                        .when(dl_speed > 0, |el| {
                            el.child(
                                div()
                                    .text_color(palette.primary)
                                    .child(format!("↓ {}/s", bytes_to_size(dl_speed))),
                            )
                        })
                        .when(ul_speed > 0, |el| {
                            el.child(
                                div()
                                    .text_color(palette.success)
                                    .child(format!("↑ {}/s", bytes_to_size(ul_speed))),
                            )
                        })
                        .child(status_label(&status, t)),
                ),
        );

    if expanded && expandable {
        let mut sub = v_flex()
            .mt_1()
            .pt_1p5()
            .border_t_1()
            .border_color(palette.border)
            .gap_1();
        if files.len() > 1 {
            for f in files.iter().take(12) {
                let fp = f.get("path").and_then(Value::as_str).unwrap_or("");
                let len = task_u64(f, "length");
                let done = task_u64(f, "completedLength");
                sub = sub.child(
                    h_flex()
                        .justify_between()
                        .text_xs()
                        .text_color(palette.text_2)
                        .child(
                            div().overflow_hidden().child(
                                std::path::Path::new(fp)
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or(fp)
                                    .to_string(),
                            ),
                        )
                        .child(format!("{} / {}", bytes_to_size(done), bytes_to_size(len))),
                );
            }
            if files.len() > 12 {
                sub = sub.child(
                    div()
                        .text_xs()
                        .text_color(palette.text_2)
                        .child(format!("+{} more files", files.len() - 12)),
                );
            }
        } else if let Some(uris) = files
            .first()
            .and_then(|f| f.get("uris"))
            .and_then(Value::as_array)
        {
            for u in uris.iter().take(6) {
                let uri = u.get("uri").and_then(Value::as_str).unwrap_or("");
                let st = u.get("status").and_then(Value::as_str).unwrap_or("waiting");
                sub = sub.child(
                    h_flex()
                        .justify_between()
                        .text_xs()
                        .text_color(palette.text_2)
                        .child(div().overflow_hidden().child(uri.to_string()))
                        .child(st.to_string()),
                );
            }
        }
        card = card.child(sub);
    }

    card
}

fn status_label(status: &str, t: &I18n) -> String {
    match status {
        "active" => t.t("task.active"),
        "waiting" => t.t("task.waiting"),
        "paused" => t.t("task.paused"),
        "complete" => t.t("task.stopped"),
        "error" => t.t("task.error"),
        "removed" => t.t("task.removed"),
        other => other.to_string(),
    }
}
