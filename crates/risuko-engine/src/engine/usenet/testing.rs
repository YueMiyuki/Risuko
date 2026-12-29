use std::collections::HashMap;
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::credentials::{ResolveFuture, UsenetCredentialResolver, UsenetCredentials};
use super::profile::UsenetProviderProfile;

pub(super) type Stream = BufReader<TcpStream>;

// Decodes to "A"
pub(super) const ARTICLE: &[u8] = b"=ybegin line=128 size=1 name=x\r\nk\r\n=yend size=1\r\n";

pub(super) fn profile(id: &str, port: u16, priority: i32) -> UsenetProviderProfile {
    UsenetProviderProfile {
        id: id.into(),
        name: id.into(),
        host: "127.0.0.1".into(),
        port,
        security_mode: "plain".into(),
        enabled: true,
        priority,
        max_connections: 1,
        allow_plain: true,
        deleted_at: None,
        updated_at: None,
    }
}

// Knows "user-<profile>" with the password "secret" and counts the questions
#[derive(Default)]
pub(super) struct Logins {
    pub(super) asked: Mutex<Vec<String>>,
}

impl Logins {
    pub(super) fn asked_for(&self, profile_id: &str) -> usize {
        self.asked
            .lock()
            .iter()
            .filter(|id| *id == profile_id)
            .count()
    }
}

impl UsenetCredentialResolver for Logins {
    fn resolve<'a>(&'a self, profile_id: &'a str) -> ResolveFuture<'a> {
        Box::pin(async move {
            self.asked.lock().push(profile_id.to_string());
            Ok(Some(UsenetCredentials {
                username: Some(format!("user-{profile_id}")),
                password: Some("secret".into()),
            }))
        })
    }
}

pub(super) async fn listen() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

pub(super) async fn say(stream: &mut Stream, text: &str) {
    stream.get_mut().write_all(text.as_bytes()).await.unwrap();
}

pub(super) async fn read_command(stream: &mut Stream) -> String {
    let mut line = String::new();
    let read = stream.read_line(&mut line).await.unwrap();
    assert_ne!(read, 0, "client closed the fake NNTP connection early");
    line.trim_end().to_string()
}

pub(super) async fn greet(listener: &TcpListener, greeting: &str) -> Stream {
    let mut stream = BufReader::new(listener.accept().await.unwrap().0);
    say(&mut stream, &format!("{greeting}\r\n")).await;
    stream
}

// Accepts a connection and lets the profile's login in
pub(super) async fn login(listener: &TcpListener, profile_id: &str) -> Stream {
    let mut stream = greet(listener, "200 ready").await;
    answer_login(&mut stream, profile_id).await;
    stream
}

pub(super) async fn answer_login(stream: &mut Stream, profile_id: &str) {
    let user = read_command(stream).await;
    assert_eq!(user, format!("AUTHINFO USER user-{profile_id}"));
    say(stream, "381 password required\r\n").await;
    assert_eq!(read_command(stream).await, "AUTHINFO PASS secret");
    say(stream, "281 authenticated\r\n").await;
}

pub(super) async fn send_article(stream: &mut Stream, body: &[u8]) {
    let mut answer = b"220 article follows\r\n".to_vec();
    answer.extend_from_slice(body);
    answer.extend_from_slice(b".\r\n");
    stream.get_mut().write_all(&answer).await.unwrap();
}

pub(super) async fn serve(stream: &mut Stream, ids: &[&str]) {
    for id in ids {
        assert_eq!(read_command(stream).await, format!("ARTICLE <{id}>"));
        send_article(stream, ARTICLE).await;
    }
}

// Answers logins and every article command until the client goes
pub(super) async fn serve_all(mut stream: Stream) {
    let mut line = String::new();
    while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
        let answer: &[u8] = if line.starts_with("AUTHINFO USER") {
            b"381 password required\r\n"
        } else if line.starts_with("AUTHINFO PASS") {
            b"281 authenticated\r\n"
        } else {
            line.clear();
            send_article(&mut stream, ARTICLE).await;
            continue;
        };
        line.clear();
        if stream.get_mut().write_all(answer).await.is_err() {
            return;
        }
    }
}

pub(super) struct ArticleServer {
    pub(super) port: u16,
    pub(super) requested: Arc<Mutex<Vec<String>>>,
}

// Serves the given articles by id, "430" for every other one
pub(super) async fn article_server(
    articles: HashMap<String, Vec<u8>>,
    on_request: impl Fn(&str) + Send + Sync + 'static,
) -> ArticleServer {
    let (listener, port) = listen().await;
    let requested = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::new((articles, on_request, requested.clone()));
    tokio::spawn(async move {
        loop {
            let mut stream = greet(&listener, "200 ready").await;
            let shared = shared.clone();
            tokio::spawn(async move {
                let (articles, on_request, requested) = &*shared;
                let mut line = String::new();
                while stream.read_line(&mut line).await.unwrap_or(0) > 0 {
                    let id = line
                        .trim_end()
                        .strip_prefix("ARTICLE <")
                        .and_then(|rest| rest.strip_suffix('>'))
                        .unwrap_or_default()
                        .to_string();
                    line.clear();
                    if id.starts_with("AUTHINFO") || id.is_empty() {
                        say(&mut stream, "500 unknown command\r\n").await;
                        continue;
                    }
                    on_request(&id);
                    requested.lock().push(id.clone());
                    match articles.get(&id) {
                        Some(body) => send_article(&mut stream, body).await,
                        None => say(&mut stream, "430 no such article\r\n").await,
                    }
                }
            });
        }
    });
    ArticleServer { port, requested }
}

// One part of a two part file as (first byte, last byte, file size), or a whole file
pub(super) fn yenc_article(name: &str, data: &[u8], part: Option<(u64, u64, u64)>) -> Vec<u8> {
    let mut out = match part {
        Some((begin, end, total)) => format!(
            "=ybegin part=1 total=2 line=128 size={total} name={name}\r\n=ypart begin={begin} end={end}\r\n"
        ),
        None => format!("=ybegin line=128 size={} name={name}\r\n", data.len()),
    }
    .into_bytes();
    let mut line = Vec::new();
    for byte in data {
        let encoded = byte.wrapping_add(42);
        if matches!(encoded, 0 | b'\n' | b'\r' | b'=' | b'.') {
            line.extend([b'=', encoded.wrapping_add(64)]);
        } else {
            line.push(encoded);
        }
        if line.len() >= 128 {
            out.append(&mut line);
            out.extend_from_slice(b"\r\n");
        }
    }
    if !line.is_empty() {
        out.append(&mut line);
        out.extend_from_slice(b"\r\n");
    }
    let tail = match part {
        Some(_) => format!("=yend size={} part=1\r\n", data.len()),
        None => format!("=yend size={}\r\n", data.len()),
    };
    out.extend_from_slice(tail.as_bytes());
    out
}
