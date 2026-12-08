//! Whether a Claude config directory holds a sign-in, read from the client's own credentials file.

use serde_json::Value;
use std::path::Path;

/// What a signed-in directory says about its account. No token is carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignIn {
    pub subscription: Option<String>,
    pub tier: Option<String>,
}

/// `<dir>/.credentials.json` holds a non-empty `claudeAiOauth.refreshToken`; else which of those
/// facts fails, naming `dir`.
pub fn check(dir: &Path) -> Result<SignIn, String> {
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let file = dir.join(".credentials.json");
    if !file.is_file() {
        return judge(dir, None);
    }
    match std::fs::read_to_string(&file) {
        Ok(text) => judge(dir, Some(&text)),
        Err(e) => Err(format!("{} is unreadable: {}", file.display(), e.kind())),
    }
}

/// [`check`] over the text of `<dir>/.credentials.json`, `None` when it could not be read.
pub fn judge(dir: &Path, credentials: Option<&str>) -> Result<SignIn, String> {
    let file = dir.join(".credentials.json");
    let Some(text) = credentials else {
        return Err(format!(
            "{} has no readable .credentials.json",
            dir.display()
        ));
    };
    let creds: Value =
        serde_json::from_str(text).map_err(|_| format!("{} is not JSON", file.display()))?;
    let oauth = &creds["claudeAiOauth"];
    if oauth["refreshToken"].as_str().is_none_or(str::is_empty) {
        return Err(format!("{} holds no claudeAiOauth sign-in", file.display()));
    }
    let field = |k: &str| {
        oauth[k]
            .as_str()
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    Ok(SignIn {
        subscription: field("subscriptionType"),
        tier: field("rateLimitTier"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "sk-fixture-refresh-token";

    fn dir_with(creds: Option<&str>) -> testkit::TempDir {
        let d = testkit::TempDir::new("signin");
        if let Some(c) = creds {
            std::fs::write(d.path().join(".credentials.json"), c).unwrap();
        }
        d
    }

    fn refused(d: &testkit::TempDir, want: &str) {
        let e = check(d.path()).unwrap_err();
        assert!(e.contains(&d.path().display().to_string()), "{e}");
        assert!(e.contains(want), "{e}");
        assert!(!e.contains(TOKEN), "{e}");
    }

    #[test_id(tigohba)]
    #[test]
    fn a_signed_in_directory_reads_back_its_subscription_and_tier() {
        let d = dir_with(Some(&format!(
            r#"{{"claudeAiOauth":{{"refreshToken":"{TOKEN}","subscriptionType":"max","rateLimitTier":"max_5x"}}}}"#
        )));
        let s = check(d.path()).unwrap();
        assert_eq!(
            s,
            SignIn {
                subscription: Some("max".into()),
                tier: Some("max_5x".into())
            }
        );
    }

    #[test_id(tbwpvmp)]
    #[test]
    fn a_missing_directory_is_refused_naming_it() {
        let d = testkit::TempDir::new("signin");
        let gone = d.path().join("gone");
        let e = check(&gone).unwrap_err();
        assert!(
            e.contains(&gone.display().to_string()) && e.contains("not a directory"),
            "{e}"
        );
    }

    #[test_id(tihgz1k)]
    #[test]
    fn a_directory_without_a_credentials_file_is_refused() {
        refused(&dir_with(None), "no readable .credentials.json");
    }

    #[test_id(t7hcqws)]
    #[test]
    fn a_credentials_file_that_is_not_json_is_refused() {
        refused(&dir_with(Some(&format!("{TOKEN} not json"))), "not JSON");
    }

    #[test_id(thsmxyv)]
    #[test]
    fn a_credentials_file_without_claude_ai_oauth_is_refused() {
        refused(
            &dir_with(Some(&format!(r#"{{"mcpOAuth":{{"x":"{TOKEN}"}}}}"#))),
            "no claudeAiOauth sign-in",
        );
    }

    #[test_id(t6aj41z)]
    #[test]
    fn an_empty_refresh_token_is_refused() {
        refused(
            &dir_with(Some(
                r#"{"claudeAiOauth":{"refreshToken":"","accessToken":"sk-fixture-access"}}"#,
            )),
            "no claudeAiOauth sign-in",
        );
    }
}
