use serde_json::{json, Value};
use std::io::Write;
use std::time::{Duration, Instant};

use crate::rpc_client::RpcClient;

const POLL_KEYS: &[&str] = &[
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

pub async fn watch_download(
    client: &RpcClient,
    gid: &str,
    json_output: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let start = Instant::now();
    let mut name_known = false;
    let mut cached_name = String::from("unknown");
    let mut wait = FIRST_POLL_WAIT;
    let mut printed: Option<(Instant, String)> = None;

    loop {
        let with_files = json_output || !name_known;
        let keys: Vec<Value> = POLL_KEYS
            .iter()
            .chain(with_files.then_some(&"files"))
            .map(|k| json!(k))
            .collect();
        let status = client
            .call("risuko.tellStatus", vec![json!(gid), json!(keys)])
            .await?;

        let task_status = status
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        let total: u64 = parse_num(&status, "totalLength");
        let completed: u64 = parse_num(&status, "completedLength");
        let speed: u64 = parse_num(&status, "downloadSpeed");
        if with_files {
            let name = extract_filename(&status, "");
            if !name.is_empty() {
                cached_name = name;
                name_known = true;
            }
        }
        let name = cached_name.clone();

        let last = printed.as_ref().map(|(at, status)| (*at, status.as_str()));
        let now = Instant::now();
        if print_due(last, now, task_status) {
            printed = Some((now, task_status.to_string()));
            if json_output {
                println!("{}", serde_json::to_string(&status)?);
            } else {
                print_progress(&name, task_status, total, completed, speed);
            }
        }

        match task_status {
            "complete" => {
                if !json_output {
                    println!();
                    print_summary(&name, total, start.elapsed());
                    if missing_parts(&status) {
                        println!("  {MISSING_PARTS}");
                    }
                }
                return Ok(());
            }
            "error" => {
                if !json_output {
                    println!();
                }
                let msg = status
                    .get("errorMessage")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown error");
                return Err(format!("Download failed: {}", msg).into());
            }
            "removed" => {
                if !json_output {
                    println!();
                }
                return Err("Download was removed".into());
            }
            _ => {}
        }

        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(POLL_INTERVAL);
    }
}

fn print_due(last: Option<(Instant, &str)>, now: Instant, status: &str) -> bool {
    last.is_none_or(|(at, printed)| printed != status || now.duration_since(at) >= POLL_INTERVAL)
}

pub const MISSING_PARTS: &str = "Some parts are missing: the server did not send them";

pub fn missing_parts(status: &Value) -> bool {
    status.get("missingParts").and_then(Value::as_bool) == Some(true)
}

pub fn parse_num(val: &Value, key: &str) -> u64 {
    val.get(key)
        .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()))
        .unwrap_or(0)
}

pub fn extract_filename(status: &Value, fallback: &str) -> String {
    status
        .get("files")
        .and_then(|f| f.as_array())
        .and_then(|arr| arr.first())
        .and_then(|f| f.get("path"))
        .and_then(|p| p.as_str())
        .and_then(|p| {
            std::path::Path::new(p)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
        })
        .map(|n| n.strip_suffix(".part").unwrap_or(&n).to_string())
        .unwrap_or_else(|| fallback.into())
}

fn print_progress(name: &str, status: &str, total: u64, completed: u64, speed: u64) {
    let pct = if total > 0 {
        (completed as f64 / total as f64) * 100.0
    } else {
        0.0
    };

    let bar_width = 30;
    let filled = if total > 0 {
        ((completed as f64 / total as f64 * bar_width as f64) as usize).min(bar_width)
    } else {
        0
    };
    let empty = bar_width - filled;

    let eta = if speed > 0 && total > completed {
        let remaining = total - completed;
        let secs = remaining / speed;
        format_duration(Duration::from_secs(secs))
    } else {
        "-".to_string()
    };

    let display_name = if name.chars().count() > 30 {
        let truncated: String = name.chars().take(27).collect();
        format!("{}...", truncated)
    } else {
        name.to_string()
    };

    print!(
        "\r{} [{}{}] {:>5.1}%  {}  ETA: {}  [{}]",
        display_name,
        "█".repeat(filled),
        "░".repeat(empty),
        pct,
        format_size_speed(speed),
        eta,
        status,
    );
    let _ = std::io::stdout().flush();
}

fn print_summary(name: &str, total: u64, elapsed: Duration) {
    let avg_speed = if elapsed.as_secs() > 0 {
        total / elapsed.as_secs()
    } else {
        total
    };

    println!("Download complete: {}", name);
    println!(
        "  Size: {}  Time: {}  Avg speed: {}",
        format_size(total),
        format_duration(elapsed),
        format_size_speed(avg_speed),
    );
}

pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = 1024 * KB;
    const GB: u64 = 1024 * MB;
    const TB: u64 = 1024 * GB;

    if bytes >= TB {
        format!("{:.1} TB", bytes as f64 / TB as f64)
    } else if bytes >= GB {
        format!("{:.1} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{} B", bytes)
    }
}

pub fn format_size_speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        return "-".to_string();
    }
    format!("{}/s", format_size(bytes_per_sec))
}

pub fn format_duration(d: Duration) -> String {
    let secs = d.as_secs();
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let s = secs % 60;
    if hours > 0 {
        format!("{:02}:{:02}:{:02}", hours, mins, s)
    } else {
        format!("{:02}:{:02}", mins, s)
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
        let client = RpcClient::new_with_host("127.0.0.1", port, None);
        let start = Instant::now();
        watch_download(&client, "g", true).await.unwrap();
        assert!(start.elapsed() < Duration::from_millis(800));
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
