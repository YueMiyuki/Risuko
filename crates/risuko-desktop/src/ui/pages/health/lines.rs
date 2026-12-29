use gpui_kit::SharedString;
use risuko_core::logging::LogEntry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Unknown,
}

impl Level {
    pub const ALL: [Self; 6] = [
        Self::Trace,
        Self::Debug,
        Self::Info,
        Self::Warn,
        Self::Error,
        Self::Unknown,
    ];

    fn parse(name: &str) -> Self {
        match name {
            "trace" => Self::Trace,
            "debug" => Self::Debug,
            "info" => Self::Info,
            "warn" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Trace => "health.log-levels.trace",
            Self::Debug => "health.log-levels.debug",
            Self::Info => "health.log-levels.info",
            Self::Warn => "health.log-levels.warn",
            Self::Error => "health.log-levels.error",
            Self::Unknown => "health.log-levels.unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Line {
    pub number: usize,
    pub level: Level,
    pub time: Option<SharedString>,
    pub message: SharedString,
    pub raw: SharedString,
    folded: String,
}

impl From<LogEntry> for Line {
    fn from(entry: LogEntry) -> Self {
        let time = entry.timestamp.map(|stamp| {
            let time = stamp.split_once('T').map(|(_, time)| time);
            let short = time.and_then(|time| time.get(..12));
            SharedString::from(short.unwrap_or(&stamp).to_string())
        });
        Self {
            number: entry.line,
            level: Level::parse(&entry.level),
            time,
            message: entry.message.into(),
            folded: entry.raw.to_lowercase(),
            raw: entry.raw.into(),
        }
    }
}

#[derive(Debug, Default)]
pub struct Filtered {
    pub rows: Vec<usize>,
    pub widest: usize,
}

pub fn filter(lines: &[Line], level: Option<Level>, query: &str) -> Filtered {
    let query = query.trim().to_lowercase();
    let rows: Vec<usize> = (0..lines.len())
        .filter(|&index| {
            let line = &lines[index];
            level.is_none_or(|level| line.level == level)
                && (query.is_empty() || line.folded.contains(&query))
        })
        .collect();
    let cells = |index: usize| -> usize {
        let chars = lines[index].message.chars();
        chars.map(|c| if c < '\u{1100}' { 3 } else { 5 }).sum()
    };
    let widest = (0..rows.len()).max_by_key(|&row| cells(rows[row]));
    Filtered {
        widest: widest.unwrap_or(0),
        rows,
    }
}

#[cfg(test)]
mod tests {
    use risuko_core::logging::LogEntry;

    use super::{filter, Level, Line};

    #[test]
    fn filters_by_level_and_any_part_of_the_line_in_either_case() {
        let line = |level: &str, message: &str| {
            Line::from(LogEntry {
                line: 1,
                timestamp: Some("2026-12-25T09:14:08.346640Z".into()),
                level: level.into(),
                message: message.into(),
                raw: format!("2026-12-25T09:14:08.346640Z {level} {message}"),
            })
        };
        let lines = [line("info", "Listening"), line("error", "404 Not Found")];
        assert_eq!(lines[0].time.as_deref(), Some("09:14:08.346"));
        assert_eq!(filter(&lines, None, " NOT found").rows, [1]);
        assert_eq!(filter(&lines, Some(Level::Info), "").rows, [0]);
        assert_eq!(filter(&lines, Some(Level::Info), "404").rows, [0; 0]);
        assert_eq!(filter(&lines, None, "").widest, 1);
    }
}
