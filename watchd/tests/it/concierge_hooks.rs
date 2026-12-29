//! The Concierge's hooks are shell scripts and are the subject (the binary-spawning
//! exception): SessionStart and the settings `concierge.sh` builds run under `bash`.

use std::path::PathBuf;
use std::process::{Command, Stdio};

fn hook_path(name: &str) -> PathBuf {
    testkit::manifest_dir().join("../spira/hooks").join(name)
}

/// The record a Concierge started by `concierge.sh` leaves: session `s1` in the brain directory.
const RECORD_S1: &str = "s1\n/brain\n";

/// The hook's per-call limit under test, far past anything a loaded host takes.
const CALL_SECS: (&str, &str) = ("SPIRA_SESSION_HOOK_CALL_SECS", "3600");

/// One run of the SessionStart hook beside an empty `conf.sh`, as the harness in force.
struct Hook {
    env: Vec<(String, String)>,
    payload: String,
    sub: String,
    duty: Option<String>,
    timeout: Option<String>,
    call_secs: Option<String>,
    record: Option<String>,
    mail: String,
}

/// What a run left behind. `sub` is each `spira-sub` call but `session-start`, `mail` each
/// `mail` call with the body it was given on stdin.
struct Ran {
    out: String,
    sub: String,
    mail: Vec<String>,
    record: String,
    dir: testkit::TempDir,
}

impl Ran {
    /// The one `mail` call; a hook that made none says why on stdout.
    fn one_mail(&self) -> &str {
        assert_eq!(
            self.mail.len(),
            1,
            "{:?}; hook said: {}",
            self.mail,
            self.out
        );
        &self.mail[0]
    }
}

impl Hook {
    fn new(env: &[(&str, &str)], payload: &str) -> Hook {
        Hook {
            env: env
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            payload: payload.to_string(),
            sub: "exit 0".to_string(),
            duty: None,
            timeout: None,
            call_secs: Some(CALL_SECS.1.to_string()),
            record: Some(RECORD_S1.to_string()),
            mail: "exit 0".to_string(),
        }
    }

    fn run(&self) -> Ran {
        let tmp = testkit::TempDir::new("concierge-session-start");
        let d = tmp.path();
        for sub in ["hooks", "bin", "run"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::copy(hook_path("session.sh"), d.join("hooks/session.sh")).unwrap();
        std::fs::write(d.join("conf.sh"), "").unwrap();
        std::fs::write(d.join("fixture.toml"), "").unwrap();
        std::fs::write(d.join("payload.json"), &self.payload).unwrap();
        if let Some(record) = &self.record {
            std::fs::write(d.join("run/concierge-session"), record).unwrap();
        }
        // No watcher at all: the header is the whole table.
        testkit::write_exe(
            d.join("bin/watchd"),
            "#!/bin/sh\n[ \"$1\" = status ] && echo NAME\nexit 0\n",
        );
        // The decision is the real spira-sub's; every other call is recorded and answered here.
        testkit::write_exe(
            d.join("bin/spira-sub"),
            &format!(
                "#!/bin/sh\n[ \"$1\" = session-start ] && exec '{}' \"$@\"\necho \"$*\" >> '{}'\n{}\n",
                testkit::bin_exe("spira-sub").display(),
                d.join("sub.argv").display(),
                self.sub
            ),
        );
        testkit::write_exe(
            d.join("bin/mail"),
            &format!(
                "#!/bin/sh\nprintf 'CALL %s\\n' \"$*\" >> '{log}'\ncat >> '{log}'\nprintf 'END\\n' >> '{log}'\n{}\n",
                self.mail,
                log = d.join("mail.log").display()
            ),
        );
        if let Some(body) = &self.duty {
            testkit::write_exe(d.join("bin/duty"), &format!("#!/bin/sh\n{body}\n"));
        }
        if let Some(body) = &self.timeout {
            testkit::write_exe(d.join("bin/timeout"), &format!("#!/bin/sh\n{body}\n"));
        }
        let out = Command::new("bash")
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
            .env("SPIRA_HOME", d)
            .env("SPIRA_TOML", d.join("fixture.toml"))
            .envs(self.call_secs.iter().map(|v| (CALL_SECS.0, v)))
            .envs(self.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::from(
                std::fs::File::open(d.join("payload.json")).unwrap(),
            ))
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let log = std::fs::read_to_string(d.join("mail.log")).unwrap_or_default();
        Ran {
            out: String::from_utf8_lossy(&out.stdout).into_owned(),
            sub: std::fs::read_to_string(d.join("sub.argv")).unwrap_or_default(),
            mail: log.split_terminator("END\n").map(str::to_string).collect(),
            record: std::fs::read_to_string(d.join("run/concierge-session")).unwrap_or_default(),
            dir: tmp,
        }
    }
}

/// The SessionStart hook's output, run with the record naming `s1`.
fn session_start(env: &[(&str, &str)]) -> String {
    session_start_beside(env, &started_by("startup"), None).0
}

/// The same hook given `payload` on stdin; with `sub`, a `spira-sub` of that shell body answers
/// every call but `session-start`. The second value is what was recorded.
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
    let mut hook = Hook::new(env, payload);
    hook.sub = sub.unwrap_or("exit 0").to_string();
    hook.duty = duty.map(str::to_string);
    let ran = hook.run();
    (ran.out, ran.sub)
}

fn started_by(source: &str) -> String {
    started_as("s1", source)
}

fn started_as(id: &str, source: &str) -> String {
    format!(
        r#"{{"hook_event_name":"SessionStart","source":"{source}","session_id":"{id}","cwd":"/brain"}}"#
    )
}

const CONCIERGE: &[(&str, &str)] = &[("SPIRA_CONCIERGE", "1")];

#[test_id(tdu9s6h)]
#[test]
fn a_compact_of_the_concierges_session_sends_one_hello_and_a_clear_to_another_session_none() {
    let ran = Hook::new(CONCIERGE, &started_by("compact")).run();
    assert_eq!(ran.sub, "hello --as concierge\n", "{}", ran.out);
    assert!(!ran.out.contains("hello failed"), "{}", ran.out);
    assert!(
        !ran.out.contains("## Spira watchers"),
        "the fixture has no watcher: {}",
        ran.out
    );

    let mut hook = Hook::new(CONCIERGE, &started_as("s1", "clear"));
    hook.record = Some("s0\n/brain\n".to_string());
    let ran = hook.run();
    assert_eq!(ran.sub, "", "{}", ran.out);
    assert_eq!(ran.record, "s0\n/brain\n");
    ran.one_mail();
}

#[test_id(tnq4n0n)]
#[test]
fn no_hello_is_sent_for_another_source_another_session_or_a_dwarf() {
    for (env, source) in [
        (CONCIERGE, "startup"),
        (CONCIERGE, "resume"),
        (&[][..], "compact"),
        (&[][..], "clear"),
        (
            &[("SPIRA_CONCIERGE", "1"), ("SPIRA_DWARF", "builder")][..],
            "compact",
        ),
    ] {
        let ran = Hook::new(env, &started_by(source)).run();
        assert_eq!(ran.sub, "", "{env:?} {source}");
    }
    for source in ["startup", "resume", "compact", "clear", "fork"] {
        let mut hook = Hook::new(CONCIERGE, &started_as("s2", source));
        hook.record = Some("s0\n/brain\n".to_string());
        let ran = hook.run();
        assert_eq!(ran.sub, "", "{source}: {}", ran.out);
    }
    for source in ["startup", "resume"] {
        let ran = Hook::new(CONCIERGE, &started_by(source)).run();
        assert!(ran.out.contains("spira-sub list"), "{source}: {}", ran.out);
    }
}

#[test_id(tio2mtk)]
#[test]
fn a_hello_that_fails_says_why_on_one_line_and_the_session_still_starts() {
    let mut hook = Hook::new(CONCIERGE, &started_by("compact"));
    hook.sub =
        "printf 'spira-sub: no acking reader attached\\nsecond line\\n' >&2; exit 1".to_string();
    let ran = hook.run();
    assert_eq!(ran.sub, "hello --as concierge\n");
    let lines: Vec<&str> = ran
        .out
        .lines()
        .filter(|l| l.contains("hello failed"))
        .collect();
    assert_eq!(lines.len(), 1, "{}", ran.out);
    assert!(
        lines[0].contains("no acking reader attached second line"),
        "{}",
        ran.out
    );
}

/// What the Concierge must hold on its stream.
const STANDING: [&str; 11] = [
    "watch/#",
    "ask/#",
    "mail/concierge/#",
    "alarm/#",
    "round/#",
    "session/+/age/#",
    "test/+/red",
    "duty/concierge/#",
    "review/#",
    "rework/#",
    "release-run/#",
];

/// What it must also hold, batched, listed after `STANDING`.
const BATCHED: [&str; 2] = ["pr/#", "issue/#"];

#[test_id(tlyqnrs)]
#[test]
fn the_concierges_session_start_names_its_subscriptions_and_asks_for_no_reader() {
    let out = session_start(CONCIERGE);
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

    let mut hook = Hook::new(CONCIERGE, &started_by("startup"));
    hook.record = Some("s0\n/brain\n".to_string());
    hook.duty = Some("echo DUTY >> \"$0.called\"; echo listing".to_string());
    let ran = hook.run();
    assert!(!ran.out.contains("duty"), "{}", ran.out);
    assert!(!ran.out.contains("listing"), "{}", ran.out);
    assert!(
        !ran.dir.path().join("bin/duty.called").exists(),
        "duty list was called for a session the record does not name"
    );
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

/// The settings the `concierge` program gives the session, with `release` as its release.
fn session_settings() -> serde_json::Value {
    let run = testkit::TempDir::new("session-settings");
    let out = Command::new(testkit::bin_exe("concierge"))
        .args(["--home", "home", "--repo", "repo", "_settings"])
        .env_clear()
        .env("SPIRA_RUN", run.path())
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
fn the_concierge_session_is_given_only_its_bash_hooks_the_compaction_notice_and_the_stop_count() {
    assert_eq!(
        session_hooks(),
        [
            "PostCompact statute-check-hook.sh --compacted",
            "PreToolUse concierge-raw-pr-fence.sh",
            "PreToolUse statute-check-hook.sh",
            "Stop statute-check-hook.sh --stop"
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
    let source =
        std::fs::read_to_string(testkit::manifest_dir().join("../concierge/src/launch.rs"))
            .unwrap();
    let channels: Vec<&str> = source
        .split("\"--channels\", \"plugin:")
        .skip(1)
        .map(|rest| rest.split('"').next().unwrap())
        .collect();
    assert_eq!(channels, [id.as_str()]);
}

const A_RECORD: &str = "A\n/home/brain\n";

#[test_id(t3hs6pm)]
#[test]
fn a_start_of_a_session_the_record_does_not_name_leaves_it_and_reports_it_to_the_operator() {
    let in_brain = r#"{"hook_event_name":"SessionStart","source":"startup","session_id":"B","cwd":"/home/brain"}"#;
    let mut hook = Hook::new(CONCIERGE, in_brain);
    hook.record = Some(A_RECORD.to_string());
    let ran = hook.run();
    assert_eq!(
        ran.record, A_RECORD,
        "the record is byte for byte as it was"
    );
    assert_eq!(ran.sub, "", "no hello: {}", ran.out);
    assert!(!ran.out.contains("spira-sub list"), "{}", ran.out);
    assert!(!ran.out.contains("Your open duties"), "{}", ran.out);

    for source in ["resume", "startup", "compact", "clear", "fork"] {
        let mut hook = Hook::new(CONCIERGE, &started_as("B", source));
        hook.record = Some(A_RECORD.to_string());
        let ran = hook.run();
        assert_eq!(ran.record, A_RECORD, "{source}");
        assert_eq!(ran.sub, "", "{source}: {}", ran.out);
        assert!(!ran.out.contains("spira-sub list"), "{source}: {}", ran.out);
        assert!(ran.out.contains("not recorded"), "{source}: {}", ran.out);
        assert!(ran.out.contains("names A"), "{source}: {}", ran.out);
        assert!(
            ran.out.contains("the operator has been told"),
            "{source}: {}",
            ran.out
        );
        assert!(
            !ran.out.contains("designate"),
            "{source}: the session is given no command: {}",
            ran.out
        );
        let call = ran.one_mail();
        assert!(call.starts_with("CALL send operator "), "{source}: {call}");
        assert!(call.contains("--kind alert"), "{source}: {call}");
        for want in ["B", source, "A", "concierge.sh designate B"] {
            assert!(call.contains(want), "{source}: {want} in {call}");
        }
        assert_eq!(
            call.contains("ensure-cockpit rotate"),
            source == "clear",
            "{source}: {call}"
        );
    }
}

#[test_id(tj1m5da)]
#[test]
fn a_start_with_no_record_at_all_is_refused_and_says_none_is_recorded() {
    let mut hook = Hook::new(CONCIERGE, &started_as("B", "startup"));
    hook.record = None;
    let ran = hook.run();
    assert_eq!(ran.record, "");
    assert!(ran.out.contains("no session is recorded"), "{}", ran.out);
    let call = ran.one_mail();
    assert!(
        call.contains("recorded Concierge session: no session is recorded"),
        "{call}"
    );
}

#[test_id(tu7e1ck)]
#[test]
fn a_report_that_cannot_be_sent_is_said_so_and_the_session_still_starts() {
    let mut hook = Hook::new(CONCIERGE, &started_as("B", "resume"));
    hook.record = Some(A_RECORD.to_string());
    hook.mail = "echo 'mail: broker down' >&2; exit 1".to_string();
    let ran = hook.run();
    assert_eq!(ran.record, A_RECORD);
    assert_eq!(ran.sub, "");
    assert!(ran.out.contains("could not be sent"), "{}", ran.out);
    assert!(ran.out.contains("mail: broker down"), "{}", ran.out);
    assert!(!ran.out.contains("has been told"), "{}", ran.out);
    assert!(!ran.out.contains("designate"), "{}", ran.out);
}

#[test_id(txq5n0a)]
#[test]
fn a_clear_is_refused_whichever_of_its_end_and_start_comes_first() {
    for end_first in [true, false] {
        let mut hook = Hook::new(CONCIERGE, &started_as("C", "clear"));
        hook.record = Some(A_RECORD.to_string());
        let ran = hook.run();
        ran.one_mail();
        let d = ran.dir.path();
        let end = |_: ()| {
            let payload = r#"{"hook_event_name":"SessionEnd","reason":"clear","session_id":"A","transcript_path":"/t/A.jsonl"}"#;
            let mut child = Command::new("bash")
                .arg(d.join("hooks/session.sh"))
                .arg("end")
                .env_clear()
                .envs(CONCIERGE.iter().copied())
                .env("PATH", format!("{}:/usr/bin:/bin", d.join("bin").display()))
                .env("SPIRA_RUN", d.join("run"))
                .env("SPIRA_ARCHIVE", d.join("archive"))
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            std::io::Write::write_all(&mut child.stdin.take().unwrap(), payload.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
        };
        let again = || {
            Command::new("bash")
                .arg(d.join("hooks/session.sh"))
                .env_clear()
                .envs(CONCIERGE.iter().copied())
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
                .env(CALL_SECS.0, CALL_SECS.1)
                .stdin(Stdio::from(
                    std::fs::File::open(d.join("payload.json")).unwrap(),
                ))
                .output()
                .unwrap()
        };
        // The first run above was the start; run the end around a second start, so each order is seen.
        let log = d.join("mail.log");
        std::fs::remove_file(&log).unwrap();
        let start = if end_first {
            end(());
            again()
        } else {
            let start = again();
            end(());
            start
        };
        assert!(start.status.success());
        let said = String::from_utf8_lossy(&start.stdout);
        assert_eq!(
            std::fs::read_to_string(d.join("run/concierge-session")).unwrap(),
            A_RECORD
        );
        let calls = std::fs::read_to_string(&log).unwrap_or_default();
        assert_eq!(
            calls.matches("CALL send operator").count(),
            1,
            "end_first={end_first}: {calls}; hook said: {said}"
        );
        assert_eq!(
            std::fs::read_to_string(d.join("sub.argv")).unwrap_or_default(),
            ""
        );
        let mut run_files: Vec<String> = std::fs::read_dir(d.join("run"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        run_files.sort();
        assert_eq!(
            run_files,
            ["concierge-session"],
            "nothing names C beside the record"
        );
        for f in run_files {
            let text = std::fs::read_to_string(d.join("run").join(f)).unwrap();
            assert!(!text.contains('C'), "{text}");
        }
    }
}

#[test_id(tb9r4wj)]
#[test]
fn a_payload_with_no_session_id_is_told_nothing_and_reports_nothing() {
    for payload in [
        "",
        "{}",
        r#"{"hook_event_name":"SessionStart","source":"startup","cwd":"/home/brain"}"#,
    ] {
        let mut hook = Hook::new(CONCIERGE, payload);
        hook.record = Some(A_RECORD.to_string());
        let ran = hook.run();
        assert_eq!(ran.record, A_RECORD);
        assert!(!ran.out.contains("spira-sub list"), "{}", ran.out);
        assert!(!ran.out.contains("not recorded"), "{}", ran.out);
        assert_eq!(ran.mail.len(), 0, "{payload}");
        assert_eq!(ran.sub, "");
    }
}

#[test_id(tjfax4n)]
#[test]
fn every_call_the_hook_bounds_takes_the_configured_limit_and_none_is_made_without_one() {
    let start = |record: &str, call_secs: Option<&str>| {
        let mut hook = Hook::new(CONCIERGE, &started_by("compact"));
        hook.record = Some(record.to_string());
        hook.call_secs = call_secs.map(str::to_string);
        hook.duty = Some("exit 0".to_string());
        // Records the limit, then runs the command unbounded: no verdict rides on the clock.
        hook.timeout = Some("echo \"$1 $2 $3\" >> \"$0.called\"; shift; exec \"$@\"".to_string());
        let ran = hook.run();
        let bounded = std::fs::read_to_string(ran.dir.path().join("bin/timeout.called"));
        (bounded.unwrap_or_default(), ran)
    };
    let (bounded, ran) = start(RECORD_S1, Some("2"));
    assert_eq!(
        bounded, "2 spira-sub session-start\n2 duty list\n2 spira-sub hello\n",
        "{}",
        ran.out
    );
    let (bounded, ran) = start(A_RECORD, Some("2"));
    assert_eq!(
        bounded, "2 spira-sub session-start\n2 mail send\n",
        "{}",
        ran.out
    );

    for unusable in [None, Some(""), Some("0")] {
        let (bounded, ran) = start(A_RECORD, unusable);
        assert_eq!(bounded, "", "{unusable:?}");
        assert_eq!(ran.mail.len(), 0, "{unusable:?}");
        assert!(
            ran.out.contains("SPIRA_SESSION_HOOK_CALL_SECS is missing"),
            "{unusable:?}: {}",
            ran.out
        );
    }
}
