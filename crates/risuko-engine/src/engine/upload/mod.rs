mod config;
mod ftp;
pub mod manager;
mod post_action;
mod queue;
mod rules;
mod s3;
mod sftp;
mod sink;
mod webdav;

pub use config::{
    FtpConfig, PostUploadAction, S3Config, SftpConfig, SinkConfig, UploadSinkRecord, WebdavConfig,
};
pub use manager::UploadSinkManager;
pub use queue::{JobStatus, UploadJob};
pub use rules::{RuleMatch, UploadRule};

#[derive(Debug, Clone)]
pub struct UploadFileSnapshot {
    pub local_path: std::path::PathBuf,
    pub remote_relative: String,
}

const CATEGORIES: &[(&str, &[&str])] = &[
    (
        "music",
        &["aac", "ape", "flac", "m4a", "mp3", "ogg", "wav", "wma"],
    ),
    (
        "video",
        &[
            "avi", "flv", "m3u8", "m4v", "mkv", "mov", "mp4", "mpg", "rmvb", "ts", "vob", "wmv",
        ],
    ),
    (
        "image",
        &[
            "ai", "bmp", "eps", "fig", "gif", "heic", "icn", "ico", "jpeg", "jpg", "png", "psd",
            "raw", "sketch", "svg", "tif", "webp", "xd",
        ],
    ),
    (
        "document",
        &[
            "azw3", "csv", "doc", "docx", "epub", "key", "mobi", "numbers", "pages", "pdf", "ppt",
            "pptx", "txt", "xls", "xlsx",
        ],
    ),
    (
        "compressed",
        &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst", "iso"],
    ),
    (
        "program",
        &["exe", "msi", "dmg", "pkg", "deb", "rpm", "appimage", "apk"],
    ),
];

pub fn resolve_category(name: &str) -> Option<String> {
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let extension = extension.to_ascii_lowercase();
    CATEGORIES
        .iter()
        .find(|(_, extensions)| extensions.contains(&extension.as_str()))
        .map(|(category, _)| category.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_category_follows_the_extension() {
        assert_eq!(resolve_category("clip.FLV").as_deref(), Some("video"));
        assert_eq!(resolve_category("song.flac").as_deref(), Some("music"));
        for name in ["not-real.flav", ".mp3", "mp3", "trailing."] {
            assert_eq!(resolve_category(name), None, "{name}");
        }
    }
}
