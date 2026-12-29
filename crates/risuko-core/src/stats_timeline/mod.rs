mod preset;
mod received;

use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Days, LocalResult, NaiveDate, TimeZone, Timelike};
use risuko_engine::engine::stats::{DownloadStatsQuery, ProtocolSpeedPoint, ProtocolTotal};
use serde::{Deserialize, Serialize};

use crate::utils::format::shift_month;

pub use preset::{build_stats_timeline_at, StatsSpeedSlot, StatsTimelineView};
pub use received::{received_breakdown, ReceivedBreakdown};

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
            let (y, m) = shift_month(now.year(), now.month(), -5);
            let first = NaiveDate::from_ymd_opt(y, m, 1).unwrap_or_else(|| now.date_naive());
            tz_midnight_secs(&tz, first)
        }
        StatsPreset::Year => {
            let (y, m) = shift_month(now.year(), now.month(), -11);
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
            let (sy, sm) = shift_month(now.year(), now.month(), -6);
            let (ey, em) = shift_month(now.year(), now.month(), 1);
            (format_year_month(sy, sm), format_year_month(ey, em))
        }
        StatsPreset::Year => {
            let (sy, sm) = shift_month(now.year(), now.month(), -12);
            let (ey, em) = shift_month(now.year(), now.month(), 1);
            (format_year_month(sy, sm), format_year_month(ey, em))
        }
        StatsPreset::Day | StatsPreset::Week | StatsPreset::Month => {
            let (sy, sm) = shift_month(now.year(), now.month(), -2);
            let (ey, em) = shift_month(now.year(), now.month(), 1);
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

fn add_received(map: &mut BTreeMap<String, u64>, protocols: &[ProtocolSpeedPoint]) {
    for p in protocols.iter().filter(|p| p.received_bytes > 0) {
        *map.entry(p.protocol.clone()).or_default() += p.received_bytes;
    }
}

// One entry per period, with what arrived in it
type PeriodSlot = (String, String, BTreeMap<String, u64>);

// The periods as buckets, their protocols added into the totals
fn to_buckets(
    slots: Vec<PeriodSlot>,
    totals: &mut BTreeMap<String, u64>,
) -> Vec<StatsPeriodBucket> {
    slots
        .into_iter()
        .map(|(key, label, map)| {
            for (protocol, bytes) in &map {
                *totals.entry(protocol.clone()).or_default() += bytes;
            }
            let protocols = sort_protocol_totals(map);
            StatsPeriodBucket {
                key,
                label,
                total: protocols.iter().map(|p| p.received_bytes).sum(),
                protocols,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
