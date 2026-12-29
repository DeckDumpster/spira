//! The Concierge's channel plugin, and what the client's managed settings must say to admit it.

use crate::release_skew::CURRENT;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const MARKETPLACE: &str = "spira";
pub const PLUGIN: &str = "spira-sub";
/// The plugin as the client names it.
pub const PLUGIN_ID: &str = "spira-sub@spira";

/// The least the managed settings file must say. A channel it does not admit is dropped silently.
pub const MANAGED_SETTINGS_JSON: &str =
    include_str!("../../spira/claude-plugins/managed-settings.json");

/// Where a release ships the channel plugin's marketplace, relative to its root.
pub const RELEASE_MARKETPLACE: &str = "spira/claude-plugins";

/// The marketplace folder the client is given. It goes through `current`, so it never names one
/// release.
pub fn marketplace_dir(releases: &Path) -> PathBuf {
    releases.join(CURRENT).join(RELEASE_MARKETPLACE)
}

/// Whether `claude plugin list --json` output shows the plugin installed at user scope and read
/// from [`marketplace_dir`]; else which of those facts fails.
pub fn installed_from_current(list_json: &str, releases: &Path) -> Result<(), String> {
    let list: Vec<Value> = serde_json::from_str(list_json)
        .map_err(|e| format!("the plugin list does not parse as JSON: {e}"))?;
    let want = marketplace_dir(releases).join(PLUGIN);
    let mut why = format!("the client lists no {PLUGIN_ID} entry");
    // The client may list one id at several scopes; any entry that is right is enough.
    for entry in list.iter().filter(|e| e["id"] == PLUGIN_ID) {
        let said = |key: &str| entry[key].as_str().unwrap_or("(none)").to_string();
        if entry["scope"] != "user" {
            why = format!(
                "{PLUGIN_ID} is installed at scope {}, not user",
                said("scope")
            );
        } else if entry["readFromFolder"].as_str().map(Path::new) != Some(want.as_path()) {
            return Err(format!(
                "{PLUGIN_ID} is read from {}, not {}",
                said("readFromFolder"),
                want.display()
            ));
        } else {
            return Ok(());
        }
    }
    Err(why)
}

/// Whether managed settings `text` admits the channel. Other entries and keys are allowed: the
/// file applies to every Claude session on the host.
pub fn admits_spira_sub(text: &str) -> Result<(), String> {
    let settings: Value =
        serde_json::from_str(text).map_err(|e| format!("it does not parse as JSON: {e}"))?;
    if settings.get("channelsEnabled") != Some(&Value::Bool(true)) {
        return Err("channelsEnabled is not true".into());
    }
    let admitted = settings
        .get("allowedChannelPlugins")
        .and_then(Value::as_array)
        .is_some_and(|allowed| {
            allowed
                .iter()
                .any(|entry| entry["marketplace"] == MARKETPLACE && entry["plugin"] == PLUGIN)
        });
    if !admitted {
        return Err(format!(
            "allowedChannelPlugins does not list marketplace {MARKETPLACE}, plugin {PLUGIN}"
        ));
    }
    Ok(())
}

/// The one command that writes [`MANAGED_SETTINGS_JSON`] to `path`. It replaces the file. macOS's
/// `install` has no `-D` for this, and the folder there has a space in its name.
pub fn sudo_command(path: &str) -> String {
    let dir = Path::new(path).parent().unwrap_or(Path::new("/")).display();
    format!(
        "printf '%s\\n' '{}' | (sudo mkdir -p '{dir}' && sudo tee '{path}' >/dev/null)",
        MANAGED_SETTINGS_JSON.trim()
    )
}

/// What a person is told when the file at `path` does not admit the channel.
pub fn how_to_admit(path: &str) -> String {
    format!(
        "{path} must hold at least:\n{}\nOnly root writes it. Where it holds nothing else: {}\nWhere it holds other settings, add these keys to it by hand: that command replaces the file.",
        MANAGED_SETTINGS_JSON.trim(),
        sudo_command(path)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test_id(tannqu9)]
    #[test]
    fn the_settings_doctor_and_install_ask_for_are_ones_that_admit_the_plugin() {
        assert_eq!(admits_spira_sub(MANAGED_SETTINGS_JSON), Ok(()));
        let command = sudo_command("etc/managed.json");
        assert!(
            command.ends_with("(sudo mkdir -p 'etc' && sudo tee 'etc/managed.json' >/dev/null)"),
            "{command}"
        );
        let quoted = command
            .split('\'')
            .nth(3)
            .unwrap_or_else(|| panic!("no quoted document in {command}"));
        assert_eq!(admits_spira_sub(quoted), Ok(()), "{command}");
    }

    const INSTALLED: &str = r#"[{"id": "other@x", "scope": "user"},
        {"id": "spira-sub@spira", "version": "1.0.0", "scope": "user", "enabled": false,
         "installPath": "cache/spira/spira-sub/1.0.0",
         "readFromFolder": "releases/current/spira/claude-plugins/spira-sub"}]"#;

    #[test_id(tdx80l3)]
    #[test]
    fn the_plugin_counts_as_installed_when_the_client_lists_it_at_user_scope_from_current() {
        assert_eq!(
            installed_from_current(INSTALLED, Path::new("releases")),
            Ok(())
        );
    }

    #[test_id(t2xggko)]
    #[test]
    fn a_list_without_that_entry_is_refused_naming_the_fact_that_failed() {
        let edited = |from: &str, to: &str| INSTALLED.replace(from, to);
        for (list, why) in [
            ("[]".to_string(), "no spira-sub@spira entry"),
            (
                edited("\"spira-sub@spira\"", "\"spira-sub@other\""),
                "no spira-sub@spira entry",
            ),
            (
                edited(
                    "\"scope\": \"user\", \"enabled\"",
                    "\"scope\": \"project\", \"enabled\"",
                ),
                "scope project",
            ),
            (
                edited("releases/current/", "releases/0123abc/"),
                "releases/0123abc/spira/claude-plugins/spira-sub",
            ),
            ("not json".to_string(), "does not parse as JSON"),
        ] {
            let said = installed_from_current(&list, Path::new("releases")).unwrap_err();
            assert!(said.contains(why), "{list}: {said}");
        }
    }

    #[test_id(ti0eacg)]
    #[test]
    fn settings_that_do_not_admit_the_plugin_are_refused_saying_why() {
        for (text, why) in [
            ("{not json", "does not parse"),
            ("[]", "channelsEnabled"),
            (
                r#"{"allowedChannelPlugins": [{"marketplace": "spira", "plugin": "spira-sub"}]}"#,
                "channelsEnabled",
            ),
            (r#"{"channelsEnabled": "true"}"#, "channelsEnabled"),
            (r#"{"channelsEnabled": true}"#, "allowedChannelPlugins"),
            (
                r#"{"channelsEnabled": true, "allowedChannelPlugins": [{"marketplace": "other", "plugin": "spira-sub"}]}"#,
                "allowedChannelPlugins",
            ),
        ] {
            let said = admits_spira_sub(text).unwrap_err();
            assert!(said.contains(why), "{text}: {said}");
        }
    }
}
