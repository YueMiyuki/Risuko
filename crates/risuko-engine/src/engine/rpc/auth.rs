use serde_json::Value;
use sha2::{Digest, Sha256};

use super::protocol;

pub(super) fn authorize(secret: &str, params: &mut Vec<Value>) -> bool {
    let token = token(params);
    let is_authorized = secret.is_empty() || token.is_some_and(|t| secret_matches(t, secret));
    if is_authorized && token.is_some() {
        params.remove(0);
    }
    is_authorized
}

// A WebSocket hears about tasks only after one of its calls carried the secret
pub(super) fn carries_secret(secret: &str, message: &Value) -> bool {
    let is_secret = |params: Option<&Value>| {
        params
            .and_then(Value::as_array)
            .and_then(|params| token(params))
            .is_some_and(|t| secret_matches(t, secret))
    };
    match message {
        Value::Array(batch) => batch.iter().any(|item| carries_secret(secret, item)),
        Value::Object(request) => {
            let params = request.get("params");
            if request.get("method").and_then(Value::as_str) != Some(protocol::MULTICALL) {
                return is_secret(params);
            }
            params.and_then(Value::as_array).is_some_and(|params| {
                protocol::multicall_calls(params)
                    .iter()
                    .any(|call| is_secret(call.get("params")))
            })
        }
        _ => false,
    }
}

fn token(params: &[Value]) -> Option<&str> {
    params.first()?.as_str()?.strip_prefix("token:")
}

// Comparing digests byte by byte takes the same time wherever the guess goes wrong
fn secret_matches(provided: &str, secret: &str) -> bool {
    let provided = Sha256::digest(provided.as_bytes());
    let secret = Sha256::digest(secret.as_bytes());
    let difference = provided
        .iter()
        .zip(secret.iter())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b));
    difference == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_token_is_checked_and_taken_off_the_params() {
        for (secret, params, is_authorized, left) in [
            ("", json!(["hello"]), true, json!(["hello"])),
            ("", json!(["token:abc", "arg"]), true, json!(["arg"])),
            ("s", json!(["token:s", "gid"]), true, json!(["gid"])),
            (
                "s",
                json!(["token:wrong", "gid"]),
                false,
                json!(["token:wrong", "gid"]),
            ),
            ("s", json!(["s", "gid"]), false, json!(["s", "gid"])),
            ("s", json!([42]), false, json!([42])),
            ("s", json!([]), false, json!([])),
        ] {
            let mut list = params.as_array().unwrap().clone();
            assert_eq!(authorize(secret, &mut list), is_authorized, "{params}");
            assert_eq!(Value::Array(list), left, "{params}");
        }
    }
}
