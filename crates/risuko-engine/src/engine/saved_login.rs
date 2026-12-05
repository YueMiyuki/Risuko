#[cfg(feature = "upload-sinks")]
use std::sync::{Arc, LazyLock, RwLock};
#[cfg(feature = "upload-sinks")]
use std::time::Duration;

use serde_json::{Map, Value};
#[cfg(feature = "upload-sinks")]
use tokio::sync::watch;

use super::ftp::{FtpProtocol, FtpUri};
use super::upload::SinkConfig;
#[cfg(feature = "upload-sinks")]
use super::upload::UploadSinkManager;

pub const OPTION: &str = "saved-login";

const UNAVAILABLE: &str = "Saved logins are only available in the desktop and Android apps";
#[cfg(feature = "upload-sinks")]
const REMOVED: &str =
    "The destination whose saved login this download uses was removed; add the login to the link instead";

#[cfg(feature = "upload-sinks")]
const LOADING_WAIT: Duration = Duration::from_secs(20);

#[cfg(feature = "upload-sinks")]
static SINKS: RwLock<Option<Arc<UploadSinkManager>>> = RwLock::new(None);
#[cfg(feature = "upload-sinks")]
static LOADING: LazyLock<watch::Sender<bool>> = LazyLock::new(|| watch::channel(false).0);

pub struct SecretsLoading(());

impl SecretsLoading {
    pub fn begin() -> Self {
        #[cfg(feature = "upload-sinks")]
        LOADING.send_replace(true);
        Self(())
    }
}

impl Drop for SecretsLoading {
    fn drop(&mut self) {
        #[cfg(feature = "upload-sinks")]
        LOADING.send_replace(false);
    }
}

// a download resumed at start would otherwise sign in before the keychain has given the password back
#[cfg(feature = "upload-sinks")]
async fn loaded(mut loading: watch::Receiver<bool>, limit: Duration) {
    let _ = tokio::time::timeout(limit, loading.wait_for(|loading| !*loading)).await;
}

#[cfg(feature = "upload-sinks")]
pub(crate) fn set_sinks(sinks: Option<Arc<UploadSinkManager>>) {
    *SINKS
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = sinks;
}

#[derive(Debug, PartialEq, Eq)]
pub struct SavedLogin {
    pub user: String,
    pub password: Option<String>,
    pub private_key: Option<String>,
}

// 21 and 990 are one server's plain and TLS ports; any other port is a different service
fn same_ftp_port(saved: u16, link: u16) -> bool {
    saved == link || (matches!(saved, 21 | 990) && matches!(link, 21 | 990))
}

fn same_host(a: &str, b: &str) -> bool {
    let bare = |host: &str| {
        host.trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase()
    };
    !bare(a).is_empty() && bare(a) == bare(b)
}

pub fn login_for(destination: &SinkConfig, link: &FtpUri) -> Option<SavedLogin> {
    if link.user.is_some() || link.password.is_some() {
        return None;
    }
    let filled = |text: &str| (!text.is_empty()).then(|| text.to_string());
    let login = match (destination, link.protocol) {
        (SinkConfig::Sftp(sftp), FtpProtocol::Sftp)
            if same_host(&sftp.host, &link.host) && sftp.port == link.port =>
        {
            SavedLogin {
                user: sftp.username.clone(),
                password: filled(&sftp.password),
                private_key: filled(&sftp.private_key),
            }
        }
        // a login kept for an encrypted destination is never sent over plain FTP
        (SinkConfig::Ftp(ftp), FtpProtocol::Ftp | FtpProtocol::Ftps)
            if same_host(&ftp.host, &link.host)
                && same_ftp_port(ftp.port, link.port)
                && (!ftp.secure || link.protocol == FtpProtocol::Ftps) =>
        {
            SavedLogin {
                user: ftp.username.clone(),
                password: filled(&ftp.password),
                private_key: None,
            }
        }
        _ => return None,
    };
    (!login.user.is_empty()).then_some(login)
}

pub fn copy_login(from: &SinkConfig, to: &mut SinkConfig) -> Result<(), String> {
    const OTHER_SERVER: &str = "A saved login can only be reused for the same server and user name";
    let same_user = |saved: &str, typed: &str| typed.is_empty() || typed == saved;
    match (from, to) {
        (SinkConfig::Sftp(saved), SinkConfig::Sftp(fresh))
            if same_host(&saved.host, &fresh.host)
                && saved.port == fresh.port
                && same_user(&saved.username, &fresh.username) =>
        {
            fresh.username = saved.username.clone();
            if fresh.password.is_empty() && fresh.private_key.is_empty() {
                fresh.password = saved.password.clone();
                fresh.private_key = saved.private_key.clone();
            }
            Ok(())
        }
        (SinkConfig::Ftp(saved), SinkConfig::Ftp(fresh))
            if same_host(&saved.host, &fresh.host)
                && same_ftp_port(saved.port, fresh.port)
                && (!saved.secure || fresh.secure)
                && same_user(&saved.username, &fresh.username) =>
        {
            fresh.username = saved.username.clone();
            if fresh.password.is_empty() {
                fresh.password = saved.password.clone();
            }
            Ok(())
        }
        _ => Err(OTHER_SERVER.into()),
    }
}

pub(crate) async fn for_download(
    options: &Map<String, Value>,
    link: &FtpUri,
) -> Result<Option<SavedLogin>, String> {
    let chosen = options
        .get(OPTION)
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty());
    let Some(_id) = chosen else {
        return Ok(None);
    };
    #[cfg(not(feature = "upload-sinks"))]
    {
        let _ = link;
        Err(UNAVAILABLE.into())
    }
    #[cfg(feature = "upload-sinks")]
    {
        let id = _id;
        let sinks = SINKS
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(sinks) = sinks else {
            return Err(UNAVAILABLE.into());
        };
        loaded(LOADING.subscribe(), LOADING_WAIT).await;
        let destinations = sinks.list_sinks().await;
        let Some(destination) = destinations.iter().find(|sink| sink.id == id) else {
            return Err(REMOVED.into());
        };
        Ok(login_for(&destination.config, link))
    }
}

#[cfg(test)]
mod tests {
    use super::super::ftp::parse_ftp_uri;
    use super::super::upload::{FtpConfig, SftpConfig};
    use super::*;

    fn sftp(host: &str, port: u16) -> SinkConfig {
        SinkConfig::Sftp(SftpConfig {
            host: host.into(),
            port,
            username: "alice".into(),
            password: "pw".into(),
            private_key: String::new(),
            base_path: String::new(),
        })
    }

    fn ftp(host: &str, secure: bool) -> SinkConfig {
        SinkConfig::Ftp(FtpConfig {
            host: host.into(),
            port: 21,
            username: "bob".into(),
            password: "pw".into(),
            base_path: String::new(),
            secure,
            insecure: false,
        })
    }

    fn offered(destination: &SinkConfig, link: &str) -> Option<SavedLogin> {
        login_for(destination, &parse_ftp_uri(link).unwrap())
    }

    #[test]
    fn a_login_goes_only_to_the_server_it_was_saved_for() {
        let nas = sftp("nas.example", 22);
        let login = offered(&nas, "sftp://NAS.example/file.bin").unwrap();
        assert_eq!(
            login,
            SavedLogin {
                user: "alice".into(),
                password: Some("pw".into()),
                private_key: None
            }
        );
        assert!(offered(&nas, "sftp://nas.example:22/file.bin").is_some());
        for elsewhere in [
            "sftp://other.example/file.bin",
            "sftp://nas.example:2222/file.bin",
            "sftp://nas.example.evil.test/file.bin",
            "ftp://nas.example/file.bin",
            "ftps://nas.example/file.bin",
        ] {
            assert_eq!(offered(&nas, elsewhere), None, "{elsewhere}");
        }
    }

    #[test]
    fn a_link_with_its_own_login_keeps_it() {
        let nas = sftp("nas.example", 22);
        assert_eq!(offered(&nas, "sftp://carol@nas.example/file.bin"), None);
        assert_eq!(offered(&nas, "sftp://carol:x@nas.example/file.bin"), None);
    }

    #[test]
    fn an_encrypted_ftp_login_is_not_sent_in_the_clear() {
        let plain = ftp("files.example", false);
        assert!(offered(&plain, "ftp://files.example/a").is_some());
        assert!(offered(&plain, "ftps://files.example/a").is_some());
        assert_eq!(offered(&plain, "sftp://files.example/a"), None);

        let secure = ftp("files.example", true);
        assert_eq!(offered(&secure, "ftp://files.example/a"), None);
        assert_eq!(
            offered(&secure, "ftps://files.example/a").unwrap().user,
            "bob"
        );
    }

    #[test]
    fn an_ftp_login_is_not_sent_to_another_port_of_the_same_host() {
        let usual = ftp("files.example", false);
        for same in [
            "ftp://files.example:21/a",
            "ftps://files.example:990/a",
            "ftps://files.example:21/a",
        ] {
            assert!(offered(&usual, same).is_some(), "{same}");
        }
        for elsewhere in ["ftp://files.example:2121/a", "ftps://files.example:8990/a"] {
            assert_eq!(offered(&usual, elsewhere), None, "{elsewhere}");
        }

        let mut odd = ftp("files.example", false);
        if let SinkConfig::Ftp(config) = &mut odd {
            config.port = 2121;
        }
        assert!(offered(&odd, "ftp://files.example:2121/a").is_some());
        assert_eq!(offered(&odd, "ftp://files.example/a"), None);
        assert_eq!(offered(&odd, "ftps://files.example/a"), None);
    }

    #[cfg(feature = "upload-sinks")]
    #[tokio::test(start_paused = true)]
    async fn a_download_waits_for_the_keychain_but_not_for_ever() {
        let (loading, seen) = watch::channel(true);
        let waiting = tokio::spawn(loaded(seen, LOADING_WAIT));
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waiting.is_finished());
        loading.send_replace(false);
        waiting.await.unwrap();

        let (_stuck, seen) = watch::channel(true);
        let started = tokio::time::Instant::now();
        loaded(seen, LOADING_WAIT).await;
        assert_eq!(started.elapsed(), LOADING_WAIT);

        let (_idle, seen) = watch::channel(false);
        let started = tokio::time::Instant::now();
        loaded(seen, LOADING_WAIT).await;
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[test]
    fn a_destination_without_a_user_name_or_of_another_kind_offers_nothing() {
        let mut anonymous = ftp("files.example", false);
        if let SinkConfig::Ftp(config) = &mut anonymous {
            config.username.clear();
        }
        assert_eq!(offered(&anonymous, "ftp://files.example/a"), None);
    }

    #[test]
    fn a_new_destination_can_reuse_a_login_only_for_the_same_server_and_user() {
        let saved = sftp("nas.example", 22);
        let blank = |host: &str, port: u16, user: &str| {
            SinkConfig::Sftp(SftpConfig {
                host: host.into(),
                port,
                username: user.into(),
                password: String::new(),
                private_key: String::new(),
                base_path: "/other".into(),
            })
        };
        let mut fresh = blank("NAS.example", 22, "");
        copy_login(&saved, &mut fresh).unwrap();
        let SinkConfig::Sftp(filled) = &fresh else {
            unreachable!()
        };
        assert_eq!(
            (filled.username.as_str(), filled.password.as_str()),
            ("alice", "pw")
        );
        assert_eq!(filled.base_path, "/other");

        let mut typed = blank("nas.example", 22, "alice");
        if let SinkConfig::Sftp(config) = &mut typed {
            config.password = "mine".into();
        }
        copy_login(&saved, &mut typed).unwrap();
        let SinkConfig::Sftp(kept) = &typed else {
            unreachable!()
        };
        assert_eq!(kept.password, "mine");

        for mut elsewhere in [
            blank("other.example", 22, ""),
            blank("nas.example", 2222, ""),
            blank("nas.example", 22, "mallory"),
            ftp("nas.example", false),
        ] {
            assert!(copy_login(&saved, &mut elsewhere).is_err(), "{elsewhere:?}");
        }
        let mut plain = ftp("files.example", false);
        if let SinkConfig::Ftp(config) = &mut plain {
            config.password.clear();
        }
        assert!(copy_login(&ftp("files.example", true), &mut plain).is_err());
        copy_login(&ftp("files.example", false), &mut plain).unwrap();

        let on_port = |port: u16| {
            let mut fresh = ftp("files.example", false);
            if let SinkConfig::Ftp(config) = &mut fresh {
                config.port = port;
                config.password.clear();
            }
            fresh
        };
        copy_login(&ftp("files.example", false), &mut on_port(990)).unwrap();
        assert!(copy_login(&ftp("files.example", false), &mut on_port(2121)).is_err());
    }

    #[tokio::test]
    async fn a_download_without_the_option_needs_no_destinations() {
        let link = parse_ftp_uri("ftp://files.example/a").unwrap();
        assert_eq!(for_download(&Map::new(), &link).await, Ok(None));
        let mut blank = Map::new();
        blank.insert(OPTION.into(), Value::String(String::new()));
        assert_eq!(for_download(&blank, &link).await, Ok(None));
    }
}
