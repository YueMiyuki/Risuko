use risuko_core::parsers::rename_pattern::build_outs;
use risuko_core::utils::saved_login::saved_login_fits;
use risuko_engine::engine::upload::UploadSinkRecord;
use serde_json::{Map, Value};

use super::item::FileKind;

#[derive(Debug, Clone, PartialEq)]
pub enum What {
    Link(String),
    // One file that several links serve
    Mirrors(Vec<String>),
    File(String, FileKind),
}

// One item of the list as it is to be added
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub what: What,
    pub name: String,
    pub own: Map<String, Value>,
    // The select-file option; empty when every file is wanted, none when no file is
    pub select: Option<String>,
    pub force_ytdlp: bool,
    pub format: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Shared {
    pub options: Map<String, Value>,
    pub name: String,
    pub login: Option<UploadSinkRecord>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Job {
    pub id: u64,
    pub what: What,
    pub name: String,
    pub options: Map<String, Value>,
}

// The name in the form names a single torrent, or numbers several links by its pattern
fn form_names(entries: &[Entry], form: &str) -> Vec<String> {
    let is_link = |entry: &&Entry| !matches!(entry.what, What::File(..));
    let is_torrent = |entry: &&Entry| matches!(entry.what, What::File(_, FileKind::Torrent));
    let links = entries.iter().filter(is_link).count();
    let torrents = entries.iter().filter(is_torrent).count();
    let mut numbered = build_outs(links, form).into_iter();
    entries
        .iter()
        .map(|entry| match entry.what {
            What::Link(_) | What::Mirrors(_) => numbered.next(),
            What::File(_, FileKind::Torrent) => (torrents == 1).then(|| form.to_string()),
            What::File(..) => None,
        })
        .map(Option::unwrap_or_default)
        .collect()
}

// The options of a cURL command win over the shared ones; header lines of both are sent
pub fn overlay(options: &mut Map<String, Value>, own: &Map<String, Value>) {
    for (key, value) in own {
        match (options.get_mut(key), value) {
            (Some(Value::Array(lines)), Value::Array(more)) => {
                let name = |line: &Value| {
                    let name = line.as_str().and_then(|line| line.split_once(':'));
                    name.map(|(name, _)| name.trim().to_ascii_lowercase())
                };
                lines.retain(|line| more.iter().all(|new| name(new) != name(line)));
                lines.extend(more.iter().cloned());
            }
            _ => {
                options.insert(key.clone(), value.clone());
            }
        }
    }
}

fn links_of(what: &What) -> &[String] {
    match what {
        What::Link(link) => std::slice::from_ref(link),
        What::Mirrors(links) => links,
        What::File(..) => &[],
    }
}

// An item that cannot be added comes with the key of the reason
pub fn jobs(entries: Vec<Entry>, shared: &Shared) -> Vec<Result<Job, (u64, &'static str)>> {
    let names = form_names(&entries, shared.name.trim());
    let entries = entries.into_iter().zip(names);
    entries
        .map(|(entry, from_form)| {
            let Some(select) = entry.select else {
                return Err((entry.id, "task.select-at-least-one"));
            };
            let mut options = shared.options.clone();
            overlay(&mut options, &entry.own);
            if !select.is_empty() {
                options.insert("select-file".into(), select.into());
            }
            if entry.force_ytdlp {
                options.insert("force-ytdlp".into(), "true".into());
            }
            if let Some(format) = entry.format {
                options.insert("media-format".into(), format.into());
            }
            // A torrent starts when it is added
            if matches!(entry.what, What::File(_, FileKind::Torrent)) {
                options.remove("risuko-start-at");
            }
            let login = shared.login.as_ref().filter(|sink| {
                let links = links_of(&entry.what);
                links
                    .iter()
                    .any(|link| saved_login_fits(&sink.config, link))
            });
            if let Some(sink) = login {
                options.insert("saved-login".into(), sink.id.clone().into());
            }
            let name = Some(entry.name).filter(|name| !name.is_empty());
            Ok(Job {
                id: entry.id,
                what: entry.what,
                name: name.unwrap_or(from_form),
                options,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(id: u64, link: &str) -> Entry {
        Entry {
            id,
            what: What::Link(link.to_string()),
            name: String::new(),
            own: Map::new(),
            select: Some(String::new()),
            force_ytdlp: false,
            format: None,
        }
    }

    fn map(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn what_a_curl_command_brought_stays_with_its_link() {
        let mut secret = entry(1, "https://a.test/f");
        secret.own = map(json!({ "header": ["Authorization: mine"] }));
        let shared = Shared {
            options: map(json!({ "header": ["authorization: all", "X: 1"] })),
            name: "part-(1+1).bin".to_string(),
            login: None,
        };
        let jobs: Vec<Job> = jobs(vec![secret, entry(2, "https://b.test/f")], &shared)
            .into_iter()
            .flatten()
            .collect();
        assert_eq!(
            jobs[0].options["header"],
            json!(["X: 1", "Authorization: mine"])
        );
        assert_eq!(
            jobs[1].options["header"],
            json!(["authorization: all", "X: 1"])
        );
        assert_eq!([&jobs[0].name, &jobs[1].name], ["part-1.bin", "part-2.bin"]);
    }
}
