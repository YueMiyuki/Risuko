use chrono::{Datelike as _, Duration, Local, NaiveDate};

use super::format::{local_parts_from_epoch, now_local_parts, LocalDateTimeParts};
use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Day {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub is_past: bool,
    pub is_today: bool,
}

pub struct Month {
    pub title: String,
    pub weekdays: Vec<String>,
    pub days: Vec<Day>,
}

pub fn month_page(year: i32, month: u32, i18n: &I18n) -> Month {
    let first_weekday = i18n.t("calendar.first-weekday").parse().unwrap_or(0);
    let months = i18n.t("calendar.months");
    let name = months.split('|').nth(month as usize - 1).unwrap_or("");
    let title = i18n.t_args(
        "calendar.title",
        &[("month", name), ("year", &year.to_string())],
    );
    let weekdays = i18n.t("calendar.weekdays");
    let names = weekdays.split('|').map(String::from);
    let weekdays = names.cycle().skip(first_weekday).take(7).collect();
    Month {
        title,
        weekdays,
        days: days(year, month, first_weekday as i64),
    }
}

fn days(year: i32, month: u32, first_weekday: i64) -> Vec<Day> {
    let Some(first) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Vec::new();
    };
    let lead = (i64::from(first.weekday().num_days_from_sunday()) - first_weekday).rem_euclid(7);
    let today = Local::now().date_naive();
    let day = |offset| {
        let date = first + Duration::days(offset - lead);
        Day {
            year: date.year(),
            month: date.month(),
            day: date.day(),
            is_past: date < today,
            is_today: date == today,
        }
    };
    (0..42).map(day).collect()
}

pub fn parts_or_now(epoch_secs: Option<u64>) -> LocalDateTimeParts {
    epoch_secs
        .and_then(local_parts_from_epoch)
        .unwrap_or_else(now_local_parts)
}

pub fn clock_text(hour: u32, minute: u32, is_24h: bool) -> String {
    if is_24h {
        return format!("{hour:02}:{minute:02}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
}

// "12-25"
pub fn short_day(epoch_secs: u64) -> String {
    let at = parts_or_now(Some(epoch_secs));
    format!("{:02}-{:02}", at.month, at.day)
}

pub fn short_time(epoch_secs: u64, is_24h: bool) -> String {
    let at = parts_or_now(Some(epoch_secs));
    let clock = clock_text(at.hour, at.minute, is_24h);
    format!("{} {clock}", short_day(epoch_secs))
}

// Names the years only when they differ
pub fn short_range(start: u64, end: u64) -> String {
    let years = [start, end].map(|at| parts_or_now(Some(at)).year);
    let day = |at, year| {
        if years[0] == years[1] {
            short_day(at)
        } else {
            format!("{year}-{}", short_day(at))
        }
    };
    format!("{} – {}", day(start, years[0]), day(end, years[1]))
}

// "18:30", "6:30 pm", "6pm", "1830" and "18" all name a time
pub fn read_clock(text: &str) -> Option<(u32, u32)> {
    let text = text.trim().to_lowercase();
    let digits = text.trim_end_matches(|c: char| !c.is_ascii_digit());
    let half = text[digits.len()..].replace(['.', ' '], "");
    let (hour, minute) = match digits.split_once([':', '.', ' ']) {
        Some(parts) => parts,
        None if digits.len() > 2 => digits.split_at_checked(digits.len() - 2)?,
        None => (digits, "0"),
    };
    let (hour, minute): (u32, u32) = (hour.trim().parse().ok()?, minute.trim().parse().ok()?);
    let hour = match half.as_str() {
        "" => hour,
        "am" | "pm" if !(1..=12).contains(&hour) => return None,
        "am" => hour % 12,
        "pm" => hour % 12 + 12,
        _ => return None,
    };
    (hour < 24 && minute < 60).then_some((hour, minute))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::format::epoch_from_local_parts;

    #[test]
    fn a_month_page_begins_on_the_first_weekday_of_the_language() {
        let day = |tag| {
            let page = month_page(2026, 12, &I18n::new(tag));
            (page.title, page.weekdays[0].clone(), page.days[0].day)
        };
        assert_eq!(day("en-US"), ("December 2026".into(), "Sun".into(), 29));
        assert_eq!(day("de"), ("Dezember 2026".into(), "Mo".into(), 30));
        assert_eq!(day("zh-TW").0, "2026年12月");
    }

    #[test]
    fn a_time_is_read_the_way_people_type_it() {
        for (text, time) in [
            ("18:30", Some((18, 30))),
            ("6:30 pm", Some((18, 30))),
            ("12am", Some((0, 0))),
            ("12 PM", Some((12, 0))),
            ("1830", Some((18, 30))),
            ("9", Some((9, 0))),
            ("24:00", None),
            ("13 pm", None),
            ("7:61", None),
            ("noon", None),
        ] {
            assert_eq!(read_clock(text), time, "{text}");
        }
        assert_eq!(clock_text(0, 5, false), "12:05 AM");
        assert_eq!(clock_text(18, 5, true), "18:05");
    }

    #[test]
    fn a_range_names_the_years_only_when_they_differ() {
        let at = |year, month, day| {
            let (hour, minute) = (18, 5);
            let parts = LocalDateTimeParts {
                year,
                month,
                day,
                hour,
                minute,
            };
            epoch_from_local_parts(parts).unwrap()
        };
        let (fall, winter) = (at(2026, 11, 5), at(2026, 12, 16));
        assert_eq!(short_range(fall, winter), "11-05 – 12-16");
        assert_eq!(
            short_range(winter, at(2027, 1, 1)),
            "2026-12-16 – 2027-01-01"
        );
        assert_eq!(short_time(fall, false), "11-05 6:05 PM");
    }
}
