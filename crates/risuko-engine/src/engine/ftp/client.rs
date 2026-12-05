use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

const MAX_REPLY_LINE_BYTES: usize = 8 * 1024;
const MAX_REPLY_LINES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Passive,
    ExtendedPassive,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Response {
    pub code: u16,
    pub body: Vec<u8>,
}

impl Response {
    #[cfg(test)]
    pub fn new(code: u16, body: Vec<u8>) -> Self {
        Self { code, body }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).trim().to_string()
    }
}

impl fmt::Display for Response {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.text())
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum FtpError {
    #[error("Unexpected response: {0}")]
    UnexpectedResponse(Response),
    #[error("Connection error: {0}")]
    ConnectionError(#[from] io::Error),
    #[error("Bad response")]
    BadResponse,
    #[error("Secure error: {0}")]
    SecureError(String),
    #[error("Invalid address: {0}")]
    InvalidAddress(String),
    #[error("Data connection already open")]
    DataConnectionAlreadyOpen,
}

pub(crate) type FtpResult<T> = Result<T, FtpError>;

pub(crate) type PassiveFuture =
    Pin<Box<dyn Future<Output = FtpResult<TcpStream>> + Send + Sync + 'static>>;
type PassiveBuilder = Box<dyn Fn(SocketAddr) -> PassiveFuture + Send + Sync + 'static>;

enum InnerStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl InnerStream {
    fn peer_ip(&self) -> Option<IpAddr> {
        match self {
            Self::Plain(s) => s.peer_addr().ok().map(|a| a.ip()),
            Self::Tls(s) => s.get_ref().0.peer_addr().ok().map(|a| a.ip()),
        }
    }
}

impl AsyncRead for InnerStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for InnerStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_flush(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Self::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

struct TlsState {
    connector: TlsConnector,
    server_name: rustls::pki_types::ServerName<'static>,
}

pub(crate) struct FtpClient {
    reader: BufReader<InnerStream>,
    tls: Option<TlsState>,
    mode: Mode,
    nat_workaround: bool,
    passive_builder: Option<PassiveBuilder>,
    data_open: bool,
}

pub(crate) struct DataStream {
    stream: Option<InnerStream>,
}

impl AsyncRead for DataStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut().stream.as_mut() {
            Some(s) => Pin::new(s).poll_read(cx, buf),
            None => Poll::Ready(Ok(())),
        }
    }
}

impl AsyncWrite for DataStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut().stream.as_mut() {
            Some(s) => Pin::new(s).poll_write(cx, buf),
            None => Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "data stream closed",
            ))),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut().stream.as_mut() {
            Some(s) => Pin::new(s).poll_flush(cx),
            None => Poll::Ready(Ok(())),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut().stream.as_mut() {
            Some(s) => Pin::new(s).poll_shutdown(cx),
            None => Poll::Ready(Ok(())),
        }
    }
}

fn server_name_for(domain: &str) -> FtpResult<rustls::pki_types::ServerName<'static>> {
    rustls::pki_types::ServerName::try_from(domain.to_string())
        .map_err(|e| FtpError::SecureError(format!("invalid TLS server name '{domain}': {e}")))
}

fn check_clean_arg(arg: &str) -> FtpResult<()> {
    if arg.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err(FtpError::InvalidAddress(
            "FTP command argument contains control characters".into(),
        ));
    }
    Ok(())
}

impl FtpClient {
    pub async fn connect(addr: &str) -> FtpResult<Self> {
        let tcp = TcpStream::connect(addr).await?;
        Self::connect_with_stream(tcp).await
    }

    pub async fn connect_with_stream(tcp: TcpStream) -> FtpResult<Self> {
        let mut client = Self {
            reader: BufReader::new(InnerStream::Plain(tcp)),
            tls: None,
            mode: Mode::Passive,
            nat_workaround: false,
            passive_builder: None,
            data_open: false,
        };
        client.expect_reply(&[220]).await?;
        Ok(client)
    }

    pub async fn connect_secure_implicit(
        addr: &str,
        connector: TlsConnector,
        domain: &str,
    ) -> FtpResult<Self> {
        let server_name = server_name_for(domain)?;
        let tcp = TcpStream::connect(addr).await?;
        let tls_stream = connector
            .connect(server_name.clone(), tcp)
            .await
            .map_err(|e| FtpError::SecureError(e.to_string()))?;
        let mut client = Self {
            reader: BufReader::new(InnerStream::Tls(Box::new(tls_stream))),
            tls: Some(TlsState {
                connector,
                server_name,
            }),
            mode: Mode::Passive,
            nat_workaround: false,
            passive_builder: None,
            data_open: false,
        };
        client.expect_reply(&[220]).await?;
        client.command("PBSZ 0", &[200]).await?;
        client.command("PROT P", &[200]).await?;
        Ok(client)
    }

    pub async fn into_secure(mut self, connector: TlsConnector, domain: &str) -> FtpResult<Self> {
        let server_name = server_name_for(domain)?;
        self.command("AUTH TLS", &[234]).await?;
        let inner = self.reader.into_inner();
        let tcp = match inner {
            InnerStream::Plain(tcp) => tcp,
            InnerStream::Tls(_) => {
                return Err(FtpError::SecureError("connection already secured".into()));
            }
        };
        let tls_stream = connector
            .connect(server_name.clone(), tcp)
            .await
            .map_err(|e| FtpError::SecureError(e.to_string()))?;
        self.reader = BufReader::new(InnerStream::Tls(Box::new(tls_stream)));
        self.tls = Some(TlsState {
            connector,
            server_name,
        });
        self.command("PBSZ 0", &[200]).await?;
        self.command("PROT P", &[200]).await?;
        Ok(self)
    }

    pub fn set_passive_nat_workaround(&mut self, enable: bool) {
        self.nat_workaround = enable;
    }

    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
    }

    pub fn passive_stream_builder(
        mut self,
        builder: impl Fn(SocketAddr) -> PassiveFuture + Send + Sync + 'static,
    ) -> Self {
        self.passive_builder = Some(Box::new(builder));
        self
    }

    pub async fn login(&mut self, user: &str, password: &str) -> FtpResult<()> {
        check_clean_arg(user)?;
        check_clean_arg(password)?;
        let resp = self.send_command(&format!("USER {user}")).await?;
        match resp.code {
            230 => Ok(()),
            331 => {
                self.command(&format!("PASS {password}"), &[230]).await?;
                Ok(())
            }
            _ => Err(FtpError::UnexpectedResponse(resp)),
        }
    }

    pub async fn binary_mode(&mut self) -> FtpResult<()> {
        self.command("TYPE I", &[200]).await?;
        Ok(())
    }

    pub async fn size(&mut self, path: &str) -> FtpResult<u64> {
        check_clean_arg(path)?;
        let resp = self.command(&format!("SIZE {path}"), &[213]).await?;
        let text = resp.text();
        let raw = text.strip_prefix("213").unwrap_or(&text).trim();
        raw.split_whitespace()
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(FtpError::BadResponse)
    }

    pub async fn mdtm(&mut self, path: &str) -> FtpResult<i64> {
        check_clean_arg(path)?;
        let resp = self.command(&format!("MDTM {path}"), &[213]).await?;
        parse_mdtm_timestamp(&resp.text())
    }

    pub async fn resume_transfer(&mut self, offset: u64) -> FtpResult<()> {
        self.command(&format!("REST {offset}"), &[350]).await?;
        Ok(())
    }

    pub async fn retr_as_stream(&mut self, path: &str) -> FtpResult<DataStream> {
        check_clean_arg(path)?;
        self.open_data_transfer(&format!("RETR {path}")).await
    }

    #[cfg(any(feature = "upload-sinks", test))]
    pub async fn put_with_stream(&mut self, path: &str) -> FtpResult<DataStream> {
        check_clean_arg(path)?;
        self.open_data_transfer(&format!("STOR {path}")).await
    }

    pub async fn finish_stream(&mut self, mut data: DataStream) -> FtpResult<()> {
        if let Some(mut stream) = data.stream.take() {
            let _ = stream.shutdown().await;
        }
        self.data_open = false;
        self.expect_reply(&[226, 250]).await?;
        Ok(())
    }

    #[cfg(any(feature = "upload-sinks", test))]
    pub async fn mkdir(&mut self, path: &str) -> FtpResult<()> {
        check_clean_arg(path)?;
        self.command(&format!("MKD {path}"), &[257]).await?;
        Ok(())
    }

    #[cfg(any(feature = "upload-sinks", test))]
    pub async fn rm(&mut self, path: &str) -> FtpResult<()> {
        check_clean_arg(path)?;
        self.command(&format!("DELE {path}"), &[250]).await?;
        Ok(())
    }

    #[cfg(any(feature = "upload-sinks", test))]
    pub async fn rename(&mut self, from: &str, to: &str) -> FtpResult<()> {
        check_clean_arg(from)?;
        check_clean_arg(to)?;
        self.command(&format!("RNFR {from}"), &[350]).await?;
        self.command(&format!("RNTO {to}"), &[250]).await?;
        Ok(())
    }

    #[cfg(any(feature = "upload-sinks", test))]
    pub async fn pwd(&mut self) -> FtpResult<String> {
        let resp = self.command("PWD", &[257]).await?;
        let text = resp.text();
        if let Some(start) = text.find('"') {
            if let Some(end) = text[start + 1..].find('"') {
                return Ok(text[start + 1..start + 1 + end].to_string());
            }
        }
        Ok(text)
    }

    pub async fn quit(&mut self) -> FtpResult<()> {
        self.command("QUIT", &[221]).await?;
        Ok(())
    }

    async fn open_data_transfer(&mut self, cmd: &str) -> FtpResult<DataStream> {
        if self.data_open {
            return Err(FtpError::DataConnectionAlreadyOpen);
        }
        let target = self.negotiate_passive().await?;
        let tcp = if let Some(ref builder) = self.passive_builder {
            builder(target).await?
        } else {
            TcpStream::connect(target).await?
        };
        self.command(cmd, &[125, 150]).await?;
        let data = if let Some(ref tls) = self.tls {
            let stream = tls
                .connector
                .connect(tls.server_name.clone(), tcp)
                .await
                .map_err(|e| FtpError::SecureError(e.to_string()))?;
            InnerStream::Tls(Box::new(stream))
        } else {
            InnerStream::Plain(tcp)
        };
        self.data_open = true;
        Ok(DataStream { stream: Some(data) })
    }

    async fn negotiate_passive(&mut self) -> FtpResult<SocketAddr> {
        let peer_ip = self.reader.get_ref().peer_ip();
        if self.mode == Mode::ExtendedPassive || matches!(peer_ip, Some(IpAddr::V6(_))) {
            let resp = self.send_command("EPSV").await?;
            if resp.code == 229 {
                let port = parse_epsv_port(&resp.text())?;
                let ip = peer_ip.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
                return Ok(SocketAddr::new(ip, port));
            }
            if self.mode == Mode::ExtendedPassive && matches!(peer_ip, Some(IpAddr::V6(_))) {
                return Err(FtpError::UnexpectedResponse(resp));
            }
        }
        let resp = self.command("PASV", &[227]).await?;
        parse_pasv_addr(&resp.text(), peer_ip, self.nat_workaround)
    }

    async fn command(&mut self, cmd: &str, expected: &[u16]) -> FtpResult<Response> {
        let resp = self.send_command(cmd).await?;
        if expected.contains(&resp.code) {
            Ok(resp)
        } else {
            Err(FtpError::UnexpectedResponse(resp))
        }
    }

    async fn send_command(&mut self, cmd: &str) -> FtpResult<Response> {
        let line = format!("{cmd}\r\n");
        self.reader.get_mut().write_all(line.as_bytes()).await?;
        self.reader.get_mut().flush().await?;
        self.read_reply().await
    }

    async fn expect_reply(&mut self, expected: &[u16]) -> FtpResult<Response> {
        let resp = self.read_reply().await?;
        if expected.contains(&resp.code) {
            Ok(resp)
        } else {
            Err(FtpError::UnexpectedResponse(resp))
        }
    }

    async fn read_reply(&mut self) -> FtpResult<Response> {
        let mut first = Vec::new();
        read_bounded_line(&mut self.reader, &mut first).await?;
        let code = parse_code(&first).ok_or(FtpError::BadResponse)?;
        let mut body = first.clone();
        if first.get(3) == Some(&b'-') {
            let prefix = format!("{code:03} ");
            for _ in 0..MAX_REPLY_LINES {
                let mut next = Vec::new();
                read_bounded_line(&mut self.reader, &mut next).await?;
                body.extend_from_slice(&next);
                if next.starts_with(prefix.as_bytes()) {
                    return Ok(Response { code, body });
                }
            }
            return Err(FtpError::BadResponse);
        }
        Ok(Response { code, body })
    }
}

async fn read_bounded_line<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
    out: &mut Vec<u8>,
) -> FtpResult<()> {
    out.clear();
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            return Err(FtpError::ConnectionError(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "FTP control connection closed",
            )));
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if out.len() + take > MAX_REPLY_LINE_BYTES {
                return Err(FtpError::BadResponse);
            }
            out.extend_from_slice(&buf[..take]);
            reader.consume(take);
            return Ok(());
        }
        let len = buf.len();
        if out.len() + len > MAX_REPLY_LINE_BYTES {
            return Err(FtpError::BadResponse);
        }
        out.extend_from_slice(buf);
        reader.consume(len);
    }
}

fn parse_code(line: &[u8]) -> Option<u16> {
    if line.len() < 3 || !line[..3].iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(&line[..3]).ok()?.parse::<u16>().ok()
}

fn parse_pasv_addr(
    line: &str,
    peer_ip: Option<IpAddr>,
    nat_workaround: bool,
) -> FtpResult<SocketAddr> {
    let start = line.find('(').ok_or(FtpError::BadResponse)?;
    let end = line[start + 1..].find(')').ok_or(FtpError::BadResponse)?;
    let inside = &line[start + 1..start + 1 + end];
    let nums: Vec<u8> = inside
        .split(',')
        .map(|s| s.trim().parse::<u8>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| FtpError::InvalidAddress(inside.to_string()))?;
    if nums.len() != 6 {
        return Err(FtpError::InvalidAddress(inside.to_string()));
    }
    let reported = Ipv4Addr::new(nums[0], nums[1], nums[2], nums[3]);
    let port = ((nums[4] as u16) << 8) | (nums[5] as u16);
    if port == 0 {
        return Err(FtpError::InvalidAddress(inside.to_string()));
    }
    let ip = if nat_workaround {
        match peer_ip {
            Some(IpAddr::V4(peer)) => IpAddr::V4(peer),
            Some(IpAddr::V6(peer)) => match peer.to_ipv4_mapped() {
                Some(v4) => IpAddr::V4(v4),
                None => IpAddr::V6(peer),
            },
            None => IpAddr::V4(reported),
        }
    } else {
        IpAddr::V4(reported)
    };
    Ok(SocketAddr::new(ip, port))
}

fn parse_epsv_port(line: &str) -> FtpResult<u16> {
    let start = line.find('(').ok_or(FtpError::BadResponse)?;
    let end = line[start + 1..].find(')').ok_or(FtpError::BadResponse)?;
    let inside = &line[start + 1..start + 1 + end];
    let bytes = inside.as_bytes();
    if bytes.len() < 5 {
        return Err(FtpError::InvalidAddress(inside.to_string()));
    }
    let delim = bytes[0];
    if bytes[1] != delim || bytes[2] != delim || bytes[bytes.len() - 1] != delim {
        return Err(FtpError::InvalidAddress(inside.to_string()));
    }
    let port_str = std::str::from_utf8(&bytes[3..bytes.len() - 1])
        .map_err(|_| FtpError::InvalidAddress(inside.to_string()))?;
    let port = port_str
        .parse::<u16>()
        .map_err(|_| FtpError::InvalidAddress(inside.to_string()))?;
    if port == 0 {
        return Err(FtpError::InvalidAddress(inside.to_string()));
    }
    Ok(port)
}

fn parse_mdtm_timestamp(text: &str) -> FtpResult<i64> {
    let raw = text.strip_prefix("213").unwrap_or(text).trim();
    let token = raw.split_whitespace().next().unwrap_or("");
    let digits = token.split('.').next().unwrap_or("");
    if digits.len() != 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FtpError::BadResponse);
    }
    let year: i64 = digits[0..4].parse().map_err(|_| FtpError::BadResponse)?;
    let month: u32 = digits[4..6].parse().map_err(|_| FtpError::BadResponse)?;
    let day: u32 = digits[6..8].parse().map_err(|_| FtpError::BadResponse)?;
    let hour: i64 = digits[8..10].parse().map_err(|_| FtpError::BadResponse)?;
    let min: i64 = digits[10..12].parse().map_err(|_| FtpError::BadResponse)?;
    let sec: i64 = digits[12..14].parse().map_err(|_| FtpError::BadResponse)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return Err(FtpError::BadResponse);
    }
    let days = days_from_civil(year, month, day);
    Ok(days * 86_400 + hour * 3_600 + min * 60 + sec)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pasv_and_applies_nat_workaround() {
        let addr = parse_pasv_addr(
            "227 Entering Passive Mode (10,0,0,5,19,136).",
            Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10))),
            true,
        )
        .unwrap();
        assert_eq!(
            addr,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), 5000)
        );
    }

    #[test]
    fn parses_epsv_port() {
        assert_eq!(
            parse_epsv_port("229 Entering Extended Passive Mode (|||6446|)").unwrap(),
            6446
        );
    }

    #[test]
    fn parses_mdtm_to_unix_epoch() {
        assert_eq!(parse_mdtm_timestamp("213 19700101000000").unwrap(), 0);
        assert_eq!(
            parse_mdtm_timestamp("213 20240229123045.123").unwrap(),
            1709209845
        );
    }

    #[test]
    fn rejects_crlf_in_arguments() {
        assert!(check_clean_arg("foo\r\nDELE bar").is_err());
    }

    #[test]
    fn pasv_nat_workaround_always_uses_peer_ip_and_unwraps_v4_mapped_v6() {
        let peer_v4 = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10));
        for reply in [
            "227 Entering Passive Mode (169,254,169,254,19,136).",
            "227 Entering Passive Mode (100,64,0,1,19,136).",
            "227 Entering Passive Mode (198,51,100,9,19,136).",
            "227 Entering Passive Mode (127,0,0,1,19,136).",
        ] {
            assert_eq!(
                parse_pasv_addr(reply, Some(peer_v4), true).unwrap(),
                SocketAddr::new(peer_v4, 5000),
                "{reply}"
            );
        }
        let mapped = IpAddr::V6(Ipv4Addr::new(203, 0, 113, 10).to_ipv6_mapped());
        assert_eq!(
            parse_pasv_addr(
                "227 Entering Passive Mode (169,254,169,254,19,136).",
                Some(mapped),
                true,
            )
            .unwrap(),
            SocketAddr::new(peer_v4, 5000)
        );
        assert_eq!(
            parse_pasv_addr(
                "227 Entering Passive Mode (198,51,100,9,19,136).",
                Some(peer_v4),
                false,
            )
            .unwrap(),
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)), 5000)
        );
    }

    #[tokio::test]
    async fn size_parses_values_above_u32_max() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            sock.write_all(b"220 ready\r\n").await.unwrap();
            let (r, mut w) = sock.split();
            let mut lines = tokio::io::BufReader::new(r);
            let mut line = String::new();
            lines.read_line(&mut line).await.unwrap();
            assert_eq!(line, "SIZE big.iso\r\n");
            w.write_all(b"213 5368709120\r\n").await.unwrap();
        });
        let mut client = FtpClient::connect(&addr.to_string()).await.unwrap();
        assert_eq!(client.size("big.iso").await.unwrap(), 5_368_709_120u64);
        server.await.unwrap();
    }
}
