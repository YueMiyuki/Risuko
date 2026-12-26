use bytes::Bytes;
use http::{header, HeaderMap, HeaderValue, Request, StatusCode};
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use serde_json::Value;
use sha1::{Digest, Sha1};
use tokio::sync::broadcast::error::RecvError;

use super::http::{text_response, HttpResponse};
use super::ws::{ServerWebSocket, WsMessage};
use super::{auth, protocol, Connection, Listener, RpcState};

const ACCEPT_GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

type Socket = ServerWebSocket<TokioIo<hyper::upgrade::Upgraded>>;

pub(super) fn is_upgrade(headers: &HeaderMap) -> bool {
    headers
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
}

pub(super) fn upgrade(
    state: RpcState,
    connection: &Connection,
    request: Request<Incoming>,
) -> HttpResponse {
    let Some(key) = request
        .headers()
        .get(header::SEC_WEBSOCKET_KEY)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|key| !key.is_empty())
    else {
        return text_response(StatusCode::BAD_REQUEST, "Missing Sec-WebSocket-Key");
    };
    let digest = Sha1::new()
        .chain_update(key.as_bytes())
        .chain_update(ACCEPT_GUID)
        .finalize();
    let accept = data_encoding::BASE64.encode(&digest);
    let Ok(accept) = HeaderValue::from_str(&accept) else {
        return text_response(StatusCode::INTERNAL_SERVER_ERROR, "");
    };

    let upgraded = hyper::upgrade::on(request);
    let connection = connection.clone();
    tokio::spawn(async move {
        let serving = async {
            if let Ok(upgraded) = upgraded.await {
                serve(state, ServerWebSocket::new(TokioIo::new(upgraded))).await;
            }
        };
        tokio::select! {
            biased;
            _ = connection.stopped.cancelled() => {}
            _ = serving => {}
        }
    });

    let mut response = text_response(StatusCode::SWITCHING_PROTOCOLS, Bytes::new());
    let headers = response.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    response
}

async fn serve(state: RpcState, mut socket: Socket) {
    let mut events = state.events.subscribe();
    let mut uses_aria2 = state.listener == Listener::PeerBanHelper;
    let mut is_authorized = state.secret.is_empty();

    loop {
        let outgoing = tokio::select! {
            message = socket.next_message() => match message {
                Some(Ok(WsMessage::Text(text))) => {
                    let parsed = serde_json::from_str::<Value>(&text);
                    if let Ok(message) = &parsed {
                        uses_aria2 = uses_aria2 || uses_aria2_names(message);
                        is_authorized = is_authorized || auth::carries_secret(&state.secret, message);
                    }
                    let answer = protocol::answer(&state, parsed).await;
                    answer.map(|answer| protocol::to_text(&answer))
                }
                Some(Ok(WsMessage::Ping(payload))) => {
                    if socket.send_pong(&payload).await.is_err() {
                        break;
                    }
                    None
                }
                Some(Ok(WsMessage::Close(_)) | Err(_)) | None => break,
                Some(Ok(WsMessage::Binary(_) | WsMessage::Pong(_))) => None,
            },
            event = events.recv() => match event {
                Ok(event) if is_authorized => {
                    let notification = event.to_notification(uses_aria2);
                    notification.map(|event| protocol::to_text(&event))
                }
                Ok(_) => None,
                Err(RecvError::Lagged(missed)) => {
                    tracing::warn!("WebSocket client lagged, dropped {missed} event(s)");
                    None
                }
                Err(RecvError::Closed) => break,
            },
        };
        if let Some(outgoing) = outgoing {
            if socket.send_text(&outgoing).await.is_err() {
                break;
            }
        }
    }
}

// Notifications are named the way the client names its calls
fn uses_aria2_names(message: &Value) -> bool {
    match message {
        Value::Array(batch) => batch.iter().any(uses_aria2_names),
        _ => message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method.starts_with("aria2.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aria2_names_are_noticed_in_single_and_batch_requests() {
        assert!(uses_aria2_names(&json!({"method": "aria2.tellActive"})));
        assert!(uses_aria2_names(&json!([
            {"method": "risuko.tellActive"},
            {"method": "aria2.getGlobalStat"}
        ])));
        assert!(!uses_aria2_names(&json!({"method": "risuko.tellActive"})));
        assert!(!uses_aria2_names(&json!({"method": "system.listMethods"})));
    }
}
