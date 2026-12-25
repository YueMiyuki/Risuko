use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};

use http::Uri;
use hyper::rt::ReadBufCursor;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio_rustls::TlsConnector;
use tower_service::Service;

use crate::dial::{unbracket, Dialer};
use crate::error::{Error, Result};
use crate::io::BoxedIo;
use crate::tls;

#[derive(Clone)]
pub(crate) struct Connector {
    pub(crate) dialer: Dialer,
    pub(crate) tls: Arc<OnceLock<Arc<ClientConfig>>>,
    pub(crate) accept_invalid_certs: bool,
    pub(crate) http1_only: bool,
}

impl Connector {
    fn tls_connector(&self) -> TlsConnector {
        let config = self
            .tls
            .get_or_init(|| tls::client_config(self.accept_invalid_certs, self.http1_only));
        TlsConnector::from(config.clone())
    }

    async fn connect(self, dst: Uri) -> Result<ConnIo> {
        let host = unbracket(
            dst.host()
                .ok_or_else(|| Error::Url("missing host".into()))?,
        );
        let is_https = dst.scheme_str() == Some("https");
        let port = dst.port_u16().unwrap_or(if is_https { 443 } else { 80 });
        // Loading the roots can take long, so no dialled peer should wait on it
        let tls = is_https.then(|| self.tls_connector());

        let forward = self.dialer.forwarding_proxy(host, port, is_https);
        let is_forwarded = forward.is_some();
        let stream = match forward {
            Some(proxy) => BoxedIo::new(self.dialer.dial_proxy(proxy).await?),
            None => self.dialer.connect(host, port).await?,
        };
        let Some(tls) = tls else {
            return Ok(ConnIo::new(stream, false, is_forwarded));
        };
        let server_name = ServerName::try_from(host.to_string())
            .map_err(|e| Error::Tls(format!("invalid server name: {e}")))?;
        let handshake = async {
            tls.connect(server_name, stream)
                .await
                .map_err(|e| Error::Tls(e.to_string()))
        };
        let secured = self
            .dialer
            .within(|| Error::Tls("TLS handshake timeout".into()), handshake)
            .await?;
        let is_h2 = secured.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
        Ok(ConnIo::new(BoxedIo::new(secured), is_h2, is_forwarded))
    }
}

impl Service<Uri> for Connector {
    type Response = ConnIo;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<ConnIo>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        Box::pin(self.clone().connect(dst))
    }
}

pub(crate) struct ConnIo {
    io: TokioIo<BoxedIo>,
    is_h2: bool,
    is_forwarded: bool,
}

impl ConnIo {
    fn new(io: BoxedIo, is_h2: bool, is_forwarded: bool) -> Self {
        Self {
            io: TokioIo::new(io),
            is_h2,
            is_forwarded,
        }
    }
}

impl Connection for ConnIo {
    fn connected(&self) -> Connected {
        let connected = Connected::new().proxy(self.is_forwarded);
        if self.is_h2 {
            connected.negotiated_h2()
        } else {
            connected
        }
    }
}

impl hyper::rt::Read for ConnIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl hyper::rt::Write for ConnIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        hyper::rt::Write::is_write_vectored(&self.io)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn tls_is_set_up_only_for_https_before_dialling_and_shared_by_clones() {
        let connector = Connector {
            dialer: Dialer::default(),
            tls: Arc::default(),
            accept_invalid_certs: false,
            http1_only: false,
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let plain: Uri = format!("http://127.0.0.1:{port}/").parse().unwrap();
        assert!(connector.clone().connect(plain).await.is_ok());
        assert!(connector.tls.get().is_none());

        drop(listener);
        let secure: Uri = format!("https://127.0.0.1:{port}/").parse().unwrap();
        assert!(connector.clone().connect(secure.clone()).await.is_err());
        let first = connector.tls.get().cloned().unwrap();
        assert!(connector.clone().connect(secure).await.is_err());
        assert!(Arc::ptr_eq(&first, connector.tls.get().unwrap()));
    }
}
