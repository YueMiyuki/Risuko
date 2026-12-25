use super::*;

fn status_ok_frame(id: u32) -> Vec<u8> {
    let mut buf = PacketBuilder::new(SSH_FXP_STATUS, id);
    buf.put_u32(0);
    buf.put_str("");
    buf.put_str("");
    buf.finish()
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> (u8, u32, Vec<u8>) {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf).await.unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.unwrap();
    let kind = body[0];
    let id = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
    (kind, id, body)
}

#[tokio::test(start_paused = true)]
async fn write_frame_times_out_when_writer_queue_stalls() {
    let (client, _server) = tokio::io::duplex(4);
    let session = RawSftpSession::with_queue_capacity(client, 1);
    session.set_timeout(2);

    let big = vec![0x42u8; 32];
    session.write_frame(big.clone()).await.unwrap();
    tokio::task::yield_now().await;
    session.write_frame(big.clone()).await.unwrap();

    let err = session.write_frame(big).await.unwrap_err();
    assert!(matches!(err, SftpError::Timeout), "{err:?}");
}

#[tokio::test]
async fn cancelling_request_never_splits_frames_on_the_wire() {
    let (client, mut server) = tokio::io::duplex(8);
    let session = Arc::new(RawSftpSession::with_queue_capacity(client, 1));
    session.set_timeout(5);

    let s1 = Arc::clone(&session);
    let first = tokio::spawn(async move { s1.close(b"handle-one-padding").await });
    tokio::task::yield_now().await;

    let cancelled = tokio::time::timeout(
        Duration::from_millis(10),
        session.close(b"handle-two-padding"),
    )
    .await;
    assert!(cancelled.is_err());

    let s3 = Arc::clone(&session);
    let third = tokio::spawn(async move { s3.close(b"handle-three").await });

    let mut seen = Vec::new();
    while seen.len() < 2 {
        let (kind, id, body) = read_frame(&mut server).await;
        assert_eq!(kind, SSH_FXP_CLOSE);
        seen.push((id, body));
        server.write_all(&status_ok_frame(id)).await.unwrap();
    }
    if let Ok(Ok((kind, id, body))) = tokio::time::timeout(Duration::from_millis(50), async {
        Ok::<_, ()>(read_frame(&mut server).await)
    })
    .await
    {
        assert_eq!(kind, SSH_FXP_CLOSE);
        seen.push((id, body));
        server.write_all(&status_ok_frame(id)).await.unwrap();
    }

    first.await.unwrap().unwrap();
    third.await.unwrap().unwrap();
    assert!(seen.iter().all(|(_, b)| b.len() >= 9));
}

#[tokio::test(start_paused = true)]
async fn queued_reads_and_writes_outlive_the_request_timeout() {
    let (client, mut server) = tokio::io::duplex(4096);
    let session = RawSftpSession::new(client);
    session.set_timeout(60);

    let responder = tokio::spawn(async move {
        let mut queued = Vec::new();
        for _ in 0..4 {
            let (kind, id, _) = read_frame(&mut server).await;
            queued.push((kind, id));
        }
        for (kind, id) in queued {
            tokio::time::sleep(Duration::from_secs(40)).await;
            let reply = if kind == SSH_FXP_READ {
                let mut buf = PacketBuilder::new(SSH_FXP_DATA, id);
                buf.put_bytes(b"data");
                buf.finish()
            } else {
                status_ok_frame(id)
            };
            server.write_all(&reply).await.unwrap();
        }
        server
    });

    let (first, second, third, fourth) = tokio::join!(
        session.read(b"h", 0, 4),
        session.read(b"h", 4, 4),
        session.write(b"h", 0, b"data"),
        session.write(b"h", 4, b"data"),
    );
    assert_eq!(&first.map(|r| r.data).unwrap()[..], b"data");
    assert_eq!(&second.map(|r| r.data).unwrap()[..], b"data");
    third.unwrap();
    fourth.unwrap();

    let _silent = responder.await.unwrap();
    let err = session.close(b"h").await.unwrap_err();
    assert!(matches!(err, SftpError::Timeout), "{err:?}");
}

#[tokio::test(start_paused = true)]
async fn zero_timeout_disables_default_reply_deadline() {
    let (client, mut server) = tokio::io::duplex(256);
    let session = Arc::new(RawSftpSession::new(client));
    session.set_timeout(0);

    let responder = tokio::spawn(async move {
        let (kind, id, _) = read_frame(&mut server).await;
        assert_eq!(kind, SSH_FXP_CLOSE);
        tokio::time::sleep(Duration::from_secs(60)).await;
        server.write_all(&status_ok_frame(id)).await.unwrap();
    });

    session.close(b"h").await.unwrap();
    responder.await.unwrap();
}
