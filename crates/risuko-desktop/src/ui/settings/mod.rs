mod own;
mod row;
mod save;

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{
    div, point, px, AnyView, AppContext as _, ClickEvent, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use risuko_core::settings::{search, Kind, Setting, Tab, SECTIONS};

pub use row::SettingRow;
pub use save::{change, change_one, take_unsaved};

use super::frame::Page;
use super::kit::{empty, search_field, Group, Header, NavItem};
use super::shared::{i18n, prefs, tr};
use super::spacing::{gap, inset, page_inset};

const TABS_WIDTH: f32 = 192.;
const CONTENT_WIDTH: f32 = 680.;
// Below this window width the tabs show only their icons
const RAIL_BELOW: f32 = 900.;
const MOST_HITS: usize = 40;

const fn mark_of(tab: Tab) -> IconName {
    match tab {
        Tab::General => IconName::SlidersHorizontal,
        Tab::Appearance => IconName::Palette,
        Tab::Downloads => IconName::Download,
        Tab::Network => IconName::Globe,
        Tab::P2p => IconName::Network,
        Tab::Usenet => IconName::Radio,
        Tab::CloudSinks => IconName::CloudUpload,
        Tab::Sync => IconName::RefreshCw,
        Tab::Advanced => IconName::Wrench,
    }
}

type Titled = (&'static str, Vec<&'static Setting>);

pub struct SettingsPage {
    tab: Tab,
    query: Entity<InputState>,
    // Only the settings on screen have a view
    rows: HashMap<&'static str, AnyView>,
    scroll: ScrollHandle,
    _typed: Subscription,
}

impl SettingsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = tr("preferences.search-placeholder", cx);
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let typed = cx.subscribe(&query, |page, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                page.scroll.set_offset(point(px(0.), px(0.)));
                cx.notify();
            }
        });
        Self {
            tab: Tab::General,
            query,
            rows: HashMap::new(),
            scroll: ScrollHandle::new(),
            _typed: typed,
        }
    }

    // A field saves when it loses the focus, so its view has to live until then
    fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        let left = std::mem::take(&mut self.rows);
        window.on_next_frame(move |window, _| window.on_next_frame(move |_, _| drop(left)));
    }

    pub fn find(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| {
            query.set_value(text.to_string(), window, cx)
        });
        self.scroll.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn open(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.find("", window, cx);
    }

    fn query(&self, cx: &Context<Self>) -> String {
        self.query.read(cx).value().trim().to_string()
    }

    fn sections(&self, cx: &Context<Self>) -> Vec<Titled> {
        let prefs = prefs(cx);
        let is_shown = |setting: &&Setting| setting.is_here() && setting.is_shown(prefs.all());
        let own = SECTIONS.iter().filter(|section| section.tab == self.tab);
        let own = own.map(|section| {
            (
                section.title,
                section.settings.iter().filter(is_shown).collect(),
            )
        });
        own.filter(|(_, settings): &Titled| !settings.is_empty())
            .collect()
    }

    fn hits(query: &str, cx: &Context<Self>) -> Vec<Titled> {
        let prefs = prefs(cx);
        let mut found: Vec<&'static Setting> = Vec::new();
        for hit in search(query, &i18n(cx)) {
            // A setting that waits for another one is offered through that one
            let mut waits_for = hit.when.iter().filter_map(|(key, _)| Setting::find(key));
            let shown = if hit.is_shown(prefs.all()) {
                Some(hit)
            } else {
                waits_for.next_back()
            };
            if let Some(shown) =
                shown.filter(|shown| found.iter().all(|other| other.key != shown.key))
            {
                found.push(shown);
            }
        }
        found.truncate(MOST_HITS);
        let tab_of = |setting: &Setting| {
            let mut sections = SECTIONS.iter();
            let holds = |section: &&risuko_core::settings::Section| {
                section
                    .settings
                    .iter()
                    .any(|other| other.key == setting.key)
            };
            sections
                .find(holds)
                .map_or(Tab::General, |section| section.tab)
        };
        let mut groups: Vec<Titled> = Vec::new();
        for setting in found {
            let title = tab_of(setting).label();
            match groups.iter_mut().find(|(other, _)| *other == title) {
                Some((_, settings)) => settings.push(setting),
                None => groups.push((title, vec![setting])),
            }
        }
        groups
    }

    fn row(
        &mut self,
        setting: &'static Setting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyView {
        let row = self.rows.entry(setting.key).or_insert_with(|| {
            if let Kind::Own { own } = setting.kind {
                own::view(own, setting, window, cx)
            } else {
                cx.new(|cx| SettingRow::new(setting, window, cx)).into()
            }
        });
        row.clone()
    }

    fn tabs(&self, is_searching: bool, is_rail: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = Tab::ALL.map(|tab| {
            let id = SharedString::from(format!("pref-tab-{tab:?}"));
            let open = cx.listener(move |page, click: &ClickEvent, window, cx| {
                // The keyboard has already left the field, a click has not
                if !matches!(click, ClickEvent::Keyboard(_)) {
                    page.leave_field(window, cx);
                }
                page.open(tab, window, cx);
            });
            NavItem::new(id, tr(tab.label(), cx), mark_of(tab), open)
                .on(!is_searching && tab == self.tab)
                .rail(is_rail)
        });
        let width = if is_rail { px(52.) } else { px(TABS_WIDTH) };
        let list = v_flex().flex_shrink_0().w(width).gap(px(2.));
        list.ps(inset::PAGE - inset::CONTROL, cx).children(tabs)
    }
}

impl Page for SettingsPage {
    fn shown(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        // What these list can change while the page is away
        for key in ["protocols", "saved-cookies", "saved-logins"] {
            self.rows.remove(key);
        }
        cx.notify();
    }

    fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| query.focus(window, cx));
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.query(cx);
        let is_searching = !query.is_empty();
        let sections = if is_searching {
            Self::hits(&query, cx)
        } else {
            self.sections(cx)
        };
        let is_shown = |key: &str| {
            let mut shown = sections.iter().flat_map(|(_, settings)| settings);
            shown.any(|setting| setting.key == key)
        };
        self.rows.retain(|key, _| is_shown(key));
        let content = if sections.is_empty() {
            let text = tr("preferences.search-no-results", cx);
            empty(IconName::Search, text, None, cx).into_any_element()
        } else {
            let groups: Vec<_> = sections
                .into_iter()
                .map(|(title, settings)| {
                    let rows: Vec<_> = settings
                        .into_iter()
                        .map(|setting| self.row(setting, window, cx))
                        .collect();
                    let group = if title.is_empty() {
                        Group::new()
                    } else {
                        Group::new().title(tr(title, cx))
                    };
                    group.children(rows)
                })
                .collect();
            let list = v_flex().w_full().max_w(px(CONTENT_WIDTH)).gap(gap::REGION);
            list.pb(inset::PAGE).children(groups).into_any_element()
        };
        let is_rail = window.viewport_size().width < px(RAIL_BELOW);
        v_flex()
            .size_full()
            .child(
                Header::new(tr("app.nav-settings", cx)).child(
                    div()
                        .w(px(220.))
                        .child(search_field(&self.query, cx).id("pref-search")),
                ),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .child(self.tabs(is_searching, is_rail, cx))
                    .child(
                        div()
                            .id("pref-content")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .px(page_inset(window))
                            .child(content),
                    ),
            )
    }
}
