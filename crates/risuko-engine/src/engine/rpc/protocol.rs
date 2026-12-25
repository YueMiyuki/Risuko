use std::borrow::Cow;

use serde_json::{json, Map, Value};

use super::methods::{self, Needs, Params};
use super::{auth, pbh, Listener, RpcState};

const PARSE_ERROR: i64 = -32700;
pub(super) const INVALID_REQUEST: i64 = -32600;
pub(super) const METHOD_NOT_FOUND: i64 = -32601;
pub(super) const INVALID_PARAMS: i64 = -32602;
pub(super) const MULTICALL: &str = "system.multicall";

#[derive(Debug)]
pub(super) struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    pub(super) fn failed(message: impl Into<String>) -> Self {
        Self {
            code: 1,
            message: message.into(),
        }
    }

    pub(super) fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: INVALID_PARAMS,
            message: message.into(),
        }
    }

    fn method_not_found(message: String) -> Self {
        Self {
            code: METHOD_NOT_FOUND,
            message,
        }
    }

    fn unauthorized() -> Self {
        Self::failed("Unauthorized")
    }

    fn to_value(&self) -> Value {
        json!({ "code": self.code, "message": self.message })
    }
}

impl From<String> for RpcError {
    fn from(message: String) -> Self {
        Self::failed(message)
    }
}

pub(super) type Reply = Result<Value, RpcError>;

pub(super) fn to_text(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

// json! would deep copy the result, which can be very large
fn envelope(id: Value, key: &str, body: Value) -> Value {
    Value::Object(Map::from_iter([
        ("jsonrpc".to_string(), Value::String("2.0".to_string())),
        ("id".to_string(), id),
        (key.to_string(), body),
    ]))
}

pub(super) fn error_envelope(id: Value, error: &RpcError) -> Value {
    envelope(id, "error", error.to_value())
}

pub(super) fn invalid_request(id: Value) -> Value {
    let error = RpcError {
        code: INVALID_REQUEST,
        message: "Invalid Request".to_string(),
    };
    error_envelope(id, &error)
}

pub(super) async fn answer_text(
    state: &RpcState,
    parsed: serde_json::Result<Value>,
) -> Option<Value> {
    match parsed {
        Ok(message) => answer(state, message).await,
        Err(_) => {
            let error = RpcError {
                code: PARSE_ERROR,
                message: "Parse error".to_string(),
            };
            Some(error_envelope(Value::Null, &error))
        }
    }
}

pub(super) async fn answer(state: &RpcState, message: Value) -> Option<Value> {
    match message {
        Value::Array(batch) if !batch.is_empty() => {
            let mut answers = Vec::with_capacity(batch.len());
            for request in batch {
                answers.extend(answer_request(state, request).await);
            }
            (!answers.is_empty()).then_some(Value::Array(answers))
        }
        Value::Object(_) => answer_request(state, message).await,
        _ => Some(invalid_request(Value::Null)),
    }
}

pub(super) async fn answer_request(state: &RpcState, mut request: Value) -> Option<Value> {
    let id = request.get_mut("id").map(Value::take);
    let params = request.get_mut("params").map(Value::take);
    let Some(method) = request
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
    else {
        return Some(invalid_request(id.unwrap_or_default()));
    };

    let mut params = match params {
        None => Vec::new(),
        Some(Value::Array(params)) => params,
        Some(Value::Object(_)) => {
            let error = RpcError::invalid_params("Named params not supported");
            return Some(error_envelope(id.unwrap_or_default(), &error));
        }
        Some(single) => vec![single],
    };

    // Each call inside a multicall carries its own token
    if method != MULTICALL && !auth::authorize(&state.secret, &mut params) {
        let error = RpcError::unauthorized();
        return Some(error_envelope(id.unwrap_or_default(), &error));
    }

    let reply = run(state, &canonical(method), params).await;
    let id = id?;
    Some(match reply {
        Ok(result) => envelope(id, "result", result),
        Err(error) => error_envelope(id, &error),
    })
}

async fn run(state: &RpcState, name: &str, params: Vec<Value>) -> Reply {
    let method = methods::find(name);
    if state.listener == Listener::PeerBanHelper && !method.is_some_and(|m| pbh::serves(m.call)) {
        return Err(RpcError::method_not_found(format!(
            "Method not available on this listener: {name}"
        )));
    }
    let Some(method) = method else {
        return Err(RpcError::method_not_found(format!(
            "Method not found: {name}"
        )));
    };
    if state.from_website && matches!(method.needs, Needs::AppRead | Needs::AppChange) {
        return Err(RpcError::failed(format!(
            "Calling {name} from a website needs an rpc-secret"
        )));
    }
    methods::call(state, method.call, Params(params)).await
}

pub(super) async fn multicall(state: &RpcState, mut params: Vec<Value>) -> Reply {
    let calls = match multicall_index(&params).map(|index| params.swap_remove(index)) {
        Some(Value::Array(calls)) => calls,
        _ => Vec::new(),
    };
    let mut replies = Vec::with_capacity(calls.len());
    for mut call in calls {
        let mut params = match call.get_mut("params").map(Value::take) {
            Some(Value::Array(params)) => params,
            _ => Vec::new(),
        };
        let reply = if auth::authorize(&state.secret, &mut params) {
            let name = call.get("methodName").and_then(Value::as_str);
            run(state, &canonical(name.unwrap_or("")), params).await
        } else {
            Err(RpcError::unauthorized())
        };
        replies.push(match reply {
            Ok(result) => Value::Array(vec![result]),
            Err(error) => error.to_value(),
        });
    }
    Ok(Value::Array(replies))
}

fn multicall_index(params: &[Value]) -> Option<usize> {
    if params.first()?.is_array() {
        return Some(0);
    }
    let has_token = params[0].as_str().is_some_and(|s| s.starts_with("token:"));
    (has_token && params.get(1).is_some_and(Value::is_array)).then_some(1)
}

pub(super) fn multicall_calls(params: &[Value]) -> &[Value] {
    multicall_index(params)
        .and_then(|index| params[index].as_array())
        .map_or(&[], Vec::as_slice)
}

pub(super) fn is_read_only(request: &Value) -> bool {
    let is_read = |name: &str| {
        methods::find(&canonical(name))
            .is_some_and(|m| matches!(m.needs, Needs::Read | Needs::AppRead))
    };
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return true;
    };
    if method != MULTICALL {
        return is_read(method);
    }
    let params = request.get("params").and_then(Value::as_array);
    params.is_none_or(|params| {
        multicall_calls(params).iter().all(|call| {
            call.get("methodName")
                .and_then(Value::as_str)
                .is_some_and(is_read)
        })
    })
}

fn canonical(method: &str) -> Cow<'_, str> {
    match method.strip_prefix("aria2.") {
        Some(name) => Cow::Owned(format!("risuko.{name}")),
        None => Cow::Borrowed(method),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multicall_is_read_only_only_when_every_call_is() {
        let multicall = |names: &[&str]| {
            let calls: Vec<Value> = names.iter().map(|n| json!({"methodName": n})).collect();
            json!({"method": MULTICALL, "params": [calls]})
        };
        assert!(is_read_only(&multicall(&[
            "aria2.tellStatus",
            "risuko.getVersion"
        ])));
        assert!(!is_read_only(&multicall(&[
            "aria2.tellStatus",
            "aria2.remove"
        ])));
        assert!(!is_read_only(&multicall(&["system.multicall"])));
        assert!(is_read_only(&json!({"method": "system.listMethods"})));
        assert!(!is_read_only(&json!({"method": "aria2.nope"})));
    }

    #[test]
    fn multicall_calls_follow_an_optional_token() {
        let calls = json!([{"methodName": "aria2.tellActive"}]);
        for params in [vec![calls.clone()], vec![json!("token:s"), calls.clone()]] {
            assert_eq!(
                multicall_calls(&params),
                calls.as_array().unwrap().as_slice()
            );
        }
        for params in [vec![json!("secret"), calls], vec![json!("token:s")], vec![]] {
            assert!(multicall_calls(&params).is_empty(), "{params:?}");
        }
    }
}
