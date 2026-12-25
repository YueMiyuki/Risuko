use gpui_kit::{App, Context, Window};
use risuko_core::preferences::{
    is_port_list, is_port_value, is_valid_doh_url, parse_and_validate_engine_overrides,
    reduce_tracker_string, DOH_PROVIDERS,
};
use serde_json::{json, Map, Value};

use crate::shell::{os_services, ShellBus, ShellCommand};
use crate::ui::theme::apply_risuko_theme;
use crate::ui::toast::{self, spawn_core_result};

use super::helpers::{
    cfg_bool, cfg_str, format_speed_limit, lines_to_comma, p2p_proxy_profile_changed,
    parse_extensions,
};
use super::state::{sync_usenet_limit_inputs, PrefModal, ScriptApprovalNext};
use super::{classify_preference_effect, PreferenceApplyEffect, PreferencesView};

pub struct BuiltPatch {
    pub patch: Value,
    pub p2p_changed: bool,
    pub dropped_override_keys: Vec<String>,
}

fn parse_u64_clamped(raw: &str, min: u64, max: u64, fallback: u64) -> u64 {
    raw.trim()
        .parse::<u64>()
        .unwrap_or(fallback)
        .clamp(min, max)
}

fn parse_f64_clamped(raw: &str, min: f64, max: f64, fallback: f64) -> f64 {
    raw.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(fallback)
        .clamp(min, max)
}

fn insert_if_changed(
    out: &mut Map<String, Value>,
    orig: &Map<String, Value>,
    key: &str,
    next: Value,
) {
    if orig.get(key) != Some(&next) {
        out.insert(key.to_string(), next);
    }
}

impl PreferencesView {
    pub(super) fn capture_original_snapshot(&mut self, cx: &App) {
        let empty = Map::new();
        let mut snap = Map::new();
        self.collect_basic_diff(&mut snap, &empty, cx);
        let _ = self.collect_advanced_diff(&mut snap, &empty, cx);
        self.original_snapshot = snap;
    }

    pub(super) fn build_draft_patch(&self, cx: &App) -> Result<BuiltPatch, String> {
        let mut out = Map::new();
        let orig = &self.original_snapshot;
        self.collect_basic_diff(&mut out, orig, cx);
        let (p2p_changed, dropped_override_keys) =
            self.collect_advanced_diff(&mut out, orig, cx)?;
        Ok(BuiltPatch {
            patch: Value::Object(out),
            p2p_changed,
            dropped_override_keys,
        })
    }

    pub fn has_unsaved_changes(&self, cx: &App) -> bool {
        if !self.adv_inputs.slsk_password.read(cx).value().is_empty() {
            return true;
        }
        match self.build_draft_patch(cx) {
            Ok(built) => built.patch.as_object().is_some_and(|m| !m.is_empty()),
            Err(_) => true,
        }
    }

    fn collect_basic_diff(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) {
        let basic_bool_keys = [
            "open-at-login",
            "resume-all-when-app-launched",
            "purge-record-on-start",
            "bt-save-metadata",
            "bt-force-encryption",
            "enable-seeding",
            "keep-seeding",
            "auto-retry",
            "auto-detect-low-speed-tasks",
            "new-task-show-downloading",
            "task-notification",
            "clipboard-watch",
            "prevent-sleep-while-downloading",
            "shutdown-when-complete",
            "no-confirm-before-delete-task",
            "use-remote-file-time",
            "auto-file-renaming",
        ];
        for key in basic_bool_keys {
            insert_if_changed(out, orig, key, json!(self.draft.flag(key)));
        }
        insert_if_changed(out, orig, "locale", json!(self.draft.locale));
        #[cfg(target_os = "macos")]
        insert_if_changed(out, orig, "run-mode", json!(self.draft.run_mode));
        self.collect_basic_dirs_and_rules(out, orig, cx);
        self.collect_basic_limits_and_tasks(out, orig, cx);
    }

    fn collect_basic_dirs_and_rules(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) {
        let dir = self.basic_inputs.dir.read(cx).value().trim().to_string();
        if !dir.is_empty() {
            insert_if_changed(out, orig, "dir", json!(dir));
        }
        let mut cat_map = Map::new();
        for (k, v) in &self.draft.category_dirs {
            if !v.trim().is_empty() {
                cat_map.insert(k.clone(), json!(v.trim()));
            }
        }
        insert_if_changed(out, orig, "file-category-dirs", Value::Object(cat_map));
        let rules_val: Vec<Value> = self
            .draft
            .routing_rules
            .iter()
            .filter_map(|r| {
                let pat = r.pattern.read(cx).value().trim().to_string();
                let dir = r.dir.read(cx).value().trim().to_string();
                if pat.is_empty() && dir.is_empty() {
                    return None;
                }
                let lbl = r.label.read(cx).value().trim().to_string();
                Some(json!({
                    "id": r.id,
                    "pattern": pat,
                    "label": lbl,
                    "dir": dir,
                    "enabled": r.enabled,
                }))
            })
            .collect();
        insert_if_changed(out, orig, "task-routing-rules", Value::Array(rules_val));
    }

    fn collect_basic_limits_and_tasks(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) {
        let dl_amt = parse_u64_clamped(&self.basic_inputs.dl_limit.read(cx).value(), 0, 65535, 0);
        let ul_amt = parse_u64_clamped(&self.basic_inputs.ul_limit.read(cx).value(), 0, 65535, 0);
        let bt_ul_amt =
            parse_u64_clamped(&self.basic_inputs.bt_ul_limit.read(cx).value(), 0, 65535, 0);
        insert_if_changed(
            out,
            orig,
            "max-overall-download-limit",
            format_speed_limit(dl_amt, self.draft.dl_unit),
        );
        insert_if_changed(
            out,
            orig,
            "max-overall-upload-limit",
            format_speed_limit(ul_amt, self.draft.ul_unit),
        );
        insert_if_changed(
            out,
            orig,
            "bt-upload-rate-limit",
            format_speed_limit(bt_ul_amt, self.draft.bt_ul_unit),
        );

        let seed_ratio = parse_f64_clamped(
            &self.basic_inputs.seed_ratio.read(cx).value(),
            0.0,
            100.0,
            0.0,
        );
        let seed_time =
            parse_u64_clamped(&self.basic_inputs.seed_time.read(cx).value(), 0, 525600, 0);
        let ratio_val = if seed_ratio.fract().abs() < 1e-9 {
            json!(seed_ratio as u64)
        } else {
            json!(seed_ratio)
        };
        insert_if_changed(out, orig, "seed-ratio", ratio_val);
        insert_if_changed(out, orig, "seed-time", json!(seed_time));
        self.collect_basic_task_nums(out, orig, cx);
    }

    fn collect_basic_task_nums(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) {
        let b = &self.basic_inputs;
        let num_specs: [(&str, &str, u64, u64, u64); 6] = [
            (
                "max-concurrent-downloads",
                &b.max_concurrent.read(cx).value(),
                1,
                10,
                5,
            ),
            ("split", &b.split.read(cx).value(), 1, 128, 16),
            (
                "auto-retry-interval",
                &b.retry_interval.read(cx).value(),
                1,
                300,
                5,
            ),
            (
                "auto-retry-max-attempts",
                &b.retry_max_attempts.read(cx).value(),
                0,
                1000,
                5,
            ),
            (
                "max-worker-retries",
                &b.worker_max_retries.read(cx).value(),
                1,
                20,
                5,
            ),
            (
                "low-speed-threshold",
                &b.low_speed_threshold.read(cx).value(),
                1,
                10240,
                20,
            ),
        ];
        for (key, raw, min, max, fb) in num_specs {
            insert_if_changed(out, orig, key, json!(parse_u64_clamped(raw, min, max, fb)));
        }
        insert_if_changed(
            out,
            orig,
            "auto-retry-strategy",
            json!(self.draft.retry_strategy),
        );
        let exts = parse_extensions(&b.clipboard_extensions.read(cx).value());
        insert_if_changed(out, orig, "clipboard-watch-extensions", json!(exts));
    }

    fn collect_advanced_diff(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<(bool, Vec<String>), String> {
        let adv_bool_keys = [
            "completion-script-enabled",
            "doh-enable",
            "doh-fallback",
            "auto-sync-tracker",
            "bt-ban-corrupt-peers",
            "bt-enable-upnp",
            "bt-enable-lsd",
            "bt-create-subfolder",
            "bt-listen-v6",
            "send-auth-to-all-mirrors",
            "ed2k-enable-kad",
            "ed2k-enable-upload",
            "slsk-enable",
            "slsk-share-enable",
            "slsk-file-in-parent-folder",
            "auto-check-update",
            "rpc-allow-origin-all",
            "rpc-allow-any-dir",
            "pbh-enable",
            "no-netrc",
        ];
        for key in adv_bool_keys {
            insert_if_changed(out, orig, key, json!(self.draft.flag(key)));
        }

        let p2p_changed = self.collect_proxy_and_doh(out, orig, cx)?;
        self.collect_bt_http_ed2k_ftp(out, orig, cx)?;
        let dropped = self.collect_rpc_ports_and_dev(out, orig, cx)?;
        Ok((p2p_changed, dropped))
    }

    fn collect_proxy_and_doh(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<bool, String> {
        let scopes: Vec<String> = self.draft.proxy_scopes.iter().cloned().collect();
        let mut next_proxy = json!({
            "http": {
                "enable": self.draft.flag("http-proxy-enable"),
                "server": self.adv_inputs.http_proxy_server.read(cx).value().trim(),
                "bypass": self.adv_inputs.http_proxy_bypass.read(cx).value().trim(),
                "scope": scopes,
            },
            "p2p": {
                "enable": self.draft.flag("p2p-proxy-enable"),
                "server": self.adv_inputs.p2p_tcp_server.read(cx).value().trim(),
                "bypass": self.adv_inputs.p2p_tcp_bypass.read(cx).value().trim(),
                "udp": {
                    "server": self.adv_inputs.p2p_udp_server.read(cx).value().trim(),
                    "bypass": self.adv_inputs.p2p_udp_bypass.read(cx).value().trim(),
                }
            }
        });
        let orig_proxy = orig.get("proxy").cloned().unwrap_or(Value::Null);
        let p2p_changed = !orig.is_empty() && p2p_proxy_profile_changed(&orig_proxy, &next_proxy);
        if p2p_changed {
            if let Some(obj) = next_proxy.as_object_mut() {
                obj.insert("p2p-profile-explicit".into(), json!(true));
            }
        }
        insert_if_changed(out, orig, "proxy", next_proxy);

        let doh_on = self.draft.flag("doh-enable");
        let provider = self.draft.doh_provider.clone();
        let doh_url = if provider == "custom" {
            let u = self.adv_inputs.doh_url.read(cx).value().trim().to_string();
            if doh_on && !is_valid_doh_url(&u) {
                return Err(self.core.i18n().t("preferences.doh-url-invalid"));
            }
            u
        } else {
            DOH_PROVIDERS
                .iter()
                .find(|(id, _, _)| *id == provider)
                .map(|(_, url, _)| (*url).to_string())
                .unwrap_or_default()
        };
        insert_if_changed(out, orig, "doh-provider", json!(provider));
        insert_if_changed(out, orig, "doh-url", json!(doh_url));
        insert_if_changed(
            out,
            orig,
            "doh-bootstrap",
            json!(self.adv_inputs.doh_bootstrap.read(cx).value().trim()),
        );
        Ok(p2p_changed)
    }

    fn collect_bt_http_ed2k_ftp(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<(), String> {
        self.collect_bt_tuning_diff(out, orig, cx);
        self.collect_http_ed2k_ftp_diff(out, orig, cx)
    }

    fn collect_bt_tuning_diff(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) {
        let tracker_str = reduce_tracker_string(&lines_to_comma(
            &self.adv_inputs.bt_tracker.read(cx).value(),
        ));
        insert_if_changed(out, orig, "bt-tracker", json!(tracker_str));
        insert_if_changed(
            out,
            orig,
            "tracker-source",
            json!(self.draft.tracker_sources),
        );
        if self.draft.last_sync_tracker_time > 0 {
            insert_if_changed(
                out,
                orig,
                "last-sync-tracker-time",
                json!(self.draft.last_sync_tracker_time),
            );
        }
        insert_if_changed(
            out,
            orig,
            "bt-max-peers-per-torrent",
            json!(parse_u64_clamped(
                &self.adv_inputs.bt_max_peers.read(cx).value(),
                10,
                500,
                100
            )),
        );
        insert_if_changed(
            out,
            orig,
            "bt-max-outstanding-per-peer",
            json!(parse_u64_clamped(
                &self.adv_inputs.bt_max_outstanding.read(cx).value(),
                0,
                500,
                0
            )),
        );
        insert_if_changed(
            out,
            orig,
            "bt-max-connections",
            json!(parse_u64_clamped(
                &self.adv_inputs.bt_max_connections.read(cx).value(),
                20,
                5000,
                400
            )),
        );
        insert_if_changed(
            out,
            orig,
            "bt-ban-corrupt-strikes",
            json!(parse_u64_clamped(
                &self.adv_inputs.bt_ban_strikes.read(cx).value(),
                1,
                100,
                3
            )),
        );
        insert_if_changed(
            out,
            orig,
            "bt-upnp-lease",
            json!(parse_u64_clamped(
                &self.adv_inputs.bt_upnp_lease.read(cx).value(),
                60,
                86400,
                300
            )),
        );
        insert_if_changed(
            out,
            orig,
            "bt-encryption-policy",
            json!(self.draft.bt_encryption_policy),
        );
    }

    fn collect_slsk_diff(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<(), String> {
        let t = self.core.i18n();
        let inputs = &self.adv_inputs;
        insert_if_changed(
            out,
            orig,
            "slsk-username",
            json!(inputs.slsk_username.read(cx).value().trim().to_string()),
        );
        let server = inputs.slsk_server.read(cx).value().trim().to_string();
        let server = if server.is_empty() {
            "server.slsknet.org:2242".to_string()
        } else {
            server
        };
        insert_if_changed(out, orig, "slsk-server", json!(server));
        let port_raw = inputs.slsk_port.read(cx).value().trim().to_string();
        let port =
            parse_validated_port(&port_raw, 2234, "preferences.slsk-listen-port-invalid", &t)?;
        insert_if_changed(out, orig, "slsk-listen-port", json!(port));
        insert_if_changed(
            out,
            orig,
            "slsk-upload-slots",
            json!(parse_u64_clamped(
                &inputs.slsk_slots.read(cx).value(),
                1,
                64,
                2
            )),
        );
        insert_if_changed(
            out,
            orig,
            "slsk-max-queued-per-user",
            json!(parse_u64_clamped(
                &inputs.slsk_queue.read(cx).value(),
                1,
                1000,
                50
            )),
        );
        insert_if_changed(
            out,
            orig,
            "slsk-download-dir",
            json!(inputs.slsk_dir.read(cx).value().trim().to_string()),
        );
        let dirs: Vec<String> = inputs
            .slsk_share_dirs
            .read(cx)
            .value()
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect();
        insert_if_changed(out, orig, "slsk-share-dirs", json!(dirs));
        Ok(())
    }

    fn collect_http_ed2k_ftp_diff(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<(), String> {
        let t = self.core.i18n();
        insert_if_changed(
            out,
            orig,
            "connect-timeout",
            json!(parse_u64_clamped(
                &self.adv_inputs.connect_timeout.read(cx).value(),
                1,
                600,
                60
            )),
        );
        insert_if_changed(
            out,
            orig,
            "nzb-body-timeout",
            json!(parse_u64_clamped(
                &self.adv_inputs.nzb_body_timeout.read(cx).value(),
                1,
                3600,
                30
            )),
        );
        let low_kib = parse_u64_clamped(
            &self.adv_inputs.lowest_speed_limit.read(cx).value(),
            0,
            1_048_576,
            0,
        );
        insert_if_changed(out, orig, "lowest-speed-limit", json!(low_kib * 1024));
        insert_if_changed(
            out,
            orig,
            "lowest-speed-limit-timeout",
            json!(parse_u64_clamped(
                &self.adv_inputs.lowest_speed_timeout.read(cx).value(),
                1,
                3600,
                30
            )),
        );
        insert_if_changed(out, orig, "uri-selector", json!(self.draft.uri_selector));
        insert_if_changed(
            out,
            orig,
            "file-allocation",
            json!(self.draft.file_allocation),
        );
        insert_if_changed(
            out,
            orig,
            "ed2k-server",
            json!(lines_to_comma(
                &self.adv_inputs.ed2k_server.read(cx).value()
            )),
        );
        let kad_raw = self
            .adv_inputs
            .ed2k_kad_port
            .read(cx)
            .value()
            .trim()
            .to_string();
        let kad_port =
            parse_validated_port(&kad_raw, 4672, "preferences.ed2k-kad-port-invalid", &t)?;
        insert_if_changed(out, orig, "ed2k-kad-port", json!(kad_port));
        self.collect_slsk_diff(out, orig, cx)?;
        insert_if_changed(
            out,
            orig,
            "ftp-user",
            json!(self.adv_inputs.ftp_user.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "ftp-passwd",
            json!(self.adv_inputs.ftp_passwd.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "sftp-private-key",
            json!(self.adv_inputs.sftp_private_key.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "sftp-private-key-passphrase",
            json!(self.adv_inputs.sftp_passphrase.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "m3u8-output-format",
            json!(self.draft.m3u8_format),
        );
        let media = self.adv_inputs.media_format.read(cx).value().to_string();
        insert_if_changed(out, orig, "media-format", json!(media));
        insert_if_changed(out, orig, "youtube-format", json!(media));
        Ok(())
    }

    fn collect_rpc_ports_and_dev(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        cx: &App,
    ) -> Result<Vec<String>, String> {
        let t = self.core.i18n();
        self.collect_script_and_rpc(out, orig, &t, cx)?;

        let bt_port = self.adv_inputs.bt_port.read(cx).value().trim().to_string();
        if !bt_port.is_empty() && !is_port_list(&bt_port) {
            return Err(t.t("preferences.listen-port-invalid"));
        }
        insert_if_changed(out, orig, "listen-port", port_or_num_val(&bt_port, 21301));

        let dht_port = self.adv_inputs.dht_port.read(cx).value().trim().to_string();
        if !dht_port.is_empty() && !is_port_list(&dht_port) {
            return Err(t.t("preferences.dht-listen-port-invalid"));
        }
        insert_if_changed(
            out,
            orig,
            "dht-listen-port",
            port_or_num_val(&dht_port, 26701),
        );

        let ed2k_p = parse_validated_port(
            self.adv_inputs.ed2k_port.read(cx).value().trim(),
            4662,
            "preferences.ed2k-port-invalid",
            &t,
        )?;
        insert_if_changed(out, orig, "ed2k-port", json!(ed2k_p));

        insert_if_changed(
            out,
            orig,
            "user-agent",
            json!(self.adv_inputs.user_agent.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "load-cookies",
            json!(self.adv_inputs.load_cookies.read(cx).value().trim()),
        );
        insert_if_changed(
            out,
            orig,
            "netrc-path",
            json!(self.adv_inputs.netrc_path.read(cx).value().trim()),
        );
        insert_if_changed(out, orig, "log-level", json!(self.draft.log_level));
        insert_if_changed(
            out,
            orig,
            "log-dir-override",
            json!(self.draft.log_dir_override.trim()),
        );

        let overrides_raw = self
            .adv_inputs
            .engine_overrides
            .read(cx)
            .value()
            .to_string();
        let (parsed_map, dropped) =
            parse_and_validate_engine_overrides(&overrides_raw).map_err(|key| t.t(key))?;
        insert_if_changed(out, orig, "engine-overrides", Value::Object(parsed_map));
        Ok(dropped)
    }

    fn collect_script_and_rpc(
        &self,
        out: &mut Map<String, Value>,
        orig: &Map<String, Value>,
        t: &risuko_core::i18n::I18n,
        cx: &App,
    ) -> Result<(), String> {
        insert_if_changed(
            out,
            orig,
            "completion-script-command",
            json!(self.adv_inputs.script_cmd.read(cx).value().trim()),
        );
        insert_if_changed(
            out,
            orig,
            "completion-script-args",
            json!(self.adv_inputs.script_args.read(cx).value()),
        );
        insert_if_changed(
            out,
            orig,
            "completion-script-timeout-ms",
            json!(parse_u64_clamped(
                &self.adv_inputs.script_timeout.read(cx).value(),
                1_000,
                300_000,
                30_000
            )),
        );
        insert_if_changed(out, orig, "rpc-host", json!(self.draft.rpc_host));

        let rpc_p = parse_validated_port(
            self.adv_inputs.rpc_port.read(cx).value().trim(),
            16800,
            "preferences.usenet-validation-port",
            t,
        )?;
        insert_if_changed(out, orig, "rpc-listen-port", json!(rpc_p));
        insert_if_changed(
            out,
            orig,
            "rpc-secret",
            json!(self.adv_inputs.rpc_secret.read(cx).value()),
        );

        let pbh_p = parse_validated_port(
            self.adv_inputs.pbh_port.read(cx).value().trim(),
            16801,
            "preferences.usenet-validation-port",
            t,
        )?;
        insert_if_changed(out, orig, "pbh-listen-port", json!(pbh_p));
        let pbh_sec: String = self
            .adv_inputs
            .pbh_secret
            .read(cx)
            .value()
            .chars()
            .take(64)
            .collect();
        insert_if_changed(out, orig, "pbh-rpc-secret", json!(pbh_sec));
        Ok(())
    }

    pub(super) fn submit_draft_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let built = match self.build_draft_patch(cx) {
            Ok(b) => b,
            Err(msg) => {
                toast::error(msg, window, cx);
                return;
            }
        };
        if !built.dropped_override_keys.is_empty() {
            let joined = built.dropped_override_keys.join(", ");
            toast::info(
                self.core.i18n().t_args(
                    "preferences.engine-overrides-reserved-keys",
                    &[("keys", &joined)],
                ),
                window,
                cx,
            );
        }
        let has_slsk_pw = !self.adv_inputs.slsk_password.read(cx).value().is_empty();
        if built.patch.as_object().is_none_or(Map::is_empty) && !has_slsk_pw {
            toast::success(
                self.core.i18n().t("preferences.save-success-message"),
                window,
                cx,
            );
            return;
        }
        if built.p2p_changed {
            self.modal = PrefModal::ConfirmP2pProxyRestart { patch: built.patch };
            cx.notify();
            return;
        }
        self.continue_submit_after_p2p(built.patch, window, cx);
    }

    pub(super) fn continue_submit_after_p2p(
        &mut self,
        patch: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let enabled = patch
            .get("completion-script-enabled")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| cfg_bool(&self.config, "completion-script-enabled", false));
        let cmd = patch
            .get("completion-script-command")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| cfg_str(&self.config, "completion-script-command", ""));
        let args = patch
            .get("completion-script-args")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| cfg_str(&self.config, "completion-script-args", ""));
        let touches_script = patch.get("completion-script-enabled").is_some()
            || patch.get("completion-script-command").is_some()
            || patch.get("completion-script-args").is_some();

        if enabled && touches_script && !cmd.trim().is_empty() {
            let cmd_check = cmd.clone();
            let args_check = args.clone();
            spawn_core_result(
                &self.core,
                move |c| async move {
                    Ok::<bool, String>(
                        c.is_completion_script_approved(&cmd_check, &args_check)
                            .await,
                    )
                },
                window,
                cx,
                move |v, res, w, cx| {
                    if res.unwrap_or(false) {
                        v.commit_patch(patch, true, w, cx);
                    } else {
                        v.modal = PrefModal::ApproveCompletionScript {
                            command: cmd,
                            args,
                            next: ScriptApprovalNext::SavePatch(patch),
                        };
                        cx.notify();
                    }
                },
            );
            return;
        }
        self.commit_patch(patch, true, window, cx);
    }

    pub(super) fn save_immediate_patch(
        &mut self,
        patch: Value,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_patch(patch, false, window, cx);
    }

    pub(super) fn commit_patch(
        &mut self,
        patch: Value,
        resync_draft: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prev = self.config.clone();
        let autostart_target = patch.get("open-at-login").and_then(Value::as_bool);
        let patch_clone = patch.clone();
        let slsk_password = if resync_draft {
            let pw = self.adv_inputs.slsk_password.read(cx).value().to_string();
            (!pw.is_empty()).then_some(pw)
        } else {
            None
        };
        let typed_slsk = slsk_password.clone();
        spawn_core_result(
            &self.core,
            move |c| async move {
                if let Some(enable) = autostart_target {
                    os_services::set_autostart(enable)?;
                }
                let pw_store = if let Some(pw) = slsk_password {
                    Some(c.slsk_save_password(&pw).await?)
                } else {
                    None
                };
                let restarted = if patch_clone.as_object().is_some_and(|m| !m.is_empty()) {
                    c.save_preference(patch_clone, false).await?
                } else {
                    false
                };
                Ok::<_, String>((restarted, pw_store))
            },
            window,
            cx,
            move |v, res, w, cx| match res {
                Ok((restarted, pw_store)) => {
                    if let Some(typed) = typed_slsk.as_deref() {
                        v.slsk_password_state = super::SlskPasswordState::Saved;
                        v.clear_slsk_password_if(typed, w, cx);
                    }
                    if let Ok(cfg) = v.core.get_config() {
                        v.config = cfg;
                    }
                    if resync_draft {
                        v.resync_draft_and_inputs(w, cx);
                    } else if patch.get("usenet-archive-limits").is_some() {
                        sync_usenet_limit_inputs(&v.usenet_inputs, &v.config, w, cx);
                    }
                    let appearance = w.appearance();
                    apply_risuko_theme(&v.config, appearance, cx);
                    v.sync_locale_ui(w, cx);
                    (v.on_config_changed)(w, cx);

                    let effect = classify_preference_effect(&prev, &patch, restarted);
                    let t = v.core.i18n();
                    match effect {
                        PreferenceApplyEffect::AppRestartRequired
                        | PreferenceApplyEffect::EngineRestarted
                        | PreferenceApplyEffect::Live => {
                            toast::success(t.t("preferences.save-success-message"), w, cx);
                        }
                    }
                    if matches!(pw_store, Some(risuko_core::slsk_ops::PasswordStore::File)) {
                        toast::warning(t.t("preferences.slsk-password-saved-file"), w, cx);
                    }
                    cx.notify();
                }
                Err(e) => {
                    toast::error(e, w, cx);
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn discard_draft_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(cfg) = self.core.get_config() {
            self.config = cfg;
        }
        self.resync_draft_and_inputs(window, cx);
        cx.notify();
    }

    pub(super) fn execute_reset_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.reset_session().await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(()) => {
                    toast::success(v.core.i18n().t("preferences.save-success-message"), w, cx);
                    (v.on_config_changed)(w, cx);
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    pub(super) fn execute_factory_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.factory_reset().await },
            window,
            cx,
            |v, res, w, cx| match res {
                Ok(()) => {
                    toast::info(v.core.i18n().t("app.update-relaunching"), w, cx);
                    cx.global::<ShellBus>().send(ShellCommand::RestartApp);
                }
                Err(e) => toast::error(e, w, cx),
            },
        );
    }

    pub(super) fn execute_clear_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        spawn_core_result(
            &self.core,
            |c| async move { c.clear_cookie_entries().await },
            window,
            cx,
            |v, res, w, cx| {
                if let Err(e) = res {
                    toast::error(e, w, cx);
                }
                v.load_cookie_entries(w, cx);
            },
        );
    }
}

fn parse_validated_port(
    raw: &str,
    default: u64,
    err_key: &str,
    t: &risuko_core::i18n::I18n,
) -> Result<u64, String> {
    if raw.is_empty() {
        Ok(default)
    } else if is_port_value(raw) {
        Ok(raw.parse::<u64>().unwrap_or(default))
    } else {
        Err(t.t(err_key))
    }
}

fn port_or_num_val(raw: &str, default: u64) -> Value {
    if raw.is_empty() {
        return json!(default);
    }
    if let Ok(n) = raw.parse::<u64>() {
        json!(n)
    } else {
        json!(raw)
    }
}
