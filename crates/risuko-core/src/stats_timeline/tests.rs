use chrono::FixedOffset;
use risuko_engine::engine::stats::{
    DownloadStatsView, MonthlyProtocolTotal, ProtocolSpeedPoint, ProtocolTotal, SpeedPoint,
};

use super::preset::build_stats_timeline_at;
use super::received::{received_breakdown_at, DAY_SECS, UNTRIMMED_MONTHS};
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

fn received_view(samples: &[(i64, &str, u64)], months: &[(&str, &str, u64)]) -> DownloadStatsView {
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
