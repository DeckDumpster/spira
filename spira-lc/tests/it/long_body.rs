//! A 20,000 character body saved by the command each enforced rune's prompt prescribes, through
//! the built `work` client against a served store, and read back.

use std::path::{Path, PathBuf};
use std::process::Command;

use testkit::filing_store::FilingStore;

const BODY_LEN: usize = 20_000;
const CONVENTION: &str = "- r: example: `src/a.rs`; code: `src/a.rs`";
const BRIEF: &str = "## Purpose\nA tool.\n## Surfaces\n- a: `src/a.rs`\n## Conventions\n- r: example: `src/a.rs`; code: `src/a.rs`\n## How to run it\nrun\n## Rulings\n- 2026-01-01: \"approved\"\n## Known departures\nnone\n";

fn demo() -> FilingStore {
    let store = FilingStore::serving(
        "long-body",
        &[
            (
                "SPIRA_RUNES",
                r#"["builder","skuld","steward","source-check"]"#,
            ),
            ("SPIRA_SKULD_LABEL", "skuld"),
        ],
    );
    let repo = store.dir().join("repo");
    std::fs::create_dir_all(repo.join(".spira")).unwrap();
    std::fs::write(repo.join(".spira/product.md"), BRIEF).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "base"],
        &["update-ref", "refs/remotes/local/main", "HEAD"],
    ] {
        let done = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .status()
            .expect("git runs");
        assert!(done.success(), "git {args:?}");
    }
    store
}

/// The one call `rune`'s prompt prescribes that starts `starts`, placeholders filled.
fn prescribed(rune: &str, starts: &str, scratch: &Path) -> String {
    let path = testkit::manifest_dir().join(format!("../spira/runes/{rune}.md"));
    let prompt = std::fs::read_to_string(path).unwrap();
    prompt
        .lines()
        .filter(|l| l.starts_with("    "))
        .map(str::trim)
        .find(|l| l.starts_with(starts) && (l.contains("--body-file") || l.contains(" - < ")))
        .unwrap_or_else(|| panic!("{rune}: no `{starts}` call with a body"))
        .replace("{{SCRATCH}}", &scratch.display().to_string())
}

/// Writes `body` where `command` reads it from and runs `command` as `rune`'s session on `bead`.
fn save(store: &FilingStore, scratch: &Path, rune: &str, bead: &str, command: &str, body: &str) {
    let file = command
        .split_once("--body-file ")
        .or_else(|| command.split_once(" - < "))
        .map(|(_, f)| f.split_whitespace().next().unwrap())
        .expect("a file");
    std::fs::write(scratch.join(file), body).unwrap();
    let out = store
        .command(Path::new("sh"))
        .args(["-c", command])
        .current_dir(scratch)
        .env("SPIRA_WORK_BEAD_ID", bead)
        .env("SPIRA_RUNE", rune)
        .env(
            "PATH",
            format!(
                "{}:{}",
                testkit::bin_exe("work").parent().unwrap().display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        )
        .output()
        .expect("sh runs");
    assert!(
        out.status.success(),
        "{command}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Text a trim or a shell would disturb.
const AWKWARD: &str = "$HOME `x` \"q\" 'a' \\ %s — é";

/// `head` padded to `BODY_LEN` with [`AWKWARD`] lines, newline terminated.
fn body(head: &str) -> String {
    let mut out = head.to_string();
    for n in 0.. {
        if out.len() >= BODY_LEN {
            break;
        }
        out.push_str(&format!("  {n}: {AWKWARD}\n"));
    }
    out.push_str("end\n");
    out
}

fn create(store: &FilingStore, title: &str, labels: &str) -> String {
    let out = store.ok(&[
        "content",
        "create",
        title,
        "--silent",
        "-l",
        labels,
        "-d",
        "the thing",
    ]);
    out.lines().last().expect("an id").trim().to_string()
}

fn request(store: &FilingStore) -> String {
    let id = create(store, "Plan the work", "repo:demo,skuld");
    store.ok(&["create-bead", &id, "--repo", "demo", "--ready"]);
    id
}

fn json(store: &FilingStore, args: &[&str]) -> serde_json::Value {
    let out = store.ok(args);
    let from = out.find(['[', '{']).expect("json");
    serde_json::from_str(&out[from..]).expect("parses")
}

/// Every string anywhere in the stored row, decoded where it is itself JSON.
fn strings(v: &serde_json::Value, into: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => {
            if let Ok(inner @ serde_json::Value::Object(_)) = serde_json::from_str(s) {
                strings(&inner, into);
            }
            into.push(s.clone());
        }
        serde_json::Value::Array(a) => a.iter().for_each(|v| strings(v, into)),
        serde_json::Value::Object(o) => o.values().for_each(|v| strings(v, into)),
        _ => {}
    }
}

fn stored(store: &FilingStore, id: &str) -> Vec<String> {
    let mut out = Vec::new();
    strings(&json(store, &["content", "show", id, "--json"]), &mut out);
    out
}

/// A commit on the product repository, and its id.
fn commit(store: &FilingStore, file: &str, text: &str) -> String {
    let repo = store.dir().join("repo");
    std::fs::write(repo.join(file), text).unwrap();
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", file]);
    git(&["rev-parse", "HEAD"])
}

/// An item built at one commit past the base, and the steward pass over its tip.
fn built_item(store: &FilingStore) -> (String, String) {
    let base = commit(store, "a.txt", "a\n");
    let tip = commit(store, "b.txt", "## Build\n");
    let item = create(store, "Two", "plan,repo:demo");
    store.ok(&["create-bead", &item, "--repo", "demo", "--ready"]);
    let out = store.ok(&[
        "content",
        "create",
        "Steward pass",
        "--silent",
        "-l",
        "steward,repo:demo",
        "-d",
        &format!("Item: {item}\nRepo: demo\nReady: 1\nTip: {tip}\nBase: {base}\n"),
    ]);
    let pass = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);
    (item, pass)
}

/// `want` has no final newline: the store's note append and its verdict judge both drop one.
fn assert_holds(store: &FilingStore, id: &str, want: &str, what: &str) {
    let held = stored(store, id);
    assert!(
        held.iter().any(|s| s.contains(want)),
        "{what}: {id} does not hold the {} characters as sent: {:?}",
        want.len(),
        held.iter().map(String::len).collect::<Vec<_>>()
    );
}

#[test_id(texev00)]
#[test]
fn every_prescribed_form_stores_a_long_body_as_sent() {
    let store = demo();
    let scratch: PathBuf = store.dir().join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();

    let plan = request(&store);
    let draft = body("### Draft: One\n\n## Build\nthe thing\n");
    let note = prescribed("skuld", "work note ", &scratch);
    save(&store, &scratch, "skuld", &plan, &note, &draft);
    assert_holds(&store, &plan, draft.trim_end(), "a Skuld draft");

    let report = body("### Root cause\n\n");
    let note = prescribed("root-cause", "work note ", &scratch);
    save(&store, &scratch, "root-cause", &plan, &note, &report);
    assert_holds(&store, &plan, report.trim_end(), "a root-cause report");

    let second = body("### Draft: Two\n\n## Build\nthe thing\n");
    let note = prescribed("skuld", "work note ", &scratch);
    save(&store, &scratch, "skuld", &plan, &note, &second);

    let (item, pass) = built_item(&store);
    let cite = format!("brief: \"{CONVENTION}\"");
    let back = body(&format!("It misses the convention. {cite}\n"));
    let command = prescribed("steward", "work verdict \"<title>\" return", &scratch)
        .replace("<title>", "Two")
        .replace("<the diff's words>", "## Build");
    save(&store, &scratch, "steward", &pass, &command, &back);
    assert_holds(&store, &item, back.trim_end(), "a return verdict");

    let out = store.ok(&[
        "content",
        "create",
        "Source-check pass",
        "--silent",
        "-l",
        "repo:demo,source-check",
        "-d",
        &format!("Request: {plan}\nRepo: demo\nReady: 1\nDrafts: one\n"),
    ]);
    let pass = out.lines().last().expect("an id").trim().to_string();
    store.ok(&["create-bead", &pass, "--repo", "demo", "--ready"]);

    let long = format!("{AWKWARD} ").repeat(BODY_LEN / AWKWARD.len() + 1);
    let findings = ["names no source", long.trim_end(), "the last row, `$x` — é"];
    let ledger: String = findings.iter().map(|f| format!("finding: {f}\n")).collect();
    assert!(ledger.len() >= BODY_LEN);
    let command =
        prescribed("source-check", "work source-verdict gaps ", &scratch).replace("<n>", "3");
    save(&store, &scratch, "source-check", &pass, &command, &ledger);
    let recorded = store.ok(&["work", "-", "source-verdict", "show", &plan]);
    for finding in findings {
        assert!(
            recorded.contains(finding),
            "a ledger row of {} characters is not read back as sent: {recorded}",
            finding.len()
        );
    }
}
