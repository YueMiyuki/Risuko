use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SinkConfig {
    Webdav(WebdavConfig),
    S3(S3Config),
    Sftp(SftpConfig),
    Ftp(FtpConfig),
}

impl SinkConfig {
    // The names are the keys the vault and the store keep these under
    pub fn secrets_mut(&mut self) -> Vec<(&'static str, &mut String)> {
        match self {
            Self::Webdav(c) => vec![("password", &mut c.password)],
            Self::S3(c) => vec![("secretAccessKey", &mut c.secret_access_key)],
            Self::Sftp(c) => vec![
                ("password", &mut c.password),
                ("privateKey", &mut c.private_key),
            ],
            Self::Ftp(c) => vec![("password", &mut c.password)],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WebdavConfig {
    pub endpoint: String,
    #[serde(default)]
    pub base_path: String,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing)]
    pub password: String,
    #[serde(default)]
    pub insecure: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct S3Config {
    pub endpoint: String,
    #[serde(default)]
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    #[serde(default, skip_serializing)]
    pub secret_access_key: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub force_path_style: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SftpConfig {
    pub host: String,
    #[serde(default = "default_sftp_port")]
    pub port: u16,
    pub username: String,
    #[serde(default, skip_serializing)]
    pub password: String,
    #[serde(default, skip_serializing)]
    pub private_key: String,
    #[serde(default)]
    pub base_path: String,
}

fn default_sftp_port() -> u16 {
    22
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FtpConfig {
    pub host: String,
    #[serde(default = "default_ftp_port")]
    pub port: u16,
    #[serde(default)]
    pub username: String,
    #[serde(default, skip_serializing)]
    pub password: String,
    #[serde(default)]
    pub base_path: String,
    #[serde(default)]
    pub secure: bool,
    #[serde(default)]
    pub insecure: bool,
}

fn default_ftp_port() -> u16 {
    21
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PostUploadAction {
    #[default]
    Keep,
    Trash,
    Move,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadSinkRecord {
    pub id: String,
    pub label: String,
    pub config: SinkConfig,
    #[serde(default)]
    pub post_action: PostUploadAction,
    #[serde(default)]
    pub move_target: Option<PathBuf>,
    pub created_at: u64,
    #[serde(default)]
    pub last_used_at: Option<u64>,
}

pub(super) fn validate_remote_relative(raw: &str) -> Result<String, String> {
    if raw.chars().any(|c| c.is_control() || c == '\\') {
        return Err(format!("Unsafe characters in remote path: '{raw}'"));
    }
    let parts: Vec<&str> = raw.split('/').filter(|part| !part.is_empty()).collect();
    if parts.iter().any(|&part| part == "." || part == "..") {
        return Err(format!(
            "Path traversal not allowed in remote path: '{raw}'"
        ));
    }
    if parts.is_empty() {
        return Err("Remote upload path is empty".to_string());
    }
    Ok(parts.join("/"))
}

pub(super) fn validate_remote_base_path(raw: &str) -> Result<(), String> {
    if raw.chars().any(|c| c.is_control() || c == '\\') {
        return Err(format!("Unsafe characters in remote base path: '{raw}'"));
    }
    if raw.split('/').any(|part| part == "..") {
        return Err(format!(
            "Path traversal not allowed in remote base path: '{raw}'"
        ));
    }
    Ok(())
}

pub(super) fn join_remote(base: &str, relative: &str) -> String {
    if base.is_empty() {
        relative.to_string()
    } else {
        format!("{}/{relative}", base.trim_end_matches('/'))
    }
}

// The folders above a file, outermost first
pub(super) fn parent_folders(path: &str) -> impl Iterator<Item = &str> {
    path.match_indices('/')
        .map(|(end, _)| &path[..end])
        .filter(|folder| !folder.is_empty() && !folder.ends_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_names_keep_spaces_and_refuse_traversal_and_controls() {
        assert_eq!(
            validate_remote_relative("/dir// sub/file.bin ").unwrap(),
            "dir/ sub/file.bin "
        );
        for bad in [
            "", "/", "///", "../evil", "a/../b", "./a", "a/./b", "a\\b", "a\nb", "a\r", "a\0b",
        ] {
            assert!(validate_remote_relative(bad).is_err(), "{bad:?}");
        }
        for ok in ["", "/", "/uploads/2026", "uploads/ sub "] {
            assert!(validate_remote_base_path(ok).is_ok(), "{ok:?}");
        }
        for bad in ["..", "../uploads", "/a/../b", "a\\b", "a\nb", "a\0b"] {
            assert!(validate_remote_base_path(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_base_folder_is_joined_and_its_parents_listed() {
        assert_eq!(join_remote("", "a/f"), "a/f");
        assert_eq!(join_remote("/", "a/f"), "/a/f");
        assert_eq!(join_remote("/data/", "f"), "/data/f");
        assert_eq!(join_remote("data", "f"), "data/f");
        let folders: Vec<_> = parent_folders("/data//a/f").collect();
        assert_eq!(folders, ["/data", "/data//a"]);
        assert_eq!(parent_folders("f").count(), 0);
    }
}
