use super::*;

mod metalink;
mod nzb;

pub(super) fn text_option<'a>(options: &'a Map<String, Value>, key: &str) -> &'a str {
    options.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn picks_own_dir(options: &Map<String, Value>, default_dir: &str) -> bool {
    let bare = |dir: &str| dir.trim().trim_end_matches(['/', '\\']).to_string();
    options
        .get("dir")
        .and_then(Value::as_str)
        .map(bare)
        .is_some_and(|dir| !dir.is_empty() && dir != bare(default_dir))
}

pub(super) fn task_requests_pause(options: &Map<String, Value>) -> bool {
    options
        .get("pause")
        .and_then(crate::engine::options::json_bool)
        .unwrap_or(false)
}

impl TaskManager {
    pub(super) async fn resolve_routing_for_task(
        &self,
        options: &Map<String, Value>,
        filename_hint: &str,
    ) -> (String, Option<String>) {
        let opts_guard = self.options.read().await;
        let merged = opts_guard.merge_task_options(options);
        let raw_dir = merged
            .get("dir")
            .and_then(|v| v.as_str())
            .unwrap_or(".")
            .to_string();
        if seeds_in_place(options) {
            return (raw_dir, None);
        }
        let rules = opts_guard.task_routing_rules();
        let file_category_dirs = opts_guard.file_category_dirs();
        let picked = picks_own_dir(options, &opts_guard.dir());
        drop(opts_guard);

        // The app hands over names with the suffix they carry while downloading
        let filename = without_part_suffix(filename_hint);
        let decision = resolve_routing(&rules, filename, &raw_dir, &file_category_dirs);
        if picked {
            return (raw_dir, decision.tag);
        }
        (decision.dir, decision.tag)
    }

    pub(super) fn send_download_start(&self, gid: &str) {
        self.events.send(EngineEvent::DownloadStart {
            gid: gid.to_string(),
        });
    }

    async fn enqueue(&self, mut task: DownloadTask) -> Result<String, String> {
        let gid = task.gid.clone();
        let pause = task_requests_pause(&task.options);

        let now = crate::engine::util::now_secs();
        let start_at = task.options.get("risuko-start-at").and_then(json_u64);
        let scheduled = start_at.filter(|&ts| ts > now);
        if let Some(ts) = scheduled {
            task.start_at = Some(ts);
            task.status = TaskStatus::Scheduled;
        } else if pause {
            task.status = TaskStatus::Paused;
        }

        self.tasks.write().await.push(task);
        self.signal_task_list_change();

        if scheduled.is_none() && !pause {
            self.try_start_next().await;
        } else if scheduled.is_some() {
            tracing::info!(
                "[task:{}] Queued as scheduled (start_at={:?})",
                gid,
                scheduled
            );
        }

        Ok(gid)
    }

    pub async fn add_link(
        &self,
        link: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        match uri_kind(link, &options) {
            UriKind::Magnet => self.add_magnet_task(link, options).await,
            UriKind::M3u8 => self.add_m3u8_task(link, options).await,
            UriKind::Ed2k => self.add_ed2k_task(link, options).await,
            UriKind::Ftp => self.add_ftp_task(link, options).await,
            UriKind::Media => self.add_media_task(link, options).await,
            UriKind::LegacyP2p(kind) => self.add_legacy_p2p_task(kind, link, options).await,
            UriKind::Http => self.add_http_task(vec![link.to_string()], options).await,
        }
    }

    pub async fn add_http_task(
        &self,
        uris: Vec<String>,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let uris = decode_thunder_http_uris(uris)?;
        if let Some(magnet) = uris.iter().find(|u| torrent::is_magnet_uri(u)) {
            return self.add_magnet_task(magnet, options).await;
        }
        if let Some(gid) = self.follow_metalink(&uris, &options).await {
            return Ok(gid);
        }
        if let Some(bad) = uris.iter().find(|u| !is_supported_http_task_uri(u)) {
            return Err(format!(
                "Unsupported URI scheme for an HTTP task: {}",
                crate::engine::util::redact_url(bad)
            ));
        }

        let gid = generate_gid();
        tracing::info!(
            "[task:{gid}] Adding HTTP task, uris={:?}",
            crate::engine::util::redact_urls(&uris)
        );
        let first = uris.first().map(String::as_str).unwrap_or_default();
        let (dir, tag) = self.route_download(&options, first).await;
        self.enqueue(DownloadTask::new_http(gid, uris, dir, tag, options))
            .await
    }

    async fn route_download(
        &self,
        options: &Map<String, Value>,
        uri: &str,
    ) -> (String, Option<String>) {
        let out = text_option(options, "out");
        let named = if out.is_empty() {
            extract_filename_from_uri(uri)
        } else {
            out.to_string()
        };
        self.resolve_routing_for_task(options, &named).await
    }

    pub async fn add_media_task(
        &self,
        uri: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        if !media_downloads_supported() {
            return Err("task.media-unsupported-android".to_string());
        }
        let gid = generate_gid();
        tracing::info!(
            "[task:{gid}] Adding media task, uri={}",
            crate::engine::util::redact_url(uri)
        );
        let out = text_option(&options, "out");
        let (dir, tag) = self.resolve_routing_for_task(&options, out).await;
        let task = DownloadTask::new_media(gid, uri.to_string(), dir, tag, options);
        self.enqueue(task).await
    }

    pub async fn add_ftp_task(
        &self,
        uri: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let gid = generate_gid();
        let (dir, tag) = self.route_download(&options, uri).await;
        let task = DownloadTask::new_ftp(gid, uri.to_string(), dir, tag, options);
        self.enqueue(task).await
    }

    pub async fn add_m3u8_task(
        &self,
        uri: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let out = match text_option(&options, "out") {
            "" => crate::engine::m3u8::default_name(uri),
            out => out.to_string(),
        };
        self.add_named_task(TaskKind::M3u8, uri, out, 0, options)
            .await
    }

    pub async fn add_ed2k_task(
        &self,
        uri: &str,
        mut options: Map<String, Value>,
    ) -> Result<String, String> {
        let link = crate::engine::ed2k::parse_ed2k_link(uri)?;
        normalize_seed_limits(&mut options, None);
        self.add_named_task(TaskKind::Ed2k, uri, link.file_name, link.file_size, options)
            .await
    }

    async fn add_named_task(
        &self,
        kind: TaskKind,
        uri: &str,
        name: String,
        size: u64,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let (dir, tag) = self.resolve_routing_for_task(&options, &name).await;
        self.enqueue(DownloadTask::new_simple_protocol(
            generate_gid(),
            kind,
            uri.to_string(),
            name,
            size,
            dir,
            tag,
            options,
        ))
        .await
    }

    pub async fn add_legacy_p2p_task(
        &self,
        kind: TaskKind,
        uri: &str,
        mut options: Map<String, Value>,
    ) -> Result<String, String> {
        if kind == TaskKind::Slsk {
            crate::engine::slsk::parse_slsk_uri(uri).map_err(|error| error.to_string())?;
        }
        let (name, size) = name_and_size(kind, uri, &options);
        let slsk_dir = match kind {
            TaskKind::Slsk => self.slsk_single_file_dir(uri, &name, &options).await?,
            _ => None,
        };
        let Some(dir) = slsk_dir else {
            return self.add_named_task(kind, uri, name, size, options).await;
        };
        // Soulseek's own folder for this file, which no routing rule overrides
        options.insert("dir".into(), Value::String(dir.clone()));
        let gid = generate_gid();
        let uri = uri.to_string();
        let task =
            DownloadTask::new_simple_protocol(gid, kind, uri, name, size, dir, None, options);
        self.enqueue(task).await
    }
}

// A task is listed and routed under the name its download will be saved as
fn name_and_size(kind: TaskKind, uri: &str, options: &Map<String, Value>) -> (String, u64) {
    let in_link = match kind {
        TaskKind::Adc => {
            crate::engine::adc::parse_dchub_file_uri(uri).map(|p| (p.file_name, p.file_size))
        }
        TaskKind::Gnutella => {
            crate::engine::gnutella::parse_gnutella_uri(uri).map(|p| (p.file_name, p.file_size))
        }
        TaskKind::G2 => crate::engine::g2::parse_g2_uri(uri).map(|p| (p.file_name, p.file_size)),
        TaskKind::Slsk => Some((
            crate::engine::slsk::file_name_for_uri(uri).unwrap_or_default(),
            crate::engine::slsk::size_hint_for_uri(uri),
        )),
        _ => None,
    };
    let (name, size) = in_link.unwrap_or_default();
    let name = match text_option(options, "out").trim() {
        "" => name,
        chosen if kind == TaskKind::Slsk => risuko_slsk::sanitize_component(chosen),
        chosen => crate::engine::util::safe_filename(chosen, &name),
    };
    (name, size)
}

#[cfg(test)]
mod tests;
