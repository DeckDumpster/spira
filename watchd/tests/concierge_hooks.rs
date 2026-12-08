//! The Concierge's hooks are shell scripts and are the subject (the binary-spawning
//! exception): SessionStart and the settings `concierge.sh` builds run under `bash`.

#[macro_use]
extern crate spira_test_id;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn hook_path(name: &str) -> PathBuf {
    testkit::manifest_dir().join("../spira/hooks").join(name)
}

/// The SessionStart hook's output, run beside an empty `conf.sh` as the harness in force.
fn session_start(env: &[(&str, &str)]) -> String {
    session_start_beside(env, "", None).0
}

/// The same hook given `payload` on stdin; with `sub`, a `spira-sub` of that shell body is on
/// `PATH` after it records its argv. The second value is what was recorded.
fn session_start_beside(
    env: &[(&str, &str)],
    payload: &str,
    sub: Option<&str>,
) -> (String, String) {
    session_start_beside_with(env, payload, sub, None)
}

fn session_start_beside_with(
    env: &[(&str, &str)],
    payload: &str,
    sub: Option<&str>,
    duty: Option<&str>,
) -> (String, String) {
    let tmp = testkit::TempDir::new("concierge-session-start");
    let d = tmp.path();
    for sub in ["hooks", "bin"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
    }
    std::fs::copy(hook_path("session.sh"), d.join("hooks/session.sh")).unwrap();
    std::fs::write(d.join("conf.sh"), "").unwrap();
    std::fs::write(d.join("fixture.toml"), "").unwrap();
    std::fs::write(d.join("payload.json"), payload).unwrap();
    // No watcher at all: the header is the whole table.
    testkit::write_exe(
        d.join("bin/watchd"),
        "#!/bin/sh\n[ \"$1\" = status ] && echo NAME\nexit 0\n",
    );
    if let Some(body) = sub {
        testkit::write_exe(
            d.join("bin/spira-sub"),
            &format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\n{body}\n",
                d.join("sub.argv").display()
            ),
        );
    }
    if let Some(body) = duty {
        testkit::write_exe(d.join("bin/duty"), &format!("#!/bin/sh\n{body}\n"));
    }
    let mut command = Command::new("bash");
    command
        .arg(d.join("hooks/session.sh"))
        .env_clear()
        .env(
            "PATH",
            format!(
                "{}:{}",
                d.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("SPIRA_RUN", d.join("run"))
        .env("SPIRA_TOML", d.join("fixture.toml"))
        .envs(env.iter().copied())
        .stdin(Stdio::from(
            std::fs::File::open(d.join("payload.json")).unwrap(),
        ));
    let out = command.output().unwrap();
    assert_eq!(
        out.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let said = std::fs::read_to_string(d.join("sub.argv")).unwrap_or_default();
    (String::from_utf8_lossy(&out.stdout).into_owned(), said)
}

fn started_by(source: &str) -> String {
    format!(
        r#"{{"hook_event_name":"SessionStart","source":"{source}","session_id":"s1","cwd":"/brain"}}"#
    )
}

#[test_id(tdu9s6h)]
#[test]
fn a_compact_or_clear_of_the_concierges_session_sends_one_hello_even_with_no_watchers() {
    let concierge: &[(&str, &str)] = &[("SPIRA_CONCIERGE", "1")];
    for source in ["compact", "clear"] {
        let (out, said) = session_start_beside(concierge, &started_by(source), Some("exit 0"));
        assert_eq!(said, "hello --as concierge\n", "{source}: {out}");
        assert!(!out.contains("hello failed"), "{source}: {out}");
        assert!(
            !out.contains("## Spira watchers"),
            "the fixture has no watcher: {out}"
        );
    }
}

#[test_id(tnq4n0n)]
#[test]
fn no_hello_is_sent_for_another_source_another_session_or_a_dwarf() {
    for (env, source) in [
        (&[("SPIRA_CONCIERGE", "1")][..], "startup"),
        (&[("SPIRA_CONCIERGE", "1")][..], "resume"),
        (&[][..], "compact"),
        (&[][..], "clear"),
        (
            &[("SPIRA_CONCIERGE", "1"), ("SPIRA_DWARF", "builder")][..],
            "compact",
        ),
    ] {
        let (_, said) = session_start_beside(env, &started_by(source), Some("exit 0"));
        assert_eq!(said, "", "{env:?} {source}");
    }
}

#[test_id(tio2mtk)]
#[test]
fn a_hello_that_fails_says_why_on_one_line_and_the_session_still_starts() {
    let refusal = "printf 'spira-sub: no acking reader attached\\nsecond line\\n' >&2; exit 1";
    let (out, said) = session_start_beside(
        &[("SPIRA_CONCIERGE", "1")],
        &started_by("compact"),
        Some(refusal),
    );
    assert_eq!(said, "hello --as concierge\n");
    let lines: Vec<&str> = out.lines().filter(|l| l.contains("hello failed")).collect();
    assert_eq!(lines.len(), 1, "{out}");
    assert!(
        lines[0].contains("no acking reader attached second line"),
        "{out}"
    );
}

/// What the Concierge must hold on its stream.
const STANDING: [&str; 8] = [
    "watch/#",
    "ask/#",
    "mail/concierge/#",
    "alarm/#",
    "round/#",
    "session/+/age/#",
    "test/+/red",
    "duty/concierge/#",
];

/// What it must also hold, batched, listed after `STANDING`.
const BATCHED: [&str; 2] = ["pr/#", "issue/#"];

#[test_id(tlyqnrs)]
#[test]
fn the_concierges_session_start_names_its_subscriptions_and_asks_for_no_reader() {
    let out = session_start(&[("SPIRA_CONCIERGE", "1")]);
    for gone in [
        "watchd drain",
        "watchd next",
        "follow",
        "MANDATORY FIRST ACTION",
    ] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    for want in [
        "spira-sub list",
        "spira-sub add <filter>",
        "spira-sub add|drop|list",
        "fixture.toml",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
    let demanded = format!("for each of {} it does not show", STANDING.join(", "));
    assert!(out.contains(&demanded), "{demanded}: {out}");
    let batched = format!(
        "for each of {} it does not show, `spira-sub add <filter> --batch 10m`",
        BATCHED.join(", ")
    );
    assert!(out.contains(&batched), "{batched}: {out}");
    assert!(
        out.contains("`spira-sub set <id> --batch 10m`"),
        "one held at once is re-batched: {out}"
    );
    assert!(
        !session_start(&[]).contains("spira-sub"),
        "another session is told nothing of it"
    );
}

#[test_id(t8t4cru)]
#[test]
fn the_concierge_rune_lists_the_standing_subscriptions_the_hook_demands() {
    let rune = std::fs::read_to_string(testkit::manifest_dir().join("../spira/runes/concierge.md"))
        .unwrap();
    let section = rune
        .split("### Watching: one event stream")
        .nth(1)
        .unwrap()
        .split("\n### ")
        .next()
        .unwrap();
    let block = section
        .split("Your standing subscriptions")
        .nth(1)
        .unwrap()
        .split("```")
        .nth(1)
        .unwrap();
    let listed: Vec<&str> = block
        .lines()
        .filter_map(|l| l.split_whitespace().next())
        .collect();
    assert_eq!(listed, [&STANDING[..], &BATCHED[..]].concat(), "{section}");
    for filter in BATCHED {
        let line = block
            .lines()
            .find(|l| l.split_whitespace().next() == Some(filter))
            .unwrap();
        assert!(line.contains("--batch 10m"), "{filter}: {line}");
    }
    assert!(
        section.contains("stay retained until their owner clears them"),
        "{section}"
    );
}

#[test_id(t1yx90c)]
#[test]
fn the_concierges_session_start_lists_its_open_duties_or_says_why_it_could_not() {
    let sub = "exit 0";
    let listing = "printf 'du-00000001\\tconcierge\\tDUE\\toverdue\\titem-live\\t1796490000\\tsp-a\\treply to Ryan\\n'";
    let (out, said) = session_start_with_duty(listing, sub);
    assert_eq!(said, "list --owner concierge\n");
    assert!(
        out.contains(
            "du-00000001\tconcierge\tDUE\toverdue\titem-live\t1796490000\tsp-a\treply to Ryan"
        ),
        "{out}"
    );
    let (out, _) = session_start_with_duty("echo 'store unreachable' >&2; exit 3", sub);
    let failed: Vec<&str> = out
        .lines()
        .filter(|l| l.contains("duty list failed"))
        .collect();
    assert_eq!(failed.len(), 1, "{out}");
    assert!(failed[0].contains("store unreachable"), "{out}");
    let (out, _) = session_start_with_duty("exit 0", sub);
    assert!(out.contains("no open duties"), "{out}");
}

/// The Concierge's SessionStart with a `duty` of that shell body on `PATH`; the second value is its recorded argv.
fn session_start_with_duty(body: &str, sub: &str) -> (String, String) {
    let tmp = testkit::TempDir::new("concierge-duty");
    let argv = tmp.path().join("duty.argv");
    let wrapped = format!("echo \"$*\" >> '{}'\n{body}", argv.display());
    let (out, _) = session_start_beside_with(
        &[("SPIRA_CONCIERGE", "1")],
        &started_by("startup"),
        Some(sub),
        Some(&wrapped),
    );
    (out, std::fs::read_to_string(argv).unwrap_or_default())
}

/// What `concierge.sh`'s `session_settings` gives the session, with `release` as its release.
fn session_settings() -> serde_json::Value {
    const RUN: &str = r#"eval "$(sed -n '/^session_settings() {$/,/^}$/p' "$1")"
session_settings"#;
    let out = Command::new("bash")
        .args(["-c", RUN, "bash"])
        .arg(testkit::manifest_dir().join("../concierge.sh"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap())
        .env("SPIRA_RELEASE", "release")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// One `event script` line per hook.
fn session_hooks() -> Vec<String> {
    let mut lines = Vec::new();
    for (event, groups) in session_settings()["hooks"].as_object().unwrap() {
        for hook in groups
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["hooks"].as_array().unwrap())
        {
            lines.push(format!(
                "{event} {}",
                hook["command"]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("release/spira/hooks/")
            ));
        }
    }
    lines.sort();
    lines
}

// covers: UC-operator-channel-49
#[test_id(txibqk0)]
#[test]
fn the_concierge_session_is_given_only_its_two_bash_hooks() {
    assert_eq!(
        session_hooks(),
        [
            "PreToolUse concierge-raw-pr-fence.sh",
            "PreToolUse statute-check-hook.sh"
        ]
    );
}

#[test_id(t07k7ut)]
#[test]
fn the_concierge_session_enables_the_channel_plugin_and_nothing_else() {
    assert_eq!(
        session_settings()["enabledPlugins"],
        serde_json::json!({"spira-sub@spira": true})
    );
}

// covers: UC-operator-channel-50
#[test_id(tdlvppc)]
#[test]
fn the_concierge_session_has_its_status_line_off() {
    let off = serde_json::json!({"type": "command", "command": "", "refreshInterval": 86400});
    assert_eq!(session_settings()["statusLine"], off);
}

fn shipped_json(path: &str) -> serde_json::Value {
    let path = testkit::manifest_dir()
        .join("../spira/claude-plugins")
        .join(path);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap()
}

#[test_id(t8dvbhy)]
#[test]
fn the_settings_the_launcher_and_the_shipped_manifests_name_one_plugin() {
    let market = shipped_json(".claude-plugin/marketplace.json");
    let plugin = shipped_json("spira-sub/.claude-plugin/plugin.json");
    let listed: Vec<&str> = market["plugins"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(listed, [plugin["name"].as_str().unwrap()]);
    let id = format!(
        "{}@{}",
        plugin["name"].as_str().unwrap(),
        market["name"].as_str().unwrap()
    );

    let enabled: Vec<String> = session_settings()["enabledPlugins"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(enabled, std::slice::from_ref(&id));
    let script = std::fs::read_to_string(testkit::manifest_dir().join("../concierge.sh")).unwrap();
    let channels: Vec<&str> = script
        .split("--channels plugin:")
        .skip(1)
        .map(|rest| rest.split([' ', '\'']).next().unwrap())
        .collect();
    assert_eq!(channels, [id.as_str()]);
}
