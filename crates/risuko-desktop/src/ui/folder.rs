use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{h_flex, v_flex, Selectable as _};
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, WeakEntity, Window,
};
use risuko_core::preferences::MAX_HISTORY_DIRECTORIES;

use crate::ui::kit::{problem, text_field, Btn, KeyPress as _, TextStyle as _};
use crate::ui::shared::{prefs, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::system::{pick, Pick};
use crate::ui::theme::Palette;

const LIST_WIDTH: f32 = 360.;

pub struct FolderChosen;

// A path to type, browse for or take from the favourite and recent folders
pub struct FolderField {
    id: &'static str,
    line: Entity<InputState>,
    known: String,
    _typed: Subscription,
}

impl EventEmitter<FolderChosen> for FolderField {}

// The end of a path says more than its start
fn show_end(line: &Entity<InputState>, cx: &mut App) {
    line.update(cx, |line, cx| {
        let end = line.value().len();
        line.set_selected_range(end..end, cx);
    });
}

impl FolderField {
    pub fn new(id: &'static str, path: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let line = cx.new(|cx| InputState::new(window, cx).default_value(path.to_string()));
        show_end(&line, cx);
        let typed = cx.subscribe(&line, |field, _, event, cx| {
            if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                field.told(cx);
            }
        });
        Self {
            id,
            line,
            known: path.to_string(),
            _typed: typed,
        }
    }

    pub fn path(&self, cx: &App) -> String {
        self.line.read(cx).value().trim().to_string()
    }

    // Any other path would lie below wherever the app was started
    pub fn is_usable(&self, cx: &App) -> bool {
        let path = self.path(cx);
        path.is_empty() || Path::new(&path).is_absolute()
    }

    pub fn set(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.line
            .update(cx, |line, cx| line.set_value(path.to_string(), window, cx));
        show_end(&self.line, cx);
        self.told(cx);
    }

    fn told(&mut self, cx: &mut Context<Self>) {
        let path = self.path(cx);
        if path != self.known && self.is_usable(cx) {
            self.known = path;
            cx.emit(FolderChosen);
        }
        cx.notify();
    }

    fn part(&self, part: &str) -> SharedString {
        format!("{}-{part}", self.id).into()
    }

    fn browse(&self, window: &mut Window, cx: &mut Context<Self>) {
        let field = cx.weak_entity();
        pick(Pick::Folder, window, cx, move |paths, window, cx| {
            if let Some(path) = paths.first() {
                let path = path.to_string_lossy();
                let _ = field.update(cx, |field, cx| field.set(&path, window, cx));
            }
        });
    }

    fn toggle_favorite(&self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            core.toggle_favorite_directory(&folder).await
        };
        cx.try_ask(window, work, |_, _, _, _| {});
    }

    fn forget(&self, folder: String, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            core.remove_history_directory(&folder).await
        };
        cx.try_ask(window, work, |_, (), _, _| {});
    }

    fn known_folders(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let prefs = prefs(cx);
        let (favorites, recent) = (
            prefs.list("favorite-directories"),
            prefs.list("history-directories"),
        );
        if favorites.is_empty() && recent.is_empty() {
            return None;
        }
        let can_star = favorites.len() < MAX_HISTORY_DIRECTORIES;
        let rows: Vec<(String, bool)> = favorites
            .into_iter()
            .map(|folder| (folder, true))
            .chain(recent.into_iter().map(|folder| (folder, false)))
            .collect();
        let field = cx.weak_entity();
        let trigger = Btn::icon(
            self.part("recent"),
            IconName::ChevronDown,
            tr("preferences.history-directories", cx),
        );
        Some(
            Popover::new(self.part("folders"))
                .trigger(trigger.height(30.))
                .content(move |state, _, cx| {
                    let popover = cx.entity();
                    let is_open = state.is_open();
                    let rows = rows.iter().enumerate().filter(|_| is_open);
                    let rows = rows.map(|(index, (folder, is_favorite))| {
                        let star = (*is_favorite || can_star).then_some(*is_favorite);
                        known_folder(index, folder.clone(), star, &field, &popover, cx)
                    });
                    v_flex().w(px(LIST_WIDTH)).children(rows)
                }),
        )
    }
}

fn known_folder(
    index: usize,
    folder: String,
    // Missing where no more favourites fit
    star: Option<bool>,
    field: &WeakEntity<FolderField>,
    popover: &Entity<gpui_kit::component::popover::PopoverState>,
    cx: &App,
) -> impl IntoElement {
    let p = Palette::current(cx);
    let act = |act: fn(&mut FolderField, String, &mut Window, &mut Context<FolderField>)| {
        let (field, folder) = (field.clone(), folder.clone());
        move |window: &mut Window, cx: &mut App| {
            let _ = field.update(cx, |field, cx| act(field, folder.clone(), window, cx));
        }
    };
    let choose = act(|field, folder, window, cx| field.set(&folder, window, cx));
    let toggle = act(|field, folder, window, cx| field.toggle_favorite(folder, window, cx));
    let forget = act(|field, folder, window, cx| field.forget(folder, window, cx));
    let popover = popover.clone();
    let star = star.map(|is_favorite| {
        let tip = if is_favorite {
            "preferences.unfavorite-directory"
        } else {
            "preferences.favorite-directory"
        };
        let id = SharedString::from(format!("folder-star-{index}"));
        Btn::icon(id, IconName::Star, tr(tip, cx))
            .selected(is_favorite)
            .on_click(move |_, window, cx| toggle(window, cx))
    });
    let name = h_flex()
        .id(SharedString::from(format!("folder-{index}")))
        .role(Role::Button)
        .aria_label(folder.clone())
        .flex_row_dir(cx)
        .flex_1()
        .min_w_0()
        .h(px(28.))
        .px(inset::CONTROL)
        .rounded(radius::CONTROL)
        .key_press(&p)
        .on_click(move |_, window, cx| {
            choose(window, cx);
            popover.update(cx, |popover, cx| popover.dismiss(window, cx));
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_ellipsis_start()
                .text_start(cx)
                .body(&p)
                .child(folder.clone()),
        );
    h_flex()
        .flex_row_dir(cx)
        .w_full()
        .rounded(radius::CONTROL)
        .hover(move |s| s.bg(p.fill))
        .child(name)
        .children(star)
        .child(
            Btn::icon(
                SharedString::from(format!("folder-forget-{index}")),
                IconName::X,
                tr("preferences.remove-history-directory", cx),
            )
            .on_click(move |_, window, cx| forget(window, cx)),
        )
}

impl Render for FolderField {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let browse = Btn::icon(
            self.part("browse"),
            IconName::FolderOpen,
            tr("app.browse", cx),
        );
        let line = h_flex()
            .flex_row_dir(cx)
            .w_full()
            .gap(gap::BOUND)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(text_field(&self.line, cx).id(self.id)),
            )
            .children(self.known_folders(cx))
            .child(
                browse
                    .height(30.)
                    .last()
                    .on_click(cx.listener(|field, _, window, cx| field.browse(window, cx))),
            );
        let refused = (!self.is_usable(cx)).then(|| problem(tr("share.folder-not-full", cx), cx));
        v_flex()
            .w_full()
            .gap(gap::BOUND)
            .child(line)
            .children(refused)
    }
}
