use std::f32::consts::TAU;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LayoutDirection;
use gpui_kit::component::Icon;
use gpui_kit::{
    px, radians, size, Animation, AnimationExt as _, AnyElement, App, ElementId, Hsla,
    IntoElement as _, Styled as _, Transformation,
};

fn turned(name: IconName) -> Option<IconName> {
    [
        (IconName::ChevronRight, IconName::ChevronLeft),
        (IconName::ChevronLeft, IconName::ChevronRight),
        (IconName::ArrowRight, IconName::ArrowLeft),
        (IconName::ArrowLeft, IconName::ArrowRight),
    ]
    .into_iter()
    .find_map(|(from, to)| (from == name).then_some(to))
}

pub fn fold_mark(is_open: bool) -> IconName {
    if is_open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    }
}

pub fn icon(name: IconName, side: f32, cx: &App) -> Icon {
    if !LayoutDirection::global(cx).is_rtl() {
        return Icon::new(name).size(px(side)).flex_shrink_0();
    }
    let has_a_side = matches!(
        name,
        IconName::ExternalLink
            | IconName::LogIn
            | IconName::LayoutList
            | IconName::ListChecks
            | IconName::FolderTree
    );
    let icon = Icon::new(turned(name).unwrap_or(name))
        .size(px(side))
        .flex_shrink_0();
    if has_a_side {
        icon.transform(Transformation::scale(size(-1., 1.)))
    } else {
        icon
    }
}

pub fn spinner(id: impl Into<ElementId>, side: f32, color: Hsla, cx: &App) -> AnyElement {
    let icon = Icon::new(IconName::LoaderCircle)
        .size(px(side))
        .flex_shrink_0()
        .text_color(color);
    if cx.reduce_motion() {
        return icon.into_any_element();
    }
    icon.with_animation(
        id,
        Animation::new(Duration::from_millis(750))
            .repeat_synced()
            .with_steps(22),
        |icon, turn| icon.rotate(radians(turn * TAU)),
    )
    .into_any_element()
}
