mod chart;
mod data;
mod look;
mod paint;
mod panels;

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::{
    div, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use risuko_core::policies::CoreEvent;
use risuko_core::stats_timeline::StatsPreset;

use self::chart::{Chart, Labels};
use self::data::{Dates, Direction, Range, Split, Stats};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::frame::Page;
use crate::ui::kit::{empty, problem, toast, Btn, Clock, DateTimeField, Header, TimeChosen};
use crate::ui::shared::{core_events, i18n, tr, AskCore as _, CoreEvents, Turn};
use crate::ui::spacing::{gap, inset, page_inset};

// A live range is asked for again this long after the last time, the samples are per minute
const STALE_AFTER: Duration = Duration::from_secs(60);
// Below this the parts stack
const WIDE: f32 = 820.;

fn now_secs() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_secs() as i64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    Idle,
    Asked,
}

pub struct StatsPage {
    range: Range,
    split: Split,
    direction: Direction,
    labels: Labels,
    stats: Option<Stats>,
    error: Option<String>,
    turn: Turn,
    // Only the refresh button shows that it is working
    refresh: Refresh,
    asked_at: Option<Instant>,
    events: Option<Subscription>,
    from: Entity<DateTimeField>,
    to: Entity<DateTimeField>,
    speed: Entity<Chart>,
    volume: Entity<Chart>,
    _watched: [Subscription; 3],
}

impl StatsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let range = Range::Last(StatsPreset::Month);
        let (start, end) = range.bounds(now_secs());
        let from = cx.new(|cx| DateTimeField::new("stats-from", Some(start as u64), window, cx));
        let to = cx.new(|cx| DateTimeField::new("stats-to", Some(end as u64), window, cx));
        let [from_chosen, to_chosen] = [&from, &to].map(|field| {
            cx.subscribe_in(field, window, |page, _, _: &TimeChosen, window, cx| {
                page.take_dates(window, cx);
            })
        });
        let clock = cx.observe_global_in::<Clock>(window, |page, window, cx| {
            page.load(window, cx);
        });
        Self {
            range,
            split: Split::Overall,
            direction: Direction::Both,
            labels: Labels::Shown,
            stats: None,
            error: None,
            turn: Turn::default(),
            refresh: Refresh::Idle,
            asked_at: None,
            events: None,
            from,
            to,
            speed: cx.new(|cx| Chart::new("stats-speed", "stats.speed", window, cx)),
            volume: cx.new(|cx| Chart::new("stats-volume", "stats.volume-chart-label", window, cx)),
            _watched: [from_chosen, to_chosen, clock],
        }
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.turn.take() {
            return;
        }
        self.asked_at = Some(Instant::now());
        let range = self.range;
        let (start, end) = range.bounds(now_secs());
        let dates = Dates {
            is_24h: Clock::of(cx).is_24h,
            locale: i18n(cx).locale().to_string(),
        };
        if matches!(range, Range::Last(_)) {
            for (field, at) in [(&self.from, start), (&self.to, end)] {
                field.update(cx, |field, cx| field.set(Some(at as u64), window, cx));
            }
        }
        cx.ask(
            window,
            move |core| async move {
                let view = core.get_download_stats(Range::query(start, end)).await?;
                Ok::<_, String>(Stats::new(&view, start, end, dates))
            },
            move |page, answer, window, cx| {
                let is_stale = page.turn.end();
                if page.range != range {
                    return page.load(window, cx);
                }
                page.refresh = Refresh::Idle;
                match answer {
                    Ok(stats) => {
                        page.stats = Some(stats);
                        page.error = None;
                        page.draw_speed(cx);
                        page.draw_volume(cx);
                    }
                    Err(error) if error.trim().is_empty() => {
                        page.error = Some(tr("stats.load-failed", cx));
                    }
                    Err(error) => page.error = Some(error),
                }
                // Shown first, so that a stream of news cannot keep the page from updating
                if is_stale {
                    page.load(window, cx);
                }
                cx.notify();
            },
        );
        cx.notify();
    }

    fn draw_speed(&mut self, cx: &mut Context<Self>) {
        let Some(stats) = &self.stats else {
            return;
        };
        let series = stats.speed_series(self.split, self.direction);
        let labels = self.labels;
        self.speed
            .update(cx, |chart, cx| chart.show(series, labels, cx));
        cx.notify();
    }

    fn draw_volume(&mut self, cx: &mut Context<Self>) {
        let Some(stats) = &self.stats else {
            return;
        };
        let series = stats.volume_series();
        self.volume
            .update(cx, |chart, cx| chart.show(series, Labels::Shown, cx));
    }

    fn choose(&mut self, preset: StatsPreset, window: &mut Window, cx: &mut Context<Self>) {
        self.range = Range::Last(preset);
        self.load(window, cx);
    }

    fn take_dates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(from), Some(to)) = (self.from.read(cx).at(), self.to.read(cx).at()) else {
            return;
        };
        self.range = Range::Between(from, to);
        self.load(window, cx);
    }

    fn ask_to_clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = cx.weak_entity();
        Confirm::ask("stats-clear-confirm", tr("stats.clear-title", cx), cx)
            .text(tr("stats.clear-text", cx))
            .yes(tr("app.clear", cx))
            .danger()
            .then(window, cx, move |answer, window, cx| {
                if answer != Answer::No {
                    let _ = page.update(cx, |page, cx| page.clear(window, cx));
                }
            });
    }

    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.try_ask(
            window,
            |core| async move { core.clear_stats().await },
            |page, (), window, cx| {
                toast::success(tr("stats.cleared", cx), window, cx);
                page.load(window, cx);
            },
        );
    }

    fn on_event(
        &mut self,
        _: &Entity<CoreEvents>,
        event: &CoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let is_live = matches!(self.range, Range::Last(_));
        let is_old = self.asked_at.is_none_or(|at| at.elapsed() >= STALE_AFTER);
        let is_news = matches!(event, CoreEvent::DownloadComplete { .. })
            || (matches!(event, CoreEvent::StatUpdated(_)) && is_old);
        if is_live && is_news {
            self.load(window, cx);
        }
    }
}

impl Page for StatsPage {
    fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let events = core_events(cx);
        self.events = Some(cx.subscribe_in(&events, window, Self::on_event));
        self.load(window, cx);
    }

    fn hidden(&mut self, _: &mut Context<Self>) {
        self.events = None;
    }
}

impl Render for StatsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_wide = f32::from(window.viewport_size().width) >= WIDE;
        let side = page_inset(window);
        let header = Header::new(tr("app.nav-stats", cx))
            .child(
                Btn::icon(
                    "stats-refresh",
                    IconName::RefreshCw,
                    tr("task.media-format-refresh", cx),
                )
                .busy(self.refresh == Refresh::Asked)
                .on_click(cx.listener(|page, _, window, cx| {
                    page.refresh = Refresh::Asked;
                    page.load(window, cx);
                })),
            )
            .child(
                Btn::icon("stats-clear", IconName::Trash, tr("stats.clear", cx))
                    .last()
                    .on_click(cx.listener(|page, _, window, cx| page.ask_to_clear(window, cx))),
            );
        let mut body = gpui_kit::component::v_flex()
            .w_full()
            .min_h_full()
            .px(side)
            .pt(inset::WELL)
            .pb(side.min(gap::REGION))
            .gap(gap::SECTION)
            .child(self.range_row(is_wide, cx))
            .children(self.error.clone().map(|error| problem(error, cx)));
        body = match &self.stats {
            None => body,
            Some(stats) if stats.is_empty() => body.child(empty(
                IconName::ChartColumn,
                tr("stats.empty", cx),
                None,
                cx,
            )),
            Some(stats) => body
                .child(panels::totals(stats, cx))
                .child(self.speed_card(stats, cx))
                .child(self.bottom_row(stats, is_wide, cx)),
        };
        gpui_kit::component::v_flex()
            .size_full()
            .child(header)
            .child(
                div()
                    .id("stats-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::TestAppContext;
    use risuko_core::policies::CoreEvent;
    use serde_json::json;

    use crate::ui::shared::core_events;
    use crate::ui::stage::Stage;

    #[gpui_kit::test]
    fn news_leaves_an_open_calendar_on_its_month(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("nav-stats");
        stage.click("stats-from");
        stage.click("month-before");
        stage.click("month-before");
        let first_of_shown = |stage: &mut Stage| {
            let ids = stage.draw(|window, _| {
                let is_there = |id: &String| window.try_find(id.clone()).is_some();
                let ids =
                    (2020..2040).flat_map(|y| (1..13).map(move |m| format!("day-{y}-{m:02}-15")));
                ids.filter(is_there).collect::<Vec<_>>()
            });
            ids.join(" ")
        };
        let paged = first_of_shown(&mut stage);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        stage.app(|cx| {
            core_events(cx).update(cx, |_, cx| {
                cx.emit(CoreEvent::DownloadComplete {
                    gid: String::new(),
                    name: String::new(),
                    path: String::new(),
                    seeding: false,
                    missing_parts: false,
                });
            });
        });
        assert_eq!(first_of_shown(&mut stage), paged);
    }

    #[gpui_kit::test]
    fn clearing_asks_first_and_says_so(cx: &mut TestAppContext) {
        let mut stage = Stage::new(&json!({}), 1100., cx);
        stage.click("nav-stats");
        stage.click("stats-preset-1d");
        stage.click("stats-clear");
        stage.click("stats-clear-confirm-yes");
        stage.until("the answer", |stage| {
            let told = stage.last_toast().map(|(_, text)| text);
            told.as_deref() == Some("Statistics cleared")
        });
    }
}
