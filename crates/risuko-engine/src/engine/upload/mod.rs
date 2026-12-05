#[cfg(feature = "upload-sinks")]
pub mod ftp;
#[cfg(feature = "upload-sinks")]
pub mod manager;
pub mod rules;
#[cfg(feature = "upload-sinks")]
pub mod s3;
#[cfg(feature = "upload-sinks")]
pub mod sftp;
pub mod sink;
#[cfg(feature = "upload-sinks")]
pub mod webdav;

#[cfg(feature = "upload-sinks")]
pub use manager::{JobStatus, UploadJob, UploadSinkManager};
pub use rules::{RuleInput, RuleMatch, UploadRule};
pub use sink::{
    FtpConfig, PostUploadAction, S3Config, SftpConfig, SinkConfig, UploadControl, UploadFile,
    UploadProgress, UploadSink, UploadSinkRecord, WebdavConfig,
};

#[derive(Debug, Clone)]
pub struct UploadFileSnapshot {
    pub local_path: std::path::PathBuf,
    pub remote_relative: String,
    pub category: Option<String>,
}

pub fn resolve_category(name: &str) -> Option<String> {
    if name.is_empty() {
        return None;
    }
    let dot = name.rfind('.')?;
    if dot == 0 || dot >= name.len() - 1 {
        return None;
    }
    let ext = name[dot..].to_ascii_lowercase();
    static MUSIC: &[&str] = &[
        ".aac", ".ape", ".flac", ".m4a", ".mp3", ".ogg", ".wav", ".wma",
    ];
    static VIDEO: &[&str] = &[
        ".avi", ".flv", ".m3u8", ".m4v", ".mkv", ".mov", ".mp4", ".mpg", ".rmvb", ".ts", ".vob",
        ".wmv",
    ];
    static IMAGE: &[&str] = &[
        ".ai", ".bmp", ".eps", ".fig", ".gif", ".heic", ".icn", ".ico", ".jpeg", ".jpg", ".png",
        ".psd", ".raw", ".sketch", ".svg", ".tif", ".webp", ".xd",
    ];
    static DOCUMENT: &[&str] = &[
        ".azw3", ".csv", ".doc", ".docx", ".epub", ".key", ".mobi", ".numbers", ".pages", ".pdf",
        ".ppt", ".pptx", ".txt", ".xls", ".xlsx",
    ];
    static COMPRESSED: &[&str] = &[
        ".zip", ".rar", ".7z", ".tar", ".gz", ".bz2", ".xz", ".zst", ".iso",
    ];
    static PROGRAM: &[&str] = &[
        ".exe",
        ".msi",
        ".dmg",
        ".pkg",
        ".deb",
        ".rpm",
        ".appimage",
        ".apk",
    ];
    for &(cat, table) in &[
        ("music", MUSIC),
        ("video", VIDEO),
        ("image", IMAGE),
        ("document", DOCUMENT),
        ("compressed", COMPRESSED),
        ("program", PROGRAM),
    ] {
        if table.contains(&ext.as_str()) {
            return Some(cat.to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_category_maps_flv_to_video_and_ignores_typo() {
        assert_eq!(resolve_category("clip.flv").as_deref(), Some("video"));
        assert_eq!(resolve_category("song.flac").as_deref(), Some("music"));
        assert_eq!(resolve_category("not-real.flav"), None);
    }
}
