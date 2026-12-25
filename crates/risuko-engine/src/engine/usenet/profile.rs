use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetProviderProfile {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub security_mode: String,
    pub enabled: bool,
    pub priority: i32,
    pub max_connections: u32,
    pub allow_plain: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<u64>,
}

pub fn validate_provider_profile(profile: &UsenetProviderProfile) -> Result<(), String> {
    if profile.id.trim().is_empty() || profile.host.trim().is_empty() {
        return Err("Usenet provider id and host are required".into());
    }
    if profile.port == 0 {
        return Err("Usenet provider port must be between 1 and 65535".into());
    }
    match profile.security_mode.as_str() {
        "implicit-tls" | "starttls" => {}
        "plain" if profile.allow_plain => {}
        "plain" => return Err("Plain NNTP requires explicit per-profile opt-in".into()),
        _ => return Err("Unsupported Usenet security mode".into()),
    }
    if profile.max_connections == 0 {
        return Err("Usenet provider max connections must be positive".into());
    }
    Ok(())
}

pub fn profiles_from_options(
    options: &Map<String, Value>,
) -> Result<Vec<UsenetProviderProfile>, String> {
    let value = options
        .get("usenet-profiles")
        .or_else(|| options.get("usenetProfiles"))
        .ok_or("No Usenet provider profiles configured")?;
    let entries = value
        .as_array()
        .ok_or("Invalid Usenet provider profiles: not a list")?;
    let read = |entry| {
        UsenetProviderProfile::deserialize(entry)
            .inspect_err(|error| tracing::warn!("Skipping an unreadable Usenet server: {error}"))
            .ok()
    };
    Ok(entries.iter().filter_map(read).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_transport_requires_explicit_opt_in() {
        let mut profile = UsenetProviderProfile {
            id: "a".into(),
            name: "a".into(),
            host: "news".into(),
            port: 119,
            security_mode: "plain".into(),
            enabled: true,
            priority: 0,
            max_connections: 1,
            allow_plain: false,
            deleted_at: None,
            updated_at: None,
        };
        assert!(validate_provider_profile(&profile).is_err());
        profile.allow_plain = true;
        assert!(validate_provider_profile(&profile).is_ok());
    }
}
