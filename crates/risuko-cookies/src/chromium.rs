use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::browsers::{self, expand};
use crate::host::{cookie_covers_host, host_key_candidates};
use crate::platform::{self, os};
use crate::snapshot::copy_db_snapshot;
use crate::{Cookie, APP_BOUND_UNSUPPORTED};

const HOST_HASH_DB_VERSION: i64 = 24;
const HOST_HASH_LEN: usize = 32;
// Seconds between 1601, where Chromium counts from, and 1970
const WEBKIT_EPOCH_OFFSET: u64 = 11_644_473_600;

pub(crate) struct Browser {
    pub(crate) profiles: &'static str,
    #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "Keychain entry"))]
    pub(crate) keychain: (&'static str, &'static str),
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "keyring attribute")
    )]
    pub(crate) secret_app: &'static str,
}

pub(crate) fn databases(browser: &Browser) -> Vec<PathBuf> {
    databases_in(&expand(browser.profiles))
}

// Opera keeps its database in the folder itself, the others one profile folder further down
fn databases_in(root: &Path) -> Vec<PathBuf> {
    std::iter::once(root.to_path_buf())
        // Opera's own `Network` folder is already reached from the root
        .chain(
            browsers::children(root)
                .into_iter()
                .filter(|folder| !folder.ends_with("Network")),
        )
        .flat_map(|profile| [profile.join("Cookies"), profile.join("Network/Cookies")])
        .filter(|database| database.is_file())
        .collect()
}

fn local_state(database: &Path) -> Option<PathBuf> {
    database
        .ancestors()
        .skip(1)
        .take(3)
        .map(|folder| folder.join("Local State"))
        .find(|candidate| candidate.is_file())
}

struct Row {
    name: String,
    encrypted: Vec<u8>,
    plain: String,
    domain: String,
    path: String,
    secure: bool,
    http_only: bool,
    expires: Option<u64>,
}

#[derive(Default)]
struct Profile {
    cookies: Vec<Cookie>,
    app_bound: usize,
    failure: Option<String>,
}

pub(crate) fn cookies(browser: &Browser, host: &str) -> Result<Vec<Cookie>, String> {
    let databases = databases(browser);
    if databases.is_empty() {
        return Err("cookie database not found".to_string());
    }
    // One key per Local State, and none asked for until a cookie needs it
    let mut keys: HashMap<Option<PathBuf>, OnceCell<platform::Key>> = HashMap::new();
    let profiles = browsers::read_each(&databases, |database| {
        let (rows, db_version) = read_rows(database, host)?;
        let state = local_state(database);
        let key = keys.entry(state.clone()).or_default();
        let load = || {
            key.get_or_init(|| os::load_key(browser, state.as_deref()))
                .as_deref()
                .map_err(String::clone)
        };
        Ok(decrypt_rows(rows, db_version, |value| {
            os::decrypt(value, &load)
        }))
    })?;
    merge(profiles)
}

fn decrypt_rows(
    rows: Vec<Row>,
    db_version: i64,
    decrypt: impl Fn(&[u8]) -> Result<Vec<u8>, String>,
) -> Profile {
    let mut profile = Profile::default();
    for row in rows {
        let value = if row.encrypted.is_empty() {
            Ok(row.plain)
        } else {
            decrypt(&row.encrypted).and_then(|plain| {
                strip_host_hash(plain, &row.encrypted, db_version)
                    .and_then(|plain| String::from_utf8(plain).ok())
                    .ok_or_else(|| "invalid plaintext".to_string())
            })
        };
        match value {
            Ok(value) => profile.cookies.push(Cookie {
                name: row.name,
                value,
                domain: row.domain,
                path: row.path,
                secure: row.secure,
                http_only: row.http_only,
                expires: row.expires,
            }),
            Err(error) if error.contains(APP_BOUND_UNSUPPORTED) => profile.app_bound += 1,
            Err(error) => profile.failure = Some(error),
        }
    }
    profile
}

// Nothing readable is reported as the reason, not as a browser without cookies for the host
fn merge(profiles: Vec<Profile>) -> Result<Vec<Cookie>, String> {
    let mut cookies = Vec::new();
    let mut app_bound = 0;
    let mut failure = None;
    for profile in profiles {
        cookies.extend(profile.cookies);
        app_bound += profile.app_bound;
        failure = profile.failure.or(failure);
    }
    if app_bound > 0 {
        if cookies.is_empty() {
            return Err(APP_BOUND_UNSUPPORTED.to_string());
        }
        tracing::warn!("{app_bound} app-bound cookie(s) could not be read");
    }
    match failure {
        Some(error) if cookies.is_empty() => {
            Err(format!("cookies could not be decrypted: {error}"))
        }
        _ => Ok(cookies),
    }
}

// Newer databases put a hash of the host in front of each encrypted value
fn strip_host_hash(mut plain: Vec<u8>, encrypted: &[u8], db_version: i64) -> Option<Vec<u8>> {
    let is_prefixed = [b"v10", b"v11", b"v20"]
        .iter()
        .any(|prefix| encrypted.starts_with(*prefix));
    if !is_prefixed || db_version < HOST_HASH_DB_VERSION {
        return Some(plain);
    }
    if plain.len() < HOST_HASH_LEN {
        return None;
    }
    plain.drain(..HOST_HASH_LEN);
    Some(plain)
}

// The rows that apply to `host`, and the database version
fn read_rows(database: &Path, host: &str) -> Result<(Vec<Row>, i64), String> {
    let copy = copy_db_snapshot(database)?;
    let connection = Connection::open(copy.db_path()).map_err(|e| e.to_string())?;
    let db_version = connection
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM meta WHERE key = 'version'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(0);

    let candidates = host_key_candidates(host);
    let placeholders = vec!["?"; candidates.len()].join(",");
    let sql = format!(
        "SELECT name, encrypted_value, value, host_key, path, is_secure, is_httponly, expires_utc FROM cookies WHERE host_key IN ({placeholders})"
    );
    let mut statement = connection.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(&candidates), |row| {
            let expires: i64 = row.get(7)?;
            Ok(Row {
                name: row.get(0)?,
                encrypted: row.get(1)?,
                plain: row.get(2)?,
                domain: row.get(3)?,
                path: row.get(4)?,
                secure: row.get(5)?,
                http_only: row.get(6)?,
                expires: u64::try_from(expires / 1_000_000)
                    .ok()
                    .and_then(|seconds| seconds.checked_sub(WEBKIT_EPOCH_OFFSET)),
            })
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|row| !row.encrypted.is_empty() || !row.plain.is_empty())
        .filter(|row| cookie_covers_host(host, &row.domain))
        .collect();
    Ok((rows, db_version))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(cookies: usize, app_bound: usize, failure: Option<&str>) -> Profile {
        let cookie = Cookie {
            name: "a".into(),
            value: "v".into(),
            domain: "example.com".into(),
            path: "/".into(),
            secure: true,
            http_only: false,
            expires: None,
        };
        Profile {
            cookies: vec![cookie; cookies],
            app_bound,
            failure: failure.map(String::from),
        }
    }

    #[test]
    fn unreadable_cookies_are_reported_only_when_none_could_be_read() {
        let refused = merge(vec![profile(0, 3, None), profile(0, 0, None)]).unwrap_err();
        assert_eq!(refused, APP_BOUND_UNSUPPORTED);
        let denied = merge(vec![profile(0, 0, Some("keychain access failed"))]).unwrap_err();
        assert!(denied.contains("keychain access failed"), "{denied}");

        let readable = merge(vec![profile(0, 3, Some("x")), profile(1, 0, None)]).unwrap();
        assert_eq!(readable.len(), 1);
        assert!(merge(vec![profile(0, 0, None)]).unwrap().is_empty());
    }

    #[test]
    fn host_hash_is_stripped_from_encrypted_values_of_new_databases() {
        let mut plain = vec![7u8; 32];
        plain.extend_from_slice(b"value");
        assert_eq!(
            strip_host_hash(plain.clone(), b"v10xxxx", 24),
            Some(b"value".to_vec())
        );
        for (prefix, version) in [(b"v10xxxx", 23), (b"rawxxxx", 24)] {
            assert_eq!(
                strip_host_hash(plain.clone(), prefix, version),
                Some(plain.clone())
            );
        }
        assert_eq!(strip_host_hash(vec![1; 5], b"v11xxxx", 24), None);
    }

    #[test]
    fn every_profile_and_both_database_places_are_found() {
        let root = tempfile::tempdir().unwrap();
        for file in [
            "Cookies",
            "Network/Cookies",
            "Default/Cookies",
            "Profile 1/Network/Cookies",
        ] {
            let path = root.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"db").unwrap();
        }
        std::fs::write(root.path().join("Local State"), b"{}").unwrap();
        let found = databases_in(root.path());
        assert_eq!(found.len(), 4);
        for database in found {
            assert_eq!(
                local_state(&database),
                Some(root.path().join("Local State"))
            );
        }
    }
}
