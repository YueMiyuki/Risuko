use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    h_flex, v_flex, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use risuko_bt::core::MetaVersion;
use risuko_core::torrent_ops::{
    CreateTorrentProgress, CreateTorrentRequest, CreateTorrentResult, TorrentSourceInfo,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::theme::{font_family_for_pref, RisukoPalette};
use crate::ui::toast::Tone;
use crate::ui::{
    control_input, control_textarea, copy_to_clipboard, icon_button, prompt_directory,
    prompt_files, run_on_core, BoxUiAction,
};

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

use crate::ui::Choice;

struct Form {
    path: Entity<InputState>,
    output: Entity<InputState>,
    trackers: Entity<TextareaState>,
    web_seeds: Entity<TextareaState>,
    comment: Entity<InputState>,
    source_tag: Entity<InputState>,
    format: Entity<SelectState<Vec<Choice<MetaVersion>>>>,
    piece: Entity<SelectState<Vec<Choice<Option<u32>>>>>,
    more: bool,
    private: bool,
    seed: bool,
}

impl Form {
    fn new(core: &RisukoCore, window: &mut Window, cx: &mut Context<CreateTorrentView>) -> Self {
        let t = core.i18n();
        let mut sizes = vec![Choice(t.t("task.create-torrent-piece-auto"), None)];
        sizes.extend((14..=25).map(|n| Choice(bytes_to_size(1 << n), Some(1 << n))));
        let piece = cx.new(|cx| SelectState::new(sizes, Some(IndexPath::default()), window, cx));
        let format = cx.new(|cx| {
            SelectState::new(
                vec![
                    Choice(
                        t.t("task.create-torrent-format-hybrid"),
                        MetaVersion::Hybrid,
                    ),
                    Choice(t.t("task.create-torrent-format-v2"), MetaVersion::V2),
                    Choice(t.t("task.create-torrent-format-v1"), MetaVersion::V1),
                ],
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
        cx.observe(&piece, |_, _, cx| cx.notify()).detach();
        cx.observe(&format, |_, _, cx| cx.notify()).detach();
        Self {
            path: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t.t("task.create-torrent-no-source"))
            }),
            output: cx.new(|cx| InputState::new(window, cx)),
            trackers: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(3)
                    .placeholder(t.t("task.create-torrent-trackers-hint"))
            }),
            web_seeds: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .rows(2)
                    .placeholder(t.t("task.create-torrent-web-seeds-hint"))
            }),
            comment: cx.new(|cx| InputState::new(window, cx)),
            source_tag: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t.t("task.create-torrent-source-tag-hint"))
            }),
            format,
            piece,
            more: false,
            private: false,
            seed: true,
        }
    }

    fn version(&self, cx: &App) -> MetaVersion {
        self.format
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(MetaVersion::Hybrid)
    }
    fn piece_length(&self, cx: &App) -> Option<u32> {
        self.piece.read(cx).selected_value().copied().flatten()
    }
    fn request(&self, cx: &App) -> CreateTorrentRequest {
        let text = self.trackers.read(cx).value();
        let lines: Vec<_> = text.lines().map(str::trim).collect();
        let trackers = lines
            .split(|s| s.is_empty())
            .filter(|tier| !tier.is_empty())
            .map(|tier| tier.iter().map(|s| (*s).to_owned()).collect())
            .collect();
        let optional = |input: &Entity<InputState>| {
            let value = input.read(cx).value().trim().to_owned();
            (!value.is_empty()).then_some(value)
        };
        CreateTorrentRequest {
            path: self.path.read(cx).value().to_string(),
            output_dir: self.output.read(cx).value().to_string(),
            version: self.version(cx),
            piece_length: self.piece_length(cx),
            trackers,
            web_seeds: self
                .web_seeds
                .read(cx)
                .value()
                .lines()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
            comment: optional(&self.comment),
            source: optional(&self.source_tag),
            private: self.private,
            seed: self.seed,
        }
    }
}

pub struct CreateTorrentView {
    core: Arc<RisukoCore>,
    form: Form,
    source_info: Option<TorrentSourceInfo>,
    job: Option<String>,
    progress: CreateTorrentProgress,
    result: Option<CreateTorrentResult>,
    on_close: BoxUiAction,
}

impl CreateTorrentView {
    pub fn new(
        core: Arc<RisukoCore>,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            form: Form::new(&core, window, cx),
            core,
            source_info: None,
            job: None,
            progress: CreateTorrentProgress {
                hashed: 0,
                total: 0,
            },
            result: None,
            on_close: Box::new(on_close),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.job.is_some()
    }

    fn pick(&mut self, directory: bool, output: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rx = if directory {
            prompt_directory(cx)
        } else {
            prompt_files(false, cx)
        };
        cx.spawn_in(window, async move |this, cx| {
            let paths = match rx.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Err(e)) => {
                    let _ = this.update(cx, |_, cx| Tone::Error.msg(e.to_string(), cx));
                    return;
                }
                _ => return,
            };
            let Some(path) = paths.first() else {
                return;
            };
            let value = path.to_string_lossy().into_owned();
            let inspect = this.update_in(cx, |this, window, cx| {
                if this.is_busy() || this.result.is_some() {
                    return None;
                }
                if output {
                    this.form
                        .output
                        .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                    cx.notify();
                    return None;
                }
                this.form
                    .path
                    .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
                if this.form.output.read(cx).value().is_empty() {
                    if let Some(parent) = path.parent() {
                        this.form.output.update(cx, |s, cx| {
                            s.set_value(parent.to_string_lossy().into_owned(), window, cx)
                        });
                    }
                }
                this.source_info = None;
                cx.notify();
                let path = value.clone();
                Some(run_on_core(&this.core, |core| async move {
                    core.inspect_torrent_source(path).await
                }))
            });
            if let Ok(Some(inspect)) = inspect {
                if let Ok(Ok(info)) = inspect.await {
                    let _ = this.update(cx, |this, cx| {
                        if this.form.path.read(cx).value().as_str() == value {
                            this.source_info = Some(info);
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn can_create(&self, cx: &App) -> bool {
        !self.is_busy()
            && self.result.is_none()
            && !self.form.path.read(cx).value().is_empty()
            && !self.form.output.read(cx).value().is_empty()
    }

    fn start_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_create(cx) {
            return;
        }
        let req = self.form.request(cx);
        let id = format!("desktop-tor-{}", NEXT_JOB.fetch_add(1, Ordering::Relaxed));
        self.job = Some(id.clone());
        self.progress = CreateTorrentProgress {
            hashed: 0,
            total: 0,
        };
        cx.notify();
        let (progress_tx, progress_rx) = async_channel::unbounded();
        let rx = run_on_core(&self.core, |core| async move {
            let dir = req.output_dir.clone();
            let result = core
                .create_torrent(id, req, move |p| {
                    let _ = progress_tx.try_send(p);
                })
                .await;
            if result.is_ok() {
                let _ = core.record_history_directory(&dir).await;
            }
            result
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Ok(progress) = progress_rx.recv().await {
                if this
                    .update(cx, |v, cx| {
                        v.progress = progress;
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let res = rx.await;
            let _ = this.update(cx, |v, cx| {
                v.job = None;
                match res {
                    Ok(Ok(result)) => v.result = Some(result),
                    Ok(Err(e)) if e == "task.create-torrent-cancelled" => {
                        Tone::Info.msg(v.core.i18n().t(&e), cx)
                    }
                    Ok(Err(e)) => Tone::Error.msg(e, cx),
                    Err(e) => Tone::Error.msg(e.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_form(&self, p: RisukoPalette, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.core.i18n();
        let form = &self.form;
        let busy = self.is_busy();
        let field = |key: &str, element: AnyElement| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(p.text_2)
                        .child(t.t(key)),
                )
                .child(element)
        };
        let path = |state, key| control_input(state, p).readonly(true).aria_label(t.t(key));
        let text = |state, key| control_input(state, p).disabled(busy).aria_label(t.t(key));
        let textarea = |state, key| {
            control_textarea(state, p)
                .disabled(busy)
                .aria_label(t.t(key))
                .font_family(font_family_for_pref("mono"))
        };
        let padding = self.source_info.as_ref().and_then(|info| {
            let size = form.piece_length(cx).unwrap_or(info.auto_piece_length);
            let pad = *info.hybrid_padding.get(&size)?;
            (form.version(cx) == MetaVersion::Hybrid && pad > info.total_length).then(|| {
                t.t_args(
                    "task.create-torrent-padding-warning",
                    &[
                        ("padding", &bytes_to_size(pad)),
                        ("size", &bytes_to_size(info.total_length)),
                    ],
                )
            })
        });
        let mut body = v_flex()
            .gap(px(12.))
            .child(field(
                "task.create-torrent-source",
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(path(&form.path, "task.create-torrent-source")),
                    )
                    .child(
                        Button::new("ctor-pick-file")
                            .small()
                            .label(t.t("task.create-torrent-pick-file"))
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.pick(false, false, w, cx))),
                    )
                    .child(
                        Button::new("ctor-pick-dir")
                            .small()
                            .label(t.t("task.create-torrent-pick-folder"))
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.pick(true, false, w, cx))),
                    )
                    .into_any_element(),
            ))
            .child(field(
                "task.create-torrent-save-to",
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(path(&form.output, "task.create-torrent-save-to")),
                    )
                    .child(
                        icon_button("ctor-output", t.t("task.create-torrent-save-to"), 28.)
                            .child(Icon::new(IconName::FolderOpen).size(px(14.)))
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| v.pick(true, true, w, cx))),
                    )
                    .into_any_element(),
            ))
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(field(
                        "task.create-torrent-format",
                        Select::new(&form.format)
                            .accessibility_label(t.t("task.create-torrent-format"))
                            .disabled(busy)
                            .into_any_element(),
                    ))
                    .child(field(
                        "task.task-piece-length",
                        Select::new(&form.piece)
                            .accessibility_label(t.t("task.task-piece-length"))
                            .disabled(busy)
                            .into_any_element(),
                    )),
            )
            .when_some(padding, |col, warning| {
                col.child(
                    h_flex()
                        .gap(px(8.))
                        .p(px(8.))
                        .rounded(px(6.))
                        .bg(p.warning.opacity(0.1))
                        .child(
                            div()
                                .flex_1()
                                .text_size(px(11.))
                                .text_color(p.warning)
                                .child(warning),
                        )
                        .child(
                            Button::new("ctor-use-v2")
                                .small()
                                .label(t.t("task.create-torrent-use-v2"))
                                .disabled(busy)
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.form.format.update(cx, |s, cx| {
                                        s.set_selected_value(&MetaVersion::V2, w, cx)
                                    })
                                })),
                        ),
                )
            })
            .child(field(
                "task.create-torrent-trackers",
                textarea(&form.trackers, "task.create-torrent-trackers").into_any_element(),
            ));
        for (id, key, hint, value) in [
            (
                "ctor-seed",
                "task.create-torrent-seed",
                "task.create-torrent-seed-hint",
                form.seed,
            ),
            (
                "ctor-private",
                "task.create-torrent-private",
                "task.create-torrent-private-hint",
                form.private,
            ),
        ] {
            body = body.child(
                h_flex()
                    .gap(px(12.))
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().text_size(px(12.)).child(t.t(key)))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(p.text_2)
                                    .child(t.t(hint)),
                            ),
                    )
                    .child(
                        Switch::new(id)
                            .accessibility_label(t.t(key))
                            .checked(value)
                            .disabled(busy)
                            .on_click(cx.listener(move |v, value: &bool, _, cx| {
                                if id == "ctor-seed" {
                                    v.form.seed = *value
                                } else {
                                    v.form.private = *value
                                };
                                cx.notify();
                            })),
                    ),
            );
        }
        body.child(
            h_flex().child(
                Button::new("ctor-more")
                    .small()
                    .ghost()
                    .aria_expanded(form.more)
                    .label(t.t("task.create-torrent-more-options"))
                    .icon(if form.more {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .on_click(cx.listener(|v, _, _, cx| {
                        v.form.more = !v.form.more;
                        cx.notify();
                    })),
            ),
        )
        .when(form.more, |col| {
            col.child(field(
                "task.create-torrent-web-seeds",
                textarea(&form.web_seeds, "task.create-torrent-web-seeds").into_any_element(),
            ))
            .child(
                h_flex()
                    .gap(px(12.))
                    .child(field(
                        "task.task-bittorrent-comment",
                        text(&form.comment, "task.task-bittorrent-comment").into_any_element(),
                    ))
                    .child(field(
                        "task.create-torrent-source-tag",
                        text(&form.source_tag, "task.create-torrent-source-tag").into_any_element(),
                    )),
            )
        })
    }

    fn render_result(
        &self,
        result: &CreateTorrentResult,
        p: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.core.i18n();
        let output = result.output.clone();
        let magnet = result.magnet.clone();
        let mut body = v_flex()
            .gap(px(8.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        Icon::new(IconName::CircleCheck)
                            .size(px(18.))
                            .text_color(p.success),
                    )
                    .child(result.name.clone()),
            )
            .child(t.t_args(
                "task.create-torrent-summary",
                &[
                    ("count", &result.file_count.to_string()),
                    ("size", &bytes_to_size(result.total_length)),
                ],
            ))
            .when(result.gid.is_some(), |col| {
                col.child(t.t("task.create-torrent-seeding"))
            })
            .when_some(result.seed_error.as_ref(), |col, error| {
                col.child(
                    div()
                        .text_color(p.danger)
                        .child(t.t_args("task.create-torrent-seed-failed", &[("error", error)])),
                )
            });
        for (key, value) in [
            ("task.create-torrent-saved-to", Some(&output)),
            (
                "task.create-torrent-info-hash-v1",
                result.info_hash.as_ref(),
            ),
            (
                "task.create-torrent-info-hash-v2",
                result.info_hash_v2.as_ref(),
            ),
            ("task.create-torrent-magnet", Some(&magnet)),
        ] {
            if let Some(value) = value {
                let mut row = h_flex()
                    .gap(px(6.))
                    .items_center()
                    .p(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font_family_for_pref("mono"))
                            .child(value.clone()),
                    );
                if key == "task.create-torrent-saved-to" {
                    let path = output.clone();
                    row = row.child(
                        icon_button("ctor-reveal", t.t("task.show-in-folder"), 24.)
                            .child(Icon::new(IconName::FolderOpen).size(px(14.)))
                            .on_click(move |_, _, cx| {
                                if let Err(e) = os_services::reveal_in_folder(Path::new(&path)) {
                                    Tone::Error.msg(e, cx);
                                }
                            }),
                    );
                } else if key == "task.create-torrent-magnet" {
                    let magnet = magnet.clone();
                    row = row.child(
                        Button::new("ctor-copy-magnet")
                            .small()
                            .label(t.t("edit.copy"))
                            .on_click(cx.listener(move |v, _, _, cx| {
                                copy_to_clipboard(&v.core, magnet.clone(), cx);
                                Tone::Success
                                    .msg(v.core.i18n().t("task.create-torrent-copied"), cx);
                            })),
                    );
                }
                body = body.child(
                    v_flex()
                        .gap(px(4.))
                        .child(div().text_color(p.text_2).child(t.t(key)))
                        .child(row),
                );
            }
        }
        body.text_size(px(12.))
    }
}

impl Render for CreateTorrentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let busy = self.is_busy();
        let result = self.result.is_some();
        let size = window.viewport_size();
        let body = if let Some(result) = &self.result {
            self.render_result(result, p, cx).into_any_element()
        } else {
            self.render_form(p, cx).into_any_element()
        };
        v_flex()
            .id("create-torrent-dialog")
            .w((size.width * 0.92).min(px(576.)))
            .max_h(size.height * 0.85)
            .rounded(px(8.))
            .bg(p.bg)
            .border_1()
            .border_color(p.border_strong)
            .shadow_xl()
            .overflow_hidden()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(8.))
                    .px(px(16.))
                    .py(px(12.))
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        Icon::new(IconName::FilePlus)
                            .size(px(16.))
                            .text_color(p.success),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(14.))
                            .font_medium()
                            .child(t.t("task.create-torrent")),
                    )
                    .child(
                        icon_button("ctor-close", t.t("window.close"), 26.)
                            .child(Icon::new(IconName::X).size(px(14.)))
                            .on_click(cx.listener(|v, _, w, cx| {
                                if let Some(id) = &v.job {
                                    v.core.cancel_create_torrent(id);
                                }
                                (v.on_close)(w, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .id("ctor-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .px(px(16.))
                    .py(px(12.))
                    .child(body),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(p.border)
                    .px(px(16.))
                    .py(px(12.))
                    .when(busy, |row| {
                        let pc = if self.progress.total == 0 {
                            0.
                        } else {
                            (self.progress.hashed as f64 / self.progress.total as f64).clamp(0., 1.)
                        };
                        row.child(
                            v_flex()
                                .min_w_0()
                                .flex_1()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(5.))
                                        .rounded_full()
                                        .bg(p.surface_2)
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(gpui_kit::relative(pc as f32))
                                                .bg(p.primary),
                                        ),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .text_size(px(11.))
                                        .text_color(p.text_2)
                                        .child(t.t_args(
                                            "task.create-torrent-hashing",
                                            &[
                                                ("percent", &((pc * 100.) as u32).to_string()),
                                                ("done", &bytes_to_size(self.progress.hashed)),
                                                ("total", &bytes_to_size(self.progress.total)),
                                            ],
                                        )),
                                ),
                        )
                    })
                    .when(result, |row| {
                        row.child(
                            Button::new("ctor-another")
                                .small()
                                .ghost()
                                .label(t.t("task.create-torrent-another"))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.form = Form::new(&v.core, w, cx);
                                    v.source_info = None;
                                    v.result = None;
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("ctor-done")
                                .small()
                                .primary()
                                .label(t.t("task.create-torrent-done"))
                                .on_click(cx.listener(|v, _, w, cx| (v.on_close)(w, cx))),
                        )
                    })
                    .when(!result, |row| {
                        row.child(
                            Button::new("ctor-cancel")
                                .small()
                                .ghost()
                                .label(t.t("app.cancel"))
                                .on_click(cx.listener(|v, _, w, cx| {
                                    if let Some(id) = &v.job {
                                        v.core.cancel_create_torrent(id);
                                    } else {
                                        (v.on_close)(w, cx);
                                    }
                                })),
                        )
                        .child(
                            Button::new("ctor-submit")
                                .small()
                                .primary()
                                .loading(busy)
                                .disabled(!self.can_create(cx))
                                .label(t.t("task.create-torrent-create"))
                                .on_click(cx.listener(|v, _, w, cx| v.start_create(w, cx))),
                        )
                    }),
            )
            .test_support()
    }
}
