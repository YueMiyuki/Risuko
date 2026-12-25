use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Context, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::ltr_value;

use super::{Busy, Cloudflare, Found, Way, TITLE};
use crate::ui::kit::modal::{Dialog as _, Leave};
use crate::ui::kit::{
    check, code_area, labelled, picker, remark, Btn, Sheet, Tabs, TextStyle as _,
};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::system::open_url;
use crate::ui::theme::{mono_font_family, sp, Palette};

impl Cloudflare {
    fn what(&self, cx: &App) -> impl IntoElement {
        let p = Palette::current(cx);
        let host = ltr_value(i18n(cx).locale(), &self.challenge.host);
        let explain = if self.challenge.was_retried {
            "task.task-cloudflare-tls-fingerprint"
        } else {
            "task.task-cloudflare-explain"
        };
        let explain = div()
            .text_size(sp(13.))
            .text_color(p.text_2)
            .child(paragraph(tr(explain, cx)));
        v_flex()
            .gap(gap::GROUP)
            .child(
                v_flex()
                    .child(div().truncate().body(&p).child(self.challenge.name.clone()))
                    .child(div().truncate().note(&p).child(host)),
            )
            .child(if self.challenge.was_retried {
                explain
                    .p(inset::WELL)
                    .rounded(px(10.))
                    .bg(p.danger_soft)
                    .text_color(p.text_1)
            } else {
                explain
            })
    }

    fn preview_line(&self, cx: &App) -> Option<impl IntoElement> {
        let p = Palette::current(cx);
        let cookies = self.preview.as_ref()?;
        let count = cookies.count.to_string();
        let count = i18n(cx).t_args("task.task-cloudflare-preview-title", &[("count", &count)]);
        let clearance = if cookies.has_cf_clearance {
            let name = "cf_clearance".to_string();
            remark(IconName::CircleCheck, p.success, name, cx)
        } else {
            let missing = tr("task.task-cloudflare-no-clearance-badge", cx);
            remark(IconName::TriangleAlert, p.warning, missing, cx)
        };
        let names = ltr_value(i18n(cx).locale(), &cookies.cookie_names.join(", "));
        Some(
            v_flex()
                .gap(gap::BOUND)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .justify_between()
                        .gap(gap::PEER)
                        .child(div().note(&p).child(count))
                        .child(clearance),
                )
                .child(
                    div()
                        .id("cf-cookie-names")
                        .max_h(px(64.))
                        .overflow_y_scroll()
                        .p(inset::CONTROL)
                        .rounded(px(7.))
                        .bg(p.fill)
                        .font_family(mono_font_family())
                        .text_size(sp(11.))
                        .text_color(p.text_2)
                        .child(paragraph(names)),
                ),
        )
    }

    fn cookies(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let ways = Tabs::new(self.way, move |way, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.way = way;
                cx.notify();
            });
        })
        .segments()
        .tab(
            "cf-from-browser",
            tr("task.task-cloudflare-from-browser", cx),
            Way::Browser,
        )
        .tab("cf-from-paste", tr("edit.paste", cx), Way::Paste);
        let p = Palette::current(cx);
        let choice = match (self.way, &self.browsers) {
            (Way::Paste, _) => code_area(&self.pasted, cx).into_any_element(),
            (Way::Browser, Found::Looking) => div().h(px(30.)).into_any_element(),
            (Way::Browser, Found::Nothing) => div()
                .note(&p)
                .child(paragraph(tr("task.task-cookie-import-no-browsers", cx)))
                .into_any_element(),
            (Way::Browser, Found::Some { picker: state, .. }) => {
                let preview = Btn::new("cf-preview", tr("task.task-cloudflare-preview", cx))
                    .with_icon(IconName::Eye)
                    .busy(self.busy == Busy::Previewing)
                    .on_click(cx.listener(|this, _, window, cx| this.preview(window, cx)));
                v_flex()
                    .gap(gap::PEER)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(picker(state, cx).id("cf-browser")),
                            )
                            .child(preview),
                    )
                    .children(self.preview_line(cx))
                    .into_any_element()
            }
        };
        let column = v_flex()
            .gap(gap::PEER)
            .child(h_flex().flex_row_dir(cx).child(ways))
            .child(choice);
        labelled(tr("task.task-cloudflare-pick-browser", cx), column, cx)
    }

    fn agent(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let detect_label = if self.is_detecting {
            "task.task-cloudflare-ua-capturing"
        } else {
            "task.task-cloudflare-ua-detect"
        };
        let detect = Btn::new("cf-detect-ua", tr(detect_label, cx))
            .quiet()
            .small()
            .disabled(self.is_detecting)
            .on_click(cx.listener(|this, _, window, cx| this.detect_agent(window, cx)));
        v_flex()
            .gap(gap::BOUND)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .justify_between()
                    .gap(gap::PEER)
                    .child(div().note(&p).child(tr("task.task-user-agent", cx)))
                    .child(detect),
            )
            .child(code_area(&self.agent, cx))
    }
}

impl Render for Cloudflare {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        let skip = check(
            "cf-skip-domain",
            self.skips_host,
            SharedString::from(tr("task.task-cloudflare-skip", cx)),
            move |on, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.skips_host = on;
                    cx.notify();
                });
            },
        );
        let body = v_flex()
            .gap(gap::SECTION)
            .child(self.what(cx))
            .child(self.cookies(cx))
            .child(self.agent(cx))
            .child(skip);
        let open = Btn::new(
            "cf-open-browser",
            tr("task.task-cloudflare-open-browser", cx),
        )
        .with_icon(IconName::ExternalLink)
        .disabled(self.challenge.url.is_empty())
        .on_click(cx.listener(|this, _, window, cx| {
            open_url(&this.challenge.url, window, cx);
        }));
        let cancel = Btn::new("cf-dismiss", tr("app.cancel", cx))
            .disabled(self.busy == Busy::Retrying)
            .on_click(cx.listener(|this, _, window, cx| this.leave(Leave::Escape, window, cx)));
        let retry = Btn::new("cf-retry", tr("task.task-cloudflare-retry", cx))
            .primary()
            .disabled(self.busy != Busy::No || !self.can_retry(cx))
            .busy(self.busy == Busy::Retrying)
            .on_click(cx.listener(|this, _, window, cx| this.retry(window, cx)));
        let sheet = Sheet::new("cloudflare-dialog", tr(TITLE, cx))
            .width(460.)
            .child(
                div()
                    .id("cf-body")
                    .min_h_0()
                    .overflow_y_scroll()
                    .when(self.busy == Busy::Retrying, |body| body.opacity(0.6))
                    .child(body),
            )
            .start(open)
            .action(cancel)
            .action(retry);
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .min_h_0()
            .child(sheet)
    }
}
