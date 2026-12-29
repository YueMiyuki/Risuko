use super::*;

impl TaskManager {
    // A link that turns out to be a Metalink adds what it lists
    pub(super) async fn follow_metalink(
        &self,
        uris: &[String],
        options: &Map<String, Value>,
    ) -> Option<String> {
        let [uri] = uris else {
            return None;
        };
        if !crate::engine::metalink::url_hints_metalink(uri) {
            return None;
        }
        let merged = self.options.read().await.merge_task_options(options);
        let bytes = http::fetch_for_metalink_probe(uri, &merged).await.ok()?;
        crate::engine::metalink::parse(std::str::from_utf8(&bytes).ok()?).ok()?;
        let shown = crate::engine::util::redact_url(uri);
        tracing::info!("[metalink] following metalink URL: {shown}");
        self.add_metalink_task(bytes, options.clone())
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    "[metalink] {shown} parsed but task creation failed, falling back to HTTP: {e}"
                )
            })
            .ok()
    }

    pub async fn add_metalink_task(
        &self,
        meta4: Vec<u8>,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let xml = String::from_utf8(meta4).map_err(|e| format!("metalink is not UTF-8: {e}"))?;
        let files = crate::engine::metalink::parse(&xml)?;

        let gid = generate_gid();
        let filename_hint = files.first().map(|f| f.name.clone()).unwrap_or_default();
        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;

        let mut download_files = Vec::with_capacity(files.len());
        let mut checksums = Vec::with_capacity(files.len());
        for (i, f) in files.iter().enumerate() {
            download_files.push(DownloadFile {
                index: i + 1,
                ..DownloadFile::only(format!("{dir}/{}", f.name), 0, &f.uris)
            });
            checksums.push(Value::String(
                f.checksum
                    .as_ref()
                    .map(|c| format!("{}:{}", c.algo.name(), c.hex))
                    .unwrap_or_default(),
            ));
        }

        let mut options = options;
        apply_select_file(&mut download_files, &options);
        options.insert("metalink-checksums".to_string(), Value::Array(checksums));

        tracing::info!(
            "[task:{}] Adding Metalink task, {} file(s)",
            gid,
            download_files.len()
        );
        self.enqueue(DownloadTask::new_metalink(
            gid,
            dir,
            tag,
            options,
            download_files,
        ))
        .await
    }
}
