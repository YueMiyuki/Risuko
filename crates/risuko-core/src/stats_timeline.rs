use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Days, Local, LocalResult, NaiveDate, TimeZone, Timelike};
use risuko_engine::engine::stats::{
    DownloadStatsQuery, DownloadStatsView, ProtocolSpeedPoint, ProtocolTotal, SPEED_RETENTION_SECS,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StatsPreset {
    #[serde(rename = "1d")]
    Day,
    #[serde(rename = "7d")]
    Week,
    #[serde(rename = "30d")]
    Month,
    #[serde(rename = "6mo")]
    SixMonths,
    #[serde(rename = "1yr")]
    Year,
}

impl StatsPreset {
    pub const ALL: [Self; 5] = [
        Self::Day,
        Self::Week,
        Self::Month,
        Self::SixMonths,
        Self::Year,
    ];

    pub fn from_tag(tag: &str) -> Self {
        match tag.trim().to_ascii_lowercase().as_str() {
            "1d" => Self::Day,
            "7d" => Self::Week,
            "6mo" => Self::SixMonths,
            "1yr" => Self::Year,
            _ => Self::Month,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsPeriodBucket {
    pub key: String,
    pub label: String,
    pub total: u64,
    pub protocols: Vec<ProtocolTotal>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsSpeedSlot {
    pub timestamp: i64,
    pub label: String,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub protocols: Vec<ProtocolSpeedPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatsTimelineView {
    pub preset: StatsPreset,
    pub start: i64,
    pub end: i64,
    pub buckets: Vec<StatsPeriodBucket>,
    pub speed_slots: Vec<StatsSpeedSlot>,
    pub protocol_totals: Vec<ProtocolTotal>,
    pub peak_download_speed: u64,
    pub avg_download_speed: u64,
}

fn shift_year_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    crate::utils::format::shift_month(year, month, delta)
}

fn clamp_year_month(year: i32, month: u32) -> (i32, u32) {
    if year < 1970 {
        (1970, 1)
    } else if year > 9999 {
        (9999, 12)
    } else {
        (year, month.clamp(1, 12))
    }
}

fn format_year_month(year: i32, month: u32) -> String {
    let (y, m) = clamp_year_month(year, month);
    format!("{y:04}-{m:02}")
}

fn tz_midnight_secs<Tz: TimeZone>(tz: &Tz, date: NaiveDate) -> i64 {
    let Some(ndt) = date.and_hms_opt(0, 0, 0) else {
        return 0;
    };
    match tz.from_local_datetime(&ndt) {
        LocalResult::Single(dt) => dt.timestamp(),
        LocalResult::Ambiguous(earliest, _) => earliest.timestamp(),
        LocalResult::None => date
            .and_hms_opt(1, 0, 0)
            .and_then(|fallback| tz.from_local_datetime(&fallback).earliest())
            .map(|dt| dt.timestamp() - 3600)
            .unwrap_or(0),
    }
}

fn sort_protocol_totals(map: BTreeMap<String, u64>) -> Vec<ProtocolTotal> {
    let mut result: Vec<ProtocolTotal> = map
        .into_iter()
        .map(|(protocol, received_bytes)| ProtocolTotal {
            protocol,
            received_bytes,
        })
        .collect();
    result.sort_by(|a, b| {
        b.received_bytes
            .cmp(&a.received_bytes)
            .then_with(|| a.protocol.cmp(&b.protocol))
    });
    result
}

fn window_bounds<Tz: TimeZone>(preset: StatsPreset, now: &DateTime<Tz>) -> (i64, i64) {
    let now_secs = now.timestamp();
    let tz = now.timezone();
    let start = match preset {
        StatsPreset::Day => {
            let cur_hour = now_secs - i64::from(now.minute()) * 60 - i64::from(now.second());
            cur_hour - 23 * 3600
        }
        StatsPreset::Week => {
            let first = now.date_naive() - Days::new(6);
            tz_midnight_secs(&tz, first)
        }
        StatsPreset::Month => {
            let first = now.date_naive() - Days::new(29);
            tz_midnight_secs(&tz, first)
        }
        StatsPreset::SixMonths => {
            let (y, m) = shift_year_month(now.year(), now.month(), -5);
            let first = NaiveDate::from_ymd_opt(y, m, 1).unwrap_or_else(|| now.date_naive());
            tz_midnight_secs(&tz, first)
        }
        StatsPreset::Year => {
            let (y, m) = shift_year_month(now.year(), now.month(), -11);
            let first = NaiveDate::from_ymd_opt(y, m, 1).unwrap_or_else(|| now.date_naive());
            tz_midnight_secs(&tz, first)
        }
    };
    (start, now_secs.max(start))
}

pub fn query_for_preset_at<Tz: TimeZone>(
    preset: StatsPreset,
    now: DateTime<Tz>,
) -> DownloadStatsQuery {
    let (start, end) = window_bounds(preset, &now);
    let (start_month, end_month) = match preset {
        StatsPreset::SixMonths => {
            let (sy, sm) = shift_year_month(now.year(), now.month(), -6);
            let (ey, em) = shift_year_month(now.year(), now.month(), 1);
            (format_year_month(sy, sm), format_year_month(ey, em))
        }
        StatsPreset::Year => {
            let (sy, sm) = shift_year_month(now.year(), now.month(), -12);
            let (ey, em) = shift_year_month(now.year(), now.month(), 1);
            (format_year_month(sy, sm), format_year_month(ey, em))
        }
        StatsPreset::Day | StatsPreset::Week | StatsPreset::Month => {
            let (sy, sm) = shift_year_month(now.year(), now.month(), -2);
            let (ey, em) = shift_year_month(now.year(), now.month(), 1);
            (format_year_month(sy, sm), format_year_month(ey, em))
        }
    };
    DownloadStatsQuery {
        start,
        end,
        start_month,
        end_month,
    }
}

pub fn build_stats_timeline_at<Tz: TimeZone>(
    raw: &DownloadStatsView,
    preset: StatsPreset,
    now: DateTime<Tz>,
) -> StatsTimelineView
where
    Tz::Offset: std::fmt::Display,
{
    let tz = now.timezone();
    let (start, end) = window_bounds(preset, &now);

    let mut bucket_meta: Vec<(String, String)> = Vec::new();
    let mut bucket_maps: Vec<BTreeMap<String, u64>> = Vec::new();

    match preset {
        StatsPreset::Day => {
            for i in 0..24i64 {
                let slot_ts = start + i * 3600;
                let dt = tz
                    .timestamp_opt(slot_ts, 0)
                    .single()
                    .unwrap_or_else(|| now.clone());
                bucket_meta.push((
                    dt.format("%Y-%m-%d %H:%M").to_string(),
                    dt.format("%H:%M").to_string(),
                ));
                bucket_maps.push(BTreeMap::new());
            }
            let day_end = start + 24 * 3600;
            for pt in &raw.speed {
                if pt.minute < start || pt.minute >= day_end {
                    continue;
                }
                let idx = ((pt.minute - start) / 3600).clamp(0, 23) as usize;
                for p in &pt.protocols {
                    if p.received_bytes > 0 {
                        *bucket_maps[idx].entry(p.protocol.clone()).or_default() +=
                            p.received_bytes;
                    }
                }
            }
        }
        StatsPreset::Week | StatsPreset::Month => {
            let num_days = if preset == StatsPreset::Week { 7 } else { 30 };
            let today = now.date_naive();
            let first_day = today - Days::new((num_days - 1) as u64);
            for i in 0..num_days {
                let day = first_day + Days::new(i as u64);
                bucket_meta.push((
                    day.format("%Y-%m-%d").to_string(),
                    day.format("%m-%d").to_string(),
                ));
                bucket_maps.push(BTreeMap::new());
            }
            for pt in &raw.speed {
                if pt.minute < start || pt.minute > end {
                    continue;
                }
                let Some(dt) = tz.timestamp_opt(pt.minute, 0).single() else {
                    continue;
                };
                let d = dt.date_naive();
                if d < first_day || d > today {
                    continue;
                }
                let idx = (d - first_day).num_days() as usize;
                if idx < bucket_maps.len() {
                    for p in &pt.protocols {
                        if p.received_bytes > 0 {
                            *bucket_maps[idx].entry(p.protocol.clone()).or_default() +=
                                p.received_bytes;
                        }
                    }
                }
            }
        }
        StatsPreset::SixMonths | StatsPreset::Year => {
            let num_months = if preset == StatsPreset::SixMonths {
                6
            } else {
                12
            };
            let mut key_to_idx: BTreeMap<String, usize> = BTreeMap::new();
            for i in 0..num_months {
                let delta = i as i32 - (num_months as i32 - 1);
                let (y, m) = shift_year_month(now.year(), now.month(), delta);
                let key = format_year_month(y, m);
                key_to_idx.insert(key.clone(), i);
                bucket_meta.push((key.clone(), key));
                bucket_maps.push(BTreeMap::new());
            }
            for pt in &raw.speed {
                if pt.minute < start || pt.minute > end {
                    continue;
                }
                let Some(dt) = tz.timestamp_opt(pt.minute, 0).single() else {
                    continue;
                };
                let key = format_year_month(dt.year(), dt.month());
                if let Some(&idx) = key_to_idx.get(&key) {
                    for p in &pt.protocols {
                        if p.received_bytes > 0 {
                            *bucket_maps[idx].entry(p.protocol.clone()).or_default() +=
                                p.received_bytes;
                        }
                    }
                }
            }
            for m in &raw.monthly {
                if let Some(&idx) = key_to_idx.get(&m.month) {
                    for p in &m.protocols {
                        let entry = bucket_maps[idx].entry(p.protocol.clone()).or_insert(0);
                        *entry = (*entry).max(p.received_bytes);
                    }
                }
            }
        }
    }

    let mut total_by_proto: BTreeMap<String, u64> = BTreeMap::new();
    let mut buckets = Vec::with_capacity(bucket_meta.len());
    for ((key, label), map) in bucket_meta.into_iter().zip(bucket_maps) {
        for (proto, &bytes) in &map {
            *total_by_proto.entry(proto.clone()).or_default() += bytes;
        }
        let protocols = sort_protocol_totals(map);
        let total = protocols.iter().map(|p| p.received_bytes).sum();
        buckets.push(StatsPeriodBucket {
            key,
            label,
            total,
            protocols,
        });
    }

    let slot_count: usize = match preset {
        StatsPreset::Day => 96,
        StatsPreset::Week => 84,
        StatsPreset::Month => 120,
        StatsPreset::SixMonths => 90,
        StatsPreset::Year => 120,
    };
    let end_bound = end.max(start + 60);
    let span = (end_bound - start).max(slot_count as i64);
    let slot_secs = (span as f64) / (slot_count as f64);

    #[derive(Default)]
    struct SlotAccum {
        points: u64,
        protos: BTreeMap<String, (u64, u64, u64, u64)>,
    }

    let mut slot_accums: Vec<SlotAccum> = (0..slot_count).map(|_| SlotAccum::default()).collect();
    let mut peak_download_speed = 0u64;
    let mut active_dl_sum = 0u128;
    let mut active_dl_count = 0u64;

    for pt in &raw.speed {
        if pt.minute < start || pt.minute > end_bound {
            continue;
        }
        let mut pt_dl = 0u64;
        for p in &pt.protocols {
            total_by_proto.entry(p.protocol.clone()).or_default();
            pt_dl = pt_dl.saturating_add(p.download_speed);
        }
        peak_download_speed = peak_download_speed.max(pt_dl);
        if !pt.protocols.is_empty() {
            active_dl_sum += u128::from(pt_dl);
            active_dl_count += 1;
        }
        let idx = (((pt.minute - start) as f64 / slot_secs).floor() as isize)
            .clamp(0, (slot_count - 1) as isize) as usize;
        let acc = &mut slot_accums[idx];
        acc.points += 1;
        for p in &pt.protocols {
            let e = acc.protos.entry(p.protocol.clone()).or_default();
            e.0 = e.0.saturating_add(p.download_speed);
            e.1 = e.1.saturating_add(p.upload_speed);
            e.2 = e.2.saturating_add(p.received_bytes);
            e.3 = e.3.saturating_add(p.samples);
        }
    }

    let mut speed_slots = Vec::with_capacity(slot_count);
    for (i, acc) in slot_accums.into_iter().enumerate() {
        let ts = start + (i as f64 * slot_secs).round() as i64;
        let dt = tz
            .timestamp_opt(ts, 0)
            .single()
            .unwrap_or_else(|| now.clone());
        let label = match preset {
            StatsPreset::Day => dt.format("%H:%M").to_string(),
            StatsPreset::Week | StatsPreset::Month => dt.format("%m-%d").to_string(),
            StatsPreset::SixMonths | StatsPreset::Year => dt.format("%Y-%m").to_string(),
        };
        let mut protocols = Vec::new();
        let mut dl_total = 0u64;
        let mut ul_total = 0u64;
        for (protocol, (dl_sum, ul_sum, received_bytes, samples)) in acc.protos {
            let dl = dl_sum.checked_div(acc.points).unwrap_or(0);
            let ul = ul_sum.checked_div(acc.points).unwrap_or(0);
            dl_total = dl_total.saturating_add(dl);
            ul_total = ul_total.saturating_add(ul);
            protocols.push(ProtocolSpeedPoint {
                protocol,
                download_speed: dl,
                upload_speed: ul,
                received_bytes,
                samples,
            });
        }
        speed_slots.push(StatsSpeedSlot {
            timestamp: ts,
            label,
            download_speed: dl_total,
            upload_speed: ul_total,
            protocols,
        });
    }

    let avg_download_speed = active_dl_sum
        .checked_div(u128::from(active_dl_count))
        .unwrap_or(0) as u64;

    StatsTimelineView {
        preset,
        start,
        end,
        buckets,
        speed_slots,
        protocol_totals: sort_protocol_totals(total_by_proto),
        peak_download_speed,
        avg_download_speed,
    }
}

const DAY_SECS: i64 = 24 * 60 * 60;
const HOURLY_MAX_SPAN: i64 = 2 * DAY_SECS;
const DAILY_MAX_SPAN: i64 = 62 * DAY_SECS;
const UNTRIMMED_MONTHS: usize = 13;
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

fn received_breakdown_at<Tz: TimeZone>(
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
    let mut buckets = Vec::with_capacity(slots.len());
    for (key, label, map) in slots {
        for (protocol, bytes) in &map {
            *totals.entry(protocol.clone()).or_default() += bytes;
        }
        let protocols = sort_protocol_totals(map);
        buckets.push(StatsPeriodBucket {
            key,
            label,
            total: protocols.iter().map(|p| p.received_bytes).sum(),
            protocols,
        });
    }
    ReceivedBreakdown {
        start: covered.0,
        end: covered.1,
        buckets,
        protocol_totals: sort_protocol_totals(totals),
    }
}

type PeriodSlot = (String, String, BTreeMap<String, u64>);

fn add_received(map: &mut BTreeMap<String, u64>, protocols: &[ProtocolSpeedPoint]) {
    for p in protocols.iter().filter(|p| p.received_bytes > 0) {
        *map.entry(p.protocol.clone()).or_default() += p.received_bytes;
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
        let next = shift_year_month(month.0, month.1, 1);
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

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use risuko_engine::engine::stats::{MonthlyProtocolTotal, SpeedPoint};

    use super::*;

    fn offset_plus_8() -> FixedOffset {
        FixedOffset::east_opt(8 * 3600).unwrap()
    }

    #[test]
    fn week_with_single_active_day_has_one_bar_surrounded_by_empty_bars() {
        let tz = offset_plus_8();
        let now = tz.with_ymd_and_hms(2026, 12, 5, 12, 15, 0).unwrap();
        let active_ts = tz
            .with_ymd_and_hms(2026, 12, 2, 10, 0, 0)
            .unwrap()
            .timestamp();

        let raw = DownloadStatsView {
            monthly: vec![MonthlyProtocolTotal {
                month: "2026-12".to_string(),
                total: 5_000,
                protocols: vec![ProtocolTotal {
                    protocol: "http".to_string(),
                    received_bytes: 5_000,
                }],
            }],
            speed: vec![SpeedPoint {
                minute: active_ts,
                protocols: vec![ProtocolSpeedPoint {
                    protocol: "http".to_string(),
                    download_speed: 2_000,
                    upload_speed: 100,
                    received_bytes: 5_000,
                    samples: 10,
                }],
            }],
            protocol_totals: vec![ProtocolTotal {
                protocol: "http".to_string(),
                received_bytes: 5_000,
            }],
        };

        let timeline = build_stats_timeline_at(&raw, StatsPreset::Week, now);
        assert_eq!(timeline.buckets.len(), 7);
        let labels: Vec<&str> = timeline.buckets.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["11-29", "11-30", "12-01", "12-02", "12-03", "12-04", "12-05"]
        );
        let totals: Vec<u64> = timeline.buckets.iter().map(|b| b.total).collect();
        assert_eq!(totals, vec![0, 0, 0, 5_000, 0, 0, 0]);
        assert_eq!(timeline.protocol_totals.len(), 1);
        assert_eq!(timeline.protocol_totals[0].received_bytes, 5_000);
        assert_eq!(timeline.peak_download_speed, 2_000);
        assert_eq!(timeline.avg_download_speed, 2_000);
        assert_eq!(timeline.speed_slots.len(), 84);
        assert!(timeline
            .speed_slots
            .iter()
            .any(|s| s.download_speed == 2_000));
        assert!(timeline.speed_slots.iter().any(|s| s.download_speed == 0));
    }

    #[test]
    fn empty_stats_populates_all_buckets_and_zero_speed_slots_for_every_preset() {
        let tz = offset_plus_8();
        let now = tz.with_ymd_and_hms(2026, 12, 5, 12, 15, 0).unwrap();
        let empty = DownloadStatsView {
            monthly: Vec::new(),
            speed: Vec::new(),
            protocol_totals: Vec::new(),
        };

        let expected = [
            (StatsPreset::Day, 24, 96),
            (StatsPreset::Week, 7, 84),
            (StatsPreset::Month, 30, 120),
            (StatsPreset::SixMonths, 6, 90),
            (StatsPreset::Year, 12, 120),
        ];

        for (preset, bucket_count, speed_count) in expected {
            let timeline = build_stats_timeline_at(&empty, preset, now);
            assert_eq!(timeline.buckets.len(), bucket_count);
            assert!(timeline.buckets.iter().all(|b| b.total == 0));
            assert_eq!(timeline.speed_slots.len(), speed_count);
            assert!(timeline
                .speed_slots
                .iter()
                .all(|s| s.download_speed == 0 && s.upload_speed == 0));
        }
    }

    fn received_view(
        samples: &[(i64, &str, u64)],
        months: &[(&str, &str, u64)],
    ) -> DownloadStatsView {
        DownloadStatsView {
            monthly: months
                .iter()
                .map(|(month, protocol, bytes)| MonthlyProtocolTotal {
                    month: (*month).to_string(),
                    total: *bytes,
                    protocols: vec![ProtocolTotal {
                        protocol: (*protocol).to_string(),
                        received_bytes: *bytes,
                    }],
                })
                .collect(),
            speed: samples
                .iter()
                .map(|(minute, protocol, bytes)| SpeedPoint {
                    minute: *minute,
                    protocols: vec![ProtocolSpeedPoint {
                        protocol: (*protocol).to_string(),
                        download_speed: 1,
                        upload_speed: 0,
                        received_bytes: *bytes,
                        samples: 1,
                    }],
                })
                .collect(),
            protocol_totals: Vec::new(),
        }
    }

    #[test]
    fn received_periods_follow_the_length_of_the_range() {
        let tz = offset_plus_8();
        let now = tz.with_ymd_and_hms(2026, 12, 16, 16, 45, 0).unwrap();
        let end = now.timestamp();
        let sample = tz.with_ymd_and_hms(2026, 12, 16, 9, 30, 0).unwrap();
        let raw = received_view(
            &[(sample.timestamp(), "http", 300), (end, "torrent", 0)],
            &[("2026-12", "http", 9_000)],
        );
        let filled = |days: i64| {
            let view = received_breakdown_at(&raw, end - days * DAY_SECS, end, &now);
            let hit: Vec<(String, u64)> = view
                .buckets
                .iter()
                .filter(|b| b.total > 0)
                .map(|b| (b.label.clone(), b.total))
                .collect();
            (view.buckets.len(), hit, view.protocol_totals)
        };

        let (hours, hit, totals) = filled(1);
        assert_eq!((hours, hit), (25, vec![("09:00".to_string(), 300)]));
        let totals: Vec<(&str, u64)> = totals
            .iter()
            .map(|p| (p.protocol.as_str(), p.received_bytes))
            .collect();
        assert_eq!(totals, [("http", 300), ("torrent", 0)]);

        let (days, hit, _) = filled(30);
        assert_eq!((days, hit), (31, vec![("Dec 16".to_string(), 300)]));
        let (months, hit, _) = filled(365);
        assert_eq!((months, hit), (13, vec![("2026-12".to_string(), 9_000)]));
    }

    #[test]
    fn received_periods_use_monthly_totals_once_samples_are_gone() {
        let tz = offset_plus_8();
        let now = tz.with_ymd_and_hms(2026, 12, 16, 0, 0, 0).unwrap();
        let start = tz
            .with_ymd_and_hms(2024, 3, 1, 0, 0, 0)
            .unwrap()
            .timestamp();
        let raw = received_view(&[], &[("2024-03", "http", 70), ("2026-10", "ftp", 5)]);

        let old = received_breakdown_at(&raw, start, start + 7 * DAY_SECS, &now);
        assert_eq!(old.buckets.len(), 1);
        assert_eq!(old.buckets[0].total, 70);
        let april = tz.with_ymd_and_hms(2024, 4, 1, 0, 0, 0).unwrap();
        assert_eq!((old.start, old.end), (start, april.timestamp() - 1));

        let late = received_view(&[], &[("2026-10", "ftp", 5)]);
        let trimmed = received_breakdown_at(&late, start, now.timestamp(), &now);
        assert_eq!(trimmed.buckets.len(), UNTRIMMED_MONTHS);
        assert_eq!(trimmed.buckets[0].label, "2025-12");
    }

    #[test]
    fn received_months_cut_by_the_range_count_only_the_picked_days() {
        let tz = offset_plus_8();
        let at = |m, d| {
            tz.with_ymd_and_hms(2026, m, d, 12, 0, 0)
                .unwrap()
                .timestamp()
        };
        let now = tz.with_ymd_and_hms(2026, 12, 16, 0, 0, 0).unwrap();
        let raw = received_view(
            &[
                (at(5, 2), "http", 60),
                (at(5, 20), "http", 40),
                (at(8, 3), "http", 7),
            ],
            &[
                ("2026-05", "http", 100),
                ("2026-06", "http", 500),
                ("2026-08", "http", 90),
            ],
        );

        let view = received_breakdown_at(&raw, at(5, 15), at(8, 15), &now);
        let totals: Vec<u64> = view.buckets.iter().map(|b| b.total).collect();
        assert_eq!(totals, [40, 500, 0, 7]);
        assert_eq!(view.protocol_totals[0].received_bytes, 547);
        assert_eq!((view.start, view.end), (at(5, 15), at(8, 15)));
    }

    #[test]
    fn a_year_picked_just_before_loading_starts_at_the_oldest_kept_sample() {
        let tz = offset_plus_8();
        let now = tz.with_ymd_and_hms(2026, 12, 16, 12, 0, 0).unwrap();
        let end = now.timestamp() - 5;
        let start = end - 365 * DAY_SECS;
        let raw = received_view(
            &[(start + DAY_SECS, "http", 3)],
            &[("2025-12", "http", 800), ("2026-12", "http", 20)],
        );

        let view = received_breakdown_at(&raw, start, end, &now);
        assert_eq!(view.buckets[0].total, 3);
        assert_eq!(view.buckets[12].total, 20);
        assert_eq!((view.start, view.end), (start + 5, end));

        let week = received_breakdown_at(&raw, start, start + 7 * DAY_SECS, &now);
        assert_eq!((week.buckets.len(), week.start), (8, start + 5));
        let gone = received_breakdown_at(&raw, start - 60, start, &now);
        assert_eq!((gone.buckets.len(), gone.buckets[0].total), (1, 800));
    }
}
