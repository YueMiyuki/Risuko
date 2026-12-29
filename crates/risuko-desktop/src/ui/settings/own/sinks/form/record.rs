use std::path::PathBuf;

use gpui_kit::component::input::InputState;
use gpui_kit::{App, Entity};
use risuko_core::engine::upload::manager::same_sink_destination;
use risuko_core::engine::upload::{
    FtpConfig, PostUploadAction, S3Config, SftpConfig, SinkConfig, UploadSinkRecord, WebdavConfig,
};
use risuko_core::utils::saved_login::same_login_server;

use super::{Protocol, SinkForm};

impl SinkForm {
    fn config(&self, cx: &App) -> Result<SinkConfig, &'static str> {
        let typed = |field: &Entity<InputState>| field.read(cx).value().to_string();
        let trimmed = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        let port = || match trimmed(&self.fields.port).as_str() {
            "" => Ok(self.protocol.port()),
            text => text
                .parse()
                .ok()
                .filter(|port| *port > 0)
                .ok_or("preferences.usenet-validation-port"),
        };
        let at = &self.fields;
        Ok(match self.protocol {
            Protocol::Webdav => SinkConfig::Webdav(WebdavConfig {
                endpoint: trimmed(&at.endpoint),
                base_path: trimmed(&at.path),
                username: typed(&at.user),
                password: typed(&at.secret),
                insecure: self.options.is_insecure,
            }),
            Protocol::S3 => SinkConfig::S3(S3Config {
                endpoint: trimmed(&at.endpoint),
                region: trimmed(&at.region),
                bucket: trimmed(&at.bucket),
                access_key_id: trimmed(&at.user),
                secret_access_key: trimmed(&at.secret),
                prefix: trimmed(&at.path),
                force_path_style: self.options.is_path_style,
            }),
            Protocol::Sftp => SinkConfig::Sftp(SftpConfig {
                host: trimmed(&at.host),
                port: port()?,
                username: trimmed(&at.user),
                password: typed(&at.secret),
                private_key: at.key.read(cx).value().to_string(),
                base_path: trimmed(&at.path),
            }),
            Protocol::Ftp => SinkConfig::Ftp(FtpConfig {
                host: trimmed(&at.host),
                port: port()?,
                username: typed(&at.user),
                password: typed(&at.secret),
                base_path: trimmed(&at.path),
                secure: self.options.is_ftps,
                insecure: self.options.is_insecure,
            }),
        })
    }

    pub(super) fn record(
        &self,
        cx: &App,
    ) -> Result<(UploadSinkRecord, Option<String>), &'static str> {
        let config = self.config(cx)?;
        let login = self.login_id(cx).filter(|id| {
            let mut others = self.others.iter();
            others.any(|sink| sink.id == *id && same_login_server(&sink.config, &config))
        });
        let move_target = self.fields.move_target.read(cx).value().trim().to_string();
        let before = self.before.as_ref();
        let record = UploadSinkRecord {
            id: before.map(|sink| sink.id.clone()).unwrap_or_default(),
            label: self.fields.label.read(cx).value().trim().to_string(),
            config,
            post_action: self
                .after
                .read(cx)
                .selected_value()
                .copied()
                .unwrap_or_default(),
            move_target: (!move_target.is_empty()).then(|| PathBuf::from(move_target)),
            created_at: before.map_or(0, |sink| sink.created_at),
            last_used_at: before.and_then(|sink| sink.last_used_at),
        };
        match wrong(&record, before.map(|sink| &sink.config), login.is_some()) {
            Some(key) => Err(key),
            None => Ok((record, login)),
        }
    }
}

fn is_secret_missing(config: &SinkConfig) -> bool {
    let none = |secret: &str| secret.trim().is_empty();
    match config {
        SinkConfig::Webdav(c) => !none(&c.username) && none(&c.password),
        SinkConfig::S3(c) => none(&c.secret_access_key),
        SinkConfig::Sftp(c) => none(&c.password) && none(&c.private_key),
        SinkConfig::Ftp(c) => !none(&c.username) && none(&c.password),
    }
}

fn wrong(
    record: &UploadSinkRecord,
    before: Option<&SinkConfig>,
    has_login: bool,
) -> Option<&'static str> {
    if record.label.is_empty() {
        return Some("cloudSinks.errLabelRequired");
    }
    let is_new = before.is_none();
    let missing = match &record.config {
        SinkConfig::Webdav(c) => c
            .endpoint
            .is_empty()
            .then_some("cloudSinks.errEndpointRequired"),
        SinkConfig::S3(c) => [
            (c.endpoint.is_empty(), "cloudSinks.errS3EndpointRequired"),
            (c.bucket.is_empty(), "cloudSinks.errS3BucketRequired"),
            (
                c.access_key_id.is_empty(),
                "cloudSinks.errS3AccessKeyRequired",
            ),
            (
                is_new && c.secret_access_key.is_empty(),
                "cloudSinks.errS3SecretKeyRequired",
            ),
        ]
        .into_iter()
        .find_map(|(is_missing, key)| is_missing.then_some(key)),
        SinkConfig::Sftp(c) => [
            (c.host.is_empty(), "cloudSinks.errSftpHostRequired"),
            (c.username.is_empty(), "cloudSinks.errSftpUsernameRequired"),
            (
                is_new && !has_login && is_secret_missing(&record.config),
                "cloudSinks.errSftpAuthRequired",
            ),
        ]
        .into_iter()
        .find_map(|(is_missing, key)| is_missing.then_some(key)),
        SinkConfig::Ftp(c) => c.host.is_empty().then_some("cloudSinks.errFtpHostRequired"),
    };
    if missing.is_some() {
        return missing;
    }
    // The core keeps a saved secret only while the destination stays the same
    let has_moved = before.is_some_and(|old| !same_sink_destination(old, &record.config));
    if has_moved && is_secret_missing(&record.config) {
        return Some("cloudSinks.errSecretForNewServer");
    }
    let is_move = record.post_action == PostUploadAction::Move;
    (is_move && record.move_target.is_none()).then_some("cloudSinks.errMoveTargetRequired")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webdav(endpoint: &str, password: &str) -> UploadSinkRecord {
        UploadSinkRecord {
            id: "one".into(),
            label: "Server".into(),
            config: SinkConfig::Webdav(WebdavConfig {
                endpoint: endpoint.into(),
                base_path: String::new(),
                username: "me".into(),
                password: password.into(),
                insecure: false,
            }),
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        }
    }

    #[test]
    fn another_path_on_the_server_needs_the_password_again() {
        let before = webdav("https://host/Dav", "").config;
        let kept = |endpoint| wrong(&webdav(endpoint, ""), Some(&before), false);
        assert_eq!(kept("https://host:443/Dav/"), None);
        assert_eq!(
            kept("https://host/dav"),
            Some("cloudSinks.errSecretForNewServer")
        );
    }
}
