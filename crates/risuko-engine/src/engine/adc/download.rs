use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use super::hub::Identity;
use super::link::{is_adc_uri, parse_adc_hub_uri, parse_dchub_file_uri, HubDialect};
use super::swarm::{self, Fetch, Tuning};
use crate::engine::job::Job;
use crate::engine::segmented::{self, part_path_for};

const NEEDS_FILE: &str = "the link names a hub but no file; it needs TTH, xl (size) and dn (name)";
const NMDC: &str = "this hub address uses the older NMDC protocol (dchub://, nmdc://), which is not supported; use the hub's adc:// or adcs:// address";

fn out_path(dir: &str, name: &str, tth: &str) -> PathBuf {
    let name = if name.is_empty() { tth } else { name };
    Path::new(dir).join(crate::engine::util::safe_filename(name, "adc-download"))
}

fn map_id(tth: &str) -> String {
    format!("urn:tree:tiger:{tth}")
}

pub(crate) fn content_for_uri(uri: &str) -> Option<(u64, String)> {
    let file = parse_dchub_file_uri(uri)?;
    Some((file.file_size, map_id(&file.tth?)))
}

pub(crate) fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let file = parse_dchub_file_uri(uri)?;
    let tth = file.tth?;
    Some(part_path_for(&out_path(dir, &file.file_name, &tth)))
}

pub(crate) async fn run_adc_download(job: &Job) -> Result<PathBuf, String> {
    let uri = job.uri();
    if !is_adc_uri(uri) {
        return Err(format!("not an ADC/DC URI: {uri}"));
    }
    let hub = parse_adc_hub_uri(uri)?;
    let file = parse_dchub_file_uri(uri).ok_or(NEEDS_FILE)?;
    let tth = file.tth.ok_or("ADC/DC URI missing TTH parameter")?;
    if file.file_size == 0 {
        return Err("ADC/DC URI missing xl/size parameter".to_string());
    }
    job.progress.total.store(file.file_size, Ordering::Relaxed);
    if hub.dialect == HubDialect::Nmdc {
        return Err(NMDC.to_string());
    }
    if job.cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let proxy = job.options.p2p_proxy_connector()?;
    // The partial file keeps the link's name, so a chosen name does not lose the resume data
    let named_path = out_path(&job.dir, &file.file_name, &tth);
    let chosen = segmented::chosen_name(job).map(|name| out_path(&job.dir, name, &tth));
    let fetch = Fetch {
        hub,
        size: file.file_size,
        out_path: chosen.as_deref().unwrap_or(&named_path),
        named_path: &named_path,
        map_id: map_id(&tth),
        tth,
        auto_rename: job.options.get_bool("auto-file-renaming").unwrap_or(true),
        identity: Identity::new(rand::random()),
        tuning: Tuning::default(),
    };
    segmented::with_speed(
        swarm::download(job, fetch, proxy),
        &job.progress.completed,
        &job.progress.speed,
    )
    .await
}
