use std::time::Duration;

use risuko_http::{Method, RequestBuilder, StatusCode};
use risuko_share::FileMeta;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use super::{parse_share_input, ResolvedShareSession, ShareService, CANCELLED};
use crate::cloud_auth::CloudAuthClient;

const TICKET_POLLS: u32 = 60;
const TICKET_POLL_INTERVAL: Duration = Duration::from_secs(2);

fn encoded(segment: &str) -> percent_encoding::PercentEncode<'_> {
    percent_encoding::utf8_percent_encode(segment.trim(), percent_encoding::NON_ALPHANUMERIC)
}

// An answer of the share server other than success. `status` is None when there was no answer
pub(super) struct Refusal {
    status: Option<u16>,
    pub message: String,
}

pub(super) async fn fetch<T: DeserializeOwned>(
    request: RequestBuilder,
    fallback: &str,
) -> Result<T, Refusal> {
    let unanswered = |error: String| Refusal {
        status: None,
        message: error,
    };
    let response = request
        .send()
        .await
        .map_err(|error| unanswered(error.to_string()))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(Refusal {
            status: Some(status.as_u16()),
            message: body["error"].as_str().unwrap_or(fallback).to_string(),
        });
    }
    serde_json::from_value(body).map_err(|error| unanswered(error.to_string()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Listed {
    pub share_id: Option<String>,
    pub device_code: Option<String>,
    pub url: Option<String>,
}

impl ShareService {
    pub(super) fn request(
        &self,
        auth: &CloudAuthClient,
        method: Method,
        path: &str,
    ) -> RequestBuilder {
        let url = format!("{}{path}", auth.server_url());
        auth.auth_headers()
            .into_iter()
            .fold(self.http.request(method, url), |request, (name, value)| {
                request.header(name, value)
            })
    }

    pub async fn resolve_by_code(
        &self,
        auth: &CloudAuthClient,
        raw_input: &str,
    ) -> Result<ResolvedShareSession, String> {
        let code = parse_share_input(raw_input);
        let path = format!("/share/code/{}", encoded(&code));
        let request = self.request(auth, Method::GET, &path);
        fetch(request, "Share code not found")
            .await
            .map_err(|refusal| refusal.message)
    }

    pub async fn resolve_by_id(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<ResolvedShareSession, String> {
        self.session(auth, share_id)
            .await
            .map_err(|refusal| refusal.message)
    }

    async fn session(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<ResolvedShareSession, Refusal> {
        if auth.auth_headers().is_empty() {
            return Err(Refusal {
                status: Some(401),
                message: "Login required".to_string(),
            });
        }
        let path = format!("/share/{}?format=json", encoded(share_id));
        let request = self.request(auth, Method::GET, &path);
        fetch(request, "Share session not found").await
    }

    // Polls until the sender has its ticket up
    pub(super) async fn wait_for_ticket(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<(String, Vec<FileMeta>), String> {
        self.cancelled_receives().remove(share_id);
        for _ in 0..TICKET_POLLS {
            let polled = self.session(auth, share_id).await;
            // Asked after the request: it can take long enough for the user to give up
            if self.cancelled_receives().contains(share_id) {
                return Err(CANCELLED.to_string());
            }
            match polled {
                Ok(session) => {
                    if let Some(ticket) = session.ticket {
                        return Ok((ticket, session.files));
                    }
                }
                Err(Refusal {
                    status: Some(status @ 400..=499),
                    message,
                }) if status != 429 => return Err(message),
                Err(_) => {}
            }
            tokio::time::sleep(TICKET_POLL_INTERVAL).await;
        }
        Err("Timed out waiting for the sender".to_string())
    }

    pub(super) async fn delete_remote_share(
        &self,
        auth: &CloudAuthClient,
        share_id: &str,
    ) -> Result<(), String> {
        if auth.auth_headers().is_empty() {
            return Err("Not signed in to revoke remote share".to_string());
        }
        let path = format!("/share/{}", encoded(share_id));
        let response = self
            .request(auth, Method::DELETE, &path)
            .send()
            .await
            .map_err(|error| error.to_string())?;
        let status = response.status();
        if status.is_success() || status == StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(format!("Failed to revoke share (HTTP {})", status.as_u16()))
        }
    }
}
