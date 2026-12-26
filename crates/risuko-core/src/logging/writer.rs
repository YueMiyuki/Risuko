use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::thread::JoinHandle;

use super::names::is_iso_date;

const KEPT_FILES: usize = 14;
const CHANNEL_CAPACITY: usize = 1024;

enum Message {
    Write(Vec<u8>),
    Shutdown,
}

// Dropping it writes out what is still queued
pub struct LogGuard {
    sender: SyncSender<Message>,
    worker: Option<JoinHandle<()>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        let _ = self.sender.send(Message::Shutdown);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Clone)]
pub(super) struct LogSender(SyncSender<Message>);

// One event, sent whole so that lines of different threads do not mix
pub(super) struct EventWriter {
    sender: SyncSender<Message>,
    line: Vec<u8>,
}

impl Write for EventWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.line.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        if !self.line.is_empty() {
            let line = std::mem::take(&mut self.line);
            // A slow disk loses lines rather than stalling a download
            let _ = self.sender.try_send(Message::Write(line));
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogSender {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter {
            sender: self.0.clone(),
            line: Vec::with_capacity(256),
        }
    }
}

fn current_utc_date() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

struct DailyFile {
    dir: PathBuf,
    date: String,
    file: File,
}

impl DailyFile {
    fn open(dir: &Path, date: String) -> std::io::Result<Self> {
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(format!("risuko.{date}.log")))?;
        prune(dir);
        Ok(Self {
            dir: dir.to_path_buf(),
            date,
            file,
        })
    }

    fn run(mut self, messages: &Receiver<Message>) {
        while let Ok(Message::Write(line)) = messages.recv() {
            let today = current_utc_date();
            if today != self.date {
                if let Ok(next) = Self::open(&self.dir, today) {
                    self = next;
                }
            }
            let _ = self.file.write_all(&line);
        }
        let _ = self.file.flush();
    }
}

fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dated: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let date = name.strip_prefix("risuko.")?.strip_suffix(".log")?;
            is_iso_date(date).then(|| (date.to_string(), entry.path()))
        })
        .collect();
    dated.sort();
    let surplus = dated.len().saturating_sub(KEPT_FILES);
    for (_, path) in dated.into_iter().take(surplus) {
        let _ = std::fs::remove_file(path);
    }
}

pub(super) fn start(dir: &Path) -> std::io::Result<(LogSender, LogGuard)> {
    let file = DailyFile::open(dir, current_utc_date())?;
    let (sender, messages) = sync_channel(CHANNEL_CAPACITY);
    let worker = std::thread::Builder::new()
        .name("risuko-log-writer".into())
        .spawn(move || file.run(&messages))?;
    let guard = LogGuard {
        sender: sender.clone(),
        worker: Some(worker),
    };
    Ok((LogSender(sender), guard))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::fmt::MakeWriter as _;

    #[test]
    fn writes_flushes_and_prunes_old_files() {
        let dir = tempfile::tempdir().unwrap();
        for day in 1..=16u32 {
            let name = format!("risuko.2020-01-{day:02}.log");
            std::fs::write(dir.path().join(name), "old\n").unwrap();
        }

        let (sender, guard) = start(dir.path()).unwrap();
        sender
            .make_writer()
            .write_all(b"2026-12-08T10:00:00Z  INFO hello\n")
            .unwrap();
        drop(guard);

        let today = dir
            .path()
            .join(format!("risuko.{}.log", current_utc_date()));
        assert!(std::fs::read_to_string(today).unwrap().contains("hello"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), KEPT_FILES);
        assert!(!dir.path().join("risuko.2020-01-03.log").exists());
    }
}
