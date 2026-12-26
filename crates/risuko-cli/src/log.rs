use risuko_cli::note;

struct SimpleStderrSubscriber {
    default_level: tracing::metadata::LevelFilter,
    targets: Vec<(String, tracing::metadata::LevelFilter)>,
}

impl SimpleStderrSubscriber {
    fn from_spec(spec: &str) -> Self {
        let mut default_level = tracing::metadata::LevelFilter::WARN;
        let mut targets = Vec::new();
        for part in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((target, lvl)) = part.split_once('=') {
                if let Some(level) = parse_level_filter(lvl) {
                    targets.push((target.trim().to_string(), level));
                }
            } else if let Some(level) = parse_level_filter(part) {
                default_level = level;
            }
        }
        targets.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
        Self {
            default_level,
            targets,
        }
    }

    fn level_for(&self, target: &str) -> tracing::metadata::LevelFilter {
        for (prefix, level) in &self.targets {
            if target == prefix
                || target
                    .strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.starts_with("::"))
            {
                return *level;
            }
        }
        self.default_level
    }
}

fn parse_level_filter(raw: &str) -> Option<tracing::metadata::LevelFilter> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Some(tracing::metadata::LevelFilter::OFF),
        "error" => Some(tracing::metadata::LevelFilter::ERROR),
        "warn" | "warning" => Some(tracing::metadata::LevelFilter::WARN),
        "info" => Some(tracing::metadata::LevelFilter::INFO),
        "debug" => Some(tracing::metadata::LevelFilter::DEBUG),
        "trace" => Some(tracing::metadata::LevelFilter::TRACE),
        _ => None,
    }
}

struct FieldFmt(String);

impl tracing::field::Visit for FieldFmt {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write as _;
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = write!(self.0, "{}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.0.push_str(value);
        } else {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            self.0.push_str(field.name());
            self.0.push('=');
            self.0.push_str(value);
        }
    }
}

impl tracing::Subscriber for SimpleStderrSubscriber {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= self.level_for(metadata.target())
    }

    fn register_callsite(
        &self,
        metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if self.enabled(metadata) {
            tracing::subscriber::Interest::always()
        } else {
            tracing::subscriber::Interest::never()
        }
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let meta = event.metadata();
        if !self.enabled(meta) {
            return;
        }
        let mut fmt = FieldFmt(String::new());
        event.record(&mut fmt);
        note!("{} {}: {}", meta.level(), meta.target(), fmt.0);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

pub fn init(default_level: &str) {
    let spec = std::env::var("RUST_LOG").unwrap_or_else(|_| default_level.to_string());
    let _ = tracing::subscriber::set_global_default(SimpleStderrSubscriber::from_spec(&spec));
}
