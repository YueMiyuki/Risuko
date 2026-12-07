use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};
use risuko_bt::core::MetaVersion;
use risuko_core::i18n::I18n;
use risuko_core::torrent_ops::{CreateTorrentRequest, CreateTorrentResult};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::ui::model::DesktopConfig;
use crate::ui::theme::RisukoPalette;
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{
    card_box, field_box, progress_bar, segmented_tabs, status_banner, ModalFrame, SegTabItem, UiBtn,
};
use crate::ui::{control_input, prompt_directory, prompt_files, BoxUiAction};

static NEXT_TORRENT_JOB_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_job_id() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let seq = NEXT_TORRENT_JOB_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("tor-{now}-{seq}")
}

enum CreateState {
    Idle,
    Hashing {
        progress: Arc<Mutex<(u64, u64)>>,
        cancelling: bool,
    },
    Done(CreateTorrentResult),
    Failed(String),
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
    state: CreateState,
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
        let default_dir = DesktopConfig::load(&core).dir;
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
            state: CreateState::Idle,
            on_close: Box::new(on_close),
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.state, CreateState::Hashing { .. })
    }

    fn pick_source(&mut self, dir: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let rx = if dir {
            prompt_directory(cx)
        } else {
            prompt_files(false, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                if let Some(first) = paths.into_iter().next() {
                    let s = first.to_string_lossy().into_owned();
                    let _ = this.update_in(cx, |v, w, cx| {
                        v.source_input
                            .update(cx, |st, cx| st.set_value(s.clone(), w, cx));
                        v.inspect_source(s, w, cx);
                    });
                }
            }
        })
        .detach();
    }

    fn inspect_source(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            move |c| async move { c.inspect_torrent_source(path).await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(info) => {
                    v.source_size = Some(info.total_length);
                    cx.notify();
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    fn start_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let path = self.source_input.read(cx).value().trim().to_string();
        let output_dir = self.output_dir_input.read(cx).value().trim().to_string();
        if path.is_empty() || output_dir.is_empty() {
            let msg = self.core.i18n().t("task.create-torrent-no-source");
            toast::warning(msg.clone(), window, cx);
            self.state = CreateState::Failed(msg);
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
        let prog = Arc::new(Mutex::new((0u64, 0u64)));
        self.job_id = next_job_id();
        self.state = CreateState::Hashing {
            progress: prog.clone(),
            cancelling: false,
        };
        cx.notify();

        let job_id = self.job_id.clone();
        let prog_cb = prog;
        spawn_core_result(
            &self.core,
            move |c| async move {
                c.create_torrent(job_id, req, move |p| {
                    if let Ok(mut slot) = prog_cb.lock() {
                        *slot = (p.hashed, p.total);
                    }
                })
                .await
            },
            window,
            cx,
            |v, res, w, cx| {
                let t = v.core.i18n();
                match res {
                    Ok(r) => {
                        if let Some(se) = &r.seed_error {
                            toast::warning(
                                t.t_args("task.create-torrent-seed-failed", &[("error", se)]),
                                w,
                                cx,
                            );
                        } else {
                            toast::success(t.t("task.create-torrent-done"), w, cx);
                        }
                        v.state = CreateState::Done(r);
                    }
                    Err(e) if e == "task.create-torrent-cancelled" => {
                        toast::info(t.t("task.create-torrent-cancelled"), w, cx);
                        v.state = CreateState::Failed(t.t("task.create-torrent-cancelled"));
                        (v.on_close)(w, cx);
                    }
                    Err(e) => {
                        toast::error(e.clone(), w, cx);
                        v.state = CreateState::Failed(e);
                    }
                }
                cx.notify();
            },
        );

        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let keep = this
                .update(cx, |v, cx| {
                    cx.notify();
                    v.is_busy()
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
    }

    fn cancel_or_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let CreateState::Hashing { cancelling, .. } = &mut self.state {
            if !*cancelling {
                *cancelling = true;
                self.core.cancel_create_torrent(&self.job_id);
                cx.notify();
            }
            return;
        }
        (self.on_close)(window, cx);
    }
    fn render_state_panel(
        &self,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        match &self.state {
            CreateState::Idle => None,
            CreateState::Hashing { progress: prog, .. } => {
                let (hashed, total) = prog.lock().map(|g| *g).unwrap_or((0, 0));
                let frac = if total > 0 {
                    (hashed as f32 / total as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let pct = format!("{:.0}", frac * 100.0);
                Some(
                    v_flex()
                        .gap(px(4.))
                        .child(div().text_size(px(11.5)).text_color(palette.text_2).child(
                            t.t_args(
                                "task.create-torrent-hashing",
                                &[
                                    ("percent", &pct),
                                    ("done", &bytes_to_size(hashed)),
                                    ("total", &bytes_to_size(total)),
                                ],
                            ),
                        ))
                        .child(progress_bar(frac, palette.primary, 4., palette))
                        .into_any_element(),
                )
            }
            CreateState::Failed(msg) => {
                Some(status_banner(msg.clone(), true, palette).into_any_element())
            }
            CreateState::Done(res) => {
                let magnet = res.magnet.clone();
                let seed_err = res.seed_error.clone();
                let saved = res.output.clone();
                let summary = t.t_args(
                    "task.create-torrent-summary",
                    &[
                        ("count", &res.file_count.to_string()),
                        ("size", &bytes_to_size(res.total_length)),
                    ],
                );
                Some(
                    card_box(palette)
                        .gap(px(6.))
                        .border_color(palette.success)
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(palette.success)
                                .child(summary),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(palette.text_2)
                                .child(saved),
                        )
                        .when_some(seed_err, |c, se| c.child(status_banner(se, true, palette)))
                        .child(
                            h_flex().pt(px(2.)).child(
                                UiBtn::new("ctor-copy-magnet", t.t("task.create-torrent-magnet"))
                                    .icon(IconName::Copy)
                                    .on_click(cx.listener(move |this, _, w, cx| {
                                        let ok = this.core.i18n().t("task.create-torrent-copied");
                                        toast::copy_text(&this.core, magnet.clone(), ok, w, cx);
                                    }))
                                    .render(palette, cx),
                            ),
                        )
                        .into_any_element(),
                )
            }
        }
    }
    fn version_tabs(&self, t: &I18n, cx: &mut Context<Self>) -> (usize, Vec<SegTabItem>) {
        let versions = [
            (MetaVersion::Hybrid, "task.create-torrent-format-hybrid"),
            (MetaVersion::V2, "task.create-torrent-format-v2"),
            (MetaVersion::V1, "task.create-torrent-format-v1"),
        ];
        let active = versions
            .iter()
            .position(|(v, _)| *v == self.version)
            .unwrap_or(0);
        let tabs = versions
            .into_iter()
            .map(|(v, key)| {
                SegTabItem::new(
                    SharedString::from(format!("tor-ver-{v:?}")),
                    t.t(key),
                    cx.listener(move |this, _, _, cx| {
                        if !this.is_busy() {
                            this.version = v;
                            cx.notify();
                        }
                    }),
                )
            })
            .collect();
        (active, tabs)
    }

    fn render_form_body(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let busy = self.is_busy();
        let (active_v, ver_tabs) = self.version_tabs(t, cx);

        v_flex()
            .gap(px(10.))
            .child(field_box(
                t.t("task.create-torrent-source"),
                h_flex()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(control_input(&self.source_input)),
                    )
                    .child(
                        UiBtn::new("ctor-pick-file", t.t("task.create-torrent-pick-file"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, w, cx| this.pick_source(false, w, cx)))
                            .render(palette, cx),
                    )
                    .child(
                        UiBtn::new("ctor-pick-dir", t.t("task.create-torrent-pick-folder"))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, w, cx| this.pick_source(true, w, cx)))
                            .render(palette, cx),
                    ),
                palette,
            ))
            .when_some(self.source_size, |col, sz| {
                col.child(
                    div()
                        .text_size(px(11.))
                        .text_color(palette.text_3)
                        .child(bytes_to_size(sz)),
                )
            })
            .child(field_box(
                t.t("task.create-torrent-save-to"),
                control_input(&self.output_dir_input),
                palette,
            ))
            .child(field_box(
                t.t("task.create-torrent-format"),
                segmented_tabs(
                    "ctor-ver-pill",
                    active_v,
                    ver_tabs,
                    t.is_rtl(),
                    palette,
                    window,
                    cx,
                ),
                palette,
            ))
            .child(field_box(
                t.t("task.create-torrent-trackers"),
                Textarea::new(&self.trackers_input),
                palette,
            ))
            .child(field_box(
                t.t("task.task-bittorrent-comment"),
                control_input(&self.comment_input),
                palette,
            ))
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
            .when_some(self.render_state_panel(t, palette, cx), |col, ui| {
                col.child(ui)
            })
    }
}

impl Render for CreateTorrentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let busy = self.is_busy();
        let body = self.render_form_body(&t, palette, window, cx);
        let footer = h_flex()
            .gap(px(8.))
            .child(
                UiBtn::new(
                    "ctor-cancel",
                    t.t(if matches!(self.state, CreateState::Done(_)) {
                        "task.create-torrent-done"
                    } else {
                        "app.cancel"
                    }),
                )
                .on_click(cx.listener(|this, _, w, cx| this.cancel_or_close(w, cx)))
                .render(palette, cx),
            )
            .child(
                UiBtn::new("ctor-submit", t.t("task.create-torrent-create"))
                    .primary()
                    .loading(busy)
                    .on_click(cx.listener(|this, _, w, cx| this.start_create(w, cx)))
                    .render(palette, cx),
            );

        ModalFrame::new(
            "create-torrent-dialog",
            px(500.),
            t.t("task.create-torrent"),
            body,
        )
        .closable(
            "ctor-close",
            cx.listener(|this, _, w, cx| this.cancel_or_close(w, cx)),
        )
        .footer(footer)
        .test_support()
        .render(palette)
    }
}
