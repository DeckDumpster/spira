//! Whether Tailscale Funnel forwards the webhook path to the `forge.changed` listener, judged from
//! `tailscaled`'s status and serve configuration. The scheduler judges it on `tailscaled`'s own
//! notifications; doctor judges it once, on request.

use serde_json::Value;

pub const PATH: &str = "/github"; // not a path: the URL path GitHub posts to

/// Whether `spira.tailscale` is on, from the value the key resolved to. An unset or unreadable
/// value is refused by name: Tailscale is never assumed either way.
pub fn tailscale_on(raw: &str) -> Result<bool, String> {
    match raw.trim() {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        other => Err(format!(
            "SPIRA_TAILSCALE must be true or false, got {other:?}"
        )),
    }
}

/// Why the `forge.changed` listener is dormant although deliveries are expected: a GitHub App is set
/// and a GitHub repository is registered, but the port or the secret file is blank. `None` otherwise.
pub fn dormancy(
    cfg: &dyn Fn(&str) -> Result<String, String>,
    github_registered: bool,
) -> Result<Option<String>, String> {
    if !github_registered {
        return Ok(None);
    }
    let mut blank = Vec::new();
    for (key, name) in [
        ("SPIRA_FORGE_HOOK_PORT", "spira.forge_hook_port"),
        (
            "SPIRA_FORGE_HOOK_SECRET_FILE",
            "spira.forge_hook_secret_file",
        ),
    ] {
        if cfg(key)?.trim().is_empty() {
            blank.push(name);
        }
    }
    if blank.is_empty()
        || cfg("SPIRA_GH_APP_ID")?.trim().is_empty()
        || cfg("SPIRA_GH_APP_KEY")?.trim().is_empty()
    {
        return Ok(None);
    }
    let finish = if tailscale_on(&cfg("SPIRA_TAILSCALE")?)? {
        ", then run `spira-install` (sets the Funnel mapping) and `forge webhook` (writes the secret file if missing, sets the App's URL and secret)"
    } else {
        ""
    };
    Ok(Some(format!(
        "the forge.changed listener is dormant, so no GitHub delivery arrives: set {}{finish}",
        blank.join(" and ")
    )))
}

/// Why Funnel is not forwarding the webhook path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Gap {
    /// `tailscaled` is absent, stopped or not connected, or Funnel is not granted to this node.
    Down(String),
    /// The mapping is not set.
    Absent(String),
    /// The path is mapped, but not to the listener's port.
    Elsewhere(String),
    /// The Funnel port serves something besides the webhook path, which Funnel would publish.
    Foreign(String),
}

impl std::fmt::Display for Gap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Gap::Down(s) | Gap::Absent(s) | Gap::Elsewhere(s) | Gap::Foreign(s)) = self;
        f.write_str(s)
    }
}

/// This node's name on the tailnet, without the trailing dot.
pub fn dns_name(status: &Value) -> Option<String> {
    Some(
        status["Self"]["DNSName"]
            .as_str()?
            .trim_end_matches('.')
            .to_string(),
    )
    .filter(|n| !n.is_empty())
}

/// The address GitHub posts deliveries to.
pub fn url(status: &Value, funnel_port: u16) -> Option<String> {
    let host = dns_name(status)?;
    Some(if funnel_port == 443 {
        format!("https://{host}{PATH}")
    } else {
        format!("https://{host}:{funnel_port}{PATH}")
    })
}

/// The target the mapping forwards `PATH` to: Tailscale strips the mount path and appends the rest to the target's
/// own path, so only a target ending in `PATH` delivers `POST /github` to the listener.
pub fn proxy_target(hook_port: u16) -> String {
    format!("http://127.0.0.1:{hook_port}{PATH}")
}

fn delivers_to_listener(proxy: &str, hook_port: u16) -> bool {
    let bare = proxy.trim_start_matches("http://").trim_end_matches('/');
    let bare = bare
        .strip_prefix("localhost")
        .map_or_else(|| bare.to_string(), |rest| format!("127.0.0.1{rest}"));
    bare == format!("127.0.0.1:{hook_port}{PATH}")
}

/// [`judge`] over the two documents as `tailscale status --json` and `tailscale serve status --json` print them.
pub fn judge_text(status: &str, serve: &str, funnel_port: u16, hook_port: u16) -> Result<(), Gap> {
    let parse = |what: &str, text: &str| {
        serde_json::from_str::<Value>(text)
            .map_err(|e| Gap::Down(format!("tailscale {what} is not JSON: {e}")))
    };
    judge(
        &parse("status", status)?,
        &parse("serve status", serve)?,
        funnel_port,
        hook_port,
    )
}

/// `Ok` when Funnel forwards `/github` on `funnel_port` to the listener on `hook_port`.
pub fn judge(status: &Value, serve: &Value, funnel_port: u16, hook_port: u16) -> Result<(), Gap> {
    let state = status["BackendState"].as_str().unwrap_or("unknown");
    if state != "Running" {
        return Err(Gap::Down(format!("tailscaled is {state}, not Running")));
    }
    let Some(host) = dns_name(status) else {
        return Err(Gap::Down("tailscaled reports no name for this node".into()));
    };
    if status["Self"]["CapMap"].get("funnel").is_none()
        && !status["Self"]["Capabilities"]
            .as_array()
            .is_some_and(|c| c.iter().any(|c| c == "funnel"))
    {
        return Err(Gap::Down(
            "the tailnet policy does not grant the funnel attribute to this node".into(),
        ));
    }
    let (port, key) = (funnel_port.to_string(), format!("{host}:{funnel_port}"));
    let mapping = format!("Funnel on https port {funnel_port}, {PATH} to 127.0.0.1:{hook_port}");
    if serve["AllowFunnel"][&key] != true || serve["TCP"][&port]["HTTPS"] != true {
        return Err(Gap::Absent(format!(
            "{mapping}: Funnel is not enabled on that port"
        )));
    }
    let foreign: Vec<&str> = serve["Web"][&key]["Handlers"]
        .as_object()
        .map(|h| {
            h.keys()
                .map(String::as_str)
                .filter(|k| *k != PATH)
                .collect()
        })
        .unwrap_or_default();
    if !foreign.is_empty() {
        return Err(Gap::Foreign(format!(
            "{mapping}: that port also serves {}, which Funnel would publish",
            foreign.join(", ")
        )));
    }
    match serve["Web"][&key]["Handlers"][PATH]["Proxy"].as_str() {
        None => Err(Gap::Absent(format!(
            "{mapping}: no {PATH} handler on that port"
        ))),
        Some(p) if !delivers_to_listener(p, hook_port) => {
            Err(Gap::Elsewhere(format!("{mapping}: {PATH} forwards to {p}")))
        }
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(state: &str) -> Value {
        json!({"BackendState": state, "Self": {"DNSName": "box.tail.ts.net.", "CapMap": {"funnel": null, "https": null}}})
    }

    fn serve(proxy: &str) -> Value {
        json!({"TCP": {"8443": {"HTTPS": true}}, "Web": {"box.tail.ts.net:8443": {"Handlers": {"/github": {"Proxy": proxy}}}}, "AllowFunnel": {"box.tail.ts.net:8443": true}})
        // not a path: a serve-config handler key
    }

    #[test_id(tei9xz3)]
    #[test]
    fn funnel_forwards_only_when_running_granted_enabled_and_mapped_to_the_listener() {
        assert_eq!(
            judge(
                &status("Running"),
                &serve("http://127.0.0.1:9123/github"),
                8443,
                9123
            ),
            Ok(())
        );
        assert_eq!(
            judge(
                &status("Running"),
                &serve("http://localhost:9123/github/"),
                8443,
                9123
            ),
            Ok(())
        );
        for refused in [
            "http://127.0.0.1:9123",
            "http://127.0.0.1:9123/githubx",
            "http://127.0.0.1:91234/github",
        ] {
            let gap = judge(&status("Running"), &serve(refused), 8443, 9123).unwrap_err();
            assert!(
                matches!(gap, Gap::Elsewhere(_)) && gap.to_string().contains(refused),
                "{gap}"
            );
        }
        assert!(matches!(
            judge(
                &status("Stopped"),
                &serve("http://127.0.0.1:9123/github"),
                8443,
                9123
            ),
            Err(Gap::Down(_))
        ));
        assert!(matches!(
            judge(&status("Running"), &json!({}), 8443, 9123),
            Err(Gap::Absent(_))
        ));
        let mut no_funnel = serve("http://127.0.0.1:9123/github");
        no_funnel["AllowFunnel"] = json!({});
        assert!(matches!(
            judge(&status("Running"), &no_funnel, 8443, 9123),
            Err(Gap::Absent(_))
        ));
        let elsewhere =
            judge(&status("Running"), &serve("http://127.0.0.1:1"), 8443, 9123).unwrap_err();
        assert!(
            matches!(elsewhere, Gap::Elsewhere(_))
                && elsewhere.to_string().contains("http://127.0.0.1:1"),
            "{elsewhere}"
        );
        let mut shared = serve("http://127.0.0.1:9123/github");
        shared["Web"]["box.tail.ts.net:8443"]["Handlers"]["/"] =
            json!({"Proxy": "http://127.0.0.1:8788"}); // not a path: a serve-config handler key
        let foreign = judge(&status("Running"), &shared, 8443, 9123).unwrap_err();
        assert!(
            matches!(foreign, Gap::Foreign(_)) && foreign.to_string().contains("also serves /,"),
            "{foreign}"
        );
        let mut ungranted = status("Running");
        ungranted["Self"]["CapMap"] = json!({});
        assert!(matches!(
            judge(
                &ungranted,
                &serve("http://127.0.0.1:9123/github"),
                8443,
                9123
            ),
            Err(Gap::Down(_))
        ));
    }

    #[test_id(tl7vyl6)]
    #[test]
    fn the_webhook_address_names_the_funnel_port_unless_it_is_443() {
        assert_eq!(
            url(&status("Running"), 8443).as_deref(),
            Some("https://box.tail.ts.net:8443/github")
        );
        assert_eq!(
            url(&status("Running"), 443).as_deref(),
            Some("https://box.tail.ts.net/github")
        );
        assert_eq!(url(&json!({}), 443), None);
    }
}
