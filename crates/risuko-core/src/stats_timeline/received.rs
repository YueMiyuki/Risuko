use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Local, NaiveDate, TimeZone, Timelike};
use risuko_engine::engine::stats::{DownloadStatsView, ProtocolTotal, SPEED_RETENTION_SECS};

use super::{
    add_received, format_year_month, sort_protocol_totals, to_buckets, tz_midnight_secs,
    PeriodSlot, StatsPeriodBucket,
};
use crate::utils::format::shift_month;

pub(super) const DAY_SECS: i64 = 24 * 60 * 60;
const HOURLY_MAX_SPAN: i64 = 2 * DAY_SECS;
const DAILY_MAX_SPAN: i64 = 62 * DAY_SECS;
pub(super) const UNTRIMMED_MONTHS: usize = 13;
// A preset ends when it was picked, a little before the stats finish loading
const EDGE_SLACK_SECS: i64 = 60 * 60;

#[derive(Clone, Debug, Default)]
pub struct ReceivedBreakdown {
    pub start: i64,
    pub end: i64,
    pub buckets: Vec<StatsPeriodBucket>,
    pub protocol_totals: Vec<ProtocolTotal>,
}

pub fn received_breakdown(raw: &DownloadStatsView, start: i64, end: i64) -> ReceivedBreakdown {
    received_breakdown_at(raw, start, end, &Local::now())
}

pub(super) fn received_breakdown_at<Tz: TimeZone>(
    raw: &DownloadStatsView,
    start: i64,
    end: i64,
    now: &DateTime<Tz>,
) -> ReceivedBreakdown
where
    Tz::Offset: std::fmt::Display,
{
    let tz = now.timezone();
    let (start, end) = (start.min(end), start.max(end));
    // Minute samples are pruned after a year, only the monthly totals remain
    let sampled_from = now.timestamp() - SPEED_RETENTION_SECS;
    let just_pruned = (sampled_from - EDGE_SLACK_SECS..sampled_from).contains(&start);
    let start = if just_pruned && end > sampled_from {
        sampled_from
    } else {
        start
    };
    let span = end - start;
    let has_samples = start >= sampled_from;
    let mut covered = (start, end);
    let slots = if has_samples && span <= HOURLY_MAX_SPAN {
        hourly_slots(raw, start, end, &tz)
    } else if has_samples && span <= DAILY_MAX_SPAN {
        daily_slots(raw, start, end, &tz)
    } else {
        monthly_slots(raw, &mut covered, sampled_from, now)
    };

    let mut totals: BTreeMap<String, u64> = raw
        .speed
        .iter()
        .flat_map(|pt| &pt.protocols)
        .map(|p| (p.protocol.clone(), 0))
        .collect();
    let buckets = to_buckets(slots, &mut totals);
    ReceivedBreakdown {
        start: covered.0,
        end: covered.1,
        buckets,
        protocol_totals: sort_protocol_totals(totals),
    }
}

fn hourly_slots<Tz: TimeZone>(
    raw: &DownloadStatsView,
    start: i64,
    end: i64,
    tz: &Tz,
) -> Vec<PeriodSlot>
where
    Tz::Offset: std::fmt::Display,
{
    let into_hour = tz
        .timestamp_opt(start, 0)
        .single()
        .map_or(0, |dt| i64::from(dt.minute()) * 60 + i64::from(dt.second()));
    let first = start - into_hour;
    let mut slots: Vec<PeriodSlot> = (0..=(end - first) / 3600)
        .filter_map(|i| tz.timestamp_opt(first + i * 3600, 0).single())
        .map(|dt| {
            (
                dt.format("%Y-%m-%d %H:%M").to_string(),
                dt.format("%H:%M").to_string(),
                BTreeMap::new(),
            )
        })
        .collect();
    for pt in &raw.speed {
        let idx = usize::try_from((pt.minute - first).div_euclid(3600));
        if let Some(slot) = idx.ok().and_then(|i| slots.get_mut(i)) {
            add_received(&mut slot.2, &pt.protocols);
        }
    }
    slots
}

fn daily_slots<Tz: TimeZone>(
    raw: &DownloadStatsView,
    start: i64,
    end: i64,
    tz: &Tz,
) -> Vec<PeriodSlot> {
    let day_of = |secs: i64| tz.timestamp_opt(secs, 0).single().map(|dt| dt.date_naive());
    let (Some(first), Some(last)) = (day_of(start), day_of(end)) else {
        return Vec::new();
    };
    let mut slots: Vec<PeriodSlot> = first
        .iter_days()
        .take_while(|day| *day <= last)
        .map(|day| {
            (
                day.format("%Y-%m-%d").to_string(),
                day.format("%b %-d").to_string(),
                BTreeMap::new(),
            )
        })
        .collect();
    for pt in &raw.speed {
        let idx = day_of(pt.minute).and_then(|day| usize::try_from((day - first).num_days()).ok());
        if let Some(slot) = idx.and_then(|i| slots.get_mut(i)) {
            add_received(&mut slot.2, &pt.protocols);
        }
    }
    slots
}

fn monthly_slots<Tz: TimeZone>(
    raw: &DownloadStatsView,
    covered: &mut (i64, i64),
    sampled_from: i64,
    now: &DateTime<Tz>,
) -> Vec<PeriodSlot> {
    let tz = now.timezone();
    let now = now.timestamp();
    let (start, end) = *covered;
    let month_of = |secs: i64| {
        tz.timestamp_opt(secs, 0)
            .single()
            .map(|dt| (dt.year(), dt.month()))
    };
    let (Some(first), Some(last)) = (month_of(start), month_of(end)) else {
        return Vec::new();
    };
    let month_start = |(y, m): (i32, u32)| {
        NaiveDate::from_ymd_opt(y, m, 1).map_or(start, |day| tz_midnight_secs(&tz, day))
    };
    let by_month: BTreeMap<&str, &[ProtocolTotal]> = raw
        .monthly
        .iter()
        .map(|m| (m.month.as_str(), m.protocols.as_slice()))
        .collect();
    let mut slots: Vec<PeriodSlot> = Vec::new();
    let mut month = first;
    while month <= last {
        let next = shift_month(month.0, month.1, 1);
        let (from, to) = (month_start(month), month_start(next));
        let is_whole = start <= from && (end >= to - 1 || end >= now - EDGE_SLACK_SECS);
        let key = format_year_month(month.0, month.1);
        let mut map = BTreeMap::new();
        if !is_whole && start.max(from) >= sampled_from {
            let picked = start.max(from)..=end.min(to - 1);
            for pt in raw.speed.iter().filter(|pt| picked.contains(&pt.minute)) {
                add_received(&mut map, &pt.protocols);
            }
        } else {
            if !is_whole {
                covered.0 = covered.0.min(from);
                covered.1 = covered.1.max(now.min(to - 1));
            }
            let totals = by_month.get(key.as_str()).copied().unwrap_or_default();
            map.extend(
                totals
                    .iter()
                    .map(|p| (p.protocol.clone(), p.received_bytes)),
            );
        }
        slots.push((key.clone(), key, map));
        month = next;
    }
    if slots.len() > UNTRIMMED_MONTHS {
        let empty = slots
            .iter()
            .take_while(|(_, _, map)| map.is_empty())
            .count();
        slots.drain(..empty.min(slots.len() - UNTRIMMED_MONTHS));
    }
    slots
}
