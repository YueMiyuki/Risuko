use std::net::Ipv4Addr;
use std::sync::OnceLock;
use std::time::Duration;

use url::Url;

use super::xml::{elements, escape};
use super::MapProto;

const MAPPING_DESCRIPTION: &str = "risuko";
const MAX_REPLY_BYTES: usize = 1024 * 1024;

const PERMANENT_LEASE_ONLY: u32 = 725;
const CONFLICT_IN_MAPPING: u32 = 718;
const NO_SUCH_ENTRY: u32 = 714;

#[derive(Debug, thiserror::Error)]
#[error("{message}")]
pub(super) struct SoapError {
    pub(super) code: Option<u32>,
    message: String,
}

impl SoapError {
    fn other(message: impl std::fmt::Display) -> Self {
        Self {
            code: None,
            message: message.to_string(),
        }
    }
}

pub(super) fn http_client() -> Result<&'static risuko_http::Client, SoapError> {
    static CLIENT: OnceLock<risuko_http::Client> = OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client);
    }
    let client = risuko_http::Client::builder()
        .timeout(Duration::from_secs(5))
        .redirect(risuko_http::Policy::limited(0))
        .build()
        .map_err(SoapError::other)?;
    Ok(CLIENT.get_or_init(|| client))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Service {
    pub(super) control_url: Url,
    pub(super) service_type: &'static str,
}

impl Service {
    async fn call(&self, action: &str, arguments: &[(&str, &str)]) -> Result<String, SoapError> {
        let arguments: String = arguments
            .iter()
            .map(|(name, value)| format!("<{name}>{}</{name}>", escape(value)))
            .collect();
        let body = format!(
            "<?xml version=\"1.0\"?>\
             <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" \
             s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
             <s:Body><u:{action} xmlns:u=\"{}\">{arguments}</u:{action}></s:Body>\
             </s:Envelope>",
            self.service_type
        );
        let response = http_client()?
            .post(self.control_url.clone())
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("SOAPAction", format!("\"{}#{action}\"", self.service_type))
            .body(body)
            .send()
            .await
            .map_err(SoapError::other)?;
        let status = response.status();
        let text = response
            .text_limited(MAX_REPLY_BYTES)
            .await
            .map_err(SoapError::other)?;
        if status.is_success() {
            return Ok(text);
        }
        let code = elements(&text, "errorCode")
            .next()
            .and_then(|code| code.parse().ok());
        Err(SoapError {
            code,
            message: format!("SOAP {action} HTTP {status}: {text}"),
        })
    }

    async fn add(
        &self,
        client: Ipv4Addr,
        port: u16,
        proto: MapProto,
        lease: Duration,
    ) -> Result<(), SoapError> {
        let port = port.to_string();
        self.call(
            "AddPortMapping",
            &[
                ("NewRemoteHost", ""),
                ("NewExternalPort", &port),
                ("NewProtocol", proto.as_str()),
                ("NewInternalPort", &port),
                ("NewInternalClient", &client.to_string()),
                ("NewEnabled", "1"),
                ("NewPortMappingDescription", MAPPING_DESCRIPTION),
                ("NewLeaseDuration", &lease.as_secs().to_string()),
            ],
        )
        .await
        .map(drop)
    }

    // Adds the mapping, working around routers that only take permanent leases or keep our stale one
    pub(super) async fn map(
        &self,
        client: Ipv4Addr,
        port: u16,
        proto: MapProto,
        lease: Duration,
    ) -> Result<(), SoapError> {
        let Err(error) = self.add(client, port, proto, lease).await else {
            return Ok(());
        };
        match error.code {
            Some(PERMANENT_LEASE_ONLY) if !lease.is_zero() => {
                self.add(client, port, proto, Duration::ZERO).await
            }
            Some(CONFLICT_IN_MAPPING) => match self.owner(port, proto).await {
                Ok(Some(owner)) if owner == client => {
                    let _ = self.delete(port, proto).await;
                    self.add(client, port, proto, lease).await
                }
                Ok(Some(owner)) => {
                    tracing::warn!(
                        "upnp {} {port} is already mapped to {owner} on the router, leaving it alone",
                        proto.as_str()
                    );
                    Err(SoapError::other(format!(
                        "external port {port} is mapped to another host ({owner})"
                    )))
                }
                _ => Err(error),
            },
            _ => Err(error),
        }
    }

    async fn delete(&self, port: u16, proto: MapProto) -> Result<(), SoapError> {
        self.call(
            "DeletePortMapping",
            &[
                ("NewRemoteHost", ""),
                ("NewExternalPort", &port.to_string()),
                ("NewProtocol", proto.as_str()),
            ],
        )
        .await
        .map(drop)
    }

    // Deletes the mapping only while it still points at us
    pub(super) async fn release(&self, client: Ipv4Addr, port: u16, proto: MapProto) {
        if matches!(self.owner(port, proto).await, Ok(Some(owner)) if owner == client) {
            let _ = self.delete(port, proto).await;
        }
    }

    pub(super) async fn owner(
        &self,
        port: u16,
        proto: MapProto,
    ) -> Result<Option<Ipv4Addr>, SoapError> {
        let arguments = [
            ("NewRemoteHost", ""),
            ("NewExternalPort", &port.to_string()),
            ("NewProtocol", proto.as_str()),
        ];
        match self.call("GetSpecificPortMappingEntry", &arguments).await {
            Ok(text) => address(&text, "NewInternalClient").map(Some),
            Err(error) if error.code == Some(NO_SUCH_ENTRY) => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn external_ip(&self) -> Result<Ipv4Addr, SoapError> {
        let text = self.call("GetExternalIPAddress", &[]).await?;
        address(&text, "NewExternalIPAddress")
    }
}

fn address(reply: &str, name: &str) -> Result<Ipv4Addr, SoapError> {
    elements(reply, name)
        .next()
        .ok_or_else(|| SoapError::other(format!("missing {name}")))?
        .parse()
        .map_err(SoapError::other)
}
