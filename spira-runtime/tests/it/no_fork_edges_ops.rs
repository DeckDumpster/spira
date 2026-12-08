//! No Spira→Spira subprocess edge survives in this crate's sources (scheduler consolidation
//! §2): every spawn of a Spira program or a store/unit tool named below is either gone or
//! carries a `FORK-EDGE:` comment on its line or one of the two above, saying why it stays.

use std::path::{Path, PathBuf};

fn rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            rs_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

const BANNED: &[&str] = &[
    "spira-lc",
    "bd",
    "bdq",
    "bash",
    "systemctl",
    "systemd-run",
    "tsd-write",
    "mail",
    "queue",
    "pgrep",
];
const SPAWNERS: &[&str] = &["Command::new(\"", "bounded(\"", "bounded_for(\""];

/// Every `file:line` that spawns a banned program without a `FORK-EDGE:` mark.
fn unmarked(name: &str, text: &str) -> Vec<String> {
    let joined = testkit::rejoined_calls(text);
    let lines: Vec<&str> = joined.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut hit = false;
        for s in SPAWNERS {
            let mut rest = *line;
            while let Some(at) = rest.find(s) {
                let after = &rest[at + s.len()..];
                let prog = after.split('"').next().unwrap_or("");
                let base = prog.rsplit('/').next().unwrap_or(prog);
                if BANNED.contains(&base) {
                    hit = true;
                }
                // `timeout <secs> <banned>`: the banned program rides as an argument.
                if base == "timeout" {
                    let window = lines[i..lines.len().min(i + 4)].join(" ");
                    if BANNED.iter().any(|b| window.contains(&format!("\"{b}\""))) {
                        hit = true;
                    }
                }
                rest = after;
            }
        }
        let marked = lines[i.saturating_sub(2)..=i]
            .iter()
            .any(|l| l.contains("FORK-EDGE:"));
        if hit && !marked {
            found.push(format!("{name}:{}: {}", i + 1, line.trim()));
        }
    }
    found
}

#[test_id(toyzday)]
#[test]
fn no_unmarked_fork_edge_remains() {
    let mut found = Vec::new();
    let src = testkit::manifest_dir().join("src");
    let mut files: Vec<PathBuf> = ["world.rs", "wiki_git.rs", "reconcile_host.rs"]
        .iter()
        .map(|f| src.join(f))
        .collect();
    let before = files.len();
    rs_files(&src.join("tasks"), &mut files);
    assert!(files.len() > before, "the scan read no task module");
    for p in files {
        let text = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        found.extend(unmarked(&p.display().to_string(), &text));
    }
    assert!(
        found.is_empty(),
        "unmarked fork edges:\n{}",
        found.join("\n")
    );
}

#[test_id(t8v20dl)]
#[test]
fn the_scan_catches_a_planted_site_and_passes_a_marked_one() {
    let planted =
        "fn f() {\n    let _ = std::process::Command::new(\"spira-lc\").arg(\"show\");\n}\n";
    assert_eq!(unmarked("planted.rs", planted).len(), 1);
    let via_timeout = "fn f() {\n    let _ = Command::new(\"timeout\")\n        .arg(\"5\")\n        .arg(\"bdq\");\n}\n";
    assert_eq!(unmarked("planted.rs", via_timeout).len(), 1);
    let bounded = "let _ = spira_config::bounded::bounded(\"pgrep\").arg(\"-f\");\n";
    assert_eq!(unmarked("planted.rs", bounded).len(), 1);
    let marked =
        "// FORK-EDGE: unserved verb hold\nlet _ = Command::new(\"spira-lc\").arg(\"hold\");\n";
    assert!(unmarked("planted.rs", marked).is_empty());
    let other = "let _ = Command::new(\"git\").arg(\"status\");\n";
    assert!(unmarked("planted.rs", other).is_empty());
}
