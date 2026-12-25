use std::path::{Path, PathBuf};

use rusqlite::Connection;

use crate::browsers::{self, expand};
use crate::host::{cookie_covers_host, host_key_candidates};
use crate::snapshot::copy_db_snapshot;
use crate::Cookie;

pub(crate) fn databases(profiles: &str) -> Vec<PathBuf> {
    browsers::children(&expand(profiles))
        .into_iter()
        .map(|profile| profile.join("cookies.sqlite"))
        .filter(|database| database.is_file())
        .collect()
}

pub(crate) fn cookies(profiles: &str, host: &str) -> Result<Vec<Cookie>, String> {
    let databases = databases(profiles);
    if databases.is_empty() {
        return Err("firefox cookie database not found".to_string());
    }
    let found = browsers::read_each(&databases, |database| read(database, host))?;
    Ok(found.concat())
}

// Firefox 142 switched this column from seconds to milliseconds
fn expiry_seconds(expiry: i64) -> Option<u64> {
    let expiry = u64::try_from(expiry).ok().filter(|expiry| *expiry > 0)?;
    Some(if expiry >= 100_000_000_000 {
        expiry / 1000
    } else {
        expiry
    })
}

// Reads a copy because Firefox keeps the database locked
fn read(database: &Path, host: &str) -> Result<Vec<Cookie>, String> {
    let copy = copy_db_snapshot(database)?;
    let connection = Connection::open(copy.db_path()).map_err(|e| e.to_string())?;
    let candidates = host_key_candidates(host);
    let placeholders = vec!["?"; candidates.len()].join(",");
    let sql = format!(
        "SELECT name, value, host, path, isSecure, isHttpOnly, expiry FROM moz_cookies WHERE host IN ({placeholders})"
    );
    let mut statement = connection.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = statement
        .query_map(rusqlite::params_from_iter(&candidates), |row| {
            Ok(Cookie {
                name: row.get(0)?,
                value: row.get(1)?,
                domain: row.get(2)?,
                path: row.get(3)?,
                secure: row.get(4)?,
                http_only: row.get(5)?,
                expires: expiry_seconds(row.get(6)?),
            })
        })
        .map_err(|e| e.to_string())?;
    Ok(rows
        .flatten()
        .filter(|cookie| cookie_covers_host(host, &cookie.domain))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_cookies_of_the_host_and_both_expiry_units() {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("cookies.sqlite");
        Connection::open(&database)
            .unwrap()
            .execute_batch(
                "CREATE TABLE moz_cookies (name, value, host, path, isSecure, isHttpOnly, expiry);
                 INSERT INTO moz_cookies VALUES
                    ('new', '1', '.example.com', '/', 1, 0, 1900000000000),
                    ('old', '2', 'dl.example.com', '/', 0, 1, 1900000000),
                    ('other', '3', 'example.org', '/', 0, 0, 0);",
            )
            .unwrap();
        let found = read(&database, "dl.example.com").unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|c| (c.name.as_str(), c.expires, c.secure, c.http_only))
            .collect();
        assert_eq!(
            summary,
            [
                ("new", Some(1_900_000_000), true, false),
                ("old", Some(1_900_000_000), false, true),
            ]
        );
    }
}
