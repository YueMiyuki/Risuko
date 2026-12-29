use std::path::Path;
use std::time::Duration;

use risuko_engine::engine;
use risuko_engine::engine::manager::{media_downloads_supported, uri_kind, TaskManager, UriKind};
use risuko_engine::engine::media::MediaInfo;
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::torrent::{self, decode_thunder_uri, is_magnet_uri};
use risuko_engine::engine::upload::UploadSinkRecord;
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest as _, Sha256};

use super::{manager, RisukoCore};
use crate::policies::lock;
use crate::tasks::reason_of;
use crate::utils::saved_login::saved_login_fits;

const MAX_TORRENT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_NZB_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_METALINK_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MEDIA_INFO_TIMEOUT: Duration = Duration::from_secs(30);
const MAGNET_TIMEOUT_SECS: u64 = 60;
const NOT_PLAIN: &str = "Mirrors must be plain HTTP or HTTPS links to a file";

pub type TaskOptions = Map<String, Value>;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddedFile {
    pub path: String,
    pub gid: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TorrentFile {
    pub index: usize,
    pub path: String,
    pub length: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TorrentContent {
    pub name: String,
    pub files: Vec<TorrentFile>,
}

impl From<torrent::TorrentContent> for TorrentContent {
    fn from(content: torrent::TorrentContent) -> Self {
        let files = content.files.into_iter().map(|file| TorrentFile {
            index: file.index + 1,
            path: file.path,
            length: file.length,
        });
        Self {
            files: files.collect(),
            name: content.name,
        }
    }
}

pub async fn read_torrent_file(path: &Path) -> Result<TorrentContent, String> {
    let data = read_file(path, MAX_TORRENT_FILE_BYTES).await?;
    let content = tokio::task::spawn_blocking(move || torrent::read_torrent(&data)).await;
    content
        .map_err(|e| e.to_string())?
        .map(TorrentContent::from)
}

fn clean_links(links: Vec<String>) -> Result<Vec<String>, String> {
    let links = links.iter().map(|link| {
        let link = link.trim();
        decode_thunder_uri(link).unwrap_or_else(|| link.to_string())
    });
    let links: Vec<String> = links.filter(|link| !link.is_empty()).collect();
    if links.is_empty() {
        return Err("No valid links".to_string());
    }
    Ok(links)
}

fn name_in_nzb_link(link: &str) -> Option<String> {
    let url = risuko_http::Url::parse(link).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let last = url.path().rsplit('/').next()?;
    if !last.to_ascii_lowercase().ends_with(".nzb") {
        return None;
    }
    let name = percent_encoding::percent_decode_str(last).decode_utf8_lossy();
    Some(name.trim().to_string())
}

// Two links without a name must not write one file, and an edited link goes on with what it has
fn keep_name(link: &str, options: &mut TaskOptions) {
    let given = options.get("out").and_then(Value::as_str);
    let is_named = given.is_some_and(|name| !name.trim().is_empty());
    if is_named || !matches!(uri_kind(link, options), UriKind::Http | UriKind::Ftp) {
        return;
    }
    let mut name = engine::http::infer_filename_from_uri(link);
    if !name.contains('.')
        || name.starts_with('.')
        || name.ends_with('.')
        || name.contains(['/', '\\'])
    {
        let hash = Sha256::digest(link.as_bytes());
        let hash = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]);
        name = format!("download-{hash:08x}");
    }
    options.insert("out".into(), name.into());
}

async fn add_link(
    mgr: &TaskManager,
    link: &str,
    mut options: TaskOptions,
) -> Result<String, String> {
    let Some(name) = name_in_nzb_link(link) else {
        keep_name(link, &mut options);
        return mgr.add_link(link, options).await;
    };
    options.entry("usenet-source-name").or_insert(name.into());
    let request = mgr.effective_options(&options).await;
    let nzb = engine::http::fetch_for_nzb(link, &request).await?;
    mgr.add_nzb_task(nzb, options).await
}

async fn read_file(path: &Path, limit: u64) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("The file cannot be read: {e}");
    let meta = tokio::fs::metadata(path).await.map_err(failed)?;
    if !meta.is_file() || meta.len() == 0 {
        return Err("The file is empty".to_string());
    }
    if meta.len() > limit {
        return Err("The file is too big".to_string());
    }
    tokio::fs::read(path).await.map_err(failed)
}

async fn add_file(
    mgr: &TaskManager,
    path: &str,
    mut options: TaskOptions,
) -> Result<String, String> {
    let path = Path::new(path);
    let kind = path.extension().unwrap_or_default().to_ascii_lowercase();
    match kind.to_str() {
        Some("torrent") => {
            let torrent = read_file(path, MAX_TORRENT_FILE_BYTES).await?;
            mgr.add_torrent_task(torrent, options).await
        }
        Some("nzb") => {
            let nzb = read_file(path, MAX_NZB_FILE_BYTES).await?;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            options.insert("usenet-source-name".into(), name.into());
            mgr.add_nzb_task(nzb, options).await
        }
        Some("meta4" | "metalink") => {
            let metalink = read_file(path, MAX_METALINK_FILE_BYTES).await?;
            options.remove("out");
            mgr.add_metalink_task(metalink, options).await
        }
        _ => Err("This kind of file cannot be added".to_string()),
    }
}

impl RisukoCore {
    async fn saved_login(&self, options: &TaskOptions) -> Option<UploadSinkRecord> {
        let id = options.get("saved-login")?.as_str()?.trim();
        let mut sinks = self.upload_sinks.list_sinks().await.into_iter();
        sinks.find(|sink| sink.id == id)
    }

    pub async fn add_links(
        &self,
        links: Vec<String>,
        names: &[String],
        options: TaskOptions,
    ) -> Result<Vec<String>, String> {
        let mgr = manager().await?;
        let links = clean_links(links)?;
        let login = self.saved_login(&options).await;
        let mut gids = Vec::with_capacity(links.len());
        let mut first_error = None;
        for (index, link) in links.iter().enumerate() {
            let mut options = options.clone();
            let fits = |login: &UploadSinkRecord| saved_login_fits(&login.config, link);
            if !login.as_ref().is_some_and(fits) {
                options.remove("saved-login");
            }
            let name = names.get(index).map(|name| name.trim());
            if let Some(name) = name.filter(|name| !name.is_empty()) {
                options.insert("out".into(), name.into());
            }
            match add_link(&mgr, link, options).await {
                Ok(gid) => gids.push(gid),
                Err(e) => first_error = first_error.or(Some(reason_of(&e))),
            }
        }
        self.policies.refresh();
        let _ = mgr.save_session().await;
        match first_error {
            Some(e) if gids.is_empty() => Err(e),
            _ => Ok(gids),
        }
    }

    pub async fn add_mirrors(
        &self,
        links: Vec<String>,
        mut options: TaskOptions,
    ) -> Result<String, String> {
        let mgr = manager().await?;
        let links = clean_links(links)?;
        let is_plain = |link: &String| {
            uri_kind(link, &options) == UriKind::Http && name_in_nzb_link(link).is_none()
        };
        if let Some(link) = links.iter().find(|link| !is_plain(link)) {
            return Err(format!("{NOT_PLAIN}: {link}"));
        }
        keep_name(&links[0], &mut options);
        let added = mgr.add_http_task(links, options).await;
        let gid = added.map_err(|e| reason_of(&e))?;
        self.policies.refresh();
        let _ = mgr.save_session().await;
        Ok(gid)
    }

    pub async fn add_files(
        &self,
        paths: Vec<String>,
        mut options: TaskOptions,
    ) -> Result<Vec<AddedFile>, String> {
        let mgr = manager().await?;
        if paths.len() > 1 {
            options.remove("out");
        }
        let mut added = Vec::with_capacity(paths.len());
        for path in paths {
            let (gid, error) = match add_file(&mgr, &path, options.clone()).await {
                Ok(gid) => (Some(gid), None),
                Err(e) => (None, Some(reason_of(&e))),
            };
            added.push(AddedFile { path, gid, error });
        }
        self.policies.refresh();
        let _ = mgr.save_session().await;
        Ok(added)
    }

    pub async fn media_info(&self, url: &str, options: TaskOptions) -> Result<MediaInfo, String> {
        if !media_downloads_supported() {
            return Err("Media downloads are not supported on this platform".to_string());
        }
        let is_forced = options.get("force-ytdlp").and_then(json_bool) == Some(true);
        if !is_forced && !engine::media::is_media_uri(url) {
            return Err("Not a supported media URL".to_string());
        }
        let options = match manager().await {
            Ok(mgr) => mgr.effective_options(&options).await,
            Err(_) => {
                let config = lock(&self.config);
                EngineOptions::from_config(config.get_system_config(), config.get_user_config())
                    .merge_task_options(&options)
            }
        };
        let lookup = engine::media::get_media_info(url, &options);
        let info = tokio::time::timeout(MEDIA_INFO_TIMEOUT, lookup).await;
        info.map_err(|_| "Timed out fetching media info".to_string())?
    }

    pub async fn resolve_magnet(
        &self,
        link: &str,
        options: TaskOptions,
    ) -> Result<TorrentContent, String> {
        let link = link.trim();
        if !is_magnet_uri(link) {
            return Err("Not a valid magnet URI".to_string());
        }
        let mgr = manager().await?;
        let lookup = mgr.resolve_magnet_metadata(link, options, MAGNET_TIMEOUT_SECS);
        let content = tokio::time::timeout(Duration::from_secs(MAGNET_TIMEOUT_SECS), lookup).await;
        let content = content.map_err(|_| "Timed out resolving magnet metadata".to_string())??;
        Ok(content.into())
    }
}

#[cfg(test)]
mod tests;
