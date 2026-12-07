use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_bt::core::MetaVersion;
use risuko_core::torrent_ops::{CreateTorrentRequest, CreateTorrentResult};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::ui::motion::segmented_pill_overlay;
use crate::ui::theme::RisukoPalette;
use crate::ui::{
    control_input, copy_to_clipboard, prompt_directory, prompt_files, run_on_core, BoxUiAction,
};

static NEXT_TORRENT_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_job_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = NEXT_TORRENT_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tor-{now}-{seq}")
}

pub struct CreateTorrentView {
    core: Arc<RisukoCore>,
    job_id: String,
    source_input: Entity<InputState>,
    output_dir_input: Entity<InputState>,
    trackers_input: Entity<TextareaState>,
    comment_input: Entity<InputState>,
    version: MetaVersion,
    private: bool,
    seed: bool,
    source_size: Option<u64>,
    progress: Arc<Mutex<(u64, u64)>>,
    result: Option<CreateTorrentResult>,
    busy: bool,
    error: Option<String>,
    on_close: BoxUiAction,
}

impl CreateTorrentView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let t = core.i18n();
        let default_dir = core
            .get_config()
            .ok()
            .and_then(|c| c.get("dir").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_default();
        let source_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t.t("task.create-torrent-no-source"))
        });
        let output_dir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(t.t("task.create-torrent-save-to"));
            if !default_dir.is_empty() {
                s.set_value(default_dir, window, cx);
            }
            s
        });
        let trackers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder(t.t("task.create-torrent-trackers-hint"))
        });
        let comment_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t.t("task.task-bittorrent-comment")));

        Self {
            core,
            job_id: next_job_id(),
            source_input,
            output_dir_input,
            trackers_input,
            comment_input,
            version: MetaVersion::Hybrid,
            private: false,
            seed: true,
            source_size: None,
            progress: Arc::new(Mutex::new((0, 0))),
            result: None,
            busy: false,
            error: None,
            on_close: Box::new(on_close),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn inspect_source(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let rx = run_on_core(&self.core, |core| async move {
            core.inspect_torrent_source(path).await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(info)) = rx.await {
                let _ = this.update(cx, |v, cx| {
                    v.source_size = Some(info.total_length);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn start_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let path = self.source_input.read(cx).value().trim().to_string();
        let output_dir = self.output_dir_input.read(cx).value().trim().to_string();
        if path.is_empty() || output_dir.is_empty() {
            self.error = Some(self.core.i18n().t("task.create-torrent-no-source"));
            cx.notify();
            return;
        }
        let trackers: Vec<Vec<String>> = self
            .trackers_input
            .read(cx)
            .value()
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(|l| vec![l.to_string()])
            .collect();
        let comment = self.comment_input.read(cx).value().trim().to_string();
        let req = CreateTorrentRequest {
            path,
            output_dir,
            version: self.version,
            piece_length: None,
            trackers,
            web_seeds: Vec::new(),
            comment: (!comment.is_empty()).then_some(comment),
            source: None,
            private: self.private,
            seed: self.seed,
        };
        self.job_id = next_job_id();
        if let Ok(mut slot) = self.progress.lock() {
            *slot = (0, 0);
        }
        self.busy = true;
        self.error = None;
        self.result = None;
        cx.notify();

        let job_id = self.job_id.clone();
        let prog = self.progress.clone();
        let rx = run_on_core(&self.core, |core| async move {
            core.create_torrent(job_id, req, move |p| {
                if let Ok(mut slot) = prog.lock() {
                    *slot = (p.hashed, p.total);
                }
            })
            .await
        });
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let keep_going = this
                .update(cx, |v, cx| {
                    cx.notify();
                    v.busy
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(r)) => v.result = Some(r),
                    Ok(Err(e)) => v.error = Some(e),
                    Err(_) => {}
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for CreateTorrentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let versions = [
            (
                MetaVersion::Hybrid,
                t.t("task.create-torrent-format-hybrid"),
            ),
            (MetaVersion::V2, t.t("task.create-torrent-format-v2")),
            (MetaVersion::V1, t.t("task.create-torrent-format-v1")),
        ];
        let active_idx = versions
            .iter()
            .position(|(v, _)| *v == self.version)
            .unwrap_or(0);
        let mut ver_inner = h_flex().relative().w_full().h(px(28.)).child(
            segmented_pill_overlay(
                "ctor-ver-pill",
                active_idx,
                versions.len(),
                rtl,
                palette.bg,
                px(6.),
                window,
                cx,
            )
            .shadow_xs(),
        );
        for (v, lbl) in versions {
            let active = self.version == v;
            ver_inner = ver_inner.child(
                h_flex()
                    .id(SharedString::from(format!("tor-ver-{v:?}")))
                    .relative()
                    .flex_1()
                    .h_full()
                    .rounded(px(6.))
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .text_size(px(12.))
                    .font_medium()
                    .when(active, |el| el.text_color(palette.text_1))
                    .when(!active, |el| {
                        el.text_color(palette.text_2)
                            .hover(|s| s.text_color(palette.text_1))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.version = v;
                        cx.notify();
                    }))
                    .child(lbl),
            );
        }
        let ver_row = h_flex()
            .p(px(3.))
            .rounded(px(8.))
            .bg(palette.surface_2)
            .child(ver_inner);

        let (hashed, total) = self.progress.lock().map(|g| *g).unwrap_or((0, 0));
        let pct = if total > 0 {
            (hashed as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        v_flex()
            .id("create-torrent-dialog")
            .w(px(560.))
            .rounded(px(8.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(14.))
                    .border_b_1()
                    .border_color(palette.border)
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_size(px(14.5))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child(t.t("task.create-torrent")),
                    )
                    .child(
                        h_flex()
                            .id("ctor-close")
                            .w(px(26.))
                            .h(px(26.))
                            .rounded_full()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .text_color(palette.text_3)
                            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.core.cancel_create_torrent(&this.job_id);
                                (this.on_close)(window, cx);
                            }))
                            .child(Icon::new(IconName::X).size(px(14.))),
                    ),
            )
            .child(
                v_flex()
                    .px(px(20.))
                    .py(px(16.))
                    .gap(px(12.))
                    .child(
                        v_flex()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(palette.text_2)
                                    .child(t.t("task.create-torrent-source")),
                            )
                            .child(
                                h_flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .child(control_input(&self.source_input, palette)),
                                    )
                                    .child(
                                        h_flex()
                                            .id("ctor-pick-file")
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.border_strong)
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(palette.text_1)
                                            .hover(|s| s.bg(palette.surface_2))
                                            .on_click(cx.listener(|_this, _, window, cx| {
                                                let rx = prompt_files(false, cx);
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if let Ok(Ok(Some(list))) = rx.await {
                                                        if let Some(first) = list.first() {
                                                            let p = first
                                                                .to_string_lossy()
                                                                .into_owned();
                                                            let _ = this.update_in(
                                                                cx,
                                                                |v, window, cx| {
                                                                    v.source_input.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.set_value(
                                                                                p.clone(),
                                                                                window,
                                                                                cx,
                                                                            )
                                                                        },
                                                                    );
                                                                    v.inspect_source(p, window, cx);
                                                                },
                                                            );
                                                        }
                                                    }
                                                })
                                                .detach();
                                            }))
                                            .child(t.t("task.create-torrent-pick-file")),
                                    )
                                    .child(
                                        h_flex()
                                            .id("ctor-pick-dir")
                                            .h(px(32.))
                                            .px(px(10.))
                                            .rounded(px(6.))
                                            .border_1()
                                            .border_color(palette.border_strong)
                                            .items_center()
                                            .cursor_pointer()
                                            .text_size(px(12.))
                                            .text_color(palette.text_1)
                                            .hover(|s| s.bg(palette.surface_2))
                                            .on_click(cx.listener(|_this, _, window, cx| {
                                                let rx = prompt_directory(cx);
                                                cx.spawn_in(window, async move |this, cx| {
                                                    if let Ok(Ok(Some(mut list))) = rx.await {
                                                        if let Some(dir) = list.pop() {
                                                            let p =
                                                                dir.to_string_lossy().into_owned();
                                                            let _ = this.update_in(
                                                                cx,
                                                                |v, window, cx| {
                                                                    v.source_input.update(
                                                                        cx,
                                                                        |s, cx| {
                                                                            s.set_value(
                                                                                p.clone(),
                                                                                window,
                                                                                cx,
                                                                            )
                                                                        },
                                                                    );
                                                                    v.inspect_source(p, window, cx);
                                                                },
                                                            );
                                                        }
                                                    }
                                                })
                                                .detach();
                                            }))
                                            .child(t.t("task.create-torrent-pick-folder")),
                                    ),
                            ),
                    )
                    .when_some(self.source_size, |col, sz| {
                        col.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_3)
                                .child(bytes_to_size(sz)),
                        )
                    })
                    .child(control_input(&self.output_dir_input, palette))
                    .child(ver_row)
                    .child(Textarea::new(&self.trackers_input))
                    .child(control_input(&self.comment_input, palette))
                    .child(
                        h_flex()
                            .gap(px(16.))
                            .child(
                                Checkbox::new("ctor-private")
                                    .checked(self.private)
                                    .label(t.t("task.create-torrent-private"))
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        this.private = *v;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                Checkbox::new("ctor-seed")
                                    .checked(self.seed)
                                    .label(t.t("task.create-torrent-seed"))
                                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                                        this.seed = *v;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(self.busy, |col| {
                        col.child(
                            div()
                                .w_full()
                                .h(px(4.))
                                .rounded_full()
                                .bg(palette.surface_2)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(pct))
                                        .bg(palette.primary),
                                ),
                        )
                    })
                    .when_some(self.result.clone(), |col, res| {
                        let mag = res.magnet.clone();
                        let seed_err = res.seed_error.clone().filter(|s| !s.trim().is_empty());
                        col.child(
                            v_flex()
                                .p(px(10.))
                                .rounded(px(8.))
                                .bg(palette.surface_1)
                                .border_1()
                                .border_color(palette.border)
                                .gap(px(6.))
                                .child(div().text_size(px(12.)).text_color(palette.success).child(
                                    format!(
                                        "{}: {}",
                                        t.t("task.create-torrent-saved-to"),
                                        res.output
                                    ),
                                ))
                                .when_some(seed_err, |card, warn_msg| {
                                    card.child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(palette.warning)
                                            .child(warn_msg),
                                    )
                                })
                                .child(
                                    h_flex()
                                        .id("ctor-copy-magnet")
                                        .h(px(28.))
                                        .px(px(10.))
                                        .w(px(150.))
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(palette.border_strong)
                                        .items_center()
                                        .justify_center()
                                        .gap(px(5.))
                                        .cursor_pointer()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_1)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            copy_to_clipboard(&this.core, mag.clone(), cx);
                                        }))
                                        .child(Icon::new(IconName::Copy).size(px(12.)))
                                        .child(t.t("task.create-torrent-magnet")),
                                ),
                        )
                    })
                    .when_some(self.error.clone(), |col, err| {
                        col.child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.danger)
                                .child(err),
                        )
                    }),
            )
            .child(
                h_flex()
                    .px(px(20.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(palette.border)
                    .bg(palette.surface_1)
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        h_flex()
                            .id("ctor-cancel")
                            .h(px(30.))
                            .px(px(12.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(palette.border_strong)
                            .bg(palette.bg)
                            .hover(|s| s.bg(palette.surface_2))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .text_color(palette.text_1)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.core.cancel_create_torrent(&this.job_id);
                                (this.on_close)(window, cx);
                            }))
                            .child(if self.result.is_some() {
                                t.t("task.create-torrent-done")
                            } else {
                                t.t("app.cancel")
                            }),
                    )
                    .child(
                        h_flex()
                            .id("ctor-submit")
                            .h(px(30.))
                            .px(px(16.))
                            .rounded(px(6.))
                            .bg(palette.primary)
                            .hover(|s| s.bg(palette.primary_hover))
                            .items_center()
                            .cursor_pointer()
                            .text_size(px(12.5))
                            .font_medium()
                            .text_color(gpui_kit::white())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_create(window, cx);
                            }))
                            .child(t.t("task.create-torrent-create")),
                    ),
            )
            .test_support()
    }
}
