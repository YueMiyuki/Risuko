use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::output::{self, number, text, StatusLine};
use crate::rpc_client::RpcClient;
use crate::{say, CliResult};

const POLL_KEYS: [&str; 8] = [
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "downloadSpeed",
    "uploadSpeed",
    "errorMessage",
    "missingParts",
];

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const FIRST_POLL_WAIT: Duration = Duration::from_millis(20);

pub async fn watch_download(client: &RpcClient, gid: &str, json_output: bool) -> CliResult {
    let start = Instant::now();
    let mut name: Option<String> = None;
    let mut looks = Looks::new();
    let mut printed: Option<(Instant, String)> = None;
    let mut line = StatusLine::new(std::io::stdout());

    loop {
        let mut keys = POLL_KEYS.to_vec();
        if json_output {
            keys.push("files");
        } else if name.is_none() {
            keys.extend(["files", "bittorrent"]);
        }
        let params = vec![json!(gid), json!(keys)];
        let status = client.call("risuko.tellStatus", params).await?;
        let state = text(&status, "status", "unknown");
        if name.is_none() {
            name = output::task_name(&status);
        }
        let shown = name.as_deref().unwrap_or("unknown");

        let last = printed.as_ref().map(|(at, state)| (*at, state.as_str()));
        let now = Instant::now();
        if print_due(last, now, state) {
            printed = Some((now, state.to_string()));
            if json_output {
                say!("{status}");
            } else {
                line.show(&progress_line(shown, state, &status));
            }
        }

        match state {
            "complete" => {
                if !json_output {
                    line.end();
                    print_summary(shown, number(&status, "totalLength"), start.elapsed());
                    output::warn_if_missing_parts(&status, "  ");
                }
                return Ok(());
            }
            "error" => {
                line.end();
                let message = text(&status, "errorMessage", "Unknown error");
                return Err(format!("Download failed: {message}").into());
            }
            "removed" => {
                line.end();
                return Err("Download was removed".into());
            }
            _ => {}
        }

        tokio::time::sleep(looks.next(&status)).await;
    }
}

struct Looks {
    wait: Duration,
    had_rest: bool,
}

impl Looks {
    fn new() -> Self {
        Self {
            wait: FIRST_POLL_WAIT,
            had_rest: false,
        }
    }

    // Looks again when the rest should have arrived and soon after it has, so the end is noticed at once
    fn next(&mut self, status: &Value) -> Duration {
        let rest = number(status, "totalLength").saturating_sub(number(status, "completedLength"));
        let speed = number(status, "downloadSpeed");
        let left = (rest > 0 && speed > 0)
            .then(|| Duration::from_secs_f64(rest as f64 / speed as f64))
            .filter(|left| *left < self.wait);
        if left.is_some() || (rest == 0 && self.had_rest) {
            self.wait = FIRST_POLL_WAIT;
        }
        self.had_rest = rest > 0;
        left.map_or_else(
            || {
                let next = (self.wait * 2).min(POLL_INTERVAL);
                std::mem::replace(&mut self.wait, next)
            },
            |left| left.max(FIRST_POLL_WAIT),
        )
    }
}

fn print_due(last: Option<(Instant, &str)>, now: Instant, state: &str) -> bool {
    last.is_none_or(|(at, printed)| printed != state || now.duration_since(at) >= POLL_INTERVAL)
}

fn progress_line(name: &str, state: &str, status: &Value) -> String {
    const BAR: usize = 30;
    let total = number(status, "totalLength");
    let completed = number(status, "completedLength");
    let speed = number(status, "downloadSpeed");
    let done = if total > 0 {
        completed as f64 / total as f64
    } else {
        0.0
    };
    let filled = ((done * BAR as f64) as usize).min(BAR);
    let eta = if speed > 0 && total > completed {
        duration(Duration::from_secs((total - completed) / speed))
    } else {
        "-".to_string()
    };
    format!(
        "{} [{}{}] {:>5.1}%  {}  ETA: {}  [{}]",
        output::shortened(name, 30),
        "█".repeat(filled),
        "░".repeat(BAR - filled),
        done * 100.0,
        output::speed(speed),
        eta,
        state,
    )
}

fn print_summary(name: &str, total: u64, elapsed: Duration) {
    let average = (total as f64 / elapsed.as_secs_f64().max(0.001)) as u64;
    say!("Download complete: {name}");
    say!(
        "  Size: {}  Time: {}  Avg speed: {}",
        output::size(total),
        duration(elapsed),
        output::speed(average),
    );
}

fn duration(time: Duration) -> String {
    let secs = time.as_secs();
    let (hours, mins, secs) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if hours > 0 {
        format!("{hours:02}:{mins:02}:{secs:02}")
    } else {
        format!("{mins:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn serve_statuses(statuses: &'static [&'static str]) -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            for status in statuses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"}") {
                    let mut chunk = [0u8; 1024];
                    let read = socket.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        break;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                let body = json!({"jsonrpc": "2.0", "id": 1, "result": {"status": status}});
                let body = body.to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        port
    }

    #[tokio::test]
    async fn a_download_that_ends_quickly_is_reported_quickly() {
        let port = serve_statuses(&["active", "complete"]).await;
        let client = RpcClient::new("127.0.0.1", port, None);
        let start = Instant::now();
        watch_download(&client, "g", true).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(800));
    }

    #[test]
    fn the_next_look_comes_when_the_rest_should_be_there() {
        let status = |completed: u64, speed: u64| json!({"totalLength": "1000", "completedLength": completed.to_string(), "downloadSpeed": speed.to_string()});
        let mut looks = Looks {
            wait: POLL_INTERVAL,
            had_rest: false,
        };
        assert_eq!(looks.next(&status(0, 100)), POLL_INTERVAL);
        assert_eq!(looks.next(&status(950, 0)), POLL_INTERVAL);
        // being checked, or seeding for hours
        for wait in [20, 40, 80, 160, 320, 640, 1000, 1000] {
            let wait = Duration::from_millis(wait);
            assert_eq!(looks.next(&status(1000, 100)), wait);
        }
        assert_eq!(looks.next(&status(970, 100)), Duration::from_millis(300));
        assert_eq!(looks.next(&status(970, 0)), FIRST_POLL_WAIT);
    }

    #[test]
    fn faster_polls_print_only_once_a_second_or_on_a_new_status() {
        let start = Instant::now();
        let soon = start + FIRST_POLL_WAIT;
        assert!(print_due(None, start, "active"));
        assert!(!print_due(Some((start, "active")), soon, "active"));
        assert!(print_due(Some((start, "active")), soon, "complete"));
        assert!(print_due(
            Some((start, "active")),
            start + POLL_INTERVAL,
            "active"
        ));
    }
}
