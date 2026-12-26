pub(crate) mod client;
mod ftp_source;
mod output;
mod read_ahead;
mod reply;
mod server;
mod sftp_packet;
mod sftp_source;
pub(crate) mod sftp_wire;
pub(crate) mod tls;
mod transfer;

use std::path::{Path, PathBuf};

use super::job::Job;
use super::part_file::part_path;
use super::util::redact_url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FtpProtocol {
    Ftp,
    Ftps,
    Sftp,
}

#[derive(Debug, Clone)]
pub struct FtpUri {
    pub protocol: FtpProtocol,
    pub user: Option<String>,
    pub password: Option<String>,
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub(crate) fn is_pasted_private_key(source: &str) -> bool {
    source.contains("----BEGIN")
}

pub fn is_ftp_uri(uri: &str) -> bool {
    protocol_of(uri).is_some()
}

fn protocol_of(uri: &str) -> Option<FtpProtocol> {
    let (scheme, _) = uri.trim().split_once("://")?;
    match scheme.to_ascii_lowercase().as_str() {
        "ftp" => Some(FtpProtocol::Ftp),
        "ftps" => Some(FtpProtocol::Ftps),
        "sftp" => Some(FtpProtocol::Sftp),
        _ => None,
    }
}

pub fn parse_ftp_uri(uri: &str) -> Result<FtpUri, String> {
    let protocol = protocol_of(uri).ok_or("Not an FTP/FTPS/SFTP URI")?;
    let default_port = match protocol {
        FtpProtocol::Ftp => 21,
        FtpProtocol::Ftps => 990,
        FtpProtocol::Sftp => 22,
    };
    let parsed = url::Url::parse(uri.trim()).map_err(|e| format!("Invalid URI: {e}"))?;
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8()
            .map(|decoded| decoded.into_owned())
            .map_err(|e| e.to_string())
    };
    let host = parsed
        .host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .filter(|host| !host.is_empty())
        .ok_or("Empty host in URI")?;
    let path = decode(parsed.path())?;
    Ok(FtpUri {
        protocol,
        user: match parsed.username() {
            "" => None,
            user => Some(decode(user)?),
        },
        password: parsed.password().map(decode).transpose()?,
        host: host.to_string(),
        port: parsed.port().unwrap_or(default_port),
        path: if path.is_empty() { "/".into() } else { path },
    })
}

pub(crate) async fn run_ftp_download(job: &Job) -> Result<PathBuf, String> {
    let uri = parse_ftp_uri(job.uri())?;
    tracing::info!("Starting download: {}", redact_url(job.uri()));
    let server = server::Server::new(&uri, job.options()).await?;
    let path = match uri.protocol {
        FtpProtocol::Ftp | FtpProtocol::Ftps => {
            transfer::download::<ftp_source::FtpSource>(&server, job).await?
        }
        FtpProtocol::Sftp => transfer::download::<sftp_source::SftpSource>(&server, job).await?,
    };
    tracing::info!("Download complete: {}", path.display());
    Ok(path)
}

pub(crate) fn initial_part_path(dir: &str, out: &str, uri: &str) -> Option<PathBuf> {
    let uri = parse_ftp_uri(uri).ok()?;
    let name = output::filename(&uri.path, out);
    Some(part_path(Path::new(dir), &name))
}

#[cfg(test)]
mod tests;
