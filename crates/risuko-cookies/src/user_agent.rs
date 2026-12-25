use std::path::{Path, PathBuf};

use crate::browsers::per_os;

const SYSTEM: &str = per_os(
    "Windows NT 10.0; Win64; x64",
    "Macintosh; Intel Mac OS X 10_15_7",
    "X11; Linux x86_64",
);

// Browsers built on another one may count their own versions, from 1 on
fn major(version: &str) -> Option<u32> {
    let major = version.trim().split('.').next()?.parse().ok()?;
    (major >= 100).then_some(major)
}

pub(crate) fn of_chromium(id: &str, profiles: &Path) -> String {
    let version = std::fs::read_to_string(profiles.join("Last Version")).ok();
    // Opera notes its own number there, which is close to the one of its engine
    let version = version.filter(|_| id != "opera");
    let major = version.and_then(|version| major(&version)).unwrap_or(159);
    let edge = if id == "edge" {
        format!(" Edg/{major}.0.0.0")
    } else {
        String::new()
    };
    format!("Mozilla/5.0 ({SYSTEM}) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{major}.0.0.0 Safari/537.36{edge}")
}

pub(crate) fn of_firefox(databases: &[PathBuf]) -> String {
    let version_of = |database: &PathBuf| {
        let notes = std::fs::read_to_string(database.with_file_name("compatibility.ini")).ok()?;
        let mut lines = notes.lines();
        major(lines.find_map(|line| line.strip_prefix("LastVersion="))?)
    };
    let major = databases.iter().filter_map(version_of).max().unwrap_or(140);
    let system = SYSTEM.replace("10_15_7", "10.15");
    format!("Mozilla/5.0 ({system}; rv:{major}.0) Gecko/20100101 Firefox/{major}.0")
}

#[cfg(target_os = "macos")]
pub(crate) fn of_safari() -> String {
    let version = std::process::Command::new("/usr/bin/defaults")
        .args(["read", "/Applications/Safari.app/Contents/Info"])
        .arg("CFBundleShortVersionString")
        .output();
    let version = version.map_or_else(|_| Vec::new(), |output| output.stdout);
    let version = String::from_utf8_lossy(&version);
    let version = Some(version.trim()).filter(|version| !version.is_empty());
    let version = version.unwrap_or("18.2");
    format!("Mozilla/5.0 ({SYSTEM}) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/{version} Safari/605.1.15")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_the_one_the_browser_noted() {
        let root = tempfile::tempdir().unwrap();
        let agent = |id: &str| of_chromium(id, root.path());
        std::fs::write(root.path().join("Last Version"), "143.0.7499.110").unwrap();
        assert!(agent("chrome").contains(SYSTEM));
        assert!(agent("chrome").ends_with("Chrome/143.0.0.0 Safari/537.36"));
        assert!(agent("edge").ends_with(" Edg/143.0.0.0"));
        std::fs::write(root.path().join("Last Version"), "7.1.3570.39").unwrap();
        assert!(!agent("vivaldi").contains("Chrome/7."));

        let notes = "[Compatibility]\nLastVersion=146.0.1_20251211/20251211\n";
        std::fs::write(root.path().join("compatibility.ini"), notes).unwrap();
        let agent = of_firefox(&[root.path().join("cookies.sqlite")]);
        assert!(agent.ends_with("rv:146.0) Gecko/20100101 Firefox/146.0"));
    }
}
