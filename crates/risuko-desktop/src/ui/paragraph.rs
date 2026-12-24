use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use gpui_kit::base::LayoutDirection;
use gpui_kit::{
    point, px, size, AnyElement, AnyWindowHandle, App, AvailableSpace, Bounds, Element, ElementId,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, ShapedLine, SharedString,
    Style, TextStyle, Window,
};

const LEFT_TO_RIGHT_MARK: char = '\u{200E}';
const RIGHT_TO_LEFT_MARK: char = '\u{200F}';
const LEFT_TO_RIGHT_VALUE: char = '\u{2066}';
const RIGHT_TO_LEFT_VALUE: char = '\u{2067}';
const VALUE: char = '\u{2068}';
const END_OF_VALUE: char = '\u{2069}';
const EXACT: Pixels = px(0.01);
// A box may be drawn a little narrower than it was measured
const FORGIVING: Pixels = px(1.);
const MAX_CACHED_PARAGRAPHS: usize = 256;

type MeasuredLines = (Option<Pixels>, Vec<ShapedLine>);

struct CachedParagraph {
    window: AnyWindowHandle,
    text: SharedString,
    metrics: Metrics,
    width: Option<Pixels>,
    lines: Vec<ShapedLine>,
}

#[derive(Default)]
struct ParagraphCache {
    entries: VecDeque<CachedParagraph>,
}

impl ParagraphCache {
    fn get(
        &mut self,
        window: AnyWindowHandle,
        text: &SharedString,
        metrics: &Metrics,
        bounds: Bounds<Pixels>,
    ) -> Option<Vec<ShapedLine>> {
        let pos = self.entries.iter().rposition(|entry| {
            entry.window == window
                && entry.text == *text
                && entry.metrics == *metrics
                && lines_fit_bounds(entry.width, &entry.lines, metrics.line_height, bounds)
        })?;
        let entry = self.entries.remove(pos)?;
        let lines = entry.lines.clone();
        self.entries.push_back(entry);
        Some(lines)
    }

    fn insert(&mut self, next: CachedParagraph) {
        if let Some(pos) = self.entries.iter().position(|entry| {
            entry.window == next.window
                && entry.text == next.text
                && entry.metrics == next.metrics
                && entry.width == next.width
        }) {
            self.entries.remove(pos);
        }
        if self.entries.len() >= MAX_CACHED_PARAGRAPHS {
            self.entries.pop_front();
        }
        self.entries.push_back(next);
    }
}

thread_local! {
    static PARAGRAPH_CACHE: RefCell<ParagraphCache> = RefCell::new(ParagraphCache::default());
}

fn lines_fit_bounds(
    measured_width: Option<Pixels>,
    lines: &[ShapedLine],
    line_height: Pixels,
    bounds: Bounds<Pixels>,
) -> bool {
    if line_height * lines.len() as f32 > bounds.size.height + FORGIVING {
        return false;
    }
    if measured_width == Some(bounds.size.width) {
        return true;
    }
    let widest = lines
        .iter()
        .map(|line| line.width)
        .fold(px(0.), Pixels::max);
    widest <= bounds.size.width + EXACT
        && (measured_width.is_none_or(|w| bounds.size.width <= w + EXACT) || lines.len() <= 1)
}

// gpui wraps right-to-left text from its end, so text that may need several lines is broken here
pub fn paragraph(text: impl Into<SharedString>) -> Paragraph {
    Paragraph(text.into())
}

pub struct Paragraph(SharedString);

pub enum Body {
    Plain(AnyElement),
    RightToLeft {
        metrics: Metrics,
        measured: Rc<RefCell<Option<MeasuredLines>>>,
    },
}

#[derive(Clone, PartialEq)]
pub struct Metrics {
    style: TextStyle,
    font_size: Pixels,
    line_height: Pixels,
    scale_bits: u32,
}

impl Metrics {
    fn lines(
        &self,
        text: &str,
        width: Option<Pixels>,
        tolerance: Pixels,
        window: &Window,
    ) -> Vec<ShapedLine> {
        let mark = if reads_right_to_left(text) {
            RIGHT_TO_LEFT_MARK
        } else {
            LEFT_TO_RIGHT_MARK
        };
        let shape = |line: &str| {
            let line = format!("{mark}{line}");
            let run = self.style.to_run(line.len());
            let text_system = window.text_system();
            text_system.shape_line(line.into(), self.font_size, &[run], None)
        };
        let fits = |line: &str| width.is_none_or(|width| shape(line).width <= width + tolerance);
        let lines = break_lines(text, fits);
        lines.iter().map(|line| shape(line)).collect()
    }
}

pub fn is_right_to_left(c: char) -> bool {
    matches!(c, '\u{590}'..='\u{8FF}' | '\u{FB1D}'..='\u{FDFF}' | '\u{FE70}'..='\u{FEFC}')
}

// An English error or name with a few Arabic words in it still reads from the left
fn reads_right_to_left(text: &str) -> bool {
    let mut values = 0_usize;
    let mut starts_on_the_right = None;
    let (mut right, mut left) = (0_usize, 0_usize);
    for c in text.chars() {
        match c {
            LEFT_TO_RIGHT_VALUE | RIGHT_TO_LEFT_VALUE | VALUE => values += 1,
            END_OF_VALUE => values = values.saturating_sub(1),
            RIGHT_TO_LEFT_MARK => {
                starts_on_the_right.get_or_insert(true);
            }
            _ if values > 0 || !c.is_alphabetic() => {}
            _ => {
                let is_right = is_right_to_left(c);
                starts_on_the_right.get_or_insert(is_right);
                *(if is_right { &mut right } else { &mut left }) += 1;
            }
        }
    }
    starts_on_the_right == Some(true) || right >= left
}

fn break_lines(text: &str, fits: impl Fn(&str) -> bool) -> Vec<String> {
    let mut lines = Vec::new();
    let mut open = String::new();
    let mut start = 0;
    for mut rest in text.split('\n') {
        loop {
            let (line, next) = rest.split_at(line_end(rest, &fits));
            lines.push(format!("{open}{}", line.trim_end()));
            follow_values(&text[start..], line.len(), &mut open);
            start += line.len();
            if next.is_empty() {
                break;
            }
            rest = next;
        }
        start += 1;
    }
    lines
}

// A value that goes on after a break needs its mark again, with the direction of its first letter
fn follow_values(text: &str, line_end: usize, open: &mut String) {
    for (at, c) in text[..line_end].char_indices() {
        match c {
            LEFT_TO_RIGHT_VALUE | RIGHT_TO_LEFT_VALUE => open.push(c),
            VALUE => {
                let mut value = text[at..].chars().take_while(|c| *c != END_OF_VALUE);
                let letter = value.find(|c| c.is_alphabetic());
                open.push(if letter.is_some_and(is_right_to_left) {
                    RIGHT_TO_LEFT_VALUE
                } else {
                    LEFT_TO_RIGHT_VALUE
                });
            }
            END_OF_VALUE => {
                open.pop();
            }
            _ => {}
        }
    }
}

fn line_end(text: &str, fits: &impl Fn(&str) -> bool) -> usize {
    let end = last_fitting(text, fits);
    if end == text.len() {
        return end;
    }
    let word = text[..end]
        .rfind(' ')
        .filter(|&at| !text[..at].trim().is_empty())
        .map(|at| at + 1);
    let letter = text.chars().next().map_or(0, char::len_utf8);
    word.unwrap_or(end.max(letter))
}

// Measuring all that is left of a long text for every line would take seconds
fn last_fitting(text: &str, fits: &impl Fn(&str) -> bool) -> usize {
    let fits = |end: &usize| fits(text[..*end].trim_end());
    let mut ends = text.char_indices().map(|(at, c)| at + c.len_utf8());
    let (mut fitting, mut step) = (0, 64);
    loop {
        let tried: Vec<usize> = ends.by_ref().take(step).collect();
        match tried.last() {
            None => return fitting,
            Some(last) if fits(last) => fitting = *last,
            Some(_) => {
                let last = tried[..tried.partition_point(fits)].last().copied();
                return last.unwrap_or(fitting);
            }
        }
        step *= 2;
    }
}

impl Element for Paragraph {
    type RequestLayoutState = Body;
    type PrepaintState = Vec<ShapedLine>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Body) {
        if !LayoutDirection::global(cx).is_rtl() || !self.0.chars().any(is_right_to_left) {
            let mut plain = self.0.clone().into_any_element();
            return (plain.request_layout(window, cx), Body::Plain(plain));
        }
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let line_height = style
            .line_height
            .to_pixels(font_size.into(), window.rem_size());
        let metrics = Metrics {
            style,
            font_size,
            line_height: window.pixel_snap(line_height),
            scale_bits: window.scale_factor().to_bits(),
        };
        let measured_slot: Rc<RefCell<Option<MeasuredLines>>> = Rc::default();
        let (text, measured, store) = (self.0.clone(), metrics.clone(), measured_slot.clone());
        let key = (self.0.clone(), metrics.clone());
        let id = window.request_keyed_measured_layout(
            Style::default(),
            key,
            move |known, space, window, _| {
                let width = known.width.or(match space.width {
                    AvailableSpace::Definite(width) => Some(width),
                    AvailableSpace::MinContent | AvailableSpace::MaxContent => None,
                });
                let lines = measured.lines(&text, width, EXACT, window);
                let widest = lines
                    .iter()
                    .map(|line| line.width)
                    .fold(px(0.), Pixels::max)
                    .ceil();
                let measured_size = size(
                    width.map_or(widest, |width| widest.min(width)),
                    measured.line_height * lines.len() as f32,
                );
                *store.borrow_mut() = Some((width, lines));
                measured_size
            },
        );
        (
            id,
            Body::RightToLeft {
                metrics,
                measured: measured_slot,
            },
        )
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        body: &mut Body,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<ShapedLine> {
        match body {
            Body::Plain(plain) => {
                plain.prepaint(window, cx);
                Vec::new()
            }
            Body::RightToLeft { metrics, measured } => {
                let win = window.window_handle();
                if let Some((measured_width, lines)) = measured.borrow_mut().take() {
                    if lines_fit_bounds(measured_width, &lines, metrics.line_height, bounds) {
                        PARAGRAPH_CACHE.with(|cache| {
                            cache.borrow_mut().insert(CachedParagraph {
                                window: win,
                                text: self.0.clone(),
                                metrics: metrics.clone(),
                                width: measured_width,
                                lines: lines.clone(),
                            });
                        });
                        return lines;
                    }
                }
                let cached = PARAGRAPH_CACHE
                    .with(|cache| cache.borrow_mut().get(win, &self.0, metrics, bounds));
                if let Some(lines) = cached {
                    return lines;
                }
                let width = Some(bounds.size.width);
                let mut lines = metrics.lines(&self.0, width, EXACT, window);
                if metrics.line_height * lines.len() as f32 > bounds.size.height + FORGIVING {
                    lines = metrics.lines(&self.0, width, FORGIVING, window);
                }
                PARAGRAPH_CACHE.with(|cache| {
                    cache.borrow_mut().insert(CachedParagraph {
                        window: win,
                        text: self.0.clone(),
                        metrics: metrics.clone(),
                        width,
                        lines: lines.clone(),
                    });
                });
                lines
            }
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        body: &mut Body,
        lines: &mut Vec<ShapedLine>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let height = match body {
            Body::Plain(plain) => return plain.paint(window, cx),
            Body::RightToLeft { metrics, .. } => metrics.line_height,
        };
        let align = window.text_style().text_align;
        for (row, line) in lines.iter().enumerate() {
            let origin = point(bounds.left(), bounds.top() + height * row as f32);
            let width = Some(bounds.size.width);
            if let Err(error) = line.paint(origin, height, align, width, window, cx) {
                tracing::debug!("could not draw a line of text: {error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gpui_kit::{
        point, px, size, AppContext as _, Bounds, Element as _, Empty, SharedString,
        TestAppContext, WindowOptions,
    };

    use super::{
        break_lines, line_end, lines_fit_bounds, paragraph, reads_right_to_left, Body,
        CachedParagraph, Metrics, ParagraphCache, EXACT, LEFT_TO_RIGHT_MARK, RIGHT_TO_LEFT_MARK,
    };

    #[test]
    fn names_and_errors_keep_the_direction_they_are_written_in() {
        for (text, right_to_left) in [
            ("The Message (الرسالة) 1976.mkv", false),
            ("الرسالة The Message 1976.mkv", true),
            ("DHT غير متاح", true),
            ("\u{200F}HTTPS عبر", true),
            ("cannot open /home/x/مجلد/a.zip: No such file", false),
            ("تعذر فتح \u{2068}/home/x/a very long folder\u{2069}", true),
            (
                "\u{2068}The Message (الرسالة)\u{2069} \u{2068}2\u{2069}",
                true,
            ),
        ] {
            assert_eq!(reads_right_to_left(text), right_to_left, "{text}");
        }
    }

    #[gpui_kit::test]
    fn every_line_is_drawn_in_the_direction_of_the_text(cx: &mut TestAppContext) {
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Empty))
                .expect("open window")
        });
        cx.update_window(window, |_, window, _| {
            let metrics = Metrics {
                style: window.text_style(),
                font_size: px(13.),
                line_height: px(20.),
                scale_bits: window.scale_factor().to_bits(),
            };
            for (text, mark) in [
                ("The Message\n(الرسالة)", LEFT_TO_RIGHT_MARK),
                ("الرسالة\nThe Message", RIGHT_TO_LEFT_MARK),
            ] {
                let lines = metrics.lines(text, None, EXACT, window);
                assert_eq!(lines.len(), 2);
                assert!(lines.iter().all(|line| line.text.starts_with(mark)));
            }
        })
        .expect("window");
    }

    #[test]
    fn only_a_little_more_than_a_line_is_measured_at_once() {
        for text in ["م".repeat(20_000), "كلمة ".repeat(4_000)] {
            let (longest, calls) = (Cell::new(0), Cell::new(0));
            let lines = break_lines(&text, |line| {
                let letters = line.chars().count();
                longest.set(longest.get().max(letters));
                calls.set(calls.get() + 1);
                letters <= 100
            });
            assert!(lines.len() >= 200, "{}", lines.len());
            assert!(longest.get() <= 200, "{}", longest.get());
            assert!(calls.get() <= lines.len() * 10, "{}", calls.get());
        }
    }

    #[test]
    fn lines_break_between_words_and_only_long_words_are_cut() {
        let at_most = |most: usize| move |line: &str| line.chars().count() <= most;
        let text = "واحد اثنان ثلاثة";
        assert_eq!(break_lines(text, at_most(99)), [text]);
        assert_eq!(break_lines(text, at_most(11)), ["واحد اثنان", "ثلاثة"]);
        assert_eq!(
            break_lines("ab\n\nabcdefg h", at_most(3)),
            ["ab", "", "abc", "def", "g h"]
        );
        assert_eq!(break_lines("ab", at_most(0)), ["a", "b"]);
        assert_eq!(break_lines("", at_most(0)), [""]);
    }

    #[test]
    fn a_value_keeps_its_direction_after_a_break() {
        let first_line_of = |words: usize| move |line: &str| line.matches(' ').count() < words;
        let path = "فشل \u{2068}My films (2024)\n12 b.mkv\u{2069} الآن";
        assert_eq!(
            break_lines(path, first_line_of(2)),
            [
                "فشل \u{2068}My",
                "\u{2066}films (2024)",
                "\u{2066}12 b.mkv\u{2069}",
                "الآن"
            ]
        );
        let name = "\u{2068}12 فيلم طويل.mkv\u{2069}";
        assert_eq!(
            break_lines(name, first_line_of(2))[1],
            "\u{2067}طويل.mkv\u{2069}"
        );
    }

    #[test]
    fn indented_overflowing_first_word_does_not_emit_a_blank_line() {
        let at_most = |most: usize| move |line: &str| line.chars().count() <= most;
        assert_eq!(line_end("  abcdefg", &at_most(4)), 4);
        assert_eq!(line_end(" abcdef", &at_most(3)), 3);
        assert_eq!(line_end("\t abcdefg", &at_most(4)), 4);
        assert_eq!(break_lines("  abcdefg", at_most(4)), ["  ab", "cdef", "g"]);
        assert_eq!(break_lines("  ab cd", at_most(6)), ["  ab", "cd"]);
    }

    #[gpui_kit::test]
    fn prepaint_reuses_measured_lines_and_scale_factor_invalidates_cache(cx: &mut TestAppContext) {
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| cx.new(|_| Empty))
                .expect("open window")
        });
        cx.update_window(window, |_, window, cx| {
            let text = SharedString::from("الرسالة طويلة");
            let metrics = Metrics {
                style: window.text_style(),
                font_size: px(13.),
                line_height: px(20.),
                scale_bits: 1.0_f32.to_bits(),
            };
            let lines = metrics.lines(&text, Some(px(200.)), EXACT, window);
            let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(40.)));
            assert!(lines_fit_bounds(Some(px(200.)), &lines, px(20.), bounds));

            let mut elem = paragraph(text.clone());
            let mut body = Body::RightToLeft {
                metrics: metrics.clone(),
                measured: Rc::new(RefCell::new(Some((Some(px(200.)), lines.clone())))),
            };
            let painted = elem.prepaint(None, None, bounds, &mut body, window, cx);
            assert_eq!(painted.len(), lines.len());

            let mut cache = ParagraphCache::default();
            let handle = window.window_handle();
            cache.insert(CachedParagraph {
                window: handle,
                text: text.clone(),
                metrics: metrics.clone(),
                width: Some(px(200.)),
                lines,
            });
            assert!(cache.get(handle, &text, &metrics, bounds).is_some());

            let scaled = Metrics {
                scale_bits: 2.0_f32.to_bits(),
                ..metrics
            };
            assert!(cache.get(handle, &text, &scaled, bounds).is_none());
        })
        .expect("window");
    }
}
