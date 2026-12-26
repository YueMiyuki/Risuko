use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Days, TimeZone};
use risuko_engine::engine::stats::{DownloadStatsView, ProtocolSpeedPoint, ProtocolTotal};
use serde::Serialize;

use super::{
    add_received, format_year_month, sort_protocol_totals, to_buckets, window_bounds, PeriodSlot,
    StatsPeriodBucket, StatsPreset,
};
use crate::utils::format::shift_month;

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

// What the Android statistics screen draws
pub fn build_stats_timeline_at<Tz: TimeZone>(
    raw: &DownloadStatsView,
    preset: StatsPreset,
    now: DateTime<Tz>,
) -> StatsTimelineView
where
    Tz::Offset: std::fmt::Display,
{
    let (start, end) = window_bounds(preset, &now);
    let slots = match preset {
        StatsPreset::Day => hours(raw, start, &now),
        StatsPreset::Week => days(raw, start, end, &now, 7),
        StatsPreset::Month => days(raw, start, end, &now, 30),
        StatsPreset::SixMonths => months(raw, start, end, &now, 6),
        StatsPreset::Year => months(raw, start, end, &now, 12),
    };
    let mut totals = BTreeMap::new();
    let buckets = to_buckets(slots, &mut totals);

    let speed = speed_slots(raw, preset, start, end.max(start + 60), &now);
    for protocol in speed.protocols {
        totals.entry(protocol).or_default();
    }

    StatsTimelineView {
        preset,
        start,
        end,
        buckets,
        speed_slots: speed.slots,
        protocol_totals: sort_protocol_totals(totals),
        peak_download_speed: speed.peak,
        avg_download_speed: speed.average,
    }
}

fn local_time<Tz: TimeZone>(secs: i64, now: &DateTime<Tz>) -> DateTime<Tz> {
    now.timezone()
        .timestamp_opt(secs, 0)
        .single()
        .unwrap_or_else(|| now.clone())
}

fn hours<Tz: TimeZone>(raw: &DownloadStatsView, start: i64, now: &DateTime<Tz>) -> Vec<PeriodSlot>
where
    Tz::Offset: std::fmt::Display,
{
    let mut slots: Vec<PeriodSlot> = (0..24)
        .map(|hour| {
            let at = local_time(start + hour * 3600, now);
            (
                at.format("%Y-%m-%d %H:%M").to_string(),
                at.format("%H:%M").to_string(),
                BTreeMap::new(),
            )
        })
        .collect();
    for point in &raw.speed {
        let hour = usize::try_from((point.minute - start).div_euclid(3600)).ok();
        if let Some(slot) = hour.and_then(|hour| slots.get_mut(hour)) {
            add_received(&mut slot.2, &point.protocols);
        }
    }
    slots
}

fn days<Tz: TimeZone>(
    raw: &DownloadStatsView,
    start: i64,
    end: i64,
    now: &DateTime<Tz>,
    count: u64,
) -> Vec<PeriodSlot> {
    let first = now.date_naive() - Days::new(count - 1);
    let mut slots: Vec<PeriodSlot> = (0..count)
        .map(|offset| {
            let day = first + Days::new(offset);
            (
                day.format("%Y-%m-%d").to_string(),
                day.format("%m-%d").to_string(),
                BTreeMap::new(),
            )
        })
        .collect();
    let tz = now.timezone();
    for point in raw
        .speed
        .iter()
        .filter(|p| (start..=end).contains(&p.minute))
    {
        let at = tz.timestamp_opt(point.minute, 0).single();
        let index = at.and_then(|at| usize::try_from((at.date_naive() - first).num_days()).ok());
        if let Some(slot) = index.and_then(|index| slots.get_mut(index)) {
            add_received(&mut slot.2, &point.protocols);
        }
    }
    slots
}

fn months<Tz: TimeZone>(
    raw: &DownloadStatsView,
    start: i64,
    end: i64,
    now: &DateTime<Tz>,
    count: i32,
) -> Vec<PeriodSlot> {
    let mut slots: Vec<PeriodSlot> = (1 - count..=0)
        .map(|back| {
            let (year, month) = shift_month(now.year(), now.month(), back);
            let key = format_year_month(year, month);
            (key.clone(), key, BTreeMap::new())
        })
        .collect();
    let tz = now.timezone();
    for point in raw
        .speed
        .iter()
        .filter(|p| (start..=end).contains(&p.minute))
    {
        let Some(at) = tz.timestamp_opt(point.minute, 0).single() else {
            continue;
        };
        let key = format_year_month(at.year(), at.month());
        if let Some(slot) = slots.iter_mut().find(|slot| slot.0 == key) {
            add_received(&mut slot.2, &point.protocols);
        }
    }
    // The monthly totals reach further back than the samples
    for total in &raw.monthly {
        if let Some(slot) = slots.iter_mut().find(|slot| slot.0 == total.month) {
            for p in &total.protocols {
                let bytes = slot.2.entry(p.protocol.clone()).or_default();
                *bytes = (*bytes).max(p.received_bytes);
            }
        }
    }
    slots
}

#[derive(Default)]
struct SlotSum {
    points: u64,
    // Download speed, upload speed, received bytes and samples of each protocol
    protocols: BTreeMap<String, [u64; 4]>,
}

struct Speeds {
    slots: Vec<StatsSpeedSlot>,
    protocols: Vec<String>,
    peak: u64,
    average: u64,
}

fn speed_slots<Tz: TimeZone>(
    raw: &DownloadStatsView,
    preset: StatsPreset,
    start: i64,
    end: i64,
    now: &DateTime<Tz>,
) -> Speeds
where
    Tz::Offset: std::fmt::Display,
{
    let (count, label): (usize, _) = match preset {
        StatsPreset::Day => (96, "%H:%M"),
        StatsPreset::Week => (84, "%m-%d"),
        StatsPreset::Month => (120, "%m-%d"),
        StatsPreset::SixMonths => (90, "%Y-%m"),
        StatsPreset::Year => (120, "%Y-%m"),
    };
    let slot_secs = (end - start).max(count as i64) as f64 / count as f64;

    let mut sums: Vec<SlotSum> = (0..count).map(|_| SlotSum::default()).collect();
    let mut protocols = Vec::new();
    let (mut peak, mut active_sum, mut active_points) = (0u64, 0u128, 0u64);
    for point in raw
        .speed
        .iter()
        .filter(|p| (start..=end).contains(&p.minute))
    {
        let download = point
            .protocols
            .iter()
            .fold(0u64, |sum, p| sum.saturating_add(p.download_speed));
        peak = peak.max(download);
        if !point.protocols.is_empty() {
            active_sum += u128::from(download);
            active_points += 1;
        }
        let index = ((point.minute - start) as f64 / slot_secs) as usize;
        let sum = &mut sums[index.min(count - 1)];
        sum.points += 1;
        for p in &point.protocols {
            protocols.push(p.protocol.clone());
            let totals = sum.protocols.entry(p.protocol.clone()).or_default();
            let added = [
                p.download_speed,
                p.upload_speed,
                p.received_bytes,
                p.samples,
            ];
            for (total, value) in totals.iter_mut().zip(added) {
                *total = total.saturating_add(value);
            }
        }
    }

    let slots = sums
        .into_iter()
        .enumerate()
        .map(|(index, sum)| {
            let timestamp = start + (index as f64 * slot_secs).round() as i64;
            let protocols: Vec<ProtocolSpeedPoint> = sum
                .protocols
                .into_iter()
                .map(
                    |(protocol, [download, upload, received_bytes, samples])| ProtocolSpeedPoint {
                        protocol,
                        download_speed: download.checked_div(sum.points).unwrap_or(0),
                        upload_speed: upload.checked_div(sum.points).unwrap_or(0),
                        received_bytes,
                        samples,
                    },
                )
                .collect();
            let total = |of: fn(&ProtocolSpeedPoint) -> u64| {
                protocols.iter().map(of).fold(0, u64::saturating_add)
            };
            StatsSpeedSlot {
                timestamp,
                label: local_time(timestamp, now).format(label).to_string(),
                download_speed: total(|p| p.download_speed),
                upload_speed: total(|p| p.upload_speed),
                protocols,
            }
        })
        .collect();

    Speeds {
        slots,
        protocols,
        peak,
        average: active_sum
            .checked_div(u128::from(active_points))
            .unwrap_or(0) as u64,
    }
}
