use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    canvas, div, point, px, rgb, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    PathBuilder, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{RisukoCore, TaskDetailSnapshot};
use serde_json::{Map, Value};

use crate::shell::os_services;

use super::motion::{mo_enter, segmented_pill_overlay, EnterPreset};
use super::theme::RisukoPalette;
use super::{
    copy_to_clipboard, run_on_core, status_bar_color, status_dot_color, task_copy_uri, task_gid,
    task_is_bt, task_is_seeding, task_name, task_primary_path, task_progress, task_status,
    task_u64, BoxUiAction,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetailTab {
    General,
    Activity,
    Trackers,
    Peers,
    Files,
}

pub struct TaskDetailPanel {
    core: Arc<RisukoCore>,
    gid: String,
    tab: DetailTab,
    snapshot: Option<TaskDetailSnapshot>,
    initial_file_indices: BTreeSet<usize>,
    selected_file_indices: BTreeSet<usize>,
    status_notice: Option<String>,
    inline_mode: bool,
    poll_running: bool,
    on_close: BoxUiAction,
    on_mutated: BoxUiAction,
}

impl TaskDetailPanel {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
        on_mutated: impl Fn(&mut Window, &mut gpui_kit::App) + 'static,
    ) -> Self {
        let mut panel = Self {
            core,
            gid,
            tab: DetailTab::General,
            snapshot: None,
            initial_file_indices: BTreeSet::new(),
            selected_file_indices: BTreeSet::new(),
            status_notice: None,
            inline_mode: false,
            poll_running: false,
            on_close: Box::new(on_close),
            on_mutated: Box::new(on_mutated),
        };
        panel.refresh(window, cx);
        panel
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active = self
            .snapshot
            .as_ref()
            .is_some_and(|s| matches!(task_status(&s.task), "active" | "waiting"));
        if self.poll_running || !active {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let keep_going = this
                .update_in(cx, |panel, window, cx| {
                    let active = panel
                        .snapshot
                        .as_ref()
                        .is_some_and(|s| matches!(task_status(&s.task), "active" | "waiting"));
                    if active {
                        panel.refresh(window, cx);
                        true
                    } else {
                        panel.poll_running = false;
                        false
                    }
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    pub fn set_inline_mode(&mut self, inline: bool) {
        self.inline_mode = inline;
    }

    pub fn gid(&self) -> &str {
        &self.gid
    }

    pub fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gid = self.gid.clone();
        let rx = run_on_core(
            &self.core,
            |core| async move { core.task_detail(&gid).await },
        );
        cx.spawn_in(window, async move |this, cx| match rx.await {
            Ok(Ok(snap)) => {
                let _ = this.update_in(cx, |panel, window, cx| {
                    if panel.snapshot.is_none() {
                        if let Some(files) = snap.task.get("files").and_then(Value::as_array) {
                            panel.selected_file_indices.clear();
                            for (i, f) in files.iter().enumerate() {
                                let sel = f
                                    .get("selected")
                                    .and_then(Value::as_str)
                                    .map(|s| s == "true")
                                    .or_else(|| f.get("selected").and_then(Value::as_bool))
                                    .unwrap_or(true);
                                if sel {
                                    panel.selected_file_indices.insert(i + 1);
                                }
                            }
                            panel.initial_file_indices = panel.selected_file_indices.clone();
                        }
                    }
                    panel.snapshot = Some(snap);
                    panel.ensure_active_poll(window, cx);
                    cx.notify();
                });
            }
            Ok(Err(_)) => {
                let _ = this.update_in(cx, |panel, window, cx| {
                    panel.snapshot = None;
                    panel.poll_running = false;
                    (panel.on_close)(window, cx);
                    cx.notify();
                });
            }
            Err(_) => {}
        })
        .detach();
    }

    fn files_dirty(&self) -> bool {
        self.selected_file_indices != self.initial_file_indices
    }

    fn toggle_category(&mut self, exts: &[&str], cx: &mut Context<Self>) {
        let Some(files) = self
            .snapshot
            .as_ref()
            .and_then(|s| s.task.get("files"))
            .and_then(Value::as_array)
        else {
            return;
        };
        let matching: Vec<usize> = files
            .iter()
            .enumerate()
            .filter_map(|(i, f)| {
                let p = f.get("path").and_then(Value::as_str).unwrap_or("");
                let ext = Path::new(p)
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                    .unwrap_or_default();
                exts.contains(&ext.as_str()).then_some(i + 1)
            })
            .collect();
        if matching.is_empty() {
            return;
        }
        let all_selected = matching
            .iter()
            .all(|idx| self.selected_file_indices.contains(idx));
        if all_selected {
            for idx in matching {
                self.selected_file_indices.remove(&idx);
            }
        } else {
            for idx in matching {
                self.selected_file_indices.insert(idx);
            }
        }
        cx.notify();
    }

    fn apply_file_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_file_indices.is_empty() {
            self.status_notice = Some(self.core.i18n().t("task.select-at-least-one"));
            cx.notify();
            return;
        }
        let spec: String = self
            .selected_file_indices
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let mut map = Map::new();
        map.insert("select-file".into(), Value::String(spec));
        let gid = self.gid.clone();
        let rx = run_on_core(&self.core, |core| async move {
            core.change_task_option(&gid, map).await
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |panel, window, cx| {
                match res {
                    Ok(Ok(())) => {
                        panel.initial_file_indices = panel.selected_file_indices.clone();
                        panel.status_notice = Some(panel.core.i18n().t("task.edit-success"));
                        panel.refresh(window, cx);
                        (panel.on_mutated)(window, cx);
                    }
                    Ok(Err(e)) => panel.status_notice = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn status_badge_text(task: &Value) -> &'static str {
    if task_is_seeding(task) {
        return "SEEDING";
    }
    match task_status(task) {
        "active" => "ACTIVE",
        "waiting" => "WAITING",
        "paused" => "PAUSED",
        "complete" => "COMPLETE",
        "error" => "ERROR",
        "scheduled" => "SCHEDULED",
        "removed" => "REMOVED",
        _ => "TASK",
    }
}

fn render_speed_chart(
    dl_hist: &[u64],
    ul_hist: &[u64],
    palette: RisukoPalette,
    t: &risuko_core::i18n::I18n,
) -> impl IntoElement {
    let max_speed = dl_hist
        .iter()
        .chain(ul_hist.iter())
        .copied()
        .max()
        .unwrap_or(0);
    let scale_max = max_speed.max(1024);
    let dl_pts: Vec<u64> = if dl_hist.is_empty() {
        vec![0; 2]
    } else {
        dl_hist.to_vec()
    };
    let ul_pts: Vec<u64> = if ul_hist.is_empty() {
        vec![0; 2]
    } else {
        ul_hist.to_vec()
    };
    let grid_col = palette.border;
    let dl_col: gpui_kit::Hsla = rgb(0x39d353).into();
    let ul_col = palette.primary;

    v_flex()
        .p(px(12.))
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .gap(px(6.))
        .child(
            h_flex()
                .justify_between()
                .items_center()
                .text_size(px(11.))
                .child(
                    div()
                        .font_medium()
                        .text_color(palette.text_2)
                        .child(t.t("task.task-speed-trend-aria-label")),
                )
                .child(
                    h_flex()
                        .gap(px(10.))
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(dl_col))
                                .child(
                                    div()
                                        .text_color(palette.text_3)
                                        .child(format!("{}/s", bytes_to_size(scale_max))),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap(px(4.))
                                .child(div().w(px(7.)).h(px(7.)).rounded_full().bg(ul_col))
                                .child(div().text_color(palette.text_3).child("UL")),
                        ),
                ),
        )
        .child(
            div().w_full().h(px(100.)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, _| {
                        let w = f32::from(bounds.size.width).max(1.0);
                        let h = f32::from(bounds.size.height).max(1.0);
                        for step in [0.0f32, 0.5, 1.0] {
                            let y = bounds.origin.y + px(h * step);
                            let mut grid =
                                PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(3.)]);
                            grid.move_to(point(bounds.origin.x, y));
                            grid.line_to(point(bounds.origin.x + px(w), y));
                            if let Ok(path) = grid.build() {
                                window.paint_path(path, grid_col);
                            }
                        }
                        let draw_line =
                            |series: &[u64], color: gpui_kit::Hsla, window: &mut Window| {
                                if series.len() < 2 {
                                    return;
                                }
                                let mut pb = PathBuilder::stroke(px(1.75));
                                let denom = (series.len() - 1) as f32;
                                for (i, &val) in series.iter().enumerate() {
                                    let x = bounds.origin.x + px(w * (i as f32 / denom));
                                    let norm = (val as f32 / scale_max as f32).clamp(0.0, 1.0);
                                    let y = bounds.origin.y + px(h - norm * (h - 4.0) - 2.0);
                                    if i == 0 {
                                        pb.move_to(point(x, y));
                                    } else {
                                        pb.line_to(point(x, y));
                                    }
                                }
                                if let Ok(path) = pb.build() {
                                    window.paint_path(path, color);
                                }
                            };
                        draw_line(&ul_pts, ul_col, window);
                        draw_line(&dl_pts, dl_col, window);
                    },
                )
                .size_full(),
            ),
        )
        .child(
            h_flex()
                .justify_between()
                .text_size(px(10.))
                .text_color(palette.text_3)
                .child(t.t_args("task.task-speed-time-ago", &[("seconds", "60")]))
                .child(t.t("task.task-speed-now")),
        )
}

impl Render for TaskDetailPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();

        let is_bt = self.snapshot.as_ref().is_some_and(|s| task_is_bt(&s.task));
        if !is_bt && matches!(self.tab, DetailTab::Trackers | DetailTab::Peers) {
            self.tab = DetailTab::General;
        }

        let mut tabs: Vec<(DetailTab, String, IconName)> = vec![
            (
                DetailTab::General,
                t.t("task.detail-tab-general"),
                IconName::Info,
            ),
            (
                DetailTab::Activity,
                t.t("task.detail-tab-activity"),
                IconName::Activity,
            ),
        ];
        if is_bt {
            tabs.push((
                DetailTab::Trackers,
                t.t("task.detail-tab-trackers"),
                IconName::Radar,
            ));
            tabs.push((
                DetailTab::Peers,
                t.t("task.detail-tab-peers"),
                IconName::Users,
            ));
        }
        tabs.push((
            DetailTab::Files,
            t.t("task.detail-tab-files"),
            IconName::Files,
        ));

        let active_tab_idx = tabs
            .iter()
            .position(|(tb, _, _)| *tb == self.tab)
            .unwrap_or(0);
        let mut tab_inner = h_flex().relative().w_full().h_full().child(
            segmented_pill_overlay(
                SharedString::from(format!("detail-tab-pill-{}", tabs.len())),
                active_tab_idx,
                tabs.len(),
                rtl,
                palette.bg,
                px(6.),
                window,
                cx,
            )
            .shadow_xs(),
        );
        for (tb, label, icon) in tabs {
            let active = self.tab == tb;
            tab_inner = tab_inner.child(
                h_flex()
                    .id(SharedString::from(format!("detail-tab-{tb:?}")))
                    .relative()
                    .flex_1()
                    .h_full()
                    .px(px(6.))
                    .rounded(px(6.))
                    .items_center()
                    .justify_center()
                    .gap(px(5.))
                    .cursor_pointer()
                    .when(active, |el| el.text_color(palette.text_1))
                    .when(!active, |el| {
                        el.text_color(palette.text_2)
                            .hover(|s| s.text_color(palette.text_1))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tb;
                        cx.notify();
                    }))
                    .child(Icon::new(icon).size(px(13.)))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_medium()
                            .truncate()
                            .child(label),
                    ),
            );
        }
        let tab_bar = h_flex()
            .mx(px(16.))
            .h(px(36.))
            .p(px(3.))
            .rounded(px(8.))
            .bg(palette.surface_2)
            .child(tab_inner);

        let header_title = self
            .snapshot
            .as_ref()
            .map(|s| task_name(&s.task))
            .unwrap_or_else(|| self.gid.clone());
        let badge_text = self
            .snapshot
            .as_ref()
            .map(|s| status_badge_text(&s.task))
            .unwrap_or("TASK");
        let badge_col = self
            .snapshot
            .as_ref()
            .map(|s| status_dot_color(&s.task, &palette))
            .unwrap_or(palette.text_3);

        let mut body_inner = v_flex()
            .id("detail-body-scroll")
            .flex_1()
            .overflow_y_scroll()
            .p(px(16.))
            .gap(px(12.));

        if let Some(snap) = &self.snapshot {
            let task = &snap.task;
            let total = task_u64(task, "totalLength");
            let done = task_u64(task, "completedLength");
            let dl = task_u64(task, "downloadSpeed");
            let ul = task_u64(task, "uploadSpeed");
            let uploaded = task_u64(task, "uploadLength");
            let conns = task_u64(task, "connections");
            let seeders = task_u64(task, "numSeeders");
            let prog = task_progress(task);
            let bar_col = status_bar_color(task, &palette);
            let dir = task.get("dir").and_then(Value::as_str).unwrap_or("");
            let info_hash = task.get("infoHash").and_then(Value::as_str).unwrap_or("");
            let error_msg = task
                .get("errorMessage")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            match self.tab {
                DetailTab::General => {
                    let stat_grid = v_flex()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.surface_1)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(stat_cell(
                                    &t.t("task.task-file-size"),
                                    &format!("{} / {}", bytes_to_size(done), bytes_to_size(total)),
                                    palette,
                                    true,
                                ))
                                .child(stat_cell(
                                    &t.t("task.task-status"),
                                    &format!("{:.1}%", prog * 100.0),
                                    palette,
                                    false,
                                )),
                        )
                        .child(
                            h_flex()
                                .child(stat_cell(
                                    &t.t("task.task-download-speed"),
                                    &format!("{}/s", bytes_to_size(dl)),
                                    palette,
                                    true,
                                ))
                                .child(stat_cell(
                                    &t.t("task.task-connections"),
                                    &conns.to_string(),
                                    palette,
                                    false,
                                )),
                        );

                    let dir_reveal = task_primary_path(task).unwrap_or_else(|| dir.to_string());
                    let mut general_card = v_flex()
                        .p(px(12.))
                        .rounded(px(8.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(8.))
                        .text_size(px(12.))
                        .child(meta_row(&t.t("task.task-gid"), task_gid(task), palette))
                        .child(meta_row(&t.t("task.task-name"), &header_title, palette))
                        .child(
                            h_flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(88.))
                                        .flex_shrink_0()
                                        .text_color(palette.text_3)
                                        .child(t.t("task.task-dir")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_color(palette.text_1)
                                        .child(dir.to_string()),
                                )
                                .when(!dir_reveal.is_empty(), |row| {
                                    row.child(
                                        h_flex()
                                            .id("detail-reveal-dir")
                                            .w(px(24.))
                                            .h(px(24.))
                                            .rounded(px(6.))
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .text_color(palette.text_2)
                                            .hover(|s| {
                                                s.bg(palette.surface_2).text_color(palette.text_1)
                                            })
                                            .on_click(move |_, _, _| {
                                                let _ = os_services::reveal_in_folder(Path::new(
                                                    &dir_reveal,
                                                ));
                                            })
                                            .child(Icon::new(IconName::Folder).size(px(13.))),
                                    )
                                }),
                        )
                        .child(meta_row(&t.t("task.task-status"), badge_text, palette));

                    if let Some(err) = error_msg {
                        general_card = general_card.child(
                            h_flex()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .w(px(88.))
                                        .flex_shrink_0()
                                        .text_color(palette.text_3)
                                        .child(t.t("task.task-error-info")),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .text_color(palette.danger)
                                        .child(err.to_string()),
                                ),
                        );
                    }

                    body_inner = body_inner.child(stat_grid).child(general_card);

                    if is_bt {
                        let piece_len = task_u64(task, "pieceLength");
                        let num_pieces = task_u64(task, "numPieces");
                        let comment = task
                            .get("bittorrent")
                            .and_then(|b| b.get("comment"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        let hash_copy = info_hash.to_string();
                        let mut bt_card = v_flex()
                            .p(px(12.))
                            .rounded(px(8.))
                            .bg(palette.surface_1)
                            .border_1()
                            .border_color(palette.border)
                            .gap(px(8.))
                            .text_size(px(12.))
                            .child(
                                div()
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child(t.t("task.task-bittorrent-info")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .w(px(88.))
                                            .flex_shrink_0()
                                            .text_color(palette.text_3)
                                            .child(t.t("task.task-info-hash")),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(palette.text_1)
                                            .child(info_hash.to_string()),
                                    )
                                    .when(!hash_copy.is_empty(), |row| {
                                        row.child(
                                            h_flex()
                                                .id("detail-copy-hash")
                                                .w(px(24.))
                                                .h(px(24.))
                                                .rounded(px(6.))
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_color(palette.text_2)
                                                .hover(|s| {
                                                    s.bg(palette.surface_2)
                                                        .text_color(palette.text_1)
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    copy_to_clipboard(
                                                        &this.core,
                                                        hash_copy.clone(),
                                                        cx,
                                                    );
                                                }))
                                                .child(Icon::new(IconName::Copy).size(px(12.))),
                                        )
                                    }),
                            )
                            .child(meta_row(
                                &t.t("task.task-piece-length"),
                                &bytes_to_size(piece_len),
                                palette,
                            ))
                            .child(meta_row(
                                &t.t("task.task-num-pieces"),
                                &num_pieces.to_string(),
                                palette,
                            ));
                        if !comment.is_empty() {
                            bt_card = bt_card.child(meta_row(
                                &t.t("task.task-bittorrent-comment"),
                                comment,
                                palette,
                            ));
                        }
                        body_inner = body_inner.child(bt_card);
                    }
                }
                DetailTab::Activity => {
                    body_inner = body_inner.child(render_speed_chart(
                        &snap.download_history,
                        &snap.upload_history,
                        palette,
                        &t,
                    ));

                    if !snap.piece_grid.is_empty() {
                        let mut grid = h_flex()
                            .flex_wrap()
                            .gap(px(3.))
                            .p(px(10.))
                            .rounded(px(8.))
                            .bg(palette.graphic_bg)
                            .border_1()
                            .border_color(palette.border);
                        for &level in &snap.piece_grid {
                            grid = grid.child(
                                div()
                                    .w(px(10.))
                                    .h(px(10.))
                                    .rounded(px(2.))
                                    .bg(palette.graphic[(level as usize).min(4)])
                                    .border_1()
                                    .border_color(palette.graphic_outline),
                            );
                        }
                        body_inner = body_inner.child(grid);
                    }

                    let ratio = if done > 0 {
                        format!("{:.2}", uploaded as f64 / done as f64)
                    } else {
                        "0.00".to_string()
                    };

                    body_inner = body_inner
                        .child(
                            v_flex()
                                .p(px(12.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(8.))
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_size(px(11.5))
                                        .child(
                                            div()
                                                .font_semibold()
                                                .text_color(palette.text_1)
                                                .child(format!("{:.1}%", prog * 100.0)),
                                        )
                                        .child(div().text_color(palette.text_3).child(format!(
                                            "{} / {}",
                                            bytes_to_size(done),
                                            bytes_to_size(total)
                                        ))),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(5.))
                                        .rounded_full()
                                        .bg(palette.surface_2)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_full()
                                                .w(gpui_kit::relative(prog))
                                                .bg(bar_col),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(palette.border)
                                .bg(palette.surface_1)
                                .overflow_hidden()
                                .child(
                                    h_flex()
                                        .border_b_1()
                                        .border_color(palette.border)
                                        .child(stat_cell(
                                            &t.t("task.task-download-speed"),
                                            &format!("{}/s", bytes_to_size(dl)),
                                            palette,
                                            true,
                                        ))
                                        .child(stat_cell(
                                            &t.t("task.task-upload-speed"),
                                            &format!("{}/s", bytes_to_size(ul)),
                                            palette,
                                            false,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .border_b_1()
                                        .border_color(palette.border)
                                        .child(stat_cell(
                                            &t.t("task.task-connections"),
                                            &conns.to_string(),
                                            palette,
                                            true,
                                        ))
                                        .child(stat_cell(
                                            &t.t("task.task-num-seeders"),
                                            &seeders.to_string(),
                                            palette,
                                            false,
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .child(stat_cell(
                                            &t.t("task.task-upload-length"),
                                            &bytes_to_size(uploaded),
                                            palette,
                                            true,
                                        ))
                                        .child(stat_cell(
                                            &t.t("task.task-ratio"),
                                            &ratio,
                                            palette,
                                            false,
                                        )),
                                ),
                        );
                }
                DetailTab::Trackers => {
                    let trackers: Vec<String> = task
                        .get("bittorrent")
                        .and_then(|b| b.get("announceList"))
                        .and_then(Value::as_array)
                        .map(|tiers| {
                            tiers
                                .iter()
                                .flat_map(|tier| tier.as_array().into_iter().flatten())
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let all_text = trackers.join("\n");
                    let mut list = v_flex()
                        .p(px(10.))
                        .rounded(px(8.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap(px(4.));
                    if trackers.is_empty() {
                        list = list.child(
                            div()
                                .text_size(px(12.))
                                .text_color(palette.text_3)
                                .child("—"),
                        );
                    } else {
                        for tr in trackers.iter().take(64) {
                            list = list.child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_2)
                                    .truncate()
                                    .child(tr.clone()),
                            );
                        }
                    }
                    body_inner = body_inner
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(div().text_size(px(12.)).text_color(palette.text_2).child(
                                    format!(
                                        "{} ({})",
                                        t.t("task.detail-tab-trackers"),
                                        trackers.len()
                                    ),
                                ))
                                .when(!all_text.is_empty(), |row| {
                                    row.child(
                                        h_flex()
                                            .id("copy-all-trackers")
                                            .h(px(24.))
                                            .px(px(8.))
                                            .rounded(px(6.))
                                            .bg(palette.surface_2)
                                            .items_center()
                                            .gap(px(4.))
                                            .cursor_pointer()
                                            .text_size(px(11.))
                                            .text_color(palette.text_2)
                                            .hover(|s| s.text_color(palette.text_1))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                copy_to_clipboard(&this.core, all_text.clone(), cx);
                                            }))
                                            .child(Icon::new(IconName::Copy).size(px(11.)))
                                            .child(t.t("edit.copy")),
                                    )
                                }),
                        )
                        .child(list);
                }
                DetailTab::Peers => {
                    if snap.peers.is_empty() {
                        body_inner = body_inner.child(
                            v_flex()
                                .py(px(36.))
                                .items_center()
                                .justify_center()
                                .text_size(px(12.5))
                                .text_color(palette.text_3)
                                .child(t.t("task.no-peers")),
                        );
                    } else {
                        for peer in snap.peers.iter().take(60) {
                            let ip = peer.get("ip").and_then(Value::as_str).unwrap_or("?");
                            let port = peer.get("port").and_then(Value::as_str).unwrap_or("");
                            let dl_p = task_u64(peer, "downloadSpeed");
                            let ul_p = task_u64(peer, "uploadSpeed");
                            let client = peer
                                .get("peerClientName")
                                .or_else(|| peer.get("client"))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            let peer_pct = peer
                                .get("progress")
                                .and_then(Value::as_f64)
                                .map(|p| (p * 100.0).clamp(0.0, 100.0))
                                .unwrap_or(0.0);
                            body_inner = body_inner.child(
                                v_flex()
                                    .min_h(px(60.))
                                    .px(px(12.))
                                    .py(px(9.))
                                    .rounded(px(8.))
                                    .bg(palette.surface_1)
                                    .border_1()
                                    .border_color(palette.border)
                                    .justify_between()
                                    .gap(px(4.))
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .font_medium()
                                                    .text_color(palette.text_1)
                                                    .child(format!("{ip}:{port}")),
                                            )
                                            .child(
                                                div()
                                                    .text_size(px(11.5))
                                                    .font_semibold()
                                                    .text_color(palette.primary)
                                                    .child(format!("{peer_pct:.0}%")),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .items_center()
                                            .text_size(px(11.))
                                            .text_color(palette.text_3)
                                            .child(div().truncate().child(client.to_string()))
                                            .child(format!(
                                                "↓ {}/s  ↑ {}/s",
                                                bytes_to_size(dl_p),
                                                bytes_to_size(ul_p)
                                            )),
                                    ),
                            );
                        }
                    }
                }
                DetailTab::Files => {
                    let files = task
                        .get("files")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    let mut selected_size = 0u64;
                    let mut table = v_flex()
                        .rounded(px(8.))
                        .border_1()
                        .border_color(palette.border)
                        .overflow_hidden()
                        .child(
                            h_flex()
                                .px(px(10.))
                                .py(px(6.))
                                .bg(palette.surface_1)
                                .border_b_1()
                                .border_color(palette.border)
                                .text_size(px(11.))
                                .font_medium()
                                .text_color(palette.text_3)
                                .gap(px(8.))
                                .child(div().w(px(20.)))
                                .child(div().flex_1().child(t.t("task.file-name")))
                                .child(div().w(px(44.)).child(t.t("task.file-extension")))
                                .child(div().w(px(42.)).child("%"))
                                .child(div().w(px(72.)).child(t.t("task.file-completed-size")))
                                .child(div().w(px(72.)).child(t.t("task.file-size"))),
                        );

                    for (idx, f) in files.iter().enumerate() {
                        let one_based = idx + 1;
                        let path = f.get("path").and_then(Value::as_str).unwrap_or("");
                        let fname = Path::new(path)
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or(path)
                            .to_string();
                        let ext = Path::new(path)
                            .extension()
                            .and_then(|e| e.to_str())
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        let len = task_u64(f, "length");
                        let f_done = task_u64(f, "completedLength");
                        let f_pct = if len > 0 {
                            (f_done as f32 / len as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let checked = self.selected_file_indices.contains(&one_based);
                        if checked {
                            selected_size += len;
                        }
                        table = table.child(
                            v_flex()
                                .border_b_1()
                                .border_color(palette.border)
                                .child(
                                    h_flex()
                                        .px(px(10.))
                                        .py(px(7.))
                                        .items_center()
                                        .gap(px(8.))
                                        .text_size(px(11.5))
                                        .child(
                                            Checkbox::new(SharedString::from(format!(
                                                "file-cb-{one_based}"
                                            )))
                                            .checked(checked)
                                            .on_click(cx.listener(
                                                move |this, val: &bool, _, cx| {
                                                    if *val {
                                                        this.selected_file_indices
                                                            .insert(one_based);
                                                    } else {
                                                        this.selected_file_indices
                                                            .remove(&one_based);
                                                    }
                                                    cx.notify();
                                                },
                                            )),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_color(palette.text_1)
                                                .child(fname),
                                        )
                                        .child(
                                            div()
                                                .w(px(44.))
                                                .text_color(palette.text_3)
                                                .truncate()
                                                .child(ext),
                                        )
                                        .child(
                                            div()
                                                .w(px(42.))
                                                .text_color(palette.text_2)
                                                .child(format!("{:.0}%", f_pct * 100.0)),
                                        )
                                        .child(
                                            div()
                                                .w(px(72.))
                                                .text_color(palette.text_3)
                                                .child(bytes_to_size(f_done)),
                                        )
                                        .child(
                                            div()
                                                .w(px(72.))
                                                .text_color(palette.text_2)
                                                .child(bytes_to_size(len)),
                                        ),
                                )
                                .child(div().w_full().h(px(2.)).bg(palette.surface_2).child(
                                    div().h_full().w(gpui_kit::relative(f_pct)).bg(bar_col),
                                )),
                        );
                    }

                    let sum_label = t.t_args(
                        "task.selected-files-sum",
                        &[
                            (
                                "selectedFilesCount",
                                &self.selected_file_indices.len().to_string(),
                            ),
                            ("selectedFilesTotalSize", &bytes_to_size(selected_size)),
                        ],
                    );

                    let files_toolbar = h_flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            h_flex()
                                .gap(px(4.))
                                .child(
                                    h_flex()
                                        .id("filter-video-files")
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .bg(palette.surface_2)
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_category(
                                                &["mp4", "mkv", "avi", "mov", "webm", "flv", "ts"],
                                                cx,
                                            );
                                        }))
                                        .child(Icon::new(IconName::Video).size(px(13.))),
                                )
                                .child(
                                    h_flex()
                                        .id("filter-audio-files")
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .bg(palette.surface_2)
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_category(
                                                &["mp3", "flac", "wav", "aac", "ogg", "m4a"],
                                                cx,
                                            );
                                        }))
                                        .child(Icon::new(IconName::Headphones).size(px(13.))),
                                )
                                .child(
                                    h_flex()
                                        .id("filter-image-files")
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .bg(palette.surface_2)
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_category(
                                                &["jpg", "jpeg", "png", "gif", "webp", "svg"],
                                                cx,
                                            );
                                        }))
                                        .child(Icon::new(IconName::Image).size(px(13.))),
                                )
                                .child(
                                    h_flex()
                                        .id("filter-doc-files")
                                        .w(px(26.))
                                        .h(px(26.))
                                        .rounded(px(6.))
                                        .bg(palette.surface_2)
                                        .items_center()
                                        .justify_center()
                                        .cursor_pointer()
                                        .text_color(palette.text_2)
                                        .hover(|s| s.text_color(palette.text_1))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.toggle_category(
                                                &["pdf", "doc", "docx", "txt", "md", "epub"],
                                                cx,
                                            );
                                        }))
                                        .child(Icon::new(IconName::FileText).size(px(13.))),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_3)
                                .child(sum_label),
                        );

                    body_inner = body_inner.child(table).child(files_toolbar);
                }
            }
        } else {
            body_inner = body_inner.child(
                div()
                    .py(px(32.))
                    .text_size(px(12.5))
                    .text_color(palette.text_3)
                    .child(t.t("task.get-task-name")),
            );
        }

        if let Some(notice) = &self.status_notice {
            body_inner = body_inner.child(
                div()
                    .text_size(px(11.5))
                    .text_color(palette.primary)
                    .child(notice.clone()),
            );
        }

        let body_animated = mo_enter(
            v_flex().flex_1().min_h_0().child(body_inner),
            SharedString::from(format!("detail-body-{}-{:?}", self.gid, self.tab)),
            EnterPreset::TabEnter,
            cx,
        );

        let footer_actions = {
            let task_opt = self.snapshot.as_ref().map(|s| &s.task);
            let st = task_opt.map(task_status).unwrap_or("").to_string();
            let seeding = task_opt.is_some_and(task_is_seeding);
            let path_opt = task_opt.and_then(task_primary_path);
            let uri_opt = task_opt.and_then(task_copy_uri);
            let dirty = self.files_dirty();

            let mut row = h_flex()
                .px(px(16.))
                .py(px(10.))
                .border_t_1()
                .border_color(palette.border)
                .items_center()
                .justify_center()
                .gap(px(6.));

            if dirty {
                row = row
                    .child(
                        h_flex()
                            .id("detail-files-discard")
                            .h(px(28.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border)
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(palette.text_2)
                            .hover(|s| s.bg(palette.surface_2))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_file_indices = this.initial_file_indices.clone();
                                cx.notify();
                            }))
                            .child(t.t("preferences.discard")),
                    )
                    .child(
                        h_flex()
                            .id("detail-files-save")
                            .h(px(28.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .bg(palette.primary)
                            .hover(|s| s.bg(palette.primary_hover))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .font_medium()
                            .text_color(gpui_kit::white())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.apply_file_selection(window, cx);
                            }))
                            .child(t.t("preferences.save")),
                    );
            } else {
                let toggle_icon = if seeding {
                    IconName::Square
                } else if st == "active" {
                    IconName::Pause
                } else if st == "waiting" || st == "paused" || st == "scheduled" {
                    IconName::Play
                } else {
                    IconName::RotateCcw
                };
                row = row
                    .child(
                        h_flex()
                            .id("detail-act-toggle")
                            .w(px(28.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(palette.text_2)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let gid = this.gid.clone();
                                let st_c = st.clone();
                                let rx = run_on_core(&this.core, |c| async move {
                                    if seeding || st_c == "active" {
                                        c.pause_task(&gid).await
                                    } else if st_c == "scheduled" {
                                        c.start_task_now(&gid).await.map(|_| String::new())
                                    } else if st_c == "waiting" || st_c == "paused" {
                                        c.unpause_task(&gid).await
                                    } else {
                                        c.restart_task(&gid).await
                                    }
                                });
                                cx.spawn_in(window, async move |ent, cx| {
                                    let _ = rx.await;
                                    let _ = ent.update_in(cx, |panel, window, cx| {
                                        panel.refresh(window, cx);
                                        (panel.on_mutated)(window, cx);
                                    });
                                })
                                .detach();
                            }))
                            .child(Icon::new(toggle_icon).size(px(14.))),
                    )
                    .when_some(path_opt, |r, p| {
                        r.child(
                            h_flex()
                                .id("detail-act-folder")
                                .w(px(28.))
                                .h(px(28.))
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(palette.text_2)
                                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                                .on_click(move |_, _, _| {
                                    let _ = os_services::reveal_in_folder(Path::new(&p));
                                })
                                .child(Icon::new(IconName::Folder).size(px(14.))),
                        )
                    })
                    .when_some(uri_opt, |r, u| {
                        r.child(
                            h_flex()
                                .id("detail-act-copy")
                                .w(px(28.))
                                .h(px(28.))
                                .rounded(px(6.))
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(palette.text_2)
                                .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    copy_to_clipboard(&this.core, u.clone(), cx);
                                }))
                                .child(Icon::new(IconName::Link).size(px(14.))),
                        )
                    })
                    .child(
                        h_flex()
                            .id("detail-act-refresh")
                            .w(px(28.))
                            .h(px(28.))
                            .rounded(px(6.))
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(palette.text_2)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.refresh(window, cx);
                            }))
                            .child(Icon::new(IconName::RefreshCw).size(px(14.))),
                    );
            }
            mo_enter(
                row,
                SharedString::from(format!("detail-footer-{}-{dirty}", self.gid)),
                EnterPreset::Fade,
                cx,
            )
        };

        let mut root = v_flex().h_full().bg(palette.bg);
        root = if self.inline_mode {
            root.w(px(380.)).flex_shrink_0()
        } else {
            root.w_full()
        };
        if rtl {
            root = root.border_r_1().border_color(palette.border);
        } else {
            root = root.border_l_1().border_color(palette.border);
        }

        root.child(
            h_flex()
                .px(px(16.))
                .py(px(12.))
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_semibold()
                                .text_color(palette.text_1)
                                .child(header_title),
                        )
                        .child(
                            div()
                                .h(px(20.))
                                .px(px(8.))
                                .rounded_full()
                                .bg(badge_col.opacity(0.14))
                                .flex()
                                .items_center()
                                .flex_shrink_0()
                                .text_size(px(10.))
                                .font_bold()
                                .text_color(badge_col)
                                .child(badge_text),
                        ),
                )
                .child(
                    h_flex()
                        .id("detail-close-btn")
                        .w(px(26.))
                        .h(px(26.))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(palette.text_3)
                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                        .on_click(cx.listener(|this, _, window, cx| {
                            (this.on_close)(window, cx);
                        }))
                        .child(Icon::new(IconName::X).size(px(14.))),
                ),
        )
        .child(tab_bar)
        .child(body_animated)
        .child(footer_actions)
    }
}

fn stat_cell(
    label: &str,
    value: &str,
    palette: RisukoPalette,
    border_end: bool,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .px(px(12.))
        .py(px(9.))
        .gap(px(2.))
        .when(border_end, |el| {
            el.border_r_1().border_color(palette.border)
        })
        .child(
            div()
                .text_size(px(10.5))
                .text_color(palette.text_3)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(px(12.5))
                .font_semibold()
                .text_color(palette.text_1)
                .truncate()
                .child(value.to_string()),
        )
}

fn meta_row(label: &str, value: &str, palette: RisukoPalette) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .w(px(88.))
                .flex_shrink_0()
                .text_color(palette.text_3)
                .child(label.to_string()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(palette.text_1)
                .child(value.to_string()),
        )
}
