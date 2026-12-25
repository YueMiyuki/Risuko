use std::path::PathBuf;

use crate::{chromium, firefox, user_agent, BrowserInfo, Cookie};

enum Source {
    Chromium(chromium::Browser),
    // The folder that holds the profiles
    Firefox(&'static str),
    #[cfg(target_os = "macos")]
    Safari,
}

struct Browser {
    id: &'static str,
    name: &'static str,
    source: Source,
}

pub(crate) const fn per_os(
    windows: &'static str,
    macos: &'static str,
    other: &'static str,
) -> &'static str {
    if cfg!(windows) {
        windows
    } else if cfg!(target_os = "macos") {
        macos
    } else {
        other
    }
}

const fn chromium_browser(
    id: &'static str,
    name: &'static str,
    profiles: &'static str,
    keychain: (&'static str, &'static str),
    secret_app: &'static str,
) -> Browser {
    Browser {
        id,
        name,
        source: Source::Chromium(chromium::Browser {
            profiles,
            keychain,
            secret_app,
        }),
    }
}

const fn firefox_browser(id: &'static str, name: &'static str, profiles: &'static str) -> Browser {
    Browser {
        id,
        name,
        source: Source::Firefox(profiles),
    }
}

const BROWSERS: &[Browser] = &[
    chromium_browser(
        "chrome",
        "Google Chrome",
        per_os(
            "%LOCALAPPDATA%/Google/Chrome/User Data",
            "~/Library/Application Support/Google/Chrome",
            "~/.config/google-chrome",
        ),
        ("Chrome Safe Storage", "Chrome"),
        "chrome",
    ),
    chromium_browser(
        "edge",
        "Microsoft Edge",
        per_os(
            "%LOCALAPPDATA%/Microsoft/Edge/User Data",
            "~/Library/Application Support/Microsoft Edge",
            "~/.config/microsoft-edge",
        ),
        ("Microsoft Edge Safe Storage", "Microsoft Edge"),
        "microsoft-edge",
    ),
    chromium_browser(
        "brave",
        "Brave",
        per_os(
            "%LOCALAPPDATA%/BraveSoftware/Brave-Browser/User Data",
            "~/Library/Application Support/BraveSoftware/Brave-Browser",
            "~/.config/BraveSoftware/Brave-Browser",
        ),
        ("Brave Safe Storage", "Brave"),
        "brave",
    ),
    chromium_browser(
        "chromium",
        "Chromium",
        per_os(
            "%LOCALAPPDATA%/Chromium/User Data",
            "~/Library/Application Support/Chromium",
            "~/.config/chromium",
        ),
        ("Chromium Safe Storage", "Chromium"),
        "chromium",
    ),
    chromium_browser(
        "vivaldi",
        "Vivaldi",
        per_os(
            "%LOCALAPPDATA%/Vivaldi/User Data",
            "~/Library/Application Support/Vivaldi",
            "~/.config/vivaldi",
        ),
        ("Vivaldi Safe Storage", "Vivaldi"),
        "vivaldi",
    ),
    chromium_browser(
        "opera",
        "Opera",
        per_os(
            "%APPDATA%/Opera Software/Opera Stable",
            "~/Library/Application Support/com.operasoftware.Opera",
            "~/.config/opera",
        ),
        ("Opera Safe Storage", "Opera"),
        "opera",
    ),
    #[cfg(target_os = "macos")]
    chromium_browser(
        "arc",
        "Arc",
        "~/Library/Application Support/Arc/User Data",
        ("Arc Safe Storage", "Arc"),
        "arc",
    ),
    firefox_browser(
        "firefox",
        "Firefox",
        per_os(
            "%APPDATA%/Mozilla/Firefox/Profiles",
            "~/Library/Application Support/Firefox/Profiles",
            "~/.mozilla/firefox",
        ),
    ),
    firefox_browser(
        "librewolf",
        "LibreWolf",
        per_os(
            "%APPDATA%/LibreWolf/Profiles",
            "~/Library/Application Support/LibreWolf/Profiles",
            "~/.librewolf",
        ),
    ),
    firefox_browser(
        "zen",
        "Zen Browser",
        per_os(
            "%APPDATA%/Zen/Profiles",
            "~/Library/Application Support/Zen/Profiles",
            "~/.zen",
        ),
    ),
    #[cfg(target_os = "macos")]
    Browser {
        id: "safari",
        name: "Safari",
        source: Source::Safari,
    },
];

pub(crate) fn list() -> Vec<BrowserInfo> {
    BROWSERS
        .iter()
        .map(|browser| BrowserInfo {
            id: browser.id.into(),
            name: browser.name.into(),
            available: match &browser.source {
                Source::Chromium(chromium) => !chromium::databases(chromium).is_empty(),
                Source::Firefox(profiles) => !firefox::databases(profiles).is_empty(),
                #[cfg(target_os = "macos")]
                Source::Safari => crate::safari::cookie_file().is_some(),
            },
            user_agent: browser.user_agent(),
        })
        .collect()
}

impl Browser {
    fn user_agent(&self) -> String {
        match &self.source {
            Source::Chromium(chromium) => {
                user_agent::of_chromium(self.id, &expand(chromium.profiles))
            }
            Source::Firefox(profiles) => user_agent::of_firefox(&firefox::databases(profiles)),
            #[cfg(target_os = "macos")]
            Source::Safari => user_agent::of_safari(),
        }
    }
}

pub(crate) fn read(id: &str, host: &str) -> Result<(Vec<Cookie>, String), String> {
    match BROWSERS.iter().find(|browser| browser.id == id) {
        Some(browser) => {
            let cookies = match &browser.source {
                Source::Chromium(chromium) => chromium::cookies(chromium, host),
                Source::Firefox(profiles) => firefox::cookies(profiles, host),
                #[cfg(target_os = "macos")]
                Source::Safari => crate::safari::cookies(host),
            };
            Ok((cookies?, browser.user_agent()))
        }
        None if matches!(id, "arc" | "safari") => Err(format!("{id} only available on macos")),
        None => Err(format!("unsupported browser: {id}")),
    }
}

// Expands a leading `~` or `%VARIABLE%`
pub(crate) fn expand(path: &str) -> PathBuf {
    let variable = |name: &str| std::env::var_os(name).map(PathBuf::from);
    let expanded = if let Some(rest) = path.strip_prefix("~/") {
        variable("HOME").map(|home| home.join(rest))
    } else {
        path.strip_prefix('%')
            .and_then(|path| path.split_once("%/"))
            .and_then(|(name, rest)| variable(name).map(|root| root.join(rest)))
    };
    expanded.unwrap_or_else(|| PathBuf::from(path))
}

// The folders inside `root`, sorted so profiles are always read in the same order
pub(crate) fn children(root: &std::path::Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut children: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    children.sort();
    children
}

// Cookies of every profile. An unreadable profile only matters when no profile can be read
pub(crate) fn read_each<T>(
    databases: &[PathBuf],
    mut read: impl FnMut(&std::path::Path) -> Result<T, String>,
) -> Result<Vec<T>, String> {
    let mut found = Vec::new();
    let mut failure = None;
    for database in databases {
        match read(database) {
            Ok(cookies) => found.push(cookies),
            Err(error) => {
                tracing::debug!("skipping {}: {error}", database.display());
                failure = Some(error);
            }
        }
    }
    match failure {
        Some(error) if found.is_empty() => Err(error),
        _ => Ok(found),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_profiles_only_fail_when_every_profile_does() {
        let profiles = [PathBuf::from("locked"), PathBuf::from("open")];
        let found = read_each(&profiles, |path| {
            path.ends_with("open").then_some(1).ok_or("locked".into())
        });
        assert_eq!(found, Ok(vec![1]));
        let none: Result<Vec<u8>, _> = read_each(&profiles, |path| Err(path.display().to_string()));
        assert_eq!(none, Err("open".to_string()));
    }
}
