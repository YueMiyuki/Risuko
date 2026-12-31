mod own;
mod row;
mod save;

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::base::{IndexPath, LogicalStyledExt as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::select::{SelectEvent, SelectState};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, point, px, AnyView, AppContext as _, Axis, ClickEvent, Context, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    Window,
};
use risuko_core::policies::CoreEvent;
use risuko_core::settings::{search, Kind, Setting, Tab, SECTIONS};
use risuko_core::RisukoCore;

pub use row::SettingRow;
pub use save::{change, change_one, take_unsaved};

use super::frame::Page;
use super::kit::motion::page_slot;
use super::kit::{
    empty, icon, picker, scroll_edge, search_field, Choice, Group, Header, KeyPress as _, NavItem,
};
use super::prefs::SettingsNav;
use super::shared::{core_events, i18n, prefs, tr, AskCore as _};
use super::spacing::{gap, inset, page_inset, radius};
use super::theme::{sp, Palette};

const TABS_WIDTH: f32 = 192.;
const TABS_MOST: f32 = 240.;
const CONTENT_WIDTH: f32 = 680.;
const TOP_CONTENT_WIDTH: f32 = 740.;
// A narrower window offers the tabs in a menu above the settings
const TABS_FROM: f32 = 900.;
const TOP_TABS_FROM: f32 = 640.;
const MOST_HITS: usize = 40;
const UPLOADS: &[&str] = &["upload-rules", "upload-jobs"];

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

type TabMenu = SelectState<Vec<Choice<Tab>>>;

pub struct SettingsPage {
    tab: Tab,
    menu: Entity<TabMenu>,
    query: Entity<InputState>,
    // Only the settings on screen have a view
    rows: HashMap<&'static str, AnyView>,
    // None while the hits of a search are shown
    drawn: Option<Tab>,
    scroll: ScrollHandle,
    // Upload rules and history before there is anything to upload to
    pointless: &'static [&'static str],
    _watched: [Subscription; 3],
}

impl SettingsPage {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = tr("preferences.search-placeholder", cx);
        let query = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let typed = cx.subscribe(&query, |page, _, event, cx| {
            if matches!(event, InputEvent::Change) {
                page.scroll_up();
                cx.notify();
            }
        });
        let tabs = Tab::ALL
            .map(|tab| Choice(tr(tab.label(), cx), tab))
            .to_vec();
        let menu = cx.new(|cx| TabMenu::new(tabs, Some(IndexPath::default()), window, cx));
        let picked = cx.subscribe_in(&menu, window, |page, _, event, window, cx| {
            if let SelectEvent::Confirm(Some(tab)) = event {
                page.open(*tab, window, cx);
            }
        });
        let events = core_events(cx);
        let uploads = cx.subscribe_in(&events, window, |page, _, event, window, cx| {
            if matches!(event, CoreEvent::UploadsChanged) {
                page.look_for_uploads(window, cx);
            }
        });
        let mut page = Self {
            tab: Tab::General,
            menu,
            query,
            rows: HashMap::new(),
            drawn: Some(Tab::General),
            scroll: ScrollHandle::new(),
            pointless: UPLOADS,
            _watched: [typed, picked, uploads],
        };
        page.look_for_uploads(window, cx);
        page
    }

    fn look_for_uploads(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = async move |core: std::sync::Arc<RisukoCore>| {
            if !core.list_upload_sinks().await.is_empty() {
                return &[][..];
            }
            let jobs = core.list_upload_jobs().await;
            let has_jobs = jobs.as_array().is_some_and(|jobs| !jobs.is_empty());
            if has_jobs {
                &UPLOADS[..1]
            } else {
                UPLOADS
            }
        };
        cx.ask(window, work, |page, pointless, _, cx| {
            page.pointless = pointless;
            cx.notify();
        });
    }

    // A field saves when it loses the focus, so its view has to live until then
    fn leave_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.blur(cx);
        let left = self.rows.clone();
        window.on_next_frame(move |window, _| window.on_next_frame(move |_, _| drop(left)));
    }

    fn scroll_up(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    fn set_query(&self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |query, cx| {
            query.set_value(text.to_string(), window, cx)
        });
        cx.notify();
    }

    pub fn find(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.scroll_up();
        self.set_query(text, window, cx);
    }

    fn open(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if tab == self.tab {
            self.scroll_up();
        }
        self.tab = tab;
        self.menu.update(cx, |menu, cx| {
            menu.set_selected_value(&tab, window, cx);
        });
        self.set_query("", window, cx);
    }

    fn query(&self, cx: &Context<Self>) -> String {
        self.query.read(cx).value().trim().to_string()
    }

    fn sections(&self, tab: Tab, cx: &Context<Self>) -> Vec<Titled> {
        let prefs = prefs(cx);
        let is_shown = |setting: &&Setting| {
            setting.is_here()
                && setting.is_shown(prefs.all())
                && !self.pointless.contains(&setting.key)
        };
        let own = SECTIONS.iter().filter(|section| section.tab == tab);
        let own = own.map(|section| {
            (
                section.title,
                section.settings.iter().filter(is_shown).collect(),
            )
        });
        own.filter(|(_, settings): &Titled| !settings.is_empty())
            .collect()
    }

    fn hits(&self, query: &str, cx: &Context<Self>) -> Vec<Titled> {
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
            let is_new = |shown: &&Setting| {
                !self.pointless.contains(&shown.key) && found.iter().all(|s| s.key != shown.key)
            };
            if let Some(shown) = shown.filter(is_new) {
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

    fn side_tabs(&self, is_searching: bool, cx: &mut Context<Self>) -> impl IntoElement {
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
        });
        let bordered = prefs(cx).ui_layout().chrome_borders;
        let list = v_flex()
            .flex_shrink_0()
            .min_w(px(TABS_WIDTH))
            .max_w(px(TABS_MOST))
            .when(bordered, |el| el.pt(inset::WELL))
            .gap(gap::BOUND);
        list.ps(inset::PAGE - inset::CONTROL, cx).children(tabs)
    }

    fn top_tabs(
        &self,
        is_searching: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = Palette::current(cx);
        let bordered = prefs(cx).ui_layout().chrome_borders;
        let side = page_inset(window);
        let tabs = Tab::ALL.map(|tab| {
            let on = !is_searching && tab == self.tab;
            let id = SharedString::from(format!("pref-tab-{tab:?}"));
            let label = tr(tab.label(), cx);
            let open = cx.listener(move |page, click: &ClickEvent, window, cx| {
                if !matches!(click, ClickEvent::Keyboard(_)) {
                    page.leave_field(window, cx);
                }
                page.open(tab, window, cx);
            });
            h_flex()
                .id(id)
                .flex_row_dir(cx)
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(on)
                .h(px(28.))
                .px(inset::CONTROL)
                .rounded(radius::CONTROL)
                .gap(gap::BOUND)
                .cursor_pointer()
                .text_size(sp(12.5))
                .whitespace_nowrap()
                .text_color(if on { p.text_1 } else { p.text_2 })
                .key_press(&p)
                .on_click(open)
                .when(on, |el| el.bg(p.primary_soft).font_medium())
                .hover(move |s| {
                    if on {
                        s
                    } else {
                        s.bg(p.fill).text_color(p.text_1)
                    }
                })
                .child(icon(mark_of(tab), 14., cx).when(on, |el| el.text_color(p.primary)))
                .child(label)
                .test_support()
        });
        let bar = h_flex()
            .id("pref-top-tabs")
            .flex_row_dir(cx)
            .role(Role::TabList)
            .flex_wrap()
            .w_full()
            .gap(gap::BOUND)
            .children(tabs)
            .test_support();
        v_flex()
            .w_full()
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .px(side - inset::CONTROL)
                    .py(inset::CONTROL)
                    .child(bar),
            )
            .when(bordered, |el| {
                el.child(div().mx(side).h(px(1.)).bg(p.border))
            })
    }

    fn content(
        &mut self,
        sections: Vec<Titled>,
        centered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        if sections.is_empty() {
            let text = tr("preferences.search-no-results", cx);
            return empty(IconName::Search, text, None, cx).into_any_element();
        }
        let groups: Vec<_> = sections
            .into_iter()
            .map(|(title, settings)| {
                let group = if title.is_empty() {
                    Group::new().framed()
                } else {
                    Group::new().framed().title(tr(title, cx))
                };
                settings.iter().fold(group, |group, setting| {
                    let row = self.row(setting, window, cx);
                    group.at_level(setting.level(&settings), row)
                })
            })
            .collect();
        let width = if centered {
            TOP_CONTENT_WIDTH
        } else {
            CONTENT_WIDTH
        };
        let bordered = prefs(cx).ui_layout().chrome_borders;
        v_flex()
            .w_full()
            .max_w(px(width))
            .when(centered, |el| el.mx_auto().pt(inset::WELL))
            .when(!centered && bordered, |el| el.pt(inset::WELL))
            .gap(gap::REGION)
            .pb(inset::PAGE)
            .children(groups)
            .into_any_element()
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
        let nav = prefs(cx).ui_layout().settings_nav;
        let axis = match nav {
            SettingsNav::Sidebar => Axis::Vertical,
            SettingsNav::Tabs => Axis::Horizontal,
        };
        let (shown, slot) = if is_searching {
            (None, div())
        } else {
            let (tab, slot) = page_slot("pref-slot", self.tab, axis, window, cx);
            (Some(tab), slot)
        };
        if shown != self.drawn {
            self.drawn = shown;
            self.scroll_up();
        }
        let sections = match shown {
            Some(tab) => self.sections(tab, cx),
            None => self.hits(&query, cx),
        };
        let is_shown = |key: &str| {
            let mut shown = sections.iter().flat_map(|(_, settings)| settings);
            shown.any(|setting| setting.key == key)
        };
        self.rows.retain(|key, _| is_shown(key));
        let width = window.viewport_size().width;
        let show_side = nav == SettingsNav::Sidebar && width >= px(TABS_FROM);
        let show_top = nav == SettingsNav::Tabs && width >= px(TOP_TABS_FROM);
        let show_menu = !show_side && !show_top;
        let content = self.content(sections, nav == SettingsNav::Tabs, window, cx);
        let menu = show_menu.then(|| {
            let menu = picker(&self.menu, cx).id("pref-tabs");
            let menu = menu.accessibility_label(tr("app.nav-settings", cx));
            let menu = div().w_full().max_w(px(CONTENT_WIDTH)).child(menu);
            let box_el = div().px(page_inset(window)).pt(inset::WELL);
            if nav == SettingsNav::Tabs || prefs(cx).ui_layout().chrome_borders {
                box_el.child(menu)
            } else {
                box_el.pb(inset::WELL).child(menu)
            }
        });
        v_flex()
            .size_full()
            .child(
                Header::new(tr("app.nav-settings", cx))
                    .search(220., search_field(&self.query, cx).id("pref-search")),
            )
            .children(show_top.then(|| self.top_tabs(is_searching, window, cx)))
            .children(menu)
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .items_start()
                    .children(show_side.then(|| self.side_tabs(is_searching, cx)))
                    .child(
                        div().flex_1().min_w_0().h_full().overflow_hidden().child(
                            slot.size_full().child(
                                div()
                                    .id("pref-content")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .px(page_inset(window))
                                    .child(content),
                            ),
                        ),
                    )
                    .child(scroll_edge(&self.scroll, cx)),
            )
    }
}
