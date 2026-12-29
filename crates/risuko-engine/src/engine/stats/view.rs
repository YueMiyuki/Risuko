use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::store::{is_valid_month, DownloadStatsStore};

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsQuery {
    pub start: i64,
    pub end: i64,
    pub start_month: String,
    pub end_month: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsView {
    pub monthly: Vec<MonthlyProtocolTotal>,
    pub speed: Vec<SpeedPoint>,
    pub protocol_totals: Vec<ProtocolTotal>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthlyProtocolTotal {
    pub month: String,
    pub total: u64,
    pub protocols: Vec<ProtocolTotal>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolTotal {
    pub protocol: String,
    pub received_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedPoint {
    pub minute: i64,
    pub protocols: Vec<ProtocolSpeedPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolSpeedPoint {
    pub protocol: String,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub received_bytes: u64,
    pub samples: u64,
}

pub(super) fn build_view(
    store: &DownloadStatsStore,
    query: &DownloadStatsQuery,
) -> Result<DownloadStatsView, String> {
    let month = |month: &str, field: &str| {
        let month = month.trim().to_string();
        is_valid_month(&month)
            .then_some(month)
            .ok_or_else(|| format!("Invalid {field}: expected YYYY-MM"))
    };
    let mut months = [
        month(&query.start_month, "startMonth")?,
        month(&query.end_month, "endMonth")?,
    ];
    months.sort();
    let [first_month, last_month] = months;

    let mut totals: BTreeMap<String, u64> = BTreeMap::new();
    let monthly = store
        .monthly
        .range(first_month..=last_month)
        .map(|(month, protocols)| {
            for (protocol, bytes) in protocols {
                let total = totals.entry(protocol.clone()).or_default();
                *total = total.saturating_add(*bytes);
            }
            let protocols = largest_first(protocols.clone());
            MonthlyProtocolTotal {
                month: month.clone(),
                total: protocols
                    .iter()
                    .fold(0, |sum, p| sum.saturating_add(p.received_bytes)),
                protocols,
            }
        })
        .collect();

    let speed = store
        .speed
        .range(query.start.min(query.end)..=query.start.max(query.end))
        .map(|(minute, bucket)| SpeedPoint {
            minute: *minute,
            protocols: bucket
                .protocols
                .iter()
                .map(|(protocol, sum)| {
                    let protocol = protocol.to_string();
                    totals.entry(protocol.clone()).or_default();
                    ProtocolSpeedPoint {
                        protocol,
                        download_speed: sum.download_sum.checked_div(sum.samples).unwrap_or(0),
                        upload_speed: sum.upload_sum.checked_div(sum.samples).unwrap_or(0),
                        received_bytes: sum.received_bytes,
                        samples: sum.samples,
                    }
                })
                .collect(),
        })
        .collect();

    Ok(DownloadStatsView {
        monthly,
        speed,
        protocol_totals: largest_first(totals),
    })
}

fn largest_first(totals: BTreeMap<String, u64>) -> Vec<ProtocolTotal> {
    let mut list: Vec<ProtocolTotal> = totals
        .into_iter()
        .map(|(protocol, received_bytes)| ProtocolTotal {
            protocol,
            received_bytes,
        })
        .collect();
    list.sort_by_key(|total| std::cmp::Reverse(total.received_bytes));
    list
}
