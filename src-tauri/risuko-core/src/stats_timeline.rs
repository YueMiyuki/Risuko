use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Days, LocalResult, NaiveDate, TimeZone, Timelike};
use risuko_engine::engine::stats::{
    DownloadStatsQuery, DownloadStatsView, ProtocolSpeedPoint, ProtocolTotal,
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

    pub fn as_tag(self) -> &'static str {
        match self {
            Self::Day => "1d",
            Self::Week => "7d",
            Self::Month => "30d",
            Self::SixMonths => "6mo",
            Self::Year => "1yr",
        }
    }

    pub fn i18n_key(self) -> &'static str {
        match self {
            Self::Day => "stats.preset-1d",
            Self::Week => "stats.preset-7d",
            Self::Month => "stats.preset-30d",
            Self::SixMonths => "stats.preset-6mo",
            Self::Year => "stats.preset-1yr",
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
    let serial = year * 12 + (month as i32 - 1) + delta;
    let y = serial.div_euclid(12);
    let m = (serial.rem_euclid(12) + 1) as u32;
    (y, m)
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

pub fn select_axis_labels(
    centers: &[f32],
    widths: &[f32],
    labels: &[&str],
    plot_width: f32,
    min_gap: f32,
) -> Vec<(usize, f32)> {
    let n = centers.len().min(widths.len()).min(labels.len());
    if n == 0 || plot_width <= 0.0 {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    let mut run_start = 0usize;
    while run_start < n {
        let lbl = labels[run_start];
        let mut run_end = run_start;
        while run_end + 1 < n && labels[run_end + 1] == lbl {
            run_end += 1;
        }
        let rep = if run_end + 1 == n {
            run_end
        } else {
            (run_start + run_end) / 2
        };
        candidates.push(rep);
        run_start = run_end + 1;
    }

    let m = candidates.len();
    let max_w = candidates
        .iter()
        .map(|&idx| widths[idx])
        .fold(0.0_f32, f32::max)
        .max(1.0);
    let gap = min_gap.max(4.0);
    let max_labels = (((plot_width + gap) / (max_w + gap)).floor() as usize).max(1);
    let stride = m.div_ceil(max_labels).max(1);

    let mut picked = Vec::new();
    let mut allowed_right = f32::INFINITY;
    for k in (0..m).rev() {
        if (m - 1 - k) % stride != 0 {
            continue;
        }
        let idx = candidates[k];
        let w = widths[idx];
        let left = (centers[idx] - w * 0.5).clamp(0.0, (plot_width - w).max(0.0));
        if left + w <= allowed_right {
            picked.push((idx, left));
            allowed_right = left - gap;
        }
    }
    picked.reverse();
    picked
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

    #[test]
    fn select_axis_labels_keeps_all_when_roomy_and_omits_without_overlap_when_crowded() {
        let week_labels = [
            "11-29", "11-30", "12-01", "12-02", "12-03", "12-04", "12-05",
        ];
        let slot_w = 328.0 / 7.0;
        let centers: Vec<f32> = (0..7).map(|i| (i as f32 + 0.5) * slot_w).collect();
        let widths = [32.0; 7];
        let picked = select_axis_labels(&centers, &widths, &week_labels, 328.0, 8.0);
        assert_eq!(picked.len(), 7);

        let month_labels: Vec<String> = (1..=30).map(|d| format!("11-{d:02}")).collect();
        let month_refs: Vec<&str> = month_labels.iter().map(String::as_str).collect();
        let m_slot = 328.0 / 30.0;
        let m_centers: Vec<f32> = (0..30).map(|i| (i as f32 + 0.5) * m_slot).collect();
        let m_widths = [32.0; 30];
        let m_picked = select_axis_labels(&m_centers, &m_widths, &month_refs, 328.0, 8.0);
        assert!(m_picked.len() < 30 && m_picked.len() >= 5);
        assert_eq!(m_picked.last().unwrap().0, 29);
        for pair in m_picked.windows(2) {
            let left_end = pair[0].1 + m_widths[pair[0].0];
            assert!(left_end + 8.0 <= pair[1].1 + 0.01);
        }

        let dup_labels = ["12-03", "12-03", "12-04", "12-04", "12-05", "12-05"];
        let d_slot = 300.0 / 6.0;
        let d_centers: Vec<f32> = (0..6).map(|i| (i as f32 + 0.5) * d_slot).collect();
        let d_widths = [32.0; 6];
        let d_picked = select_axis_labels(&d_centers, &d_widths, &dup_labels, 300.0, 8.0);
        let d_texts: Vec<&str> = d_picked.iter().map(|&(i, _)| dup_labels[i]).collect();
        assert_eq!(d_texts, vec!["12-03", "12-04", "12-05"]);
    }
}
