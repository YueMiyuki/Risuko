use risuko_engine::engine::upload::{SinkConfig, UploadSinkRecord};
use risuko_http::Url;
use serde::{Deserialize, Serialize};

const DEFAULT_FTP_PORT: u16 = 21;
const DEFAULT_FTPS_PORT: u16 = 990;
const DEFAULT_SFTP_PORT: u16 = 22;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLogin {
    pub id: String,
    pub label: String,
    pub protocol: String,
    pub account: String,
}

struct FileLink {
    scheme: &'static str,
    host: String,
    port: u16,
    names_login: bool,
}

fn bare_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn same_host(a: &str, b: &str) -> bool {
    let a = bare_host(a);
    !a.is_empty() && a == bare_host(b)
}

fn is_usual_ftp_port(port: u16) -> bool {
    port == DEFAULT_FTP_PORT || port == DEFAULT_FTPS_PORT
}

fn same_ftp_port(saved: u16, link: u16) -> bool {
    saved == link || (is_usual_ftp_port(saved) && is_usual_ftp_port(link))
}

fn parse_file_link(link: &str) -> Option<FileLink> {
    let text = link.trim();
    let lower = text.to_ascii_lowercase();
    let scheme = if lower.starts_with("ftps://") {
        "ftps"
    } else if lower.starts_with("sftp://") {
        "sftp"
    } else if lower.starts_with("ftp://") {
        "ftp"
    } else {
        return None;
    };
    let parsed = Url::parse(text).ok()?;
    let host = parsed.host_str()?.to_string();
    let default_port = match scheme {
        "ftps" => DEFAULT_FTPS_PORT,
        "sftp" => DEFAULT_SFTP_PORT,
        _ => DEFAULT_FTP_PORT,
    };
    let port = parsed.port().unwrap_or(default_port);
    let names_login = !parsed.username().is_empty() || parsed.password().is_some();
    Some(FileLink {
        scheme,
        host,
        port,
        names_login,
    })
}

pub fn saved_login_fits(config: &SinkConfig, link: &str) -> bool {
    let Some(parsed) = parse_file_link(link) else {
        return false;
    };
    if parsed.names_login {
        return false;
    }
    match config {
        SinkConfig::Sftp(sftp) => {
            let saved_port = if sftp.port == 0 {
                DEFAULT_SFTP_PORT
            } else {
                sftp.port
            };
            parsed.scheme == "sftp"
                && !sftp.username.trim().is_empty()
                && same_host(&sftp.host, &parsed.host)
                && saved_port == parsed.port
        }
        SinkConfig::Ftp(ftp) => {
            let saved_port = if ftp.port == 0 {
                DEFAULT_FTP_PORT
            } else {
                ftp.port
            };
            parsed.scheme != "sftp"
                && !ftp.username.trim().is_empty()
                && same_host(&ftp.host, &parsed.host)
                && same_ftp_port(saved_port, parsed.port)
                && (!ftp.secure || parsed.scheme == "ftps")
        }
        SinkConfig::Webdav(_) | SinkConfig::S3(_) => false,
    }
}

fn describe_sink(sink: &UploadSinkRecord) -> Option<SavedLogin> {
    match &sink.config {
        SinkConfig::Sftp(sftp) => {
            if sftp.username.trim().is_empty() {
                return None;
            }
            let port_suffix = if sftp.port != 0 && sftp.port != DEFAULT_SFTP_PORT {
                format!(":{}", sftp.port)
            } else {
                String::new()
            };
            Some(SavedLogin {
                id: sink.id.clone(),
                label: if sink.label.trim().is_empty() {
                    sftp.host.clone()
                } else {
                    sink.label.clone()
                },
                protocol: "sftp".to_string(),
                account: format!("{}@{}{port_suffix}", sftp.username, sftp.host),
            })
        }
        SinkConfig::Ftp(ftp) => {
            if ftp.username.trim().is_empty() {
                return None;
            }
            let port_suffix = if ftp.port != 0 && ftp.port != DEFAULT_FTP_PORT {
                format!(":{}", ftp.port)
            } else {
                String::new()
            };
            Some(SavedLogin {
                id: sink.id.clone(),
                label: if sink.label.trim().is_empty() {
                    ftp.host.clone()
                } else {
                    sink.label.clone()
                },
                protocol: if ftp.secure { "ftps" } else { "ftp" }.to_string(),
                account: format!("{}@{}{port_suffix}", ftp.username, ftp.host),
            })
        }
        SinkConfig::Webdav(_) | SinkConfig::S3(_) => None,
    }
}

pub fn saved_logins(sinks: &[UploadSinkRecord]) -> Vec<SavedLogin> {
    sinks.iter().filter_map(describe_sink).collect()
}

pub fn saved_logins_for(sinks: &[UploadSinkRecord], links: &[String]) -> Vec<SavedLogin> {
    sinks
        .iter()
        .filter(|sink| {
            links
                .iter()
                .any(|link| saved_login_fits(&sink.config, link))
        })
        .filter_map(describe_sink)
        .collect()
}

pub fn same_login_server(saved: &SinkConfig, typed: &SinkConfig) -> bool {
    match (saved, typed) {
        (SinkConfig::Sftp(s), SinkConfig::Sftp(t)) => {
            let sp = if s.port == 0 {
                DEFAULT_SFTP_PORT
            } else {
                s.port
            };
            let tp = if t.port == 0 {
                DEFAULT_SFTP_PORT
            } else {
                t.port
            };
            same_host(&s.host, &t.host)
                && sp == tp
                && (t.username.is_empty() || t.username == s.username)
        }
        (SinkConfig::Ftp(s), SinkConfig::Ftp(t)) => {
            let sp = if s.port == 0 {
                DEFAULT_FTP_PORT
            } else {
                s.port
            };
            let tp = if t.port == 0 {
                DEFAULT_FTP_PORT
            } else {
                t.port
            };
            same_host(&s.host, &t.host)
                && same_ftp_port(sp, tp)
                && (!s.secure || t.secure)
                && (t.username.is_empty() || t.username == s.username)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use risuko_engine::engine::upload::{FtpConfig, SftpConfig};

    #[test]
    fn matches_sftp_and_ftp_saved_logins() {
        let sftp = SinkConfig::Sftp(SftpConfig {
            host: "files.example.com".into(),
            port: 22,
            username: "alice".into(),
            password: String::new(),
            private_key: String::new(),
            base_path: String::new(),
        });
        assert!(saved_login_fits(&sftp, "sftp://files.example.com/a.bin"));
        assert!(!saved_login_fits(
            &sftp,
            "sftp://bob@files.example.com/a.bin"
        ));
        assert!(!saved_login_fits(&sftp, "ftp://files.example.com/a.bin"));

        let ftps = SinkConfig::Ftp(FtpConfig {
            host: "files.example.com".into(),
            port: 21,
            username: "alice".into(),
            password: String::new(),
            base_path: String::new(),
            secure: true,
            insecure: false,
        });
        assert!(saved_login_fits(&ftps, "ftps://files.example.com/a.bin"));
        assert!(!saved_login_fits(&ftps, "ftp://files.example.com/a.bin"));
    }
}
