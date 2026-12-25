#[cfg(not(target_os = "android"))]
use std::time::Duration;

#[cfg(not(target_os = "android"))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(not(target_os = "android"))]
use tokio::net::{TcpListener, TcpStream};
#[cfg(not(target_os = "android"))]
use tokio::time::timeout;

#[cfg(not(target_os = "android"))]
const CAPTURE_PATH: &str = "/risuko-ua-capture";

// Opens a page on a local port and reads the browser's name off its request
pub async fn capture_user_agent() -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        Err("Browser User-Agent capture is not supported on Android".to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind localhost listener failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("read local addr failed: {e}"))?
            .port();
        let url = format!("http://127.0.0.1:{port}{CAPTURE_PATH}");
        open::that_detached(&url).map_err(|e| format!("open the browser failed: {e}"))?;
        timeout(Duration::from_secs(60), wait_for_browser(listener))
            .await
            .map_err(|_| "timed out waiting for browser to open the capture URL".to_string())?
    }
}

#[cfg(not(target_os = "android"))]
async fn wait_for_browser(listener: TcpListener) -> Result<String, String> {
    let mut accept_errors = 0u32;
    loop {
        let mut stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                accept_errors += 1;
                if accept_errors >= 5 {
                    return Err(format!("accept failed: {e}"));
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        accept_errors = 0;
        let agent = read_user_agent(&mut stream).await;
        let response = match &agent {
            Some(_) => {
                let body = "<!doctype html><meta charset=utf-8><title>Risuko</title><h1>User-Agent captured</h1><script>setTimeout(()=>window.close(),1500)</script>";
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            }
            None => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
        };
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.shutdown().await;
        if let Some(agent) = agent {
            return Ok(agent);
        }
    }
}

#[cfg(not(target_os = "android"))]
async fn read_user_agent(stream: &mut TcpStream) -> Option<String> {
    let mut head = vec![0u8; 16 * 1024];
    let mut len = 0;
    while len < head.len() {
        let read = timeout(Duration::from_secs(5), stream.read(&mut head[len..])).await;
        let Ok(Ok(n @ 1..)) = read else {
            return None;
        };
        len += n;
        if let Some(end) = head[..len].windows(4).position(|w| w == b"\r\n\r\n") {
            return user_agent_of(&head[..end]);
        }
    }
    None
}

// Only the capture page counts, not the icon the browser asks for beside it
#[cfg(not(target_os = "android"))]
fn user_agent_of(head: &[u8]) -> Option<String> {
    let mut lines = std::str::from_utf8(head).ok()?.split("\r\n");
    let path = lines.next()?.split_whitespace().nth(1)?;
    if !path.starts_with(CAPTURE_PATH) {
        return None;
    }
    lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("user-agent"))
        .map(|(_, value)| value.trim().to_string())
        .filter(|agent| !agent.is_empty())
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capture_user_agent_rejects_missing_ua_and_accepts_large_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(wait_for_browser(listener));

        let mut s1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut r1 = Vec::new();
        s1.read_to_end(&mut r1).await.unwrap();
        assert!(String::from_utf8_lossy(&r1).starts_with("HTTP/1.1 404"));

        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let pad = "x".repeat(6000);
        let req = format!(
            "GET /risuko-ua-capture HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {pad}\r\nUser-Agent: RisukoTest/1.0\r\n\r\n"
        );
        s2.write_all(req.as_bytes()).await.unwrap();
        let mut r2 = Vec::new();
        s2.read_to_end(&mut r2).await.unwrap();
        assert!(String::from_utf8_lossy(&r2).starts_with("HTTP/1.1 200"));

        let ua = task.await.unwrap().unwrap();
        assert_eq!(ua, "RisukoTest/1.0");
    }
}
