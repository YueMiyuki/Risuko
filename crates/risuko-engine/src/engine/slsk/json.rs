use risuko_slsk::{RemoteDir, RemoteFile, SearchResponse, SlskTarget};
use serde_json::{json, Map, Value};

fn attributes(file: &RemoteFile) -> Map<String, Value> {
    file.attributes
        .iter()
        .filter_map(|(code, value)| {
            let key = match code {
                0 => "bitrate",
                1 => "duration",
                2 => "vbr",
                4 => "sampleRate",
                5 => "bitDepth",
                _ => return None,
            };
            Some((key.to_string(), json!(value)))
        })
        .collect()
}

pub(super) fn file_json(user: &str, file: &RemoteFile) -> Value {
    let target = SlskTarget {
        username: user.to_string(),
        path: file.path.clone(),
        size: Some(file.size),
    };
    json!({
        "path": file.path,
        "name": file.name(),
        "folder": file.folder(),
        "size": file.size,
        "attributes": attributes(file),
        "uri": target.to_uri(),
    })
}

pub(super) fn compact_file(file: &RemoteFile) -> Value {
    let mut entry = attributes(file);
    entry.insert("path".into(), json!(file.path));
    entry.insert("size".into(), json!(file.size));
    Value::Object(entry)
}

pub(super) fn response_json(
    response: &SearchResponse,
    file: impl Fn(&RemoteFile) -> Value,
) -> Value {
    json!({
        "username": response.username,
        "slotFree": response.slot_free,
        "uploadSpeed": response.upload_speed,
        "queueLength": response.queue_length,
        "files": response.files.iter().map(file).collect::<Vec<_>>(),
    })
}

pub(super) fn dirs_json(user: &str, dirs: &[RemoteDir]) -> Value {
    let folders: Vec<Value> = dirs
        .iter()
        .map(|dir| {
            let files: Vec<Value> = dir
                .files
                .iter()
                .map(|file| {
                    let mut entry = attributes(file);
                    entry.insert("name".into(), json!(file.name()));
                    entry.insert("size".into(), json!(file.size));
                    Value::Object(entry)
                })
                .collect();
            json!({ "path": dir.path, "files": files })
        })
        .collect();
    json!({ "username": user, "folders": folders })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote(path: &str, size: u64, attributes: Vec<(u32, u32)>) -> RemoteFile {
        RemoteFile {
            path: path.into(),
            size,
            attributes,
        }
    }

    #[test]
    fn the_three_answers_keep_their_shapes() {
        let file = remote(
            "Music\\a.flac",
            9,
            vec![(0, 320), (1, 200), (4, 44100), (5, 16), (9, 1)],
        );
        let named = json!({"bitrate": 320, "duration": 200, "sampleRate": 44100, "bitDepth": 16});
        let mut compact = named.clone();
        compact["path"] = json!("Music\\a.flac");
        compact["size"] = json!(9);
        assert_eq!(compact_file(&file), compact);

        let full = file_json("bob", &file);
        assert_eq!(full["attributes"], named);
        assert_eq!(
            (&full["name"], &full["folder"], &full["size"]),
            (&json!("a.flac"), &json!("Music"), &json!(9))
        );
        assert!(full["uri"].as_str().unwrap().starts_with("slsk://bob/"));

        let dirs = [RemoteDir {
            path: "Music".into(),
            files: vec![remote("Music\\01.mp3", 5, vec![(0, 128)])],
        }];
        assert_eq!(
            dirs_json("bob", &dirs),
            json!({"username": "bob", "folders": [
                {"path": "Music", "files": [{"name": "01.mp3", "size": 5, "bitrate": 128}]}
            ]})
        );
    }
}
