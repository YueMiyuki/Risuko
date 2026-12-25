use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, Icon};
use gpui_kit::{
    div, px, AnyElement, App, Context, Div, ElementId, InteractiveElement as _, IntoElement,
    MouseButton, MouseDownEvent, ParentElement as _, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;

use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};

use super::{ContextMenu, SoulseekView, Target, ROW_H};

pub(super) fn checkbox(checked: bool, palette: RisukoPalette) -> Div {
    let mut boxed = div()
        .size(px(16.))
        .flex_shrink_0()
        .rounded(px(4.))
        .border_1()
        .flex()
        .items_center()
        .justify_center();
    boxed = if checked {
        boxed
            .bg(palette.primary)
            .border_color(palette.primary)
            .child(
                Icon::new(IconName::Check)
                    .size(px(11.))
                    .text_color(palette.primary_fg),
            )
    } else {
        boxed.bg(palette.surface_1).border_color(palette.border)
    };
    boxed
}

pub(super) fn cell(
    width: f32,
    text: impl Into<SharedString>,
    right: bool,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let el = div()
        .w(px(width))
        .flex_shrink_0()
        .truncate()
        .text_size(sp(11.5))
        .text_color(palette.text_2)
        .child(text.into());
    if right {
        el.text_end(cx)
    } else {
        el.text_start(cx)
    }
}

pub(super) fn row_shell(
    id: impl Into<ElementId>,
    selected: bool,
    palette: RisukoPalette,
    cx: &App,
) -> Stateful<Div> {
    h_flex()
        .flex_row_dir(cx)
        .id(id)
        .w_full()
        .h(px(ROW_H))
        .px(inset::CONTROL)
        .gap(gap::PEER)
        .items_center()
        .cursor_pointer()
        .text_size(sp(12.5))
        .text_color(palette.text_1)
        .when_selected(selected, palette)
}

pub(super) fn static_row_shell(
    id: impl Into<ElementId>,
    palette: RisukoPalette,
    cx: &App,
) -> Stateful<Div> {
    h_flex()
        .flex_row_dir(cx)
        .id(id)
        .w_full()
        .h(px(ROW_H))
        .px(inset::CONTROL)
        .gap(gap::PEER)
        .items_center()
        .text_size(sp(12.5))
        .text_color(palette.text_1)
}

trait SelectedStyle {
    fn when_selected(self, selected: bool, palette: RisukoPalette) -> Self;
}

impl SelectedStyle for Stateful<Div> {
    fn when_selected(self, selected: bool, palette: RisukoPalette) -> Self {
        if selected {
            self.bg(palette.primary_soft)
        } else {
            self.hover(move |style| style.bg(palette.surface_2))
        }
    }
}

pub(super) fn hint(text: impl Into<SharedString>, palette: RisukoPalette) -> Div {
    div()
        .w_full()
        .p(inset::EMPTY)
        .flex()
        .justify_center()
        .text_size(sp(12.))
        .text_color(palette.text_3)
        .child(paragraph(text.into()))
}

pub(super) fn with_context_menu(
    row: Stateful<Div>,
    target: Target,
    cx: &mut Context<SoulseekView>,
) -> Stateful<Div> {
    row.on_mouse_down(
        MouseButton::Right,
        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
            this.ctx = Some(ContextMenu {
                at: event.position,
                target: target.clone(),
            });
            cx.notify();
        }),
    )
}

type MenuAction = Box<dyn Fn(&mut SoulseekView, &mut Window, &mut Context<SoulseekView>)>;

fn menu_item(
    id: &'static str,
    label: String,
    icon: IconName,
    palette: RisukoPalette,
    action: MenuAction,
    cx: &mut Context<SoulseekView>,
) -> AnyElement {
    h_flex()
        .flex_row_dir(cx)
        .id(id)
        .h(px(28.))
        .px(inset::CONTROL)
        .gap(gap::PEER)
        .rounded(px(5.))
        .items_center()
        .cursor_pointer()
        .text_size(sp(12.))
        .text_color(palette.text_1)
        .hover(move |style| style.bg(palette.surface_2))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.ctx = None;
            action(this, window, cx);
            cx.notify();
        }))
        .child(Icon::new(icon).size(px(13.)).text_color(palette.text_2))
        .child(label)
        .into_any_element()
}

pub(super) fn slice_rows<T: Copy>(rows: &[T], range: std::ops::Range<usize>) -> Vec<T> {
    range.filter_map(|at| rows.get(at).copied()).collect()
}

type Items = Vec<AnyElement>;

fn file_menu(
    items: &mut Items,
    view: &SoulseekView,
    (user, path, size): (&str, &str, u64),
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<SoulseekView>,
) {
    let selected = view.selected_count();
    if selected > 1 {
        items.push(menu_item(
            "slsk-ctx-selected",
            t.t_args(
                "app.soulseek-download-selected",
                &[("count", &selected.to_string())],
            ),
            IconName::Download,
            palette,
            Box::new(|this, window, cx| this.download_selected(window, cx)),
            cx,
        ));
    }
    let (u, p) = (user.to_string(), path.to_string());
    items.push(menu_item(
        "slsk-ctx-download",
        t.t("app.soulseek-download"),
        IconName::Download,
        palette,
        Box::new(move |this, window, cx| {
            this.download_files(u.clone(), vec![(p.clone(), size)], None, window, cx);
        }),
        cx,
    ));
    let (u, folder) = (
        user.to_string(),
        crate::ui::soulseek_model::parent_folder(path).to_string(),
    );
    items.push(menu_item(
        "slsk-ctx-folder",
        t.t("app.soulseek-download-folder"),
        IconName::FolderDown,
        palette,
        Box::new(move |this, window, cx| {
            this.download_folder(u.clone(), folder.clone(), window, cx);
        }),
        cx,
    ));
    items.push(browse_item(user.to_string(), t, palette, cx));
    let (u, p) = (user.to_string(), path.to_string());
    items.push(menu_item(
        "slsk-ctx-link",
        t.t("app.soulseek-menu-copy-link"),
        IconName::Link,
        palette,
        Box::new(move |this, window, cx| {
            this.copy_link(&u, &p, size, window, cx);
        }),
        cx,
    ));
    items.push(copy_path_item(path.to_string(), t, palette, cx));
}

fn browse_item(
    user: String,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<SoulseekView>,
) -> AnyElement {
    menu_item(
        "slsk-ctx-browse",
        t.t("app.soulseek-menu-browse"),
        IconName::FolderOpen,
        palette,
        Box::new(move |this, window, cx| this.browse_user(user.clone(), window, cx)),
        cx,
    )
}

fn copy_path_item(
    path: String,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<SoulseekView>,
) -> AnyElement {
    menu_item(
        "slsk-ctx-path",
        t.t("app.soulseek-menu-copy-path"),
        IconName::Copy,
        palette,
        Box::new(move |this, window, cx| this.copy_text(path.clone(), window, cx)),
        cx,
    )
}

fn folder_menu(
    items: &mut Items,
    (user, folder): (&str, &str),
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<SoulseekView>,
) {
    let (u, f) = (user.to_string(), folder.to_string());
    items.push(menu_item(
        "slsk-ctx-folder",
        t.t("app.soulseek-download-folder"),
        IconName::FolderDown,
        palette,
        Box::new(move |this, window, cx| {
            this.download_folder(u.clone(), f.clone(), window, cx);
        }),
        cx,
    ));
    items.push(browse_item(user.to_string(), t, palette, cx));
    items.push(copy_path_item(folder.to_string(), t, palette, cx));
}

pub(super) fn context_menu_body(
    target: &Target,
    view: &SoulseekView,
    t: &I18n,
    palette: RisukoPalette,
    cx: &mut Context<SoulseekView>,
) -> Div {
    let mut items: Items = Vec::new();
    match target {
        Target::File { user, path, size } => {
            file_menu(&mut items, view, (user, path, *size), t, palette, cx);
        }
        Target::Folder { user, folder } => folder_menu(&mut items, (user, folder), t, palette, cx),
        Target::User(user) => items.push(browse_item(user.clone(), t, palette, cx)),
    }
    v_flex()
        .min_w(px(190.))
        .p(inset::CHIP)
        .gap(gap::BOUND)
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .shadow_md()
        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
            this.ctx = None;
            cx.notify();
        }))
        .children(items)
}
