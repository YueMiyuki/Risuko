use super::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn an_argument_cannot_smuggle_in_a_second_command() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_all(b"220 ready\r\n").await.unwrap();
        let mut sent = String::new();
        socket.read_to_string(&mut sent).await.unwrap();
        sent
    });
    let mut client = FtpClient::connect(&addr).await.unwrap();
    assert!(client.size("a\r\nDELE b").await.is_err());
    assert!(client.login("me", "x\nDELE b").await.is_err());
    drop(client);
    assert_eq!(server.await.unwrap(), "");
}

// The data connection goes to the server we talk to, whatever address it announces
#[tokio::test]
async fn an_announced_data_address_is_ignored() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let port = data.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut lines = tokio::io::BufReader::new(reader).lines();
        writer.write_all(b"220 ready\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            let reply = match line.as_str() {
                "PASV" => format!("227 (198,51,100,9,{},{})", port >> 8, port & 255),
                _ => "150 sending".to_string(),
            };
            let reply = format!("{reply}\r\n");
            writer.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let mut client = FtpClient::connect(&addr).await.unwrap();
    client.set_passive_nat_workaround(true);
    let (stream, accepted) = tokio::join!(client.retr_as_stream("f"), data.accept());
    assert!(stream.is_ok() && accepted.is_ok());
}
