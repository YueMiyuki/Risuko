use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Anchor, AnyElement, App, Div, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::ui::model::DesktopConfig;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};

const MAX_FAVORITE_DIRS: usize = 5;

pub type DirSelectedFn = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
pub type DirChangedFn = Rc<dyn Fn(&mut Window, &mut App) + 'static>;

#[derive(Clone, Copy)]
enum DirRowKind {
    Favorite,
    History { can_favorite: bool },
}

struct DirRowCtx<'a> {
    core: &'a Arc<RisukoCore>,
    t: &'a I18n,
    palette: RisukoPalette,
    on_select: DirSelectedFn,
    on_change: DirChangedFn,
    dismiss: DirChangedFn,
}

fn render_dir_action_btn(
    id: SharedString,
    icon: IconName,
    tip: SharedString,
    color: gpui_kit::Hsla,
    hover_bg: gpui_kit::Hsla,
    hover_fg: gpui_kit::Hsla,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> gpui_kit::Stateful<Div> {
    div()
        .id(id)
        .size(px(22.))
        .flex_shrink_0()
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(color)
        .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .on_click(move |_, w, cx| on_click(w, cx))
        .child(Icon::new(icon).size(px(13.)))
}

fn render_dir_row(
    id_prefix: &str,
    idx: usize,
    dir: String,
    kind: DirRowKind,
    ctx: &DirRowCtx<'_>,
    cx: &App,
) -> Div {
    let favorited = matches!(kind, DirRowKind::Favorite);
    let show_star = match kind {
        DirRowKind::Favorite => true,
        DirRowKind::History { can_favorite } => can_favorite,
    };
    let palette = ctx.palette;
    let tip = SharedString::from(dir.clone());
    let dir_sel = dir.clone();
    let dir_fav = dir.clone();
    let dir_rm = dir.clone();
    let core_fav = ctx.core.clone();
    let core_rm = ctx.core.clone();
    let on_select = ctx.on_select.clone();
    let change_fav = ctx.on_change.clone();
    let change_rm = ctx.on_change.clone();
    let dismiss = ctx.dismiss.clone();
    let fav_tip = SharedString::from(ctx.t.t(if favorited {
        "preferences.unfavorite-directory"
    } else {
        "preferences.favorite-directory"
    }));
    let rm_tip = SharedString::from(ctx.t.t("preferences.remove-history-directory"));

    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .gap(gap::BOUND)
        .px(inset::CONTROL)
        .py(inset::CHIP)
        .rounded(px(5.))
        .hover(|s| s.bg(palette.surface_2))
        .child(
            div()
                .id(SharedString::from(format!("{id_prefix}-sel-{idx}")))
                .flex_1()
                .min_w_0()
                .truncate()
                .cursor_pointer()
                .text_size(sp(12.))
                .text_color(palette.text_1)
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(300))
                .on_click(move |_, w, cx| {
                    on_select(dir_sel.clone(), w, cx);
                    dismiss(w, cx);
                })
                .child(dir),
        )
        .when(show_star, |row| {
            row.child(render_dir_action_btn(
                SharedString::from(format!("{id_prefix}-fav-{idx}")),
                if favorited {
                    IconName::Star
                } else {
                    IconName::StarOff
                },
                fav_tip,
                if favorited {
                    palette.warning
                } else {
                    palette.text_3
                },
                palette.surface_1,
                palette.warning,
                move |w, cx| {
                    let c = core_fav.clone();
                    let d = dir_fav.clone();
                    let cb = change_fav.clone();
                    let rx = crate::ui::run_on_core(&c, move |core| async move {
                        let _ = core.toggle_favorite_directory(&d).await;
                    });
                    w.spawn(cx, async move |cx| {
                        let _ = rx.await;
                        let _ = cx.update(|w, cx| cb(w, cx));
                    })
                    .detach();
                },
            ))
        })
        .child(render_dir_action_btn(
            SharedString::from(format!("{id_prefix}-rm-{idx}")),
            IconName::Trash,
            rm_tip,
            palette.text_3,
            palette.danger_soft,
            palette.danger,
            move |w, cx| {
                let c = core_rm.clone();
                let d = dir_rm.clone();
                let cb = change_rm.clone();
                let rx = crate::ui::run_on_core(&c, move |core| async move {
                    let _ = core.remove_history_directory(&d).await;
                });
                w.spawn(cx, async move |cx| {
                    let _ = rx.await;
                    let _ = cx.update(|w, cx| cb(w, cx));
                })
                .detach();
            },
        ))
}

pub fn render_history_dir_popover(
    id: impl Into<SharedString>,
    core: Arc<RisukoCore>,
    palette: RisukoPalette,
    on_select: DirSelectedFn,
    on_change: DirChangedFn,
) -> AnyElement {
    let id = id.into();
    let t = core.i18n();
    let tip = t.t("preferences.history-directories");
    let trigger = Button::new(SharedString::from(format!("{id}-btn")))
        .outline()
        .p_0()
        .w(px(34.))
        .h(px(34.))
        .icon(Icon::new(IconName::RotateCcw).size(px(14.)))
        .tooltip(tip);

    Popover::new(id)
        .anchor(Anchor::TopLeft)
        .trigger(trigger)
        .content(move |_, _, cx| {
            let cfg = DesktopConfig::load(&core);
            let t = core.i18n();
            let favs = cfg.favorite_directories;
            let hist = cfg.history_directories;
            let empty = favs.is_empty() && hist.is_empty();
            let show_divider = !favs.is_empty() && !hist.is_empty();
            let can_favorite = favs.len() < MAX_FAVORITE_DIRS;
            let pop_entity = cx.entity();
            let dismiss: DirChangedFn = Rc::new(move |w, cx| {
                pop_entity.update(cx, |s, cx| s.dismiss(w, cx));
            });

            if empty {
                return v_flex()
                    .w(px(360.))
                    .px(inset::CONTROL)
                    .py(inset::WELL)
                    .items_center()
                    .text_size(sp(12.))
                    .text_color(palette.text_3)
                    .child(t.t("task.no-task"));
            }

            let row_ctx = DirRowCtx {
                core: &core,
                t: &t,
                palette,
                on_select: on_select.clone(),
                on_change: on_change.clone(),
                dismiss,
            };
            let mut list = v_flex().w(px(360.)).gap(gap::BOUND);
            for (idx, d) in favs.into_iter().enumerate() {
                list = list.child(render_dir_row(
                    "hdir-fav",
                    idx,
                    d,
                    DirRowKind::Favorite,
                    &row_ctx,
                    cx,
                ));
            }
            if show_divider {
                list = list.child(div().h(px(1.)).my(gap::BOUND).bg(palette.border));
            }
            for (idx, d) in hist.into_iter().enumerate() {
                list = list.child(render_dir_row(
                    "hdir-rec",
                    idx,
                    d,
                    DirRowKind::History { can_favorite },
                    &row_ctx,
                    cx,
                ));
            }
            list
        })
        .into_any_element()
}
