use std::sync::{Arc, Mutex};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_bt::core::MetaVersion;
use risuko_core::torrent_ops::{CreateTorrentRequest, CreateTorrentResult};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::{run_on_core, BoxUiAction};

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
        let default_dir = core
            .get_config()
            .ok()
            .and_then(|c| c.get("dir").and_then(|v| v.as_str()).map(str::to_string))
            .unwrap_or_default();
        let source_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("File or folder path"));
        let output_dir_input = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Output folder");
            if !default_dir.is_empty() {
                s.set_value(default_dir, window, cx);
            }
            s
        });
        let trackers_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(3)
                .placeholder("Tracker URLs (one per line)")
        });
        let comment_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Optional comment"));

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        Self {
            core,
            job_id: format!("tor-{now}"),
            source_input,
            output_dir_input,
            trackers_input,
            comment_input,
            version: MetaVersion::V1,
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
        let path = self.source_input.read(cx).value().trim().to_string();
        let output_dir = self.output_dir_input.read(cx).value().trim().to_string();
        if path.is_empty() || output_dir.is_empty() {
            self.error = Some("Select both source path and output folder".to_string());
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
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let versions = [
            (MetaVersion::V1, "v1"),
            (MetaVersion::V2, "v2"),
            (MetaVersion::Hybrid, "Hybrid"),
        ];
        let mut ver_row = h_flex().gap_1p5();
        for (v, lbl) in versions {
            let active = self.version == v;
            ver_row = ver_row.child(
                div()
                    .id(SharedString::from(format!("tor-ver-{lbl}")))
                    .px_2p5()
                    .py_1()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .bg(if active {
                        palette.primary
                    } else {
                        palette.surface_2
                    })
                    .text_color(if active {
                        gpui_kit::white()
                    } else {
                        palette.text_1
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.version = v;
                        cx.notify();
                    }))
                    .child(lbl),
            );
        }

        let (hashed, total) = self.progress.lock().map(|g| *g).unwrap_or((0, 0));
        let pct = if total > 0 {
            (hashed as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        v_flex()
            .w(px(540.))
            .p_5()
            .gap_3()
            .rounded_xl()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_base()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Create Torrent"),
                    )
                    .child(
                        Button::new("ctor-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.core.cancel_create_torrent(&this.job_id);
                                (this.on_close)(window, cx);
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.source_input)))
                    .child(
                        Button::new("ctor-pick-file")
                            .small()
                            .label("File")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let rx = run_on_core(&this.core, |_| async move {
                                    os_services::pick_files("Select source file", "All", &[]).await
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Ok(list) = rx.await {
                                        if let Some(first) = list.first() {
                                            let p = first.to_string_lossy().into_owned();
                                            let _ = this.update_in(cx, |v, window, cx| {
                                                v.source_input.update(cx, |s, cx| {
                                                    s.set_value(p.clone(), window, cx)
                                                });
                                                v.inspect_source(p, window, cx);
                                            });
                                        }
                                    }
                                })
                                .detach();
                            })),
                    )
                    .child(
                        Button::new("ctor-pick-dir")
                            .small()
                            .label("Folder")
                            .on_click(cx.listener(|this, _, window, cx| {
                                let rx = run_on_core(&this.core, |_| async move {
                                    os_services::pick_directory(None).await
                                });
                                cx.spawn_in(window, async move |this, cx| {
                                    if let Ok(Some(dir)) = rx.await {
                                        let p = dir.to_string_lossy().into_owned();
                                        let _ = this.update_in(cx, |v, window, cx| {
                                            v.source_input.update(cx, |s, cx| {
                                                s.set_value(p.clone(), window, cx)
                                            });
                                            v.inspect_source(p, window, cx);
                                        });
                                    }
                                })
                                .detach();
                            })),
                    ),
            )
            .when_some(self.source_size, |col, sz| {
                col.child(
                    div()
                        .text_xs()
                        .text_color(palette.text_2)
                        .child(format!("Source size: {}", bytes_to_size(sz))),
                )
            })
            .child(Input::new(&self.output_dir_input))
            .child(ver_row)
            .child(Textarea::new(&self.trackers_input))
            .child(Input::new(&self.comment_input))
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        Checkbox::new("ctor-private")
                            .checked(self.private)
                            .label("Private torrent")
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                this.private = *v;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("ctor-seed")
                            .checked(self.seed)
                            .label("Start seeding immediately")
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
                col.child(
                    v_flex()
                        .p_2p5()
                        .rounded_md()
                        .bg(palette.surface_1)
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .text_color(palette.success)
                                .child(format!("Created {}", res.output)),
                        )
                        .child(
                            Button::new("ctor-copy-magnet")
                                .small()
                                .icon(IconName::Copy)
                                .label("Copy Magnet Link")
                                .on_click(move |_, _, _| {
                                    let _ = os_services::copy_to_clipboard(&mag);
                                }),
                        ),
                )
            })
            .when_some(self.error.clone(), |col, err| {
                col.child(div().text_xs().text_color(palette.danger).child(err))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("ctor-cancel")
                            .small()
                            .label("Close")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.core.cancel_create_torrent(&this.job_id);
                                (this.on_close)(window, cx);
                            })),
                    )
                    .child(
                        Button::new("ctor-submit")
                            .primary()
                            .small()
                            .loading(self.busy)
                            .label("Create")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.start_create(window, cx);
                            })),
                    ),
            )
    }
}
