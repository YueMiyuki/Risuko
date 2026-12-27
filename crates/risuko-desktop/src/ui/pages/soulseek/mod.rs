mod acts;
mod browse;
mod chrome;
mod library;
mod model;
mod results;
mod row;
mod search;
mod transfers;

use std::collections::HashSet;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::v_flex;
use gpui_kit::{
    Axis, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, Task, Window,
};
use risuko_core::slsk_view::Status;

use self::acts::{Act, Source};
use self::browse::Browse;
use self::chrome::settings_button;
use self::search::Search;
use self::transfers::Transfers;
use crate::ui::frame::Page;
use crate::ui::kit::motion::page_slot;
use crate::ui::kit::{empty, is_composing, toast};
use crate::ui::shared::{i18n, tr, AskCore as _, Turn};
use crate::ui::spacing::gap;
use crate::ui::tasks::may_follow;
use crate::ui::theme::Palette;

const STATUS_EVERY: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Search,
    Library,
    Transfers,
}

pub struct SoulseekPage {
    tab: Tab,
    status: Option<Status>,
    is_scanning: bool,
    asking: Turn,
    watch: Option<Task<()>>,
    search: Search,
    browse: Browse,
    transfers: Transfers,
    focus: FocusHandle,
    _inputs: [Subscription; 3],
}

impl SoulseekPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = Search::new(window, cx);
        let browse = Browse::new(window, cx);
        let inputs = [
            Self::on_enter(&search.query, window, cx, Self::start_search),
            Self::on_enter(&browse.user, window, cx, |page, window, cx| {
                let user = page.browse.user.read(cx).value().to_string();
                page.browse(&user, window, cx);
            }),
            cx.subscribe(&browse.filter, |page, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    page.browse.refilter(cx);
                    cx.notify();
                }
            }),
        ];
        cx.on_release(|page: &mut Self, cx| {
            page.search.end(cx);
            page.browse.abandon(cx);
        })
        .detach();
        Self {
            tab: Tab::Search,
            status: None,
            is_scanning: false,
            asking: Turn::default(),
            watch: None,
            search,
            browse,
            transfers: Transfers::default(),
            focus: cx.focus_handle(),
            _inputs: inputs,
        }
    }

    // Set on every visit, the language may have changed since the last one
    fn name_inputs(&self, window: &mut Window, cx: &mut Context<Self>) {
        for (input, key) in [
            (&self.search.query, "app.soulseek-search-placeholder"),
            (&self.browse.user, "app.soulseek-browse-placeholder"),
            (&self.browse.filter, "app.soulseek-library-filter"),
        ] {
            let hint = tr(key, cx);
            input.update(cx, |input, cx| input.set_placeholder(hint, window, cx));
        }
    }

    fn on_enter(
        input: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Subscription {
        cx.subscribe_in(
            input,
            window,
            move |page, _, event: &InputEvent, window, cx| {
                // Enter also accepts the word an input method is composing
                if matches!(event, InputEvent::PressEnter { .. }) && !is_composing(window, cx) {
                    run(page, window, cx);
                }
            },
        )
    }

    fn ask_status(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.asking.take() {
            return;
        }
        cx.ask(
            window,
            |core| async move { core.slsk_status().await },
            |page, answer: Result<Status, String>, window, cx| {
                // A failed look keeps what was known, the next one follows soon
                if let Ok(status) = answer {
                    page.got_status(status, cx);
                }
                if page.asking.end() {
                    page.ask_status(window, cx);
                }
            },
        );
    }

    fn got_status(&mut self, mut status: Status, cx: &mut Context<Self>) {
        self.transfers.arrange(&mut status);
        if self.status.as_ref() == Some(&status) {
            return;
        }
        self.transfers.downloads = transfers::waiting(&status.downloads);
        self.status = Some(status);
        cx.notify();
    }

    fn rescan(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.is_scanning = true;
        cx.notify();
        cx.ask(
            window,
            |core| async move { core.slsk_rescan().await },
            |page, answer: Result<Status, String>, window, cx| {
                page.is_scanning = false;
                cx.notify();
                match answer {
                    Ok(status) => {
                        let line = status.shared_line(&i18n(cx));
                        if status.shared_files > 0 {
                            toast::success(line, window, cx);
                        } else {
                            toast::warning(line, window, cx);
                        }
                        page.got_status(status, cx);
                    }
                    Err(error) => toast::error(error, window, cx),
                }
            },
        );
    }

    fn set_tab(&mut self, tab: Tab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    fn chosen_count(&self) -> usize {
        match self.tab {
            Tab::Search => self.search.chosen.len(),
            Tab::Library => self.browse.open().map_or(0, |open| open.chosen.len()),
            Tab::Transfers => 0,
        }
    }

    fn download_chosen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (batches, source) = match self.tab {
            Tab::Search => (
                self.search.batches(),
                Source::Search(self.search.generation()),
            ),
            Tab::Library => (
                self.browse
                    .open()
                    .map(|open| open.batches())
                    .unwrap_or_default(),
                Source::Library(self.browse.open().map_or(0, |open| open.request)),
            ),
            Tab::Transfers => return,
        };
        self.download(batches, None, source, window, cx);
    }

    fn unchoose(&mut self, source: Source, done: &HashSet<usize>) {
        match source {
            Source::Search(generation) if generation == self.search.generation() => {
                self.search.chosen.retain(|id| !done.contains(id));
            }
            Source::Library(request) => {
                let open = self.browse.open_library();
                if let Some(open) = open.filter(|open| open.request == request) {
                    open.chosen.retain(|id| !done.contains(id));
                }
            }
            Source::Search(_) | Source::Row => {}
        }
    }
}

impl Page for SoulseekPage {
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.name_inputs(window, cx);
        self.ask_status(window, cx);
        self.watch = Some(cx.spawn_in(window, async move |page, cx| loop {
            cx.background_executor().timer(STATUS_EVERY).await;
            let asked = page.update_in(cx, |page, window, cx| {
                if may_follow(window, cx) {
                    page.ask_status(window, cx);
                }
            });
            if asked.is_err() {
                break;
            }
        }));
    }

    fn hidden(&mut self, _: &mut Context<Self>) {
        self.watch = None;
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = if self.tab == Tab::Library && self.browse.open().is_some() {
            &self.browse.filter
        } else if self.tab == Tab::Library {
            &self.browse.user
        } else {
            self.tab = Tab::Search;
            &self.search.query
        };
        input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        match self.tab {
            Tab::Search => self.search.choose_all(),
            Tab::Library => {
                if let Some(open) = self.browse.open_library() {
                    open.choose_all();
                }
            }
            Tab::Transfers => {}
        }
        cx.notify();
    }
}

impl Render for SoulseekPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let page = v_flex()
            .id("soulseek-view")
            .size_full()
            .overflow_hidden()
            .bg(p.bg)
            .track_focus(&self.focus)
            .on_action(cx.listener(|page, act: &Act, window, cx| {
                page.run(act.clone(), window, cx);
            }))
            .child(self.header(window, cx));
        if self.is_off() {
            let text = tr("app.soulseek-disabled", cx);
            let settings = settings_button("app.soulseek-set-up", cx).primary();
            return page.child(empty(IconName::Headphones, text, Some(settings), cx));
        }
        let body = match self.tab {
            Tab::Search => self.search_tab(window, cx),
            Tab::Library => self.library_tab(window, cx),
            Tab::Transfers => self.transfers_tab(window, cx),
        };
        let at = self.tab as usize;
        let slot = page_slot("soulseek-slot", at, Axis::Horizontal, window, cx);
        page.gap(gap::PEER)
            .children(self.sign_in_problem(window, cx))
            .child(self.toolbar(window, cx))
            .child(slot.flex().flex_col().flex_1().min_h_0().child(body))
            .children(self.footer(window, cx))
    }
}

#[cfg(test)]
mod tests;
