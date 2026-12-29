use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState, ColorSelect};
use gpui_kit::component::{h_flex, v_flex, Sizable as _};
use gpui_kit::{
    div, px, rgb, AppContext as _, Context, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Rgba, SharedString, Styled as _, Subscription, TestSupportExt as _, Window,
};
use risuko_core::theme::{ColorRole, CustomColorScheme, SchemePolarity};

use super::{label_of, Theme};
use crate::ui::kit::{labelled, Btn};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::Palette;

pub struct Editor {
    pickers: [Entity<ColorPickerState>; 6],
    _picked: Vec<Subscription>,
}

const fn label_key(role: ColorRole) -> &'static str {
    match role {
        ColorRole::Accent => "preferences.color-scheme-accent",
        ColorRole::Background => "preferences.color-scheme-background",
        ColorRole::Text => "preferences.color-scheme-text",
        ColorRole::Success => "preferences.color-scheme-success",
        ColorRole::Warning => "preferences.color-scheme-warning",
        ColorRole::Danger => "preferences.color-scheme-danger",
    }
}

fn rgb_of(color: Hsla) -> u32 {
    let color = Rgba::from(color);
    [color.r, color.g, color.b]
        .into_iter()
        .fold(0, |all, part| {
            (all << 8) | (part.clamp(0., 1.) * 255.).round() as u32
        })
}

impl Editor {
    pub fn new(polarity: SchemePolarity, window: &mut Window, cx: &mut Context<Theme>) -> Self {
        let pickers: [_; 6] =
            std::array::from_fn(|_| cx.new(|cx| ColorPickerState::new(window, cx)));
        let picked = ColorRole::ALL.iter().zip(&pickers).map(|(&role, state)| {
            cx.subscribe_in(state, window, move |theme, _, event, _, cx| {
                if let ColorPickerEvent::Change(Some(color)) = event {
                    theme.preview(polarity, role, rgb_of(*color), cx);
                }
            })
        });
        Self {
            _picked: picked.collect(),
            pickers,
        }
    }

    pub fn render(
        &self,
        polarity: SchemePolarity,
        prefix: &str,
        custom: CustomColorScheme,
        window: &mut Window,
        cx: &mut Context<Theme>,
    ) -> impl IntoElement {
        let p = Palette::current(cx);
        let fields = ColorRole::ALL
            .iter()
            .zip(&self.pickers)
            .map(|(&role, state)| {
                let wanted = custom.colors().get(role);
                if state.read(cx).value().map(rgb_of) != Some(wanted) {
                    state.update(cx, |state, cx| state.set_value(rgb(wanted), window, cx));
                }
                let label = tr(label_key(role), cx);
                let select = ColorSelect::new(state)
                    .small()
                    .accessibility_label(label.clone());
                let id = SharedString::from(format!("{prefix}-color-{}", role.key()));
                div()
                    .id(id)
                    .w(px(136.))
                    .child(labelled(label, select, cx))
                    .test_support()
            });
        let fields: Vec<_> = fields.collect();
        let base = label_of(custom.base().name(), cx);
        let reset = i18n(cx).t_args("preferences.color-scheme-reset", &[("name", &base)]);
        let reset = Btn::new(SharedString::from(format!("{prefix}-reset")), reset)
            .small()
            .on_click(cx.listener(move |theme, _, _, cx| theme.reset(polarity, cx)));
        let delete = tr("preferences.color-scheme-delete", cx);
        let delete = Btn::new(SharedString::from(format!("{prefix}-delete")), delete)
            .small()
            .quiet()
            .on_click(cx.listener(move |theme, _, _, cx| theme.delete(polarity, cx)));
        let row = || h_flex().flex_row_dir(cx).flex_wrap();
        v_flex()
            .w_full()
            .p(inset::WELL)
            .gap(gap::GROUP)
            .rounded(radius::CONTROL)
            .bg(p.fill)
            .child(row().gap(gap::GROUP).children(fields))
            .child(row().gap(gap::PEER).child(reset).child(delete))
    }
}
