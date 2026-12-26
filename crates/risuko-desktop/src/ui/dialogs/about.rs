use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, img, px, App, AppContext as _, Context, DismissEvent, Div, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
    Window,
};
use risuko_core::utils::format::current_year;

use crate::shell::{os_services, update};
use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{dialog_card, scrolling, Btn, Group, NavItem, Row, TextStyle as _};
use crate::ui::paragraph::paragraph;
use crate::ui::shared::{core, i18n, tr};
use crate::ui::spacing::{gap, inset};
use crate::ui::system::{copy, open_url};
use crate::ui::theme::{sp, Palette};

const SITE: &str = "https://risuko.app";
const SOURCE: &str = "https://github.com/YueMiyuki/Risuko";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const WIDTH: f32 = 720.;
const SIDE: f32 = 272.;
const NARROW: f32 = 440.;

struct About {
    engine: String,
    features: Vec<String>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for About {}

pub fn open(window: &mut Window, cx: &mut App) {
    if modal::raise::<About>(window, cx).is_some() {
        return;
    }
    let info = core(cx).engine_version();
    let text = |value: &serde_json::Value| value.as_str().map(str::to_string);
    let features = info["enabledFeatures"].as_array();
    let dialog = cx.new(|cx| About {
        engine: text(&info["version"]).unwrap_or_default(),
        features: features.into_iter().flatten().filter_map(text).collect(),
        focus: cx.focus_handle(),
    });
    modal::open(&dialog, window, cx);
}

impl Focusable for About {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for About {
    fn leave(&mut self, _: Leave, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

fn system() -> String {
    let name = if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(target_os = "windows") {
        "Windows"
    } else {
        "Linux"
    };
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        other => other,
    };
    format!("{name} {arch}")
}

fn identity(icon_size: f32, cx: &App) -> Div {
    let p = Palette::current(cx);
    let name = v_flex()
        .items_center()
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(22.))
                .line_height(sp(28.))
                .font_semibold()
                .text_color(p.text_1)
                .child("Risuko"),
        )
        .child(div().body(&p).child(format!("v{VERSION}")))
        .child(
            div()
                .body(&p)
                .text_color(p.text_2)
                .child(paragraph(tr("about.tagline", cx))),
        );
    let check = (!os_services::updates_via_package_manager()).then(|| {
        Btn::new("about-updates", tr("about.check-updates", cx))
            .primary()
            .busy(update::is_busy(cx))
            .on_click(|_, window, cx| update::check(window, cx))
    });
    let site = Btn::new("about-brand-link", format!("© {} Risuko", current_year()))
        .quiet()
        .small()
        .on_click(|_, window, cx| open_url(SITE, window, cx));
    v_flex()
        .items_center()
        .text_center()
        .gap(gap::REGION)
        .child(
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(gap::PEER)
                .child(img("app-icon.svg").size(px(icon_size)))
                .child(name),
        )
        .child(
            v_flex()
                .items_center()
                .gap(gap::PEER)
                .children(check)
                .child(site),
        )
}

fn links(cx: &App) -> Group {
    let link = |id: &'static str, mark: IconName, label: String, path: &'static str| {
        let url = format!("{SOURCE}{path}");
        let item = NavItem::new(id, label, mark, move |_, window, cx| {
            open_url(&url, window, cx);
        });
        div().flex_1().min_w_0().child(item)
    };
    let row = || h_flex().flex_row_dir(cx).gap(gap::BOUND);
    let t = i18n(cx);
    let grid = v_flex()
        .p(inset::CHIP)
        .gap(gap::BOUND)
        .child(
            row()
                .child(link("about-gh", IconName::Github, "GitHub".into(), ""))
                .child(link(
                    "about-rel",
                    IconName::Tag,
                    t.t("about.release"),
                    "/releases",
                )),
        )
        .child(
            row()
                .child(link(
                    "about-sup",
                    IconName::LifeBuoy,
                    t.t("about.support"),
                    "/issues",
                ))
                .child(link(
                    "about-lic",
                    IconName::Scale,
                    t.t("about.license"),
                    "/blob/main/LICENSE",
                )),
        );
    Group::new().child(grid)
}

impl About {
    fn facts(&self, cx: &App) -> Div {
        let p = Palette::current(cx);
        let t = i18n(cx);
        let value = |text: String| div().body(&p).text_color(p.text_2).child(text);
        let engine = self.engine.rsplit('/').next().unwrap_or_default();
        let protocols = self.features.iter().map(|name| {
            let tag = div().px(inset::CHIP).rounded(px(4.)).bg(p.fill);
            tag.note(&p).text_color(p.text_2).child(name.clone())
        });
        let protocols = h_flex()
            .flex_row_dir(cx)
            .flex_wrap()
            .gap(gap::BOUND)
            .children(protocols);
        let info = format!("Risuko {VERSION}\nEngine {}\n{}", self.engine, system());
        v_flex()
            .gap(gap::PEER)
            .child(
                Group::new()
                    .child(Row::new(t.t("about.engine-version")).control(value(engine.into())))
                    .child(Row::new(t.t("health.categories.system")).control(value(system())))
                    .child(Row::new(t.t("about.protocols")).below(protocols)),
            )
            .child(
                h_flex().flex_row_dir(cx).child(
                    Btn::new("about-copy-info", t.t("about.copy-info"))
                        .with_icon(IconName::Copy)
                        .quiet()
                        .small()
                        .on_click(move |_, window, cx| {
                            copy(info.clone(), "about.copied", window, cx)
                        }),
                ),
            )
    }
}

impl Render for About {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let is_wide = window.viewport_size().width >= px(WIDTH) + inset::PAGE * 2.;
        let (width, icon_size) = if is_wide {
            (WIDTH, 128.)
        } else {
            (NARROW, 80.)
        };
        let who = identity(icon_size, cx);
        let (facts, links) = (self.facts(cx), links(cx));
        let card = dialog_card("about-dialog", "Risuko", width, cx);
        let content = scrolling("about-scroll").gap(gap::REGION);
        let card = if is_wide {
            let who = who
                .flex_shrink_0()
                .w(px(SIDE))
                .p(inset::DIALOG)
                .bg(p.surface_1)
                .rounded_s(px(13.), cx);
            let content = v_flex()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .p(inset::DIALOG)
                .child(content.child(facts).child(links));
            card.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_stretch()
                    .min_h_0()
                    .child(who)
                    .child(content),
            )
        } else {
            let content = content.p(inset::WELL);
            card.p(inset::CONTROL)
                .child(content.child(who).child(facts).child(links))
        };
        v_flex().min_h_0().track_focus(&self.focus).child(card)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;
    use serde_json::json;

    use crate::shell::Command;
    use crate::ui::kit::toast::Kind;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn about_copies_the_versions_and_closes(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1000., cx);
        stage.app(|cx| Command::About.send(cx));
        stage.click("about-copy-info");
        assert_eq!(stage.last_toast().map(|toast| toast.0), Some(Kind::Success));
        let copied = stage.app(|cx| cx.read_from_clipboard().and_then(|item| item.text()));
        assert!(copied.is_some_and(|text| text.starts_with("Risuko ")));
        stage.press("escape");
        assert!(stage.find("about-dialog").is_none());
    }
}
