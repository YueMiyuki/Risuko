use base64::Engine as _;
use minisign_verify::{PublicKey, Signature};

// The signed comment names the file and the version, so an older package cannot pose as this one
pub fn check_comment(comment: &str, file: &str, version: &str) -> Result<(), String> {
    let field = |name: &str| {
        let mut fields = comment.trim().split('\t').filter_map(|f| f.split_once(':'));
        let found = fields.rfind(|(key, _)| key.trim() == name);
        found.map(|(_, value)| value.trim())
    };
    let plain = |version: &str| version.trim().trim_start_matches(['v', 'V']).to_string();
    if field("file") != Some(file) {
        return Err(format!("Signature file metadata mismatch: expected {file}"));
    }
    if field("version").map(plain) != Some(plain(version)) {
        return Err(format!(
            "Signature version metadata mismatch: expected {version}"
        ));
    }
    Ok(())
}

// Tauri hands out the two-line minisign files as base64
fn decode_text(base64: &str) -> Result<String, String> {
    let clean: String = base64
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(clean)
        .map_err(|e| format!("Invalid base64: {e}"))?;
    String::from_utf8(bytes).map_err(|e| format!("Invalid UTF-8: {e}"))
}

pub fn decode_signature(text: &str) -> Result<Signature, String> {
    let text = text.trim();
    let decoded = if text.starts_with("untrusted comment:") {
        text.to_string()
    } else {
        decode_text(text)?
    };
    Signature::decode(decoded.trim()).map_err(|e| e.to_string())
}

pub fn decode_pubkey(text: &str) -> Result<PublicKey, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("No signing public key configured".to_string());
    }
    if let Ok(key) = PublicKey::from_base64(text) {
        return Ok(key);
    }
    let decoded = if text.starts_with("untrusted comment:") {
        text.to_string()
    } else {
        decode_text(text)?
    };
    PublicKey::decode(decoded.trim()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::{check_comment, decode_pubkey};

    #[test]
    fn trusted_comment_validation_checks_file_and_version() {
        let file = "Risuko_1.4.0_darwin_arm64.app.tar.gz";
        let signed = "file:Risuko_1.4.0_darwin_arm64.app.tar.gz\tversion:1.4.0";
        assert!(check_comment(signed, file, "v1.4.0").is_ok());
        assert!(check_comment(signed, "wrong.tar.gz", "1.4.0").is_err());
        assert!(check_comment(signed, file, "1.5.0").is_err());
        assert!(check_comment("", file, "1.4.0").is_err());
        assert!(check_comment("arbitrary text", file, "1.4.0").is_err());
    }

    #[test]
    fn pubkey_decoder_accepts_bare_raw_and_tauri_base64_formats() {
        let bare = "RWTd4Yzh9GXgnM46g1U78JdfLJDLxX+n8kRPAkn/Vdhm6KLi7JHknZSn";
        let raw_two_line = format!("untrusted comment: minisign public key\n{bare}\n");
        let tauri_b64 = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXkKUldUZDRZemg5R1hnbk00NmcxVTc4SmRmTEpETHhYK244a1JQQWtuL1ZkaG02S0xpN0pIa25aU24K";
        assert!(decode_pubkey(bare).is_ok());
        assert!(decode_pubkey(&raw_two_line).is_ok());
        assert!(decode_pubkey(tauri_b64).is_ok());
        assert!(decode_pubkey("").is_err());
        assert!(decode_pubkey("not-a-valid-key").is_err());
    }
}
