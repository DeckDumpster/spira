//! The Concierge's channel plugin, and what the client's managed settings must say to admit it.

use serde_json::Value;

pub const MARKETPLACE: &str = "spira";
pub const PLUGIN: &str = "spira-sub";
/// The plugin as the client names it.
pub const PLUGIN_ID: &str = "spira-sub@spira";

/// The least the managed settings file must say. A channel it does not admit is dropped silently.
pub const MANAGED_SETTINGS_JSON: &str = include_str!("../../spira/claude-plugins/managed-settings.json");

/// Whether managed settings `text` admits the channel. Other entries and keys are allowed: the
/// file applies to every Claude session on the host.
pub fn admits_spira_sub(text: &str) -> Result<(), String> {
    let settings: Value = serde_json::from_str(text).map_err(|e| format!("it does not parse as JSON: {e}"))?;
    if settings.get("channelsEnabled") != Some(&Value::Bool(true)) {
        return Err("channelsEnabled is not true".into());
    }
    let admitted = settings.get("allowedChannelPlugins").and_then(Value::as_array).is_some_and(|allowed| {
        allowed.iter().any(|entry| entry["marketplace"] == MARKETPLACE && entry["plugin"] == PLUGIN)
    });
    if !admitted {
        return Err(format!("allowedChannelPlugins does not list marketplace {MARKETPLACE}, plugin {PLUGIN}"));
    }
    Ok(())
}

/// The one command that writes [`MANAGED_SETTINGS_JSON`] to `path`. It replaces the file.
pub fn sudo_command(path: &str) -> String {
    format!("printf '%s\\n' '{}' | sudo install -D -m 0644 /dev/stdin {path}", MANAGED_SETTINGS_JSON.trim())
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

    #[test_id(tannqu9)]
    #[test]
    fn the_settings_doctor_and_install_ask_for_are_ones_that_admit_the_plugin() {
        assert_eq!(admits_spira_sub(MANAGED_SETTINGS_JSON), Ok(()));
        let command = sudo_command("etc/managed.json");
        assert!(command.contains("sudo install -D -m 0644 /dev/stdin etc/managed.json"), "{command}");
        let quoted = command.split('\'').nth(3).unwrap_or_else(|| panic!("no quoted document in {command}"));
        assert_eq!(admits_spira_sub(quoted), Ok(()), "{command}");
    }

    #[test_id(ti0eacg)]
    #[test]
    fn settings_that_do_not_admit_the_plugin_are_refused_saying_why() {
        for (text, why) in [
            ("{not json", "does not parse"),
            ("[]", "channelsEnabled"),
            (r#"{"allowedChannelPlugins": [{"marketplace": "spira", "plugin": "spira-sub"}]}"#, "channelsEnabled"),
            (r#"{"channelsEnabled": "true"}"#, "channelsEnabled"),
            (r#"{"channelsEnabled": true}"#, "allowedChannelPlugins"),
            (r#"{"channelsEnabled": true, "allowedChannelPlugins": [{"marketplace": "other", "plugin": "spira-sub"}]}"#, "allowedChannelPlugins"),
        ] {
            let said = admits_spira_sub(text).unwrap_err();
            assert!(said.contains(why), "{text}: {said}");
        }
    }
}
