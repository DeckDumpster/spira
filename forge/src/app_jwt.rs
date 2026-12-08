//! The GitHub App's own JWT: RS256 over `{iat, exp, iss}`, valid for ten minutes, from the App's private key file.

use std::path::Path;

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{RsaKeyPair, RSA_PKCS1_SHA256};

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The JWT for `app_id` as of `now_secs`, signed with the PEM at `key_file` (PKCS#1 or PKCS#8).
pub fn sign(app_id: &str, key_file: &Path, now_secs: u64) -> Result<String, String> {
    if app_id.is_empty() || key_file.as_os_str().is_empty() {
        return Err("no App credentials: SPIRA_GH_APP_ID and SPIRA_GH_APP_KEY are not set".into());
    }
    let pem = std::fs::read_to_string(key_file)
        .map_err(|e| format!("the App key file cannot be read: {e}"))?;
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(body.trim())
        .map_err(|_| "the App key file is not a PEM".to_string())?;
    let key = if pem.contains("BEGIN RSA PRIVATE KEY") {
        RsaKeyPair::from_der(&der)
    } else {
        RsaKeyPair::from_pkcs8(&der)
    }
    .map_err(|_| "the App key file holds no usable RSA key".to_string())?;
    let input = format!(
        "{}.{}",
        b64url(br#"{"alg":"RS256","typ":"JWT"}"#),
        b64url(
            format!(
                r#"{{"iat":{},"exp":{},"iss":"{app_id}"}}"#,
                now_secs.saturating_sub(60),
                now_secs + 540
            )
            .as_bytes()
        )
    );
    let mut sig = vec![0u8; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        input.as_bytes(),
        &mut sig,
    )
    .map_err(|_| "the App key could not sign".to_string())?;
    Ok(format!("{input}.{}", b64url(&sig)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn fixture_key() -> std::path::PathBuf {
        spira_config::resolve::checkout_root_for_process()
            .unwrap()
            .join("forge/tests/fixtures/app-key.pem")
    }

    #[test_id(t55dqzy)]
    #[test]
    fn the_jwt_names_the_app_and_a_missing_or_empty_credential_is_refused() {
        let jwt = sign("123", &fixture_key(), 1_000_000).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[1])
            .unwrap();
        assert_eq!(
            String::from_utf8(claims).unwrap(),
            r#"{"iat":999940,"exp":1000540,"iss":"123"}"#
        );
        assert!(sign("", &fixture_key(), 0).is_err() && sign("1", Path::new(""), 0).is_err());
        assert!(sign("1", Path::new("no-such-key.pem"), 0)
            .unwrap_err()
            .contains("cannot be read"));
    }
}
