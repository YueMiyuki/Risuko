use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::os_services::updates_via_package_manager;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const UPDATER_PUBKEY: &str = match option_env!("RISUKO_UPDATER_PUBKEY") {
    Some(v) => v,
    None => "",
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub url: String,
    pub signature: Option<String>,
}

pub fn is_signed_updater_available() -> bool {
    !updates_via_package_manager() && !UPDATER_PUBKEY.trim().is_empty()
}

pub async fn check_for_updates(proxy_url: Option<String>) -> Result<Option<UpdateInfo>, String> {
    if updates_via_package_manager() {
        return Ok(None);
    }
    let target = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    let arch = match std::env::consts::ARCH {
        "x86" => "i686",
        other => other,
    };
    let endpoint = format!("https://risuko.app/api/update/{target}/{arch}/{CURRENT_VERSION}");
    let mut builder = risuko_http::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("Risuko/{CURRENT_VERSION}"));
    if let Some(proxy_str) = proxy_url.filter(|s| !s.trim().is_empty()) {
        let proxy = risuko_http::Proxy::all(proxy_str.trim())
            .map_err(|e| format!("Invalid proxy URL: {e}"))?;
        builder = builder.proxy(proxy);
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let resp = client
        .get(endpoint)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 204 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("Update server returned HTTP {}", resp.status()));
    }
    let info: UpdateInfo = resp.json().await.map_err(|e| e.to_string())?;
    if !is_newer_version(CURRENT_VERSION, info.version.trim()) {
        return Ok(None);
    }
    Ok(Some(info))
}

#[derive(Debug, PartialEq, Eq)]
struct ParsedVersion {
    core: (u64, u64, u64),
    pre: Option<Vec<String>>,
}

fn parse_version(raw: &str) -> Option<ParsedVersion> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let without_build = trimmed.split('+').next()?;
    let (core_part, pre_part) = match without_build.split_once('-') {
        Some((c, p)) if !p.is_empty() => (c, Some(p)),
        Some(_) => return None,
        None => (without_build, None),
    };
    let mut nums = core_part.split('.');
    let major = nums.next()?.parse().ok()?;
    let minor = nums.next()?.parse().ok()?;
    let patch = nums.next()?.parse().ok()?;
    if nums.next().is_some() {
        return None;
    }
    let pre = pre_part.map(|p| p.split('.').map(str::to_string).collect());
    Some(ParsedVersion {
        core: (major, minor, patch),
        pre,
    })
}

fn compare_pre_ident(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<u64>(), b.parse::<u64>()) {
        (Ok(na), Ok(nb)) => na.cmp(&nb),
        (Ok(_), Err(_)) => std::cmp::Ordering::Less,
        (Err(_), Ok(_)) => std::cmp::Ordering::Greater,
        (Err(_), Err(_)) => a.cmp(b),
    }
}

fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some(cur), Some(cand)) = (parse_version(current), parse_version(candidate)) else {
        return false;
    };
    if cand.core != cur.core {
        return cand.core > cur.core;
    }
    match (cur.pre, cand.pre) {
        (None, None) => false,
        (Some(_), None) => true,
        (None, Some(_)) => false,
        (Some(cur_ids), Some(cand_ids)) => {
            for (a, b) in cur_ids.iter().zip(cand_ids.iter()) {
                let ord = compare_pre_ident(b, a);
                if ord != std::cmp::Ordering::Equal {
                    return ord == std::cmp::Ordering::Greater;
                }
            }
            cand_ids.len() > cur_ids.len()
        }
    }
}

fn decode_base64_standard(input: &str) -> Result<Vec<u8>, String> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || !bytes.len().is_multiple_of(4) {
        return Err("Invalid base64 signature length".to_string());
    }
    let decode_val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("Invalid base64 signature character".to_string()),
        }
    };
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    for (idx, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
        let is_last = idx + 1 == bytes.len() / 4;
        let pad = if chunk[3] == b'=' {
            if chunk[2] == b'=' {
                2
            } else {
                1
            }
        } else {
            0
        };
        if pad > 0 && !is_last {
            return Err("Invalid base64 padding".to_string());
        }
        let a = decode_val(chunk[0])?;
        let b = decode_val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if pad < 2 {
            let c = decode_val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if pad == 0 {
                let d = decode_val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn decode_minisign_signature(signature_text: &str) -> Result<minisign_verify::Signature, String> {
    let trimmed = signature_text.trim();
    if trimmed.starts_with("untrusted comment:") {
        return minisign_verify::Signature::decode(trimmed).map_err(|e| e.to_string());
    }
    let decoded = decode_base64_standard(trimmed)?;
    let utf8 = String::from_utf8(decoded).map_err(|e| format!("Invalid UTF-8 signature: {e}"))?;
    minisign_verify::Signature::decode(utf8.trim()).map_err(|e| e.to_string())
}

fn validate_trusted_comment(
    trusted_comment: &str,
    expected_file: Option<&str>,
    expected_version: Option<&str>,
) -> Result<(), String> {
    let trimmed = trusted_comment.trim();
    if trimmed.is_empty() {
        return Err("Missing signature trusted comment".to_string());
    }
    let mut file_val: Option<&str> = None;
    let mut version_val: Option<&str> = None;
    for field in trimmed.split('\t') {
        if let Some((k, v)) = field.split_once(':') {
            match k.trim() {
                "file" => file_val = Some(v.trim()),
                "version" => version_val = Some(v.trim()),
                _ => {}
            }
        }
    }
    if let Some(expected) = expected_file {
        if file_val != Some(expected) {
            return Err(format!(
                "Signature file metadata mismatch: expected {expected}"
            ));
        }
    }
    if let Some(expected) = expected_version {
        let want = expected.trim().trim_start_matches(['v', 'V']);
        let got = version_val.map(|v| v.trim_start_matches(['v', 'V']));
        if got != Some(want) {
            return Err(format!(
                "Signature version metadata mismatch: expected {want}"
            ));
        }
    }
    if expected_file.is_none()
        && expected_version.is_none()
        && file_val.is_none()
        && version_val.is_none()
    {
        return Err("Signature trusted comment missing metadata".to_string());
    }
    Ok(())
}

fn decode_minisign_pubkey(pubkey_text: &str) -> Result<minisign_verify::PublicKey, String> {
    let trimmed = pubkey_text.trim();
    if trimmed.is_empty() {
        return Err("No signing public key configured".to_string());
    }
    if trimmed.starts_with("untrusted comment:") {
        return minisign_verify::PublicKey::decode(trimmed).map_err(|e| e.to_string());
    }
    if let Ok(pk) = minisign_verify::PublicKey::from_base64(trimmed) {
        return Ok(pk);
    }
    let decoded = decode_base64_standard(trimmed)?;
    let utf8 = String::from_utf8(decoded).map_err(|e| format!("Invalid UTF-8 public key: {e}"))?;
    minisign_verify::PublicKey::decode(utf8.trim()).map_err(|e| e.to_string())
}

pub fn verify_minisign_payload(
    payload: &[u8],
    signature_text: &str,
    expected_file: Option<&str>,
    expected_version: Option<&str>,
) -> Result<(), String> {
    let pk = decode_minisign_pubkey(UPDATER_PUBKEY)?;
    let sig = decode_minisign_signature(signature_text)?;
    pk.verify(payload, &sig, false).map_err(|e| e.to_string())?;
    validate_trusted_comment(sig.trusted_comment(), expected_file, expected_version)
}

#[cfg(test)]
mod tests {
    use super::{
        decode_base64_standard, decode_minisign_pubkey, is_newer_version, validate_trusted_comment,
        UpdateInfo,
    };

    #[test]
    fn trusted_comment_validation_checks_file_and_version() {
        let ok = "file:Risuko_1.4.0_darwin_arm64.app.tar.gz\tversion:1.4.0";
        assert!(validate_trusted_comment(
            ok,
            Some("Risuko_1.4.0_darwin_arm64.app.tar.gz"),
            Some("1.4.0")
        )
        .is_ok());
        assert!(validate_trusted_comment(ok, Some("wrong.tar.gz"), Some("1.4.0")).is_err());
        assert!(validate_trusted_comment(
            ok,
            Some("Risuko_1.4.0_darwin_arm64.app.tar.gz"),
            Some("1.5.0")
        )
        .is_err());
        assert!(validate_trusted_comment("", None, None).is_err());
        assert!(validate_trusted_comment("arbitrary text", None, None).is_err());
    }

    #[test]
    fn semver_comparison_rejects_downgrades_and_equal_versions() {
        assert!(!is_newer_version("1.3.0", "1.3.0"));
        assert!(!is_newer_version("1.3.0", "1.2.9"));
        assert!(!is_newer_version("1.3.0", "1.3.0-rc.1"));
        assert!(is_newer_version("1.3.0-rc.1", "1.3.0"));
        assert!(is_newer_version("1.3.0-rc.2", "1.3.0-rc.10"));
        assert!(is_newer_version("1.3.0", "v1.4.0"));
        assert!(!is_newer_version("1.3.0", ""));
    }

    #[test]
    fn update_info_defaults_missing_notes_field() {
        let info: UpdateInfo =
            serde_json::from_str(r#"{"version":"1.4.0","url":"https://risuko.app/dl"}"#)
                .expect("deserialize without notes");
        assert_eq!(info.notes, "");
    }

    #[test]
    fn base64_decoder_round_trips_standard_text() {
        assert_eq!(
            decode_base64_standard("dW50cnVzdGVkIGNvbW1lbnQ6IHRlc3Q=").unwrap(),
            b"untrusted comment: test"
        );
        assert!(decode_base64_standard("not!valid").is_err());
    }

    #[test]
    fn pubkey_decoder_accepts_bare_raw_and_tauri_base64_formats() {
        let bare = "RWTd4Yzh9GXgnM46g1U78JdfLJDLxX+n8kRPAkn/Vdhm6KLi7JHknZSn";
        let raw_two_line = format!("untrusted comment: minisign public key\n{bare}\n");
        let tauri_b64 = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUldUZDRZemg5R1hnbk00NmcxVTc4SmRmTEpETHhYK244a1JQQWtuL1ZkaG02S0xpN0pIa25aU24K";
        assert!(decode_minisign_pubkey(bare).is_ok());
        assert!(decode_minisign_pubkey(&raw_two_line).is_ok());
        assert!(decode_minisign_pubkey(tauri_b64).is_ok());
        assert!(decode_minisign_pubkey("").is_err());
        assert!(decode_minisign_pubkey("not-a-valid-key").is_err());
    }
}
