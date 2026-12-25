use super::*;

impl TaskManager {
    pub async fn change_global_option(&self, opts: Map<String, Value>) {
        // Only an RPC caller is ever refused
        let _ = self.write_global_options(opts, false).await;
    }

    pub async fn change_global_option_over_rpc(
        &self,
        opts: Map<String, Value>,
    ) -> Result<(), &'static str> {
        self.write_global_options(opts, true).await
    }

    async fn write_global_options(
        &self,
        opts: Map<String, Value>,
        keep_slsk_route: bool,
    ) -> Result<(), &'static str> {
        let touches_limits = [
            "max-overall-download-limit",
            "max-overall-upload-limit",
            "bt-upload-rate-limit",
        ]
        .iter()
        .any(|key| opts.contains_key(*key));

        let touches_doh = opts.keys().any(|k| k.starts_with("doh-"));
        let touches_proxy = ["all-proxy", "no-proxy"]
            .iter()
            .any(|key| opts.contains_key(*key));

        let touches_conns = opts.contains_key("bt-max-connections");
        let touches_ed2k_servers = opts.contains_key("ed2k-server");
        let touches_slsk = opts
            .keys()
            .any(|key| key.starts_with("slsk-") || key.starts_with("p2p-"));
        let mut max_connections = None;
        {
            let mut options = self.options.write().await;
            // Checked under the lock that writes, so Soulseek cannot be set up in between
            if let Some(key) = keep_slsk_route
                .then(|| moved_slsk_route(&options, &opts))
                .flatten()
            {
                return Err(key);
            }
            for (k, v) in opts {
                options.set(k, v);
            }
            if touches_conns {
                max_connections = Some(options.bt_max_connections());
            }
            if touches_ed2k_servers {
                if let Some(uploader) = self.ed2k_upload.read().uploader() {
                    uploader.set_servers(crate::engine::ed2k::server_list::server_list(
                        &options.ed2k_servers(),
                    ));
                }
            }
            if touches_doh {
                crate::engine::dns::apply_from_options(&options.global);
            }
            // Pooled connections were opened under the old resolver or proxy
            if touches_doh || touches_proxy {
                self.http_clients.clear();
            }
            if touches_limits {
                self.apply_global_limits(&options);
            }
        }
        if touches_slsk {
            self.slsk.apply().await;
        }
        if let Some(max) = max_connections {
            if let Some(engine) = self.torrent_engine.read().await.as_ref() {
                engine.set_max_connections(Some(max));
            }
        }
        Ok(())
    }

    fn apply_global_limits(&self, options: &EngineOptions) {
        self.global_speed_limiter
            .set_limit(options.max_overall_download_limit());
        self.global_upload_limiter
            .set_limit(options.effective_bt_upload_limit());
    }

    pub async fn get_option(&self, gid: &str) -> Result<Value, String> {
        let tasks = self.tasks.read().await;
        self.tasks
            .find_task(&tasks, gid)
            .map(|t| Value::Object(t.options.clone()))
            .ok_or_else(|| format!("GID {} not found", gid))
    }

    pub async fn effective_options(&self, options: &Map<String, Value>) -> Map<String, Value> {
        self.options.read().await.merge_task_options(options)
    }

    pub async fn get_global_option(&self) -> Value {
        Value::Object(self.options.read().await.global.clone())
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
        self.edit_routing_rules(|rules| {
            rules.push(rule.clone());
            Ok(())
        })
        .await?;
        Ok(rule)
    }

    pub async fn update_routing_rule(&self, rule: TaskRoutingRule) -> Result<(), String> {
        self.edit_routing_rules(|rules| {
            let at = rule_position(rules, &rule.id)?;
            rules[at] = rule;
            Ok(())
        })
        .await
    }

    pub async fn remove_routing_rule(&self, id: &str) -> Result<(), String> {
        self.edit_routing_rules(|rules| {
            let at = rule_position(rules, id)?;
            rules.remove(at);
            Ok(())
        })
        .await
    }

    async fn edit_routing_rules(
        &self,
        edit: impl FnOnce(&mut Vec<TaskRoutingRule>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut options = self.options.write().await;
        let mut rules = options.task_routing_rules();
        edit(&mut rules)?;
        let value = serde_json::to_value(rules)
            .map_err(|e| format!("Failed to serialize routing rules: {e}"))?;
        options.set("task-routing-rules".to_string(), value);
        Ok(())
    }

    pub async fn preview_routing(&self, filename: &str) -> crate::engine::routing::RoutingDecision {
        let options = self.options.read().await;
        let raw_dir = options.dir();
        let rules = options.task_routing_rules();
        let file_category_dirs = options.file_category_dirs();
        drop(options);
        resolve_routing(
            &rules,
            without_part_suffix(filename),
            &raw_dir,
            &file_category_dirs,
        )
    }
}

fn rule_position(rules: &[TaskRoutingRule], id: &str) -> Result<usize, String> {
    rules
        .iter()
        .position(|rule| rule.id == id)
        .ok_or_else(|| "Rule not found".to_string())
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
