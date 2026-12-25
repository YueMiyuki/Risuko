use std::time::Duration;

use serde_json::{Map, Value};

use super::{FtpProtocol, FtpUri};
use crate::engine::options::json_u64;
use crate::engine::saved_login;

pub(super) struct Server<'a> {
    pub uri: &'a FtpUri,
    pub options: &'a Map<String, Value>,
    pub user: String,
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub key_passphrase: Option<String>,
    pub timeout: Option<Duration>,
}

impl<'a> Server<'a> {
    pub async fn new(uri: &'a FtpUri, options: &'a Map<String, Value>) -> Result<Self, String> {
        let text = |key: &str| {
            options
                .get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let secs = options.get("timeout").and_then(json_u64).unwrap_or(60);
        let mut server = Self {
            uri,
            options,
            user: String::new(),
            password: None,
            private_key: None,
            key_passphrase: None,
            timeout: (secs > 0).then(|| Duration::from_secs(secs)),
        };
        if let Some(login) = saved_login::for_download(options, uri).await? {
            server.user = login.user;
            server.password = login.password;
            server.private_key = login.private_key;
            return Ok(server);
        }
        let user = uri.user.clone();
        let password = uri.password.clone();
        if uri.protocol == FtpProtocol::Sftp {
            server.user = user
                .or_else(|| text("sftp-user"))
                .or_else(|| text("ftp-user"))
                .unwrap_or_else(|| "root".to_string());
            server.password = password
                .or_else(|| text("sftp-passwd"))
                .or_else(|| text("ftp-passwd"));
            server.private_key = text("sftp-private-key");
            server.key_passphrase = text("sftp-private-key-passphrase");
        } else {
            server.user = user
                .or_else(|| text("ftp-user"))
                .unwrap_or_else(|| "anonymous".to_string());
            server.password = password
                .or_else(|| text("ftp-passwd"))
                .or_else(|| Some("risuko@".to_string()));
        }
        Ok(server)
    }

    pub fn address(&self) -> String {
        let FtpUri { host, port, .. } = self.uri;
        if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        }
    }
}
