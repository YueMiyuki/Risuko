use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    Styled as _, Window,
};
use risuko_core::RisukoCore;
use serde_json::{json, Map, Value};

use crate::ui::theme::RisukoPalette;
use crate::ui::{run_on_core, BoxUiAction};

pub struct EditTaskView {
    core: Arc<RisukoCore>,
    gid: String,
    out_input: Entity<InputState>,
    dir_input: Entity<InputState>,
    dl_limit_input: Entity<InputState>,
    ul_limit_input: Entity<InputState>,
    split_input: Entity<InputState>,
    schedule_mins_input: Entity<InputState>,
    busy: bool,
    error: Option<String>,
    on_done: BoxUiAction,
    on_cancel: BoxUiAction,
}

impl EditTaskView {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        window: &mut Window,
        cx: &mut Context<Self>,
        on_done: impl Fn(&mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let out_input = cx.new(|cx| InputState::new(window, cx).placeholder("Output filename"));
        let dir_input = cx.new(|cx| InputState::new(window, cx).placeholder("Directory"));
        let dl_limit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Download limit (bytes/s)"));
        let ul_limit_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Upload limit (bytes/s)"));
        let split_input = cx.new(|cx| InputState::new(window, cx).placeholder("Connections"));
        let schedule_mins_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Delay start by N minutes (optional)")
        });

        let mut view = Self {
            core,
            gid,
            out_input,
            dir_input,
            dl_limit_input,
            ul_limit_input,
            split_input,
            schedule_mins_input,
            busy: false,
            error: None,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        };
        view.load_existing(window, cx);
        view
    }

    fn load_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gid = self.gid.clone();
        let rx = run_on_core(
            &self.core,
            |core| async move { core.task_detail(&gid).await },
        );
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = this.update_in(cx, |v, window, cx| {
                    let set = |ent: &Entity<InputState>,
                               key: &str,
                               window: &mut Window,
                               cx: &mut Context<Self>| {
                        if let Some(val) = snap.options.get(key).or_else(|| snap.task.get(key)) {
                            let txt = match val {
                                Value::String(s) => s.clone(),
                                Value::Number(n) => n.to_string(),
                                _ => String::new(),
                            };
                            if !txt.is_empty() {
                                ent.update(cx, |s, cx| s.set_value(txt, window, cx));
                            }
                        }
                    };
                    set(&v.out_input, "out", window, cx);
                    set(&v.dir_input, "dir", window, cx);
                    set(&v.dl_limit_input, "max-download-limit", window, cx);
                    set(&v.ul_limit_input, "max-upload-limit", window, cx);
                    set(&v.split_input, "split", window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut opts = Map::new();
        let pairs = [
            (
                "max-download-limit",
                self.dl_limit_input.read(cx).value().trim().to_string(),
            ),
            (
                "max-upload-limit",
                self.ul_limit_input.read(cx).value().trim().to_string(),
            ),
            (
                "split",
                self.split_input.read(cx).value().trim().to_string(),
            ),
        ];
        for (k, v) in pairs {
            if !v.is_empty() {
                opts.insert(k.to_string(), Value::String(v));
            }
        }
        let out = self.out_input.read(cx).value().trim().to_string();
        let dir = self.dir_input.read(cx).value().trim().to_string();
        let schedule_mins: Option<u64> = self
            .schedule_mins_input
            .read(cx)
            .value()
            .trim()
            .parse()
            .ok();

        let gid = self.gid.clone();
        self.busy = true;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            if !opts.is_empty() {
                core.change_task_option(&gid, opts).await?;
            }
            if !out.is_empty() || !dir.is_empty() {
                let mut patch = Map::new();
                if !out.is_empty() {
                    patch.insert("out".into(), json!(out));
                }
                if !dir.is_empty() {
                    patch.insert("dir".into(), json!(dir));
                }
                let _ = core.update_task(&gid, Value::Object(patch)).await;
            }
            if let Some(mins) = schedule_mins.filter(|&m| m > 0) {
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                core.set_task_schedule(&gid, now_ms + mins * 60_000).await?;
            }
            Ok::<(), String>(())
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.busy = false;
                match res {
                    Ok(Ok(())) => (v.on_done)(window, cx),
                    Ok(Err(e)) => {
                        v.error = Some(e);
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        })
        .detach();
    }
}

impl Render for EditTaskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        v_flex()
            .w(px(460.))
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
                            .child("Edit Task & Schedule"),
                    )
                    .child(
                        Button::new("edit-close")
                            .ghost()
                            .xsmall()
                            .icon(IconName::X)
                            .on_click(cx.listener(|this, _, window, cx| {
                                (this.on_cancel)(window, cx);
                            })),
                    ),
            )
            .child(Input::new(&self.out_input))
            .child(Input::new(&self.dir_input))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.dl_limit_input)))
                    .child(div().flex_1().child(Input::new(&self.ul_limit_input))),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.split_input)))
                    .child(div().flex_1().child(Input::new(&self.schedule_mins_input))),
            )
            .when_some(self.error.clone(), |col, e| {
                col.child(div().text_xs().text_color(palette.danger).child(e))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("edit-cancel").small().label("Cancel").on_click(
                        cx.listener(|this, _, window, cx| {
                            (this.on_cancel)(window, cx);
                        }),
                    ))
                    .child(
                        Button::new("edit-save")
                            .primary()
                            .small()
                            .loading(self.busy)
                            .label("Save")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.save(window, cx);
                            })),
                    ),
            )
    }
}
