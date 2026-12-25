use std::sync::Arc;

use super::bt::{self, PeerSnapshot};
use super::selection::{matching, parse_select_file};
use super::stats::announce_list;
use super::TorrentEngine;

impl TorrentEngine {
    pub fn set_torrent_limits(&self, torrent_id: usize, download: u64, upload: u64) {
        if let Ok(torrent) = self.handle(torrent_id) {
            torrent.set_download_limit(download);
            torrent.set_upload_limit(upload);
        }
    }

    pub async fn set_select_file(
        &self,
        torrent_id: usize,
        raw: Option<&str>,
    ) -> Result<(), String> {
        let handle = self.handle(torrent_id)?;
        let only_files = match raw.and_then(parse_select_file) {
            None => None,
            Some(display) => handle
                .with_metadata(|meta| matching(&display, &meta.info.selectable_file_indices()))
                .map_err(str::to_string)?,
        };
        handle.set_only_files(only_files).await
    }

    pub async fn pause(&self, torrent_id: usize) -> Result<(), String> {
        let handle = self.handle(torrent_id)?;
        self.session
            .pause(&handle)
            .await
            .map_err(|e| format!("Failed to pause: {e}"))
    }

    pub async fn pause_if_halted(&self, torrent_id: usize) -> Result<(), String> {
        let handle = self.handle(torrent_id)?;
        self.session
            .pause_if_halted(&handle)
            .await
            .map_err(|e| format!("Failed to pause: {e}"))
    }

    pub async fn unpause(&self, torrent_id: usize) -> Result<(), String> {
        let handle = self.handle(torrent_id)?;
        self.session
            .unpause(&handle)
            .await
            .map_err(|e| format!("Failed to unpause: {e}"))
    }

    pub async fn add_trackers(
        &self,
        torrent_id: usize,
        urls: Vec<String>,
    ) -> Result<usize, String> {
        let info_hash = self.handle(torrent_id)?.info_hash();
        self.session
            .add_trackers(info_hash, urls)
            .await
            .map_err(|e| format!("Failed to add trackers: {e}"))
    }

    pub fn private_tracker_tiers(&self, torrent_id: usize) -> Option<Vec<Vec<String>>> {
        self.handle(torrent_id)
            .ok()?
            .with_metadata(|meta| meta.info.private.then(|| announce_list(meta)))
            .ok()
            .flatten()
    }

    pub async fn complete_file_stamps(
        &self,
        torrent_id: usize,
    ) -> Option<Vec<bt::create::FileStamp>> {
        self.handle(torrent_id).ok()?.complete_file_stamps().await
    }

    pub async fn pieces(&self, torrent_id: usize) -> Option<Vec<u8>> {
        self.handle(torrent_id).ok()?.pieces().await
    }

    pub fn peers(&self, torrent_id: usize) -> Option<Arc<[PeerSnapshot]>> {
        Some(self.handle(torrent_id).ok()?.stats().peers)
    }

    pub async fn remove(&self, torrent_id: usize, with_files: bool) -> Result<(), String> {
        self.file_details_cache.lock().remove(&torrent_id);
        self.session
            .delete(bt::TorrentIdOrHash::Id(torrent_id), with_files)
            .await
            .map_err(|e| format!("Failed to remove torrent: {e}"))
    }
}
