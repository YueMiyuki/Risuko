use std::io;
use std::net::{IpAddr, SocketAddr};

use risuko_http::{BoxedIo, ProxyConnector};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;

use super::reply::{self, read_reply};

pub(crate) use super::reply::Response;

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
}

pub(crate) type FtpResult<T> = Result<T, FtpError>;

pub(crate) type DataStream = BoxedIo;

enum Route {
    Direct {
        peer: SocketAddr,
    },
    Proxied {
        proxy: Box<ProxyConnector>,
        host: String,
    },
}

pub(crate) struct Dialed {
    stream: BoxedIo,
    route: Route,
}

impl Dialed {
    pub async fn direct(addr: &str) -> FtpResult<Self> {
        let tcp = TcpStream::connect(addr).await?;
        let peer = tcp.peer_addr()?;
        Ok(Self {
            stream: BoxedIo::new(tcp),
            route: Route::Direct { peer },
        })
    }

    pub async fn proxied(proxy: ProxyConnector, host: &str, port: u16) -> FtpResult<Self> {
        Ok(Self {
            stream: tunnel(&proxy, host, port).await?,
            route: Route::Proxied {
                proxy: Box::new(proxy),
                host: host.to_string(),
            },
        })
    }
}

async fn tunnel(proxy: &ProxyConnector, host: &str, port: u16) -> FtpResult<BoxedIo> {
    proxy
        .connect_tcp(host, port)
        .await
        .map_err(|e| FtpError::ConnectionError(io::Error::other(e.to_string())))
}

struct Tls {
    connector: TlsConnector,
    server_name: ServerName<'static>,
}

impl Tls {
    fn new(connector: TlsConnector, domain: &str) -> FtpResult<Self> {
        let server_name = ServerName::try_from(domain.to_string()).map_err(|e| {
            FtpError::SecureError(format!("invalid TLS server name '{domain}': {e}"))
        })?;
        Ok(Self {
            connector,
            server_name,
        })
    }

    // one connector for all connections, so data connections resume the control session
    async fn wrap(&self, stream: BoxedIo) -> FtpResult<BoxedIo> {
        self.connector
            .connect(self.server_name.clone(), stream)
            .await
            .map(BoxedIo::new)
            .map_err(|e| FtpError::SecureError(e.to_string()))
    }
}

pub(crate) struct FtpClient {
    control: BufReader<BoxedIo>,
    route: Route,
    tls: Option<Tls>,
    nat_workaround: bool,
}

impl FtpClient {
    pub async fn connect(addr: &str) -> FtpResult<Self> {
        Self::greet(Dialed::direct(addr).await?).await
    }

    pub async fn connect_secure_implicit(
        addr: &str,
        connector: TlsConnector,
        domain: &str,
    ) -> FtpResult<Self> {
        Self::greet_secured(Dialed::direct(addr).await?, connector, domain).await
    }

    pub async fn greet(dialed: Dialed) -> FtpResult<Self> {
        let mut client = Self::over(dialed.stream, dialed.route);
        client.expect(&[220]).await?;
        Ok(client)
    }

    pub async fn greet_secured(
        dialed: Dialed,
        connector: TlsConnector,
        domain: &str,
    ) -> FtpResult<Self> {
        let tls = Tls::new(connector, domain)?;
        let mut client = Self::over(tls.wrap(dialed.stream).await?, dialed.route);
        client.tls = Some(tls);
        client.expect(&[220]).await?;
        client.protect_data().await?;
        Ok(client)
    }

    fn over(stream: BoxedIo, route: Route) -> Self {
        Self {
            control: BufReader::new(stream),
            route,
            tls: None,
            nat_workaround: false,
        }
    }

    pub async fn into_secure(mut self, connector: TlsConnector, domain: &str) -> FtpResult<Self> {
        if self.tls.is_some() {
            return Err(FtpError::SecureError("connection already secured".into()));
        }
        let tls = Tls::new(connector, domain)?;
        self.command("AUTH TLS", &[234]).await?;
        // anything sent in the clear after the reply is dropped with the old buffer
        self.control = BufReader::new(tls.wrap(self.control.into_inner()).await?);
        self.tls = Some(tls);
        self.protect_data().await?;
        Ok(self)
    }

    async fn protect_data(&mut self) -> FtpResult<()> {
        self.command("PBSZ 0", &[200]).await?;
        self.command("PROT P", &[200]).await?;
        Ok(())
    }

    pub fn set_passive_nat_workaround(&mut self, enable: bool) {
        self.nat_workaround = enable;
    }

    pub async fn login(&mut self, user: &str, password: &str) -> FtpResult<()> {
        check_clean_arg(password)?;
        let reply = self.with_arg("USER", user, &[230, 331]).await?;
        if reply.code == 331 {
            self.with_arg("PASS", password, &[230]).await?;
        }
        Ok(())
    }

    pub async fn binary_mode(&mut self) -> FtpResult<()> {
        self.command("TYPE I", &[200]).await?;
        Ok(())
    }

    pub async fn size(&mut self, path: &str) -> FtpResult<u64> {
        let reply = self.with_arg("SIZE", path, &[213]).await?;
        reply::parse_size(&reply.text())
    }

    pub async fn mdtm(&mut self, path: &str) -> FtpResult<i64> {
        let reply = self.with_arg("MDTM", path, &[213]).await?;
        reply::parse_mdtm(&reply.text())
    }

    pub async fn resume_transfer(&mut self, offset: u64) -> FtpResult<()> {
        self.command(&format!("REST {offset}"), &[350]).await?;
        Ok(())
    }

    pub async fn retr_as_stream(&mut self, path: &str) -> FtpResult<DataStream> {
        check_clean_arg(path)?;
        self.open_data(&format!("RETR {path}")).await
    }

    pub async fn put_with_stream(&mut self, path: &str) -> FtpResult<DataStream> {
        check_clean_arg(path)?;
        self.open_data(&format!("STOR {path}")).await
    }

    pub async fn finish_stream(&mut self, mut data: DataStream) -> FtpResult<()> {
        let _ = data.shutdown().await;
        drop(data);
        self.expect(&[226, 250]).await?;
        Ok(())
    }

    pub async fn mkdir(&mut self, path: &str) -> FtpResult<()> {
        self.with_arg("MKD", path, &[257]).await?;
        Ok(())
    }

    pub async fn rm(&mut self, path: &str) -> FtpResult<()> {
        self.with_arg("DELE", path, &[250]).await?;
        Ok(())
    }

    pub async fn rename(&mut self, from: &str, to: &str) -> FtpResult<()> {
        check_clean_arg(to)?;
        self.with_arg("RNFR", from, &[350]).await?;
        self.with_arg("RNTO", to, &[250]).await?;
        Ok(())
    }

    pub async fn pwd(&mut self) -> FtpResult<String> {
        let text = self.command("PWD", &[257]).await?.text();
        let quoted = text.split('"').nth(1).map(str::to_string);
        Ok(quoted.unwrap_or(text))
    }

    pub async fn quit(&mut self) -> FtpResult<()> {
        self.command("QUIT", &[221]).await?;
        Ok(())
    }

    async fn open_data(&mut self, command: &str) -> FtpResult<DataStream> {
        let (announced, port) = self.passive().await?;
        let stream = match &self.route {
            Route::Direct { peer } => {
                let ip = match announced {
                    Some(ip) if !self.nat_workaround => ip,
                    _ => peer.ip().to_canonical(),
                };
                BoxedIo::new(TcpStream::connect((ip, port)).await?)
            }
            Route::Proxied { proxy, host } => tunnel(proxy, host, port).await?,
        };
        self.command(command, &[125, 150]).await?;
        match &self.tls {
            Some(tls) => tls.wrap(stream).await,
            None => Ok(stream),
        }
    }

    async fn passive(&mut self) -> FtpResult<(Option<IpAddr>, u16)> {
        let is_v6 = match &self.route {
            Route::Direct { peer } => peer.ip().to_canonical().is_ipv6(),
            Route::Proxied { host, .. } => host.contains(':'),
        };
        if is_v6 {
            let reply = self.send("EPSV").await?;
            if reply.code == 229 {
                return Ok((None, reply::parse_epsv(&reply.text())?));
            }
        }
        let reply = self.command("PASV", &[227]).await?;
        let (ip, port) = reply::parse_pasv(&reply.text())?;
        Ok((Some(ip.into()), port))
    }

    async fn with_arg(&mut self, verb: &str, arg: &str, expected: &[u16]) -> FtpResult<Response> {
        check_clean_arg(arg)?;
        self.command(&format!("{verb} {arg}"), expected).await
    }

    async fn command(&mut self, command: &str, expected: &[u16]) -> FtpResult<Response> {
        let reply = self.send(command).await?;
        accept(reply, expected)
    }

    async fn send(&mut self, command: &str) -> FtpResult<Response> {
        let line = format!("{command}\r\n");
        self.control.get_mut().write_all(line.as_bytes()).await?;
        self.control.get_mut().flush().await?;
        read_reply(&mut self.control).await
    }

    async fn expect(&mut self, expected: &[u16]) -> FtpResult<Response> {
        let reply = read_reply(&mut self.control).await?;
        accept(reply, expected)
    }
}

fn accept(reply: Response, expected: &[u16]) -> FtpResult<Response> {
    match expected.contains(&reply.code) {
        true => Ok(reply),
        false => Err(FtpError::UnexpectedResponse(reply)),
    }
}

fn check_clean_arg(arg: &str) -> FtpResult<()> {
    if arg.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err(FtpError::InvalidAddress(
            "FTP command argument contains control characters".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
