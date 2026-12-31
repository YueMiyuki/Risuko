use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::input::InputState;
use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::component::{h_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, ClickEvent, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::{TaskFilter, TaskList, TaskQuery, TaskSort};
use risuko_core::utils::format::{bytes_to_size, format_progress_percent};

use super::title_key;
use crate::shell::{Command, ListAct};
use crate::ui::kit::{menu_button, search_field, Btn, Header, MenuItems as _, TextStyle as _};
use crate::ui::shared::{i18n, tr};
use crate::ui::spacing::{gap, inset, page_inset, radius};
use crate::ui::theme::{sp, tabular_nums, Palette};

const PAGE_SIZES: [usize; 5] = [10, 20, 30, 40, 50];
const PILL_MIN_WIDTH: f32 = 660.;

const SORTS: [(TaskSort, &str); 4] = [
    (TaskSort::Default, "task.sort-default"),
    (TaskSort::Name, "task.sort-by-name"),
    (TaskSort::Size, "task.sort-by-size"),
    (TaskSort::Time, "task.sort-by-time"),
];

pub struct ClassicHeaderSpec<'a> {
    pub list: &'a TaskList,
    pub query: &'a TaskQuery,
    pub selected: usize,
    pub all_selected: bool,
    pub is_empty: bool,
    pub answers_query: bool,
}

fn send_list(act: ListAct) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, _, cx| Command::List(act).send(cx)
}

fn sort_label(sort: TaskSort) -> &'static str {
    match sort {
        TaskSort::Default => "task.sort-default",
        TaskSort::Name => "task.sort-by-name",
        TaskSort::Size => "task.sort-by-size",
        TaskSort::Time => "task.sort-by-time",
    }
}

fn total_progress_pill(
    list: &TaskList,
    query: &TaskQuery,
    window: &Window,
    cx: &App,
) -> Option<impl IntoElement> {
    let show = !matches!(
        query.view,
        TaskFilter::Completed | TaskFilter::Stopped | TaskFilter::Scheduled
    ) && list.total > 0
        && window.viewport_size().width >= px(PILL_MIN_WIDTH);
    show.then(|| {
        let p = Palette::current(cx);
        let locale = i18n(cx).locale();
        let size_lbl = ltr_value(
            locale,
            &format!(
                "{} / {}",
                bytes_to_size(list.completed),
                bytes_to_size(list.total)
            ),
        );
        let pct = ltr_value(locale, &format_progress_percent(list.total, list.completed));
        h_flex()
            .id("task-total-progress-pill")
            .flex_row_dir(cx)
            .flex_shrink_0()
            .h(px(24.))
            .px(inset::CONTROL)
            .me(gap::BOUND, cx)
            .rounded(radius::INNER)
            .bg(p.surface_2)
            .items_center()
            .gap(gap::BOUND)
            .note(&p)
            .font_features(tabular_nums())
            .child(div().text_color(p.text_2).child(size_lbl))
            .child(div().text_color(p.text_3).child("·"))
            .child(div().font_semibold().text_color(p.text_1).child(pct))
            .test_support()
    })
}

pub fn classic_header(spec: ClassicHeaderSpec<'_>, window: &Window, cx: &App) -> Header {
    let t = i18n(cx);
    let can_clear = matches!(spec.query.view, TaskFilter::Completed | TaskFilter::Stopped);
    let (resume, pause) = if spec.selected > 0 {
        (ListAct::Resume, ListAct::Pause)
    } else {
        (ListAct::ResumeAll, ListAct::PauseAll)
    };
    let label = |all: &str, chosen: &str| t.t(if spec.selected > 0 { chosen } else { all });
    let pill = spec
        .answers_query
        .then(|| total_progress_pill(spec.list, spec.query, window, cx))
        .flatten();
    let caption = (spec.selected > 0).then(|| {
        t.t_args(
            "app.soulseek-selected",
            &[("count", &spec.selected.to_string())],
        )
    });
    let select_label = t.t(if spec.all_selected {
        "task.deselect-all-task"
    } else {
        "task.select-all-task"
    });
    let mut header = Header::new(t.t(title_key(spec.query.view)))
        .caption(caption)
        .children(pill)
        .child(
            Btn::icon("hdr-select-all", IconName::ListChecks, select_label)
                .disabled(spec.is_empty)
                .on_click(send_list(ListAct::SelectAll)),
        )
        .child(
            Btn::icon(
                "hdr-delete-selected",
                IconName::Trash,
                t.t("task.delete-selected-tasks"),
            )
            .danger()
            .disabled(spec.selected == 0)
            .on_click(|event, _, cx| {
                let act = if event.modifiers().shift {
                    ListAct::DeleteWithFiles
                } else {
                    ListAct::Delete
                };
                Command::List(act).send(cx);
            }),
        )
        .child(
            Btn::icon("hdr-refresh", IconName::RefreshCw, t.t("task.refresh-list"))
                .on_click(send_list(ListAct::Refresh)),
        )
        .child(
            Btn::icon(
                "btn-resume-all",
                IconName::Play,
                label("task.resume-all-task", "task.resume-selected-tasks"),
            )
            .disabled(spec.is_empty)
            .on_click(send_list(resume)),
        );
    let pause_btn = Btn::icon(
        "btn-pause-all",
        IconName::Pause,
        label("task.pause-all-task", "task.pause-selected-tasks"),
    )
    .disabled(spec.is_empty)
    .on_click(send_list(pause));
    if can_clear {
        header = header.child(pause_btn).child(
            Btn::icon("btn-purge", IconName::Eraser, t.t("task.purge-record"))
                .disabled(spec.is_empty)
                .last()
                .on_click(send_list(ListAct::ClearFinished)),
        );
    } else {
        header = header.child(pause_btn.last());
    }
    header
}

pub fn page_size_button(page_size: usize, small: bool, cx: &App) -> impl IntoElement {
    let t = i18n(cx);
    let label = t.t_args("task.tasks-per-page", &[("count", &page_size.to_string())]);
    let btn = Btn::field("toolbar-pagesize-btn", label, IconName::ChevronDown);
    let btn = if small { btn.small() } else { btn };
    menu_button(btn, move |_, cx| {
        let t = i18n(cx);
        PAGE_SIZES
            .into_iter()
            .fold(NativeMenu::new(), |menu, size| {
                let text = t.t_args("task.tasks-per-page", &[("count", &size.to_string())]);
                menu.choice(
                    text,
                    page_size == size,
                    Command::List(ListAct::SetPageSize(size)),
                )
            })
    })
}

pub fn classic_toolbar(
    search: &Entity<InputState>,
    query: &TaskQuery,
    tags: &[String],
    paginated: bool,
    page_size: usize,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let t = i18n(cx);
    let side = page_inset(window);
    let show_tag = !tags.is_empty() || !query.tag.is_empty();
    let tag_btn = show_tag.then(|| {
        let tags_owned = tags.to_vec();
        let active_tag = query.tag.clone();
        let label = if query.tag.is_empty() {
            t.t("task.filter-tag-placeholder")
        } else {
            query.tag.clone()
        };
        let btn = Btn::field("toolbar-tag-btn", label, IconName::ChevronDown);
        menu_button(btn, move |_, cx| {
            let all = NativeMenu::new()
                .choice(
                    tr("task.filter-tag-all", cx),
                    active_tag.is_empty(),
                    Command::PickTag(None),
                )
                .separator();
            tags_owned.iter().fold(all, |menu, tag| {
                menu.choice(
                    tag.clone(),
                    active_tag == *tag,
                    Command::PickTag(Some(tag.clone())),
                )
            })
        })
    });
    let current_sort = query.sort;
    let sort_btn = menu_button(
        Btn::field(
            "toolbar-sort-btn",
            t.t(sort_label(current_sort)),
            IconName::ChevronDown,
        ),
        move |_, cx| {
            let t = i18n(cx);
            SORTS
                .into_iter()
                .fold(NativeMenu::new(), |menu, (sort, key)| {
                    menu.choice(
                        t.t(key),
                        current_sort == sort,
                        Command::List(ListAct::SortBy(sort)),
                    )
                })
        },
    );
    let descending = query.descending;
    let sort_dir = (query.sort != TaskSort::Default).then(|| {
        let (mark, tip) = if descending {
            (IconName::ArrowDownNarrowWide, "task.sort-descending")
        } else {
            (IconName::ArrowUpNarrowWide, "task.sort-ascending")
        };
        Btn::icon("toolbar-sort-dir", mark, t.t(tip))
            .height(30.)
            .on_click(move |_, _, cx| Command::List(ListAct::TurnOrder(!descending)).send(cx))
    });
    let is_narrow = window.viewport_size().width < px(640.);
    let controls = h_flex()
        .flex_row_dir(cx)
        .flex_wrap()
        .items_center()
        .gap(gap::PEER)
        .children(tag_btn.map(|el| div().min_w(px(116.)).child(el)))
        .child(div().min_w(px(140.)).child(sort_btn))
        .children(sort_dir)
        .children(paginated.then(|| {
            div()
                .min_w(px(132.))
                .child(page_size_button(page_size, false, cx))
        }));
    let search_box = if is_narrow {
        div().w_full().child(search_field(search, cx))
    } else {
        div()
            .w(px(200.))
            .min_w(px(140.))
            .flex_shrink(1.)
            .child(search_field(search, cx))
    };
    h_flex()
        .id("task-classic-toolbar")
        .flex_row_dir(cx)
        .flex_shrink_0()
        .flex_wrap()
        .items_center()
        .justify_between()
        .gap_x(gap::REGION)
        .gap_y(gap::PEER)
        .px(side)
        .pt(inset::WELL)
        .pb(inset::CONTROL)
        .child(search_box)
        .child(controls)
        .test_support()
}

pub fn pagination_bar(
    page: usize,
    total_pages: usize,
    page_size: usize,
    show_page_size: bool,
    window: &Window,
    cx: &App,
    on_page: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let p = Palette::current(cx);
    let t = i18n(cx);
    let on_page = std::rc::Rc::new(on_page);
    let on_prev = on_page.clone();
    let on_next = on_page;
    let prev = Btn::new("pagination-prev", t.t("task.pagination-prev"))
        .small()
        .disabled(page <= 1)
        .on_click(move |_, window, cx| on_prev(page.saturating_sub(1), window, cx));
    let next = Btn::new("pagination-next", t.t("task.pagination-next"))
        .small()
        .disabled(page >= total_pages)
        .on_click(move |_, window, cx| on_next(page + 1, window, cx));
    let counter = div()
        .id("pagination-counter")
        .text_size(sp(12.))
        .font_features(tabular_nums())
        .text_color(p.text_2)
        .child(SharedString::from(format!("{page} / {total_pages}")))
        .test_support();
    let nav = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_center()
        .gap(gap::GROUP)
        .child(prev)
        .child(counter)
        .child(next);
    let balance = show_page_size && window.viewport_size().width >= px(560.);
    h_flex()
        .id("task-pagination")
        .flex_row_dir(cx)
        .flex_shrink_0()
        .mx(page_inset(window))
        .py(inset::WELL)
        .border_t_1()
        .border_color(p.border)
        .items_center()
        .justify_center()
        .gap(gap::GROUP)
        .when(show_page_size, |el| el.justify_between())
        .when(balance, |el| el.child(div().w(px(124.))))
        .child(nav)
        .when(show_page_size, |el| {
            el.child(
                div()
                    .min_w(px(124.))
                    .child(page_size_button(page_size, true, cx)),
            )
        })
        .test_support()
}
