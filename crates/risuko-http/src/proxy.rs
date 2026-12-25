pub(crate) mod http;
pub(crate) mod socks5;

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use percent_encoding::percent_decode_str;
use url::Url;

use crate::dial::unbracket;
use crate::error::{Error, Result};
use crate::no_proxy::NoProxy;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxyScheme {
    Http,
    Socks5 { resolve_locally: bool },
}

#[derive(Clone)]
pub struct Proxy {
    url: Url,
    scheme: ProxyScheme,
    pub(crate) no_proxy: Option<Arc<NoProxy>>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy")
            .field("url", &self.redacted_url())
            .field("scheme", &self.scheme)
            .field("no_proxy", &self.no_proxy)
            .finish()
    }
}

impl Proxy {
    pub fn all<U: AsRef<str>>(url: U) -> Result<Self> {
        let url = Url::parse(url.as_ref()).map_err(|e| Error::Url(e.to_string()))?;
        let scheme = match url.scheme() {
            "http" => ProxyScheme::Http,
            "https" => {
                return Err(Error::Url(
                    "https:// proxies are not yet supported; use http:// or socks5://".into(),
                ))
            }
            "socks5" => ProxyScheme::Socks5 {
                resolve_locally: true,
            },
            "socks5h" => ProxyScheme::Socks5 {
                resolve_locally: false,
            },
            other => return Err(Error::Url(format!("unsupported proxy scheme: {other}"))),
        };
        Ok(Self {
            url,
            scheme,
            no_proxy: None,
        })
    }

    pub fn all_with_bypass<U: AsRef<str>, B: AsRef<str>>(url: U, bypass: B) -> Result<Self> {
        Ok(Self::all(url)?.with_bypass(bypass))
    }

    pub fn with_no_proxy(mut self, no_proxy: NoProxy) -> Self {
        self.no_proxy = Some(Arc::new(no_proxy));
        self
    }

    pub fn with_bypass<U: AsRef<str>>(self, bypass: U) -> Self {
        self.with_no_proxy(NoProxy::parse(bypass))
    }

    pub(crate) fn scheme(&self) -> ProxyScheme {
        self.scheme
    }

    pub(crate) fn endpoint(&self) -> Result<(&str, u16)> {
        let host = self
            .url
            .host_str()
            .ok_or_else(|| Error::Url("proxy missing host".into()))?;
        let default_port = match self.scheme {
            ProxyScheme::Http => 80,
            ProxyScheme::Socks5 { .. } => 1080,
        };
        Ok((unbracket(host), self.url.port().unwrap_or(default_port)))
    }

    pub(crate) fn credentials(&self) -> Option<(String, String)> {
        let decode = |text: &str| percent_decode_str(text).decode_utf8_lossy().into_owned();
        let user = decode(self.url.username());
        (!user.is_empty()).then(|| (user, decode(self.url.password().unwrap_or_default())))
    }

    pub(crate) fn http_basic_authorization(&self) -> Option<String> {
        let (user, password) = self
            .credentials()
            .filter(|_| self.scheme == ProxyScheme::Http)?;
        Some(format!(
            "Basic {}",
            STANDARD.encode(format!("{user}:{password}"))
        ))
    }

    pub(crate) fn redacted_url(&self) -> String {
        let mut url = self.url.clone();
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_proxy_basic_auth_decodes_url_credentials() {
        let proxy = Proxy::all("http://user%40name:p%3Ass@proxy.example:8080").unwrap();
        assert_eq!(
            proxy.http_basic_authorization().as_deref(),
            Some("Basic dXNlckBuYW1lOnA6c3M=")
        );
        let socks = Proxy::all("socks5://proxy.example:1080").unwrap();
        assert!(socks.http_basic_authorization().is_none());
    }

    #[test]
    fn proxy_debug_redacts_credentials() {
        let proxy = Proxy::all("http://user:secret@proxy.example:8080").unwrap();
        let debug = format!("{proxy:?}");
        assert!(!debug.contains("secret"));
        assert!(debug.contains("proxy.example"));
    }
}
