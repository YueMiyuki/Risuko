use super::*;
use crate::engine::archive_safety::{validate_limits_override_value, ArchiveLimits};
use crate::engine::usenet::{NzbDocument, NzbFile};

// The session file must never hold what signs in or opens an archive
const SECRET_OPTIONS: [&str; 6] = [
    "username",
    "password",
    "usenet-username",
    "usenet-password",
    "archive-password",
    "usenet-archive-password",
];

impl TaskManager {
    pub async fn add_nzb_task(
        &self,
        nzb: Vec<u8>,
        mut options: Map<String, Value>,
    ) -> Result<String, String> {
        let document = crate::engine::usenet::parse(&nzb)?;
        let filename_hint = document
            .title
            .clone()
            .or_else(|| document.files.first().map(|file| file.name.clone()))
            .unwrap_or_else(|| "usenet".to_string());
        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;
        let files = listed_files(&document.files, &dir)?;
        sanitize_options(&mut options)?;
        describe(&mut options, &document, nzb.len());
        let metadata = task_data(&document.files, &options);

        let names: Vec<String> = document.files.iter().map(safe_name).collect();
        let deferred = crate::engine::usenet::deferred_par2_volumes(&names);
        let wanted = metadata.files.iter().enumerate();
        let initial_bytes = wanted
            .filter(|(index, _)| !deferred.contains(index))
            .flat_map(|(_, file)| file.segments.iter())
            .fold(0u64, |sum, segment| sum.saturating_add(segment.bytes));
        let gid = generate_gid();
        let mut task = DownloadTask::new_usenet(gid, dir, tag, document.title, options, files)
            .with_usenet_data(metadata);
        task.total_length = initial_bytes;
        self.enqueue(task).await
    }
}

fn safe_name(file: &NzbFile) -> String {
    crate::engine::util::safe_filename(&file.name, "download")
}

fn listed_files(files: &[NzbFile], dir: &str) -> Result<Vec<DownloadFile>, String> {
    files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let length = file
                .segments
                .iter()
                .try_fold(0u64, |total, segment| total.checked_add(segment.bytes))
                .ok_or_else(|| format!("NZB file {:?} byte count overflowed", file.name))?;
            let path = Path::new(dir).join(safe_name(file));
            Ok(DownloadFile {
                index: index + 1,
                ..DownloadFile::only(path.to_string_lossy().to_string(), length, &[])
            })
        })
        .collect()
}

fn sanitize_options(options: &mut Map<String, Value>) -> Result<(), String> {
    for key in SECRET_OPTIONS {
        options.remove(key);
    }
    for key in ["usenet-profiles", "usenetProfiles"] {
        if let Some(value) = options.get_mut(key) {
            let invalid = |error| format!("Invalid Usenet provider profiles: {error}");
            let profiles: Vec<UsenetProviderProfile> =
                serde_json::from_value(value.clone()).map_err(invalid)?;
            *value = serde_json::to_value(profiles).map_err(invalid)?;
        }
    }
    if let Some(value) = options.get("usenet-archive-limits") {
        let defaults = if cfg!(target_os = "android") {
            ArchiveLimits::android_defaults()
        } else {
            ArchiveLimits::desktop_defaults()
        };
        validate_limits_override_value(defaults, value)
            .map_err(|error| format!("Invalid Usenet archive limits: {error:?}"))?;
    }
    Ok(())
}

fn describe(options: &mut Map<String, Value>, document: &NzbDocument, nzb_bytes: usize) {
    let segments: u64 = document
        .files
        .iter()
        .map(|file| file.segments.len() as u64)
        .sum();
    let title = document.title.clone().map_or(Value::Null, Value::String);
    options.insert("usenet-nzb-bytes".into(), (nzb_bytes as u64).into());
    options.insert("usenet-title".into(), title);
    options.insert("usenet-segment-count".into(), segments.into());
}

fn task_data(files: &[NzbFile], options: &Map<String, Value>) -> UsenetTaskData {
    let text = |key: &str| options.get(key).and_then(Value::as_str).map(str::to_string);
    let file = |file: &NzbFile| UsenetTaskFile {
        name: file.name.clone(),
        subject: file.subject.clone(),
        groups: file.groups.clone(),
        segments: file
            .segments
            .iter()
            .map(|segment| UsenetTaskSegment {
                number: segment.number,
                bytes: segment.bytes,
                message_id: segment.message_id.clone(),
            })
            .collect(),
    };
    UsenetTaskData {
        options: UsenetTaskOptions {
            profile_id: text("usenet-profile-id"),
            cleanup_mode: text("usenet-cleanup-mode"),
            archive_limits: options.get("usenet-archive-limits").cloned(),
        },
        files: files.iter().map(file).collect(),
    }
}
