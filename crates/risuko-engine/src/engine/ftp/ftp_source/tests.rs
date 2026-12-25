use std::sync::atomic::Ordering;

use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

use super::*;
use crate::engine::ftp::run_ftp_download;
use crate::engine::job::Job;

async fn flaky_ftp_server(listener: TcpListener, body: &'static [u8], growing: bool) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    for session in 0..=u32::MAX {
        let (socket, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut data_listener = None;
        let mut offset = 0;
        writer.write_all(b"220 ready\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            let (command, argument) = line.split_once(' ').unwrap_or((&line, ""));
            let reply = match command {
                "USER" => "331 password please".to_string(),
                "PASS" => "230 in".to_string(),
                "TYPE" => "200 binary".to_string(),
                "SIZE" if growing => format!("213 {}", session + 1),
                "SIZE" => format!("213 {}", body.len()),
                "REST" => {
                    offset = argument.parse().unwrap();
                    "350 restarting".to_string()
                }
                "PASV" => {
                    let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let port = data.local_addr().unwrap().port();
                    data_listener = Some(data);
                    format!("227 (127,0,0,1,{},{})", port >> 8, port & 255)
                }
                "RETR" if session == 0 && !growing => "425 no data connection".to_string(),
                "RETR" => {
                    let (mut data, _) = data_listener.take().unwrap().accept().await.unwrap();
                    writer.write_all(b"150 sending\r\n").await.unwrap();
                    let (end, done) = if growing {
                        (session as usize + 2, "226 done")
                    } else if session == 1 {
                        (body.len() / 2, "426 transfer aborted")
                    } else {
                        (body.len(), "226 done")
                    };
                    data.write_all(&body[offset..end]).await.unwrap();
                    drop(data);
                    done.to_string()
                }
                "QUIT" => "221 bye".to_string(),
                _ => "550 no".to_string(),
            };
            writer
                .write_all(format!("{reply}\r\n").as_bytes())
                .await
                .unwrap();
        }
    }
}

fn job(uri: &str, dir: &std::path::Path, max_tries: u64) -> Job {
    let mut options = Map::new();
    options.insert("retry-wait".into(), Value::from(1));
    options.insert("max-tries".into(), Value::from(max_tries));
    Job::new(vec![uri.into()], dir.to_str().unwrap(), options)
}

async fn download(job: &Job) -> Result<std::path::PathBuf, String> {
    tokio::time::timeout(Duration::from_secs(20), run_ftp_download(job))
        .await
        .expect("the download never ended")
}

#[tokio::test]
async fn an_interrupted_download_resumes_by_itself() {
    const BODY: &[u8] = b"0123456789abcdefghij";
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("ftp://{}/file.bin", listener.local_addr().unwrap());
    let server = tokio::spawn(flaky_ftp_server(listener, BODY, false));
    let dir = tempfile::tempdir().unwrap();

    let once = job(&uri, dir.path(), 1);
    once.progress.speed.store(999, Ordering::Relaxed);
    assert!(download(&once).await.is_err());
    assert_eq!(once.progress.speed.load(Ordering::Relaxed), 0);

    let path = download(&job(&uri, dir.path(), 5)).await.unwrap();
    assert_eq!(std::fs::read(path).unwrap(), BODY);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    server.abort();
}

#[tokio::test]
async fn a_file_that_grows_on_every_attempt_runs_out_of_tries() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("ftp://{}/file.log", listener.local_addr().unwrap());
    let server = tokio::spawn(flaky_ftp_server(listener, &[0; 4096], true));
    let dir = tempfile::tempdir().unwrap();
    let error = download(&job(&uri, dir.path(), 3)).await.unwrap_err();
    assert!(error.starts_with("FTP size mismatch"), "{error}");
    server.abort();
}

#[test]
fn only_a_passing_refusal_is_worth_another_try() {
    use crate::engine::ftp::client::Response;
    let reply = |code: u16| {
        FtpError::UnexpectedResponse(Response::new(code, format!("{code} no").into_bytes()))
    };
    assert!(is_passing(&reply(425)) && is_passing(&reply(421)));
    assert!(!is_passing(&reply(550)) && !is_passing(&reply(502)));
    assert!(!is_passing(&FtpError::BadResponse));
}
