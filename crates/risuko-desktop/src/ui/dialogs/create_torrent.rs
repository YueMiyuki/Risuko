use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    h_flex, v_flex, Disableable as _, Icon, IndexPath, Sizable as _, StyledExt as _,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, TestSupportExt as _, Window,
};
use risuko_bt::core::MetaVersion;
use risuko_core::i18n::I18n;
use risuko_core::torrent_ops::{
    CreateTorrentProgress, CreateTorrentRequest, CreateTorrentResult, TorrentSourceInfo,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::RisukoCore;

use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, tabular_nums, RisukoPalette};
use crate::ui::toast;
use crate::ui::widgets::IconBtn;
use crate::ui::{
    control_input, control_select, control_textarea, icon_button, prompt_directory, prompt_files,
    run_on_core, BoxUiAction, Choice,
};

static NEXT_JOB: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickTarget {
    SourceFile,
    SourceDir,
    OutputDir,
}

enum CreateState {
    Idle,
    Hashing {
        job_id: String,
        progress: CreateTorrentProgress,
        cancelling: bool,
    },
    Done(CreateTorrentResult),
}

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
        let output = cx.new(|cx| InputState::new(window, cx));
        Self {
            path: cx.new(|cx| {
                InputState::new(window, cx).placeholder(t.t("task.create-torrent-no-source"))
            }),
            output,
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
    source_is_dir: bool,
    add_task_waiting: bool,
    source_info: Option<TorrentSourceInfo>,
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
        Self {
            form: Form::new(&core, window, cx),
            core,
            source_is_dir: false,
            add_task_waiting: false,
            source_info: None,
            state: CreateState::Idle,
            on_close: Box::new(on_close),
        }
    }

    pub fn set_add_task_waiting(&mut self, waiting: bool, cx: &mut Context<Self>) {
        if self.add_task_waiting != waiting {
            self.add_task_waiting = waiting;
            cx.notify();
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.state, CreateState::Hashing { .. })
    }

    fn can_create(&self, cx: &App) -> bool {
        matches!(self.state, CreateState::Idle)
            && !self.form.path.read(cx).value().is_empty()
            && !self.form.output.read(cx).value().is_empty()
    }

    fn pick(&mut self, target: PickTarget, window: &mut Window, cx: &mut Context<Self>) {
        let rx = match target {
            PickTarget::SourceFile => prompt_files(false, cx),
            PickTarget::SourceDir | PickTarget::OutputDir => prompt_directory(cx),
        };
        cx.spawn_in(window, async move |this, cx| {
            let paths = match rx.await {
                Ok(Ok(Some(paths))) => paths,
                Ok(Err(e)) => {
                    let _ = this.update_in(cx, |_, w, cx| toast::error(e.to_string(), w, cx));
                    return;
                }
                Ok(Ok(None)) | Err(_) => return,
            };
            let Some(path) = paths.first() else {
                return;
            };
            let value = path.to_string_lossy().into_owned();
            let parent = path.parent().map(|p| p.to_string_lossy().into_owned());
            let inspect = this.update_in(cx, |view, window, cx| {
                view.apply_picked_path(target, value.clone(), parent, window, cx)
            });
            if let Ok(Some(inspect)) = inspect {
                if let Ok(Ok(info)) = inspect.await {
                    let _ = this.update(cx, |view, cx| {
                        if view.form.path.read(cx).value().as_str() == value {
                            view.source_info = Some(info);
                            cx.notify();
                        }
                    });
                }
            }
        })
        .detach();
    }

    fn apply_picked_path(
        &mut self,
        target: PickTarget,
        value: String,
        parent: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<tokio::sync::oneshot::Receiver<Result<TorrentSourceInfo, String>>> {
        if !matches!(self.state, CreateState::Idle) {
            return None;
        }
        if target == PickTarget::OutputDir {
            self.form
                .output
                .update(cx, |s, cx| s.set_value(value, window, cx));
            cx.notify();
            return None;
        }
        self.source_is_dir = target == PickTarget::SourceDir;
        self.form
            .path
            .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
        if self.form.output.read(cx).value().is_empty() {
            if let Some(parent_dir) = parent {
                self.form
                    .output
                    .update(cx, |s, cx| s.set_value(parent_dir, window, cx));
            }
        }
        self.source_info = None;
        cx.notify();
        Some(run_on_core(&self.core, |core| async move {
            core.inspect_torrent_source(value).await
        }))
    }

    fn start_create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_create(cx) {
            return;
        }
        let req = self.form.request(cx);
        let id = format!("desktop-tor-{}", NEXT_JOB.fetch_add(1, Ordering::Relaxed));
        self.state = CreateState::Hashing {
            job_id: id.clone(),
            progress: CreateTorrentProgress {
                hashed: 0,
                total: 0,
            },
            cancelling: false,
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
                        if let CreateState::Hashing { progress: slot, .. } = &mut v.state {
                            *slot = progress;
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    return;
                }
            }
            let res = rx.await;
            let _ = this.update_in(cx, |v, w, cx| v.finish_create(res, w, cx));
        })
        .detach();
    }

    fn finish_create(
        &mut self,
        res: Result<Result<CreateTorrentResult, String>, tokio::sync::oneshot::error::RecvError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = self.core.i18n();
        match res {
            Ok(Ok(result)) => {
                if let Some(se) = &result.seed_error {
                    toast::warning(
                        t.t_args("task.create-torrent-seed-failed", &[("error", se)]),
                        window,
                        cx,
                    );
                } else {
                    toast::success(t.t("task.create-torrent-done"), window, cx);
                }
                self.state = CreateState::Done(result);
            }
            Ok(Err(e)) if e == "task.create-torrent-cancelled" => {
                self.state = CreateState::Idle;
                toast::info(t.t(&e), window, cx);
            }
            Ok(Err(e)) => {
                self.state = CreateState::Idle;
                toast::error(e, window, cx);
            }
            Err(e) => {
                self.state = CreateState::Idle;
                toast::error(e.to_string(), window, cx);
            }
        }
        cx.notify();
    }

    fn cancel_or_close(
        &mut self,
        close_when_hashing: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let CreateState::Hashing {
            job_id, cancelling, ..
        } = &mut self.state
        {
            if !*cancelling {
                *cancelling = true;
                self.core.cancel_create_torrent(job_id);
                cx.notify();
            }
            if !close_when_hashing {
                return;
            }
        }
        (self.on_close)(window, cx);
    }

    fn padding_warning(&self, t: &I18n, cx: &App) -> Option<String> {
        let info = self.source_info.as_ref()?;
        let size = self.form.piece_length(cx).unwrap_or(info.auto_piece_length);
        let pad = *info.hybrid_padding.get(&size)?;
        (self.form.version(cx) == MetaVersion::Hybrid && pad > info.total_length).then(|| {
            t.t_args(
                "task.create-torrent-padding-warning",
                &[
                    ("padding", &bytes_to_size(pad)),
                    ("size", &bytes_to_size(info.total_length)),
                ],
            )
        })
    }

    fn render_source_fields(&self, t: &I18n, p: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let busy = self.is_busy();
        let has_src = !self.form.path.read(cx).value().is_empty();
        v_flex()
            .gap(gap::GROUP)
            .child(labeled_field(
                t.t("task.create-torrent-source"),
                p,
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .items_center()
                    .when(has_src, |row| {
                        row.child(
                            Icon::new(if self.source_is_dir {
                                IconName::Folder
                            } else {
                                IconName::File
                            })
                            .size(px(14.))
                            .text_color(p.text_2),
                        )
                    })
                    .child(
                        div().flex_1().min_w_0().child(
                            control_input(&self.form.path, p)
                                .readonly(true)
                                .aria_label(t.t("task.create-torrent-source")),
                        ),
                    )
                    .child(
                        Button::new("ctor-pick-file")
                            .outline()
                            .h(px(34.))
                            .px(inset::WELL)
                            .icon(Icon::new(IconName::FilePlus).size(px(13.)))
                            .label(t.t("task.create-torrent-pick-file"))
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.pick(PickTarget::SourceFile, w, cx);
                            })),
                    )
                    .child(
                        Button::new("ctor-pick-dir")
                            .outline()
                            .h(px(34.))
                            .px(inset::WELL)
                            .icon(Icon::new(IconName::FolderPlus).size(px(13.)))
                            .label(t.t("task.create-torrent-pick-folder"))
                            .disabled(busy)
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.pick(PickTarget::SourceDir, w, cx);
                            })),
                    )
                    .into_any_element(),
            ))
            .child(labeled_field(
                t.t("task.create-torrent-save-to"),
                p,
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::PEER)
                    .items_center()
                    .child(
                        div().flex_1().min_w_0().child(
                            control_input(&self.form.output, p)
                                .readonly(true)
                                .aria_label(t.t("task.create-torrent-save-to")),
                        ),
                    )
                    .child(
                        IconBtn::new("ctor-output", IconName::FolderOpen)
                            .input_addon()
                            .disabled(busy)
                            .tooltip(t.t("task.create-torrent-save-to"))
                            .on_click(cx.listener(|v, _, w, cx| {
                                v.pick(PickTarget::OutputDir, w, cx);
                            }))
                            .render(p),
                    )
                    .into_any_element(),
            ))
    }

    fn render_toggles(&self, t: &I18n, p: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let busy = self.is_busy();
        let mut col = v_flex().gap(gap::GROUP);
        for (id, key, hint, value) in [
            (
                "ctor-seed",
                "task.create-torrent-seed",
                "task.create-torrent-seed-hint",
                self.form.seed,
            ),
            (
                "ctor-private",
                "task.create-torrent-private",
                "task.create-torrent-private-hint",
                self.form.private,
            ),
        ] {
            col = col.child(
                h_flex()
                    .gap(gap::GROUP)
                    .items_center()
                    .child(
                        v_flex()
                            .flex_1()
                            .child(div().text_size(sp(12.)).child(t.t(key)))
                            .child(
                                div()
                                    .text_size(sp(11.))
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
                                    v.form.seed = *value;
                                } else {
                                    v.form.private = *value;
                                }
                                cx.notify();
                            })),
                    ),
            );
        }
        col
    }

    fn render_more_options(&self, t: &I18n, p: RisukoPalette) -> Div {
        let busy = self.is_busy();
        let form = &self.form;
        v_flex()
            .gap(gap::GROUP)
            .child(labeled_field(
                t.t("task.create-torrent-web-seeds"),
                p,
                control_textarea(&form.web_seeds, p)
                    .disabled(busy)
                    .aria_label(t.t("task.create-torrent-web-seeds"))
                    .font_family(mono_font_family())
                    .into_any_element(),
            ))
            .child(
                h_flex()
                    .gap(gap::GROUP)
                    .child(labeled_field(
                        t.t("task.task-bittorrent-comment"),
                        p,
                        control_input(&form.comment, p)
                            .disabled(busy)
                            .aria_label(t.t("task.task-bittorrent-comment"))
                            .into_any_element(),
                    ))
                    .child(labeled_field(
                        t.t("task.create-torrent-source-tag"),
                        p,
                        control_input(&form.source_tag, p)
                            .disabled(busy)
                            .aria_label(t.t("task.create-torrent-source-tag"))
                            .into_any_element(),
                    )),
            )
    }

    fn render_form(&self, p: RisukoPalette, cx: &mut Context<Self>) -> impl IntoElement {
        let t = self.core.i18n();
        let form = &self.form;
        let busy = self.is_busy();
        let padding = self.padding_warning(&t, cx);
        v_flex()
            .gap(gap::GROUP)
            .child(self.render_source_fields(&t, p, cx))
            .child(
                h_flex()
                    .items_start()
                    .gap(gap::GROUP)
                    .child(labeled_field(
                        t.t("task.create-torrent-format"),
                        p,
                        control_select(&form.format)
                            .accessibility_label(t.t("task.create-torrent-format"))
                            .disabled(busy)
                            .into_any_element(),
                    ))
                    .child(labeled_field(
                        t.t("task.task-piece-length"),
                        p,
                        control_select(&form.piece)
                            .accessibility_label(t.t("task.task-piece-length"))
                            .disabled(busy)
                            .into_any_element(),
                    )),
            )
            .when_some(padding, |col, warning| {
                col.child(
                    h_flex()
                        .flex_row_dir(cx)
                        .gap(gap::PEER)
                        .p(inset::CONTROL)
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.warning.opacity(0.3))
                        .bg(p.warning.opacity(0.1))
                        .items_start()
                        .child(
                            Icon::new(IconName::TriangleAlert)
                                .size(px(14.))
                                .text_color(p.warning),
                        )
                        .child(
                            div()
                                .flex_1()
                                .text_size(sp(11.))
                                .text_color(p.warning)
                                .child(warning),
                        )
                        .child(
                            Button::new("ctor-use-v2")
                                .small()
                                .outline()
                                .label(t.t("task.create-torrent-use-v2"))
                                .disabled(busy)
                                .on_click(cx.listener(|v, _, w, cx| {
                                    v.form.format.update(cx, |s, cx| {
                                        s.set_selected_value(&MetaVersion::V2, w, cx);
                                    });
                                })),
                        ),
                )
            })
            .child(labeled_field(
                t.t("task.create-torrent-trackers"),
                p,
                control_textarea(&form.trackers, p)
                    .disabled(busy)
                    .aria_label(t.t("task.create-torrent-trackers"))
                    .font_family(mono_font_family())
                    .into_any_element(),
            ))
            .child(self.render_toggles(&t, p, cx))
            .child(
                h_flex().child(
                    Button::new("ctor-more")
                        .small()
                        .ghost()
                        .aria_expanded(form.more)
                        .label(t.t("task.create-torrent-more-options"))
                        .icon(if form.more {
                            IconName::ChevronDown
                        } else {
                            crate::ui::motion::directional_icon(IconName::ChevronRight, t.is_rtl())
                        })
                        .on_click(cx.listener(|v, _, _, cx| {
                            v.form.more = !v.form.more;
                            cx.notify();
                        })),
                ),
            )
            .when(form.more, |col| col.child(self.render_more_options(&t, p)))
    }

    fn render_result(
        &self,
        result: &CreateTorrentResult,
        p: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = self.core.i18n();
        let mut body = v_flex()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .gap(gap::PEER)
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
            ("task.create-torrent-saved-to", Some(&result.output)),
            (
                "task.create-torrent-info-hash-v1",
                result.info_hash.as_ref(),
            ),
            (
                "task.create-torrent-info-hash-v2",
                result.info_hash_v2.as_ref(),
            ),
            ("task.create-torrent-magnet", Some(&result.magnet)),
        ] {
            if let Some(value) = value {
                body = body.child(self.render_result_field(key, value, &t, p, cx));
            }
        }
        body.text_size(sp(12.))
    }

    fn render_result_field(
        &self,
        key: &str,
        value: &str,
        t: &I18n,
        p: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = h_flex()
            .gap(gap::PEER)
            .items_center()
            .p(inset::CONTROL)
            .rounded(px(6.))
            .border_1()
            .border_color(p.border)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(mono_font_family())
                    .child(value.to_owned()),
            );
        if key == "task.create-torrent-saved-to" {
            let path = value.to_owned();
            row = row.child(
                icon_button("ctor-reveal", t.t("task.show-in-folder"), 24.)
                    .child(Icon::new(IconName::FolderOpen).size(px(14.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        toast::reveal_folder(&path, &v.core.i18n(), w, cx);
                    })),
            );
        } else if key == "task.create-torrent-magnet" {
            let magnet = value.to_owned();
            row = row.child(
                Button::new("ctor-copy-magnet")
                    .small()
                    .label(t.t("edit.copy"))
                    .icon(Icon::new(IconName::Copy).size(px(13.)))
                    .on_click(cx.listener(move |v, _, w, cx| {
                        let ok = v.core.i18n().t("task.create-torrent-copied");
                        toast::copy_text(&v.core, magnet.clone(), ok, w, cx);
                    })),
            );
        }
        v_flex()
            .gap(gap::BOUND)
            .child(div().text_color(p.text_2).child(t.t(key)))
            .child(row)
    }

    fn render_footer(&self, t: &I18n, p: RisukoPalette, cx: &mut Context<Self>) -> Div {
        let busy = self.is_busy();
        let has_result = matches!(self.state, CreateState::Done(_));
        let progress = match &self.state {
            CreateState::Hashing { progress, .. } => Some(progress),
            CreateState::Idle | CreateState::Done(_) => None,
        };
        h_flex()
            .flex_shrink_0()
            .items_center()
            .justify_end()
            .gap(gap::PEER)
            .border_t_1()
            .border_color(p.border)
            .px(inset::DIALOG)
            .py(inset::WELL)
            .when_some(progress, |row, prog| {
                let pc = if prog.total == 0 {
                    0.0
                } else {
                    (prog.hashed as f64 / prog.total as f64).clamp(0.0, 1.0)
                };
                row.child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap(gap::BOUND)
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
                                .text_size(sp(11.))
                                .font_features(tabular_nums())
                                .text_color(p.text_2)
                                .child(t.t_args(
                                    "task.create-torrent-hashing",
                                    &[
                                        ("percent", &((pc * 100.0) as u32).to_string()),
                                        ("done", &bytes_to_size(prog.hashed)),
                                        ("total", &bytes_to_size(prog.total)),
                                    ],
                                )),
                        ),
                )
            })
            .when(has_result, |row| {
                row.child(
                    Button::new("ctor-another")
                        .small()
                        .ghost()
                        .label(t.t("task.create-torrent-another"))
                        .on_click(cx.listener(|v, _, w, cx| {
                            v.form = Form::new(&v.core, w, cx);
                            v.source_is_dir = false;
                            v.source_info = None;
                            v.state = CreateState::Idle;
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
            .when(!has_result, |row| {
                row.child(
                    Button::new("ctor-cancel")
                        .small()
                        .ghost()
                        .label(t.t("app.cancel"))
                        .on_click(cx.listener(|v, _, w, cx| v.cancel_or_close(false, w, cx))),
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
            })
    }
}

fn labeled_field(label: String, p: RisukoPalette, element: AnyElement) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(div().text_size(sp(11.)).text_color(p.text_2).child(label))
        .child(element)
}

impl Render for CreateTorrentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let size = window.viewport_size();
        let body = match &self.state {
            CreateState::Done(result) => self.render_result(result, p, cx).into_any_element(),
            CreateState::Idle | CreateState::Hashing { .. } => {
                self.render_form(p, cx).into_any_element()
            }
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
                    .flex_row_dir(cx)
                    .flex_shrink_0()
                    .items_center()
                    .gap(gap::PEER)
                    .px(inset::DIALOG)
                    .py(inset::WELL)
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .size(px(28.))
                            .rounded(px(6.))
                            .bg(p.surface_2)
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(
                                Icon::new(IconName::FilePlus)
                                    .size(px(14.))
                                    .text_color(p.text_2),
                            ),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_size(sp(14.))
                            .font_medium()
                            .child(t.t("task.create-torrent")),
                    )
                    .child(
                        icon_button("ctor-close", t.t("window.close"), 26.)
                            .child(Icon::new(IconName::X).size(px(14.)))
                            .on_click(cx.listener(|v, _, w, cx| v.cancel_or_close(true, w, cx))),
                    ),
            )
            .child(
                div()
                    .id("ctor-body")
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(inset::DIALOG)
                    .py(inset::WELL)
                    .child(body)
                    .overflow_y_scrollbar(),
            )
            .when(self.add_task_waiting, |col| {
                col.child(
                    div()
                        .flex_shrink_0()
                        .border_t_1()
                        .border_color(p.border)
                        .px(inset::DIALOG)
                        .py(inset::CONTROL)
                        .text_size(sp(11.))
                        .text_color(p.text_2)
                        .child(t.t("task.create-torrent-add-task-waiting")),
                )
            })
            .child(self.render_footer(&t, p, cx))
            .test_support()
    }
}
