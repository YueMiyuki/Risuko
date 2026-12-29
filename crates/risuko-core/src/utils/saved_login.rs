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

#[derive(Clone, Copy, PartialEq, Eq)]
enum Protocol {
    Sftp,
    Ftp,
    Ftps,
}

impl Protocol {
    fn name(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
        }
    }
}

// The server and user a destination or a link names
struct Login<'a> {
    protocol: Protocol,
    host: &'a str,
    port: u16,
    username: &'a str,
}

// Only FTP and SFTP destinations hold a login a download can use
fn login_of(config: &SinkConfig) -> Option<Login<'_>> {
    let (protocol, host, port, default_port, username) = match config {
        SinkConfig::Sftp(c) => (
            Protocol::Sftp,
            &c.host,
            c.port,
            DEFAULT_SFTP_PORT,
            &c.username,
        ),
        SinkConfig::Ftp(c) => {
            let protocol = if c.secure {
                Protocol::Ftps
            } else {
                Protocol::Ftp
            };
            (protocol, &c.host, c.port, DEFAULT_FTP_PORT, &c.username)
        }
        SinkConfig::Webdav(_) | SinkConfig::S3(_) => return None,
    };
    Some(Login {
        protocol,
        host,
        port: if port == 0 { default_port } else { port },
        username,
    })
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

// Whether the saved login is meant for the server another one names, never a safer one for a weaker
fn reaches(saved: &Login<'_>, wanted: &Login<'_>) -> bool {
    let is_usual_ftp_port = |port| port == DEFAULT_FTP_PORT || port == DEFAULT_FTPS_PORT;
    let same_server = same_host(saved.host, wanted.host);
    match (saved.protocol, wanted.protocol) {
        (Protocol::Sftp, Protocol::Sftp) => same_server && saved.port == wanted.port,
        (Protocol::Ftp, Protocol::Ftp | Protocol::Ftps) | (Protocol::Ftps, Protocol::Ftps) => {
            let same_port = saved.port == wanted.port
                || (is_usual_ftp_port(saved.port) && is_usual_ftp_port(wanted.port));
            same_server && same_port
        }
        _ => false,
    }
}

pub fn saved_login_fits(config: &SinkConfig, link: &str) -> bool {
    let Some(saved) = login_of(config).filter(|login| !login.username.trim().is_empty()) else {
        return false;
    };
    let Ok(url) = Url::parse(link.trim()) else {
        return false;
    };
    let (protocol, default_port) = match url.scheme() {
        "sftp" => (Protocol::Sftp, DEFAULT_SFTP_PORT),
        "ftp" => (Protocol::Ftp, DEFAULT_FTP_PORT),
        "ftps" => (Protocol::Ftps, DEFAULT_FTPS_PORT),
        _ => return false,
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    // A link that brings its own login keeps it
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let wanted = Login {
        protocol,
        host,
        port: url.port().unwrap_or(default_port),
        username: "",
    };
    reaches(&saved, &wanted)
}

fn describe_sink(sink: &UploadSinkRecord) -> Option<SavedLogin> {
    let login = login_of(&sink.config).filter(|login| !login.username.trim().is_empty())?;
    let default_port = match login.protocol {
        Protocol::Sftp => DEFAULT_SFTP_PORT,
        Protocol::Ftp | Protocol::Ftps => DEFAULT_FTP_PORT,
    };
    let port = match login.port {
        port if port == default_port => String::new(),
        port => format!(":{port}"),
    };
    let label = match sink.label.trim() {
        "" => login.host,
        _ => &sink.label,
    };
    Some(SavedLogin {
        id: sink.id.clone(),
        label: label.to_string(),
        protocol: login.protocol.name().to_string(),
        account: format!("{}@{}{port}", login.username, login.host),
    })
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
    let (Some(saved), Some(typed)) = (login_of(saved), login_of(typed)) else {
        return false;
    };
    reaches(&saved, &typed) && (typed.username.is_empty() || typed.username == saved.username)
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
