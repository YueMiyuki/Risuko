use serde_json::{Map, Value};

mod headless;
mod retry;
mod script;

pub(crate) use headless::{spawn, PolicyTask};
pub use retry::{is_permanent_error, RetryQueue, RetryRules};
pub use script::{ScriptOutcome, ScriptRules, ScriptSubject};

fn number(settings: &Map<String, Value>, key: &str) -> Option<f64> {
    let number = match settings.get(key)? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    number.is_finite().then_some(number)
}

fn text<'a>(settings: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    settings.get(key).and_then(Value::as_str)
}
