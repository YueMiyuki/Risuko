use super::*;

pub(super) fn decode_thunder_http_uris(uris: Vec<String>) -> Result<Vec<String>, String> {
    uris.into_iter()
        .map(|uri| match torrent::decode_thunder_uri(&uri) {
            Some(decoded) if decoded.contains(['\r', '\n']) => {
                Err("URIs must not contain line breaks".to_string())
            }
            Some(decoded)
                if torrent::is_magnet_uri(&decoded)
                    || url::Url::parse(&decoded)
                        .ok()
                        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https")) =>
            {
                Ok(decoded)
            }
            Some(_) => Err("Unsupported Thunder URI payload".to_string()),
            None if torrent::is_thunder_uri(&uri) => Err("Invalid Thunder URI".to_string()),
            None => Ok(uri),
        })
        .collect()
}

pub(super) fn is_supported_http_task_uri(uri: &str) -> bool {
    url::Url::parse(uri)
        .ok()
        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UriKind {
    Magnet,
    M3u8,
    Ed2k,
    Ftp,
    Media,
    LegacyP2p(TaskKind),
    Http,
}

pub fn media_downloads_supported() -> bool {
    !cfg!(target_os = "android")
}

pub fn uri_kind(uri: &str, options: &Map<String, Value>) -> UriKind {
    let uri = uri.trim();
    if torrent::is_magnet_uri(uri) {
        UriKind::Magnet
    } else if crate::engine::m3u8::is_m3u8_uri(uri) {
        UriKind::M3u8
    } else if crate::engine::ed2k::is_ed2k_uri(uri) {
        UriKind::Ed2k
    } else if crate::engine::ftp::is_ftp_uri(uri) {
        UriKind::Ftp
    } else if media::is_media_uri(uri) || media::is_force_ytdlp(options) {
        UriKind::Media
    } else if crate::engine::adc::is_adc_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Adc)
    } else if crate::engine::gnutella::is_gnutella_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Gnutella)
    } else if crate::engine::g2::is_g2_uri(uri) {
        UriKind::LegacyP2p(TaskKind::G2)
    } else if crate::engine::slsk::is_slsk_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Slsk)
    } else {
        UriKind::Http
    }
}

fn picks_own_dir(options: &Map<String, Value>, default_dir: &str) -> bool {
    let bare = |dir: &str| dir.trim().trim_end_matches(['/', '\\']).to_string();
    options
        .get("dir")
        .and_then(Value::as_str)
        .map(bare)
        .is_some_and(|dir| !dir.is_empty() && dir != bare(default_dir))
}

fn extract_filename_from_uri(uris: &[String]) -> String {
    if uris.is_empty() {
        return String::new();
    }

    let uri = &uris[0];

    if let Ok(parsed) = url::Url::parse(uri) {
        if let Some(segment) = parsed
            .path_segments()
            .and_then(|mut segs| segs.next_back())
            .filter(|s| !s.is_empty())
        {
            let decoded = percent_encoding::percent_decode_str(segment)
                .decode_utf8_lossy()
                .into_owned();
            if !decoded.is_empty() {
                return decoded;
            }
        }
        return String::new();
    }

    if let Some(start) = uri.find("://") {
        let after_scheme = &uri[start + 3..];
        if let Some(path_start) = after_scheme.find('/') {
            let path = &after_scheme[path_start..];
            if let Some(file_part) = path.split('/').next_back() {
                if !file_part.is_empty() {
                    let file_name = file_part
                        .split('?')
                        .next()
                        .unwrap_or("")
                        .split('#')
                        .next()
                        .unwrap_or("");
                    if !file_name.is_empty() {
                        return file_name.to_string();
                    }
                }
            }
        }
    }

    String::new()
}

pub(super) fn header_contains_cookie(value: &Value) -> bool {
    let lines: Vec<&str> = if let Some(s) = value.as_str() {
        s.split('\n').collect()
    } else if let Some(arr) = value.as_array() {
        arr.iter().filter_map(|v| v.as_str()).collect()
    } else {
        return false;
    };
    lines.iter().any(|l| {
        let lower = l.trim().to_ascii_lowercase();
        lower.starts_with("cookie:") || lower.starts_with("cookie ")
    })
}

pub(super) fn task_requests_pause(options: &Map<String, Value>) -> bool {
    options
        .get("pause")
        .and_then(crate::engine::options::json_bool)
        .unwrap_or(false)
}

pub(super) fn parse_cf_host(msg: &str) -> Option<String> {
    let key = "host=";
    let start = msg.find(key)? + key.len();
    let rest = &msg[start..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let host = rest[..end].trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}

// Proxy and DNS settings decide where the saved Soulseek password is sent at the next sign-in
pub(super) fn moved_slsk_route(
    options: &EngineOptions,
    opts: &Map<String, Value>,
) -> Option<&'static str> {
    const ROUTE: [&str; 6] = [
        "p2p-proxy",
        "p2p-no-proxy",
        "doh-enable",
        "doh-url",
        "doh-bootstrap",
        "doh-fallback",
    ];
    let text = |value: Option<&Value>| match value {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    if !options.slsk_enabled() && options.slsk_username().is_empty() {
        return None;
    }
    ROUTE.into_iter().find(|key| {
        opts.get(*key)
            .is_some_and(|new| text(Some(new)) != text(options.global.get(*key)))
    })
}

fn infer_m3u8_output_name(uri: &str) -> String {
    let path = uri.split('?').next().unwrap_or(uri);
    let path = path.split('#').next().unwrap_or(path);
    let name = path.rsplit('/').next().unwrap_or("download");

    if let Some(stem) = name
        .strip_suffix(".m3u8")
        .or_else(|| name.strip_suffix(".m3u"))
    {
        format!("{stem}.ts")
    } else if name.is_empty() {
        "download.ts".to_string()
    } else {
        format!("{name}.ts")
    }
}

pub(super) fn looks_like_url(path: &str) -> bool {
    path.starts_with("http://")
        || path.starts_with("https://")
        || path.starts_with("ftp://")
        || path.starts_with("ed2k://")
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
        let filename = strip_part_suffix(filename_hint);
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
        let scheduled = task
            .options
            .get("risuko-start-at")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .filter(|&ts| ts > now);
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

        if uris.len() == 1 && crate::engine::metalink::url_hints_metalink(&uris[0]) {
            let merged = self.options.read().await.merge_task_options(&options);
            if let Ok(bytes) = http::fetch_for_metalink_probe(&uris[0], &merged).await {
                if std::str::from_utf8(&bytes)
                    .ok()
                    .is_some_and(|text| crate::engine::metalink::parse(text).is_ok())
                {
                    tracing::info!(
                        "[metalink] following metalink URL: {}",
                        crate::engine::util::redact_url(&uris[0])
                    );
                    match self.add_metalink_task(bytes, options.clone()).await {
                        Ok(gid) => return Ok(gid),
                        Err(e) => tracing::warn!(
                            "[metalink] {} parsed but task creation failed, falling back to HTTP: {e}",
                            crate::engine::util::redact_url(&uris[0])
                        ),
                    }
                }
            }
        }

        if let Some(bad) = uris.iter().find(|u| !is_supported_http_task_uri(u)) {
            return Err(format!(
                "Unsupported URI scheme for an HTTP task: {}",
                crate::engine::util::redact_url(bad)
            ));
        }

        let gid = generate_gid();
        tracing::info!(
            "[task:{}] Adding HTTP task, uris={:?}",
            gid,
            crate::engine::util::redact_urls(&uris)
        );
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let filename_hint = if out.is_empty() {
            extract_filename_from_uri(&uris)
        } else {
            out.clone()
        };

        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;

        self.enqueue(DownloadTask::new_http(gid, uris, dir, tag, options))
            .await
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
            "[task:{}] Adding media task, uri={}",
            gid,
            crate::engine::util::redact_url(uri)
        );
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let filename_hint = if out.is_empty() {
            String::new()
        } else {
            out.clone()
        };

        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;

        self.enqueue(DownloadTask::new_media(
            gid,
            uri.to_string(),
            dir,
            tag,
            options,
        ))
        .await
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
                path: format!("{}/{}", dir, f.name),
                length: 0,
                completed_length: 0,
                selected: true,
                uris: f.uris.iter().cloned().map(FileUri::waiting).collect(),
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

    pub async fn add_nzb_task(
        &self,
        nzb: Vec<u8>,
        options: Map<String, Value>,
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
        let files: Vec<DownloadFile> = document
            .files
            .iter()
            .enumerate()
            .map(|(index, file)| {
                let length = file
                    .segments
                    .iter()
                    .try_fold(0u64, |total, segment| total.checked_add(segment.bytes))
                    .ok_or_else(|| format!("NZB file {:?} byte count overflowed", file.name))?;
                Ok(DownloadFile {
                    index: index + 1,
                    path: Path::new(&dir)
                        .join(crate::engine::util::safe_filename(&file.name, "download"))
                        .to_string_lossy()
                        .to_string(),
                    length,
                    completed_length: 0,
                    selected: true,
                    uris: Vec::new(),
                })
            })
            .collect::<Result<_, String>>()?;
        let gid = generate_gid();
        let mut options = options;
        for key in [
            "username",
            "password",
            "usenet-username",
            "usenet-password",
            "archive-password",
            "usenet-archive-password",
        ] {
            options.remove(key);
        }
        for key in ["usenet-profiles", "usenetProfiles"] {
            if let Some(value) = options.get_mut(key) {
                let profiles: Vec<UsenetProviderProfile> = serde_json::from_value(value.clone())
                    .map_err(|error| format!("Invalid Usenet provider profiles: {error}"))?;
                *value = serde_json::to_value(profiles)
                    .map_err(|error| format!("Invalid Usenet provider profiles: {error}"))?;
            }
        }
        if let Some(value) = options.get("usenet-archive-limits") {
            let defaults = if cfg!(target_os = "android") {
                crate::engine::archive_safety::ArchiveLimits::android_defaults()
            } else {
                crate::engine::archive_safety::ArchiveLimits::desktop_defaults()
            };
            crate::engine::archive_safety::validate_limits_override_value(defaults, value)
                .map_err(|error| format!("Invalid Usenet archive limits: {error:?}"))?;
        }
        options.insert(
            "usenet-nzb-bytes".to_string(),
            Value::Number((nzb.len() as u64).into()),
        );
        options.insert(
            "usenet-title".to_string(),
            document
                .title
                .clone()
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        options.insert(
            "usenet-segment-count".to_string(),
            Value::Number(
                document
                    .files
                    .iter()
                    .map(|file| file.segments.len() as u64)
                    .sum::<u64>()
                    .into(),
            ),
        );
        let usenet_options = UsenetTaskOptions {
            profile_id: options
                .get("usenet-profile-id")
                .and_then(Value::as_str)
                .map(str::to_string),
            cleanup_mode: options
                .get("usenet-cleanup-mode")
                .and_then(Value::as_str)
                .map(str::to_string),
            archive_limits: options.get("usenet-archive-limits").cloned(),
        };
        let metadata = UsenetTaskData {
            options: usenet_options,
            files: document
                .files
                .iter()
                .map(|file| UsenetTaskFile {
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
                })
                .collect(),
        };
        let names: Vec<String> = document
            .files
            .iter()
            .map(|file| crate::engine::util::safe_filename(&file.name, "download"))
            .collect();
        let deferred = crate::engine::usenet::deferred_par2_volumes(&names);
        let initial_bytes = metadata
            .files
            .iter()
            .enumerate()
            .filter(|(index, _)| !deferred.contains(index))
            .flat_map(|(_, file)| file.segments.iter())
            .fold(0u64, |sum, segment| sum.saturating_add(segment.bytes));
        let mut task = DownloadTask::new_usenet(gid, dir, tag, document.title, options, files)
            .with_usenet_data(metadata);
        task.total_length = initial_bytes;
        self.enqueue(task).await
    }

    pub async fn add_ed2k_task(
        &self,
        uri: &str,
        mut options: Map<String, Value>,
    ) -> Result<String, String> {
        let link = crate::engine::ed2k::parse_ed2k_link(uri)?;
        normalize_seed_limits(&mut options, None);
        let gid = generate_gid();
        let file_name = link.file_name.clone();
        let file_size = link.file_size;
        let (dir, tag) = self.resolve_routing_for_task(&options, &file_name).await;

        self.enqueue(DownloadTask::new_simple_protocol(
            gid,
            TaskKind::Ed2k,
            uri.to_string(),
            file_name,
            file_size,
            dir,
            tag,
            options,
        ))
        .await
    }

    pub async fn add_m3u8_task(
        &self,
        uri: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let gid = generate_gid();

        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| infer_m3u8_output_name(uri));
        let (dir, tag) = self.resolve_routing_for_task(&options, &out).await;

        self.enqueue(DownloadTask::new_simple_protocol(
            gid,
            TaskKind::M3u8,
            uri.to_string(),
            out,
            0,
            dir,
            tag,
            options,
        ))
        .await
    }

    pub async fn add_ftp_task(
        &self,
        uri: &str,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        let gid = generate_gid();
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let filename_hint = if out.is_empty() {
            extract_filename_from_uri(&[uri.to_string()])
        } else {
            out.clone()
        };

        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;

        self.enqueue(DownloadTask::new_ftp(
            gid,
            uri.to_string(),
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
        let (out_hint, size_hint) = match kind {
            TaskKind::Adc => crate::engine::adc::parse_dchub_file_uri(uri)
                .map(|p| (p.file_name, p.file_size))
                .unwrap_or_default(),
            TaskKind::Gnutella => crate::engine::gnutella::parse_gnutella_uri(uri)
                .map(|p| (p.file_name, p.file_size))
                .unwrap_or_default(),
            TaskKind::G2 => crate::engine::g2::parse_g2_uri(uri)
                .map(|p| (p.file_name, p.file_size))
                .unwrap_or_default(),
            TaskKind::Slsk => (
                options
                    .get("out")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|out| !out.is_empty())
                    .map(risuko_slsk::sanitize_component)
                    .or_else(|| crate::engine::slsk::file_name_for_uri(uri))
                    .unwrap_or_default(),
                crate::engine::slsk::size_hint_for_uri(uri),
            ),
            _ => (String::new(), 0),
        };

        let slsk_dir = if kind == TaskKind::Slsk {
            self.slsk_single_file_dir(uri, &out_hint, &options).await?
        } else {
            None
        };
        if let Some(dir) = &slsk_dir {
            options.insert("dir".into(), Value::String(dir.clone()));
        }

        let gid = generate_gid();
        let (dir, tag) = match slsk_dir {
            Some(dir) => (dir, None),
            None => self.resolve_routing_for_task(&options, &out_hint).await,
        };

        self.enqueue(DownloadTask::new_simple_protocol(
            gid,
            kind,
            uri.to_string(),
            out_hint,
            size_hint,
            dir,
            tag,
            options,
        ))
        .await
    }

    pub async fn list_routing_rules(&self) -> Vec<TaskRoutingRule> {
        self.options.read().await.task_routing_rules()
    }

    pub async fn add_routing_rule(
        &self,
        mut rule: TaskRoutingRule,
    ) -> Result<TaskRoutingRule, String> {
        if rule.id.is_empty() {
            rule.id = risuko_util::format_uuid_v4(rand::random());
        }
        let mut opts = self.options.write().await;
        let mut rules = opts.task_routing_rules();
        rules.push(rule.clone());
        let value = serde_json::to_value(rules)
            .map_err(|e| format!("Failed to serialize routing rules: {e}"))?;
        opts.set("task-routing-rules".to_string(), value);
        Ok(rule)
    }

    pub async fn update_routing_rule(&self, rule: TaskRoutingRule) -> Result<(), String> {
        let mut opts = self.options.write().await;
        let mut rules = opts.task_routing_rules();
        let pos = rules.iter().position(|r| r.id == rule.id);
        match pos {
            Some(idx) => {
                rules[idx] = rule;
                let value = serde_json::to_value(rules)
                    .map_err(|e| format!("Failed to serialize routing rules: {e}"))?;
                opts.set("task-routing-rules".to_string(), value);
                Ok(())
            }
            None => Err("Rule not found".to_string()),
        }
    }

    pub async fn remove_routing_rule(&self, id: &str) -> Result<(), String> {
        let mut opts = self.options.write().await;
        let mut rules = opts.task_routing_rules();
        let pos = rules.iter().position(|r| r.id == id);
        match pos {
            Some(idx) => {
                rules.remove(idx);
                let value = serde_json::to_value(rules)
                    .map_err(|e| format!("Failed to serialize routing rules: {e}"))?;
                opts.set("task-routing-rules".to_string(), value);
                Ok(())
            }
            None => Err("Rule not found".to_string()),
        }
    }

    pub async fn preview_routing(&self, filename: &str) -> crate::engine::routing::RoutingDecision {
        let opts = self.options.read().await;
        let raw_dir = opts.dir();
        let rules = opts.task_routing_rules();
        let file_category_dirs = opts.file_category_dirs();
        drop(opts);
        resolve_routing(
            &rules,
            strip_part_suffix(filename),
            &raw_dir,
            &file_category_dirs,
        )
    }
}

#[cfg(test)]
mod tests;
