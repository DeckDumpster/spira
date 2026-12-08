#[macro_use]
extern crate spira_test_id;
use pilgrim_login::{clear_needs_auth, client_config_dir, login_url};
use std::ffi::OsStr;
#[test_id(tzvo4io)]
#[test]
fn the_login_url_is_the_base_plus_the_code_and_the_base_must_be_http() {
    assert_eq!(
        login_url("https://id.x/lc/", "abc").unwrap(),
        "https://id.x/lc/abc"
    );
    assert!(login_url("ssh://id.x/lc/", "abc").is_err());
}

#[test_id(t7y15dt)]
#[test]
fn the_needs_auth_cache_is_read_from_the_config_directory_itself() {
    let scratch = testkit::TempDir::new("pilgrim-login-cache");
    let dir = scratch.path().to_path_buf();
    let cache = dir.join("mcp-needs-auth-cache.json");
    std::fs::write(&cache, r#"{"shop":{"at":1},"other":{"at":2}}"#).unwrap();
    assert!(clear_needs_auth(&dir, "shop"));
    let left: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cache).unwrap()).unwrap();
    assert_eq!(left, serde_json::json!({"other":{"at":2}}));
}

#[test_id(tf60nas)]
#[test]
fn the_client_dir_is_the_named_one_else_home_dot_claude() {
    let (named, home) = (Some(OsStr::new("acct")), Some(OsStr::new("h")));
    assert_eq!(
        client_config_dir(named, home).unwrap(),
        std::path::Path::new("acct")
    );
    assert_eq!(
        client_config_dir(Some(OsStr::new("")), home).unwrap(),
        std::path::Path::new("h/.claude")
    );
    assert_eq!(
        client_config_dir(None, home).unwrap(),
        std::path::Path::new("h/.claude")
    );
    assert!(client_config_dir(None, None).is_none());
}
