use super::*;

#[test]
fn passive_replies_give_their_ports() {
    assert_eq!(
        parse_pasv("227 Entering Passive Mode (10,0,0,5,19,136).").unwrap(),
        (Ipv4Addr::new(10, 0, 0, 5), 5000)
    );
    assert_eq!(
        parse_epsv("229 Entering Extended Passive Mode (|||6446|)").unwrap(),
        6446
    );
    for bad in [
        "227 (1,2,3)",
        "227 (1,2,3,4,0,0)",
        "229 (|||0|)",
        "229 (||1|)",
        "229 )(",
    ] {
        assert!(
            parse_pasv(bad).is_err() && parse_epsv(bad).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn mdtm_is_read_as_unix_time() {
    assert_eq!(parse_mdtm("213 19700101000000").unwrap(), 0);
    assert_eq!(parse_mdtm("213 20240229123045.123").unwrap(), 1_709_209_845);
    assert!(parse_mdtm("213 20241301000000").is_err());
}

#[test]
fn sizes_above_four_gigabytes_are_read() {
    assert_eq!(parse_size("213 5368709120").unwrap(), 5_368_709_120);
}

#[tokio::test]
async fn endless_replies_are_cut_off() {
    let long = vec![b'2'; MAX_REPLY_LINE_BYTES + 1];
    let many = "220-hello\r\n".repeat(MAX_REPLY_LINES + 2).into_bytes();
    for reply in [long, many] {
        let result = read_reply(&mut reply.as_slice()).await;
        assert!(matches!(result, Err(FtpError::BadResponse)));
    }
}
