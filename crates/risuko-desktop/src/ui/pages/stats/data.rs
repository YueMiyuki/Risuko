use risuko_core::i18n::ltr_value;
use risuko_core::stats_timeline::{received_breakdown, StatsPeriodBucket, StatsPreset};
use risuko_core::utils::calendar::{clock_text, read_clock, short_day, short_range, short_time};
use risuko_core::utils::downsample::bucket_by_time;
use risuko_core::utils::format::epoch_to_year_month;
use risuko_engine::engine::stats::{
    DownloadStatsQuery, DownloadStatsView, ProtocolTotal, SpeedPoint,
};

const MAX_SPEED_POINTS: usize = 1000;
const SPEED_STEP_SECONDS: f64 = 60.;
const TIME_MARKS: u32 = 5;
const DAY: i64 = 24 * 60 * 60;
// Fewer say nothing about how the speed went
const LEAST_SPEEDS: usize = 3;

// How the page writes dates
#[derive(Clone, Default)]
pub struct Dates {
    pub is_24h: bool,
    pub locale: String,
}

impl Dates {
    fn moment(&self, at: i64) -> String {
        ltr_value(&self.locale, &short_time(at.max(0) as u64, self.is_24h))
    }

    fn day(&self, at: i64) -> String {
        ltr_value(&self.locale, &short_day(at.max(0) as u64))
    }

    // An hour follows the chosen clock
    fn period(&self, label: &str) -> String {
        let hour = label.contains(':').then(|| read_clock(label)).flatten();
        let text = hour.map(|(hour, minute)| clock_text(hour, minute, self.is_24h));
        ltr_value(&self.locale, text.as_deref().unwrap_or(label))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Range {
    Last(StatsPreset),
    Between(u64, u64),
}

impl Range {
    pub fn bounds(self, now: i64) -> (i64, i64) {
        match self {
            Self::Last(preset) => (now - length(preset), now),
            Self::Between(a, b) => (a.min(b) as i64, a.max(b) as i64),
        }
    }

    pub fn query(start: i64, end: i64) -> DownloadStatsQuery {
        DownloadStatsQuery {
            start,
            end,
            start_month: epoch_to_year_month(start),
            end_month: epoch_to_year_month(end),
        }
    }
}

fn length(preset: StatsPreset) -> i64 {
    match preset {
        StatsPreset::Day => DAY,
        StatsPreset::Week => 7 * DAY,
        StatsPreset::Month => 30 * DAY,
        StatsPreset::SixMonths => 183 * DAY,
        StatsPreset::Year => 365 * DAY,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    Overall,
    Protocol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Down,
    Up,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    Down,
    Up,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Lines,
    Bars,
}

pub struct Trace {
    // None is everything together
    pub protocol: Option<String>,
    pub way: Way,
    pub values: Vec<u64>,
    pub peak: u64,
}

pub struct Stop {
    // Where it lies between the start and the end of the chart, 0 to 1
    pub at: f32,
    pub title: String,
}

pub struct Series {
    pub form: Form,
    pub stops: Vec<Stop>,
    pub traces: Vec<Trace>,
    pub marks: Vec<(f32, String)>,
    pub max: u64,
}

impl Default for Series {
    fn default() -> Self {
        Self {
            form: Form::Lines,
            stops: Vec::new(),
            traces: Vec::new(),
            marks: Vec::new(),
            max: 0,
        }
    }
}

#[derive(Default)]
struct Speeds {
    down: Vec<u64>,
    up: Vec<u64>,
}

impl Speeds {
    fn zeroed(len: usize) -> Self {
        Self {
            down: vec![0; len],
            up: vec![0; len],
        }
    }

    fn add(&mut self, at: usize, down: u64, up: u64) {
        self.down[at] = self.down[at].max(down);
        self.up[at] = self.up[at].max(up);
    }

    fn of(&self, way: Way) -> &[u64] {
        match way {
            Way::Down => &self.down,
            Way::Up => &self.up,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Peak {
    speed: u64,
    at: i64,
}

pub struct Stats {
    dates: Dates,
    start: i64,
    end: i64,
    // What the received numbers cover, whole months for long ranges
    covered: (i64, i64),
    times: Vec<i64>,
    overall: Speeds,
    protocols: Vec<(String, Speeds)>,
    buckets: Vec<StatsPeriodBucket>,
    pub totals: Vec<ProtocolTotal>,
    pub received: u64,
    peak_down: Option<Peak>,
    peak_up: Option<Peak>,
}

fn peak_of(speed: &[SpeedPoint], way: Way) -> Option<Peak> {
    let sum = |point: &SpeedPoint| {
        let each = point.protocols.iter().map(|p| match way {
            Way::Down => p.download_speed,
            Way::Up => p.upload_speed,
        });
        Peak {
            speed: each.fold(0, u64::saturating_add),
            at: point.minute,
        }
    };
    let peaks = speed.iter().map(sum).filter(|peak| peak.speed > 0);
    peaks.reduce(|best, next| if next.speed > best.speed { next } else { best })
}

fn speeds(speed: &[SpeedPoint]) -> (Vec<i64>, Speeds, Vec<(String, Speeds)>) {
    let points: Vec<&SpeedPoint> = speed.iter().collect();
    let buckets = bucket_by_time(&points, MAX_SPEED_POINTS, SPEED_STEP_SECONDS, |p| {
        p.minute as f64
    });
    let mut overall = Speeds::zeroed(buckets.len());
    let mut protocols = std::collections::BTreeMap::<&str, Speeds>::new();
    for (index, bucket) in buckets.iter().enumerate() {
        for point in &bucket.items {
            let (mut down, mut up) = (0u64, 0u64);
            for p in &point.protocols {
                down = down.saturating_add(p.download_speed);
                up = up.saturating_add(p.upload_speed);
                protocols
                    .entry(&p.protocol)
                    .or_insert_with(|| Speeds::zeroed(buckets.len()))
                    .add(index, p.download_speed, p.upload_speed);
            }
            overall.add(index, down, up);
        }
    }
    let times = buckets.iter().map(|b| b.time.round() as i64).collect();
    let named = protocols.into_iter();
    let protocols = named.map(|(name, speeds)| (name.to_string(), speeds));
    (times, overall, protocols.collect())
}

impl Stats {
    pub fn new(view: &DownloadStatsView, start: i64, end: i64, dates: Dates) -> Self {
        let mut received = received_breakdown(view, start, end);
        for bucket in &mut received.buckets {
            bucket.label = dates.period(&bucket.label);
        }
        let (times, overall, mut protocols) = speeds(&view.speed);
        let order = |name: &str| {
            let totals = received.protocol_totals.iter();
            totals
                .map(|t| t.protocol.as_str())
                .position(|p| p == name)
                .unwrap_or(usize::MAX)
        };
        protocols.sort_by_key(|(name, _)| order(name));
        let mut totals = received.protocol_totals;
        totals.retain(|total| total.received_bytes > 0);
        Self {
            dates,
            start,
            end,
            covered: (received.start, received.end),
            times,
            overall,
            protocols,
            buckets: received.buckets,
            received: totals
                .iter()
                .map(|t| t.received_bytes)
                .fold(0, u64::saturating_add),
            totals,
            peak_down: peak_of(&view.speed, Way::Down),
            peak_up: peak_of(&view.speed, Way::Up),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.received == 0 && self.peak_down.is_none() && self.peak_up.is_none()
    }

    pub fn covered(&self) -> String {
        let (start, end) = self.covered;
        let range = short_range(start.max(0) as u64, end.max(0) as u64);
        ltr_value(&self.dates.locale, &range)
    }

    pub fn has_few_speeds(&self) -> bool {
        self.times.len() < LEAST_SPEEDS
    }

    // The highest speed and when it was
    pub fn peak(&self, way: Way) -> (u64, String) {
        let peak = match way {
            Way::Down => self.peak_down,
            Way::Up => self.peak_up,
        };
        peak.map_or_else(Default::default, |peak| {
            (peak.speed, self.dates.moment(peak.at))
        })
    }

    // The hour, day or month that brought the most
    pub fn busiest(&self) -> Option<(&str, u64)> {
        let buckets = self.buckets.iter().filter(|bucket| bucket.total > 0);
        let best = buckets.max_by_key(|bucket| bucket.total)?;
        Some((&best.label, best.total))
    }

    pub fn speed_series(&self, split: Split, direction: Direction) -> Series {
        let ways: &[Way] = match direction {
            Direction::Down => &[Way::Down],
            Direction::Up => &[Way::Up],
            Direction::Both => &[Way::Down, Way::Up],
        };
        let groups: Vec<(Option<&String>, &Speeds)> = match split {
            Split::Overall => vec![(None, &self.overall)],
            Split::Protocol => {
                let named = self.protocols.iter();
                named.map(|(name, speeds)| (Some(name), speeds)).collect()
            }
        };
        let mut traces = Vec::new();
        for (protocol, speeds) in groups {
            for &way in ways {
                let values = speeds.of(way);
                let peak = values.iter().copied().max().unwrap_or(0);
                if peak > 0 {
                    traces.push(Trace {
                        protocol: protocol.cloned(),
                        way,
                        values: values.to_vec(),
                        peak,
                    });
                }
            }
        }
        let span = (self.end - self.start).max(1) as f32;
        let at = |time: i64| ((time - self.start) as f32 / span).clamp(0., 1.);
        let stops = self.times.iter().map(|&time| Stop {
            at: at(time),
            title: self.dates.moment(time),
        });
        let marks = (0..TIME_MARKS).map(|i| {
            let share = i as f32 / (TIME_MARKS - 1) as f32;
            let time = self.start + (f64::from(span) * f64::from(share)) as i64;
            let text = if self.end - self.start > 2 * DAY {
                self.dates.day(time)
            } else {
                self.dates.moment(time)
            };
            (share, text)
        });
        Series {
            form: Form::Lines,
            stops: stops.collect(),
            max: traces.iter().map(|t| t.peak).max().unwrap_or(0),
            traces,
            marks: marks.collect(),
        }
    }

    pub fn volume_series(&self) -> Series {
        let count = self.buckets.len().max(1) as f32;
        let center = |index: usize| (index as f32 + 0.5) / count;
        let traces = self.totals.iter().map(|total| {
            let of = |bucket: &StatsPeriodBucket| {
                let found = bucket.protocols.iter();
                let mut found = found.filter(|p| p.protocol == total.protocol);
                found.next().map_or(0, |p| p.received_bytes)
            };
            let values: Vec<u64> = self.buckets.iter().map(of).collect();
            Trace {
                protocol: Some(total.protocol.clone()),
                way: Way::Down,
                peak: values.iter().copied().max().unwrap_or(0),
                values,
            }
        });
        let labelled = self.buckets.iter().enumerate();
        Series {
            form: Form::Bars,
            stops: labelled
                .clone()
                .map(|(i, bucket)| Stop {
                    at: center(i),
                    title: bucket.label.clone(),
                })
                .collect(),
            traces: traces.collect(),
            marks: labelled
                .map(|(i, bucket)| (center(i), bucket.label.clone()))
                .collect(),
            max: self.buckets.iter().map(|b| b.total).max().unwrap_or(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use risuko_engine::engine::stats::ProtocolSpeedPoint;

    use super::*;

    fn point(minute: i64, speeds: &[(&str, u64, u64)]) -> SpeedPoint {
        let protocols = speeds
            .iter()
            .map(|&(protocol, down, up)| ProtocolSpeedPoint {
                protocol: protocol.to_string(),
                download_speed: down,
                upload_speed: up,
                received_bytes: down,
                samples: 1,
            });
        SpeedPoint {
            minute,
            protocols: protocols.collect(),
        }
    }

    #[test]
    fn long_ranges_keep_peaks_and_gaps_drop_to_zero() {
        let many: Vec<_> = (0..5000)
            .map(|i| point(i * 60, &[("ftp", 2, 1), ("http", i as u64, 3)]))
            .collect();
        let (times, overall, protocols) = speeds(&many);
        assert_eq!(times.len(), MAX_SPEED_POINTS);
        assert_eq!((overall.down[0], overall.up[0]), (6, 4));
        assert_eq!(protocols[1].1.down[999], 4999);

        let apart = [point(0, &[("http", 7, 0)]), point(6000, &[("ftp", 9, 0)])];
        let (times, overall, _) = speeds(&apart);
        assert_eq!(times, [0, 60, 5940, 6000]);
        assert_eq!(overall.down, [7, 0, 0, 9]);
    }

    #[test]
    fn lines_follow_the_split_and_the_direction() {
        let view = DownloadStatsView {
            monthly: Vec::new(),
            speed: vec![point(60, &[("ftp", 50, 0), ("torrent", 0, 10)])],
            protocol_totals: Vec::new(),
        };
        let stats = Stats::new(&view, 0, 3600, Dates::default());
        let lines = |split, direction| {
            let series = stats.speed_series(split, direction);
            let names = series.traces.into_iter();
            names.map(|t| (t.protocol, t.way)).collect::<Vec<_>>()
        };
        assert_eq!(
            lines(Split::Protocol, Direction::Up),
            [(Some("torrent".to_string()), Way::Up)]
        );
        assert_eq!(
            lines(Split::Overall, Direction::Both),
            [(None, Way::Down), (None, Way::Up)]
        );
        assert_eq!(stats.peak(Way::Down).0, 50);
    }
}
