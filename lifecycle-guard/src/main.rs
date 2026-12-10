#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
mod bd_close;
mod bd_reopen;
mod bd_status;
mod bd_status_write;
mod brief;
mod finding;
mod hold_label;
mod logical;
mod rules;
mod shell;

#[cfg(test)]
mod cli_tests;
#[cfg(test)]
mod rustfmt_tests;

#[cfg(test)]
use finding::Class;
use finding::Finding;
use rules::GATE_CLASSES;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use spira_otel::metrics::{MetricsSink, Run};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let sink = MetricsSink::for_component(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "spira-lifecycle-guard",
    );
    let operation = if args.iter().any(|a| a == "--gate") {
        "gate"
    } else {
        "scan"
    };
    ExitCode::from(Run::on(sink, "lifecycle-guard", operation).finish(i32::from(run(args))) as u8)
}

const USAGE: &str = "usage: lifecycle-guard [--gate] <path>...";

fn run(args: Vec<String>) -> u8 {
    let mut gate = false;
    let mut paths: Vec<PathBuf> = Vec::new();

    for arg in &args {
        match arg.as_str() {
            "--gate" => gate = true,
            flag if flag.starts_with('-') => {
                eprintln!("unknown argument: {flag}\n{USAGE}");
                return 2;
            }
            path => paths.push(PathBuf::from(path)),
        }
    }

    if paths.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }

    let mut findings = Vec::new();
    let mut scanned = 0usize;
    for root in &paths {
        match run_one(root, gate) {
            Ok((n, mut f)) => {
                scanned += n;
                findings.append(&mut f);
            }
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    }

    if gate {
        return gate_verdict(scanned, &findings);
    }

    for f in &findings {
        println!("{f}");
    }

    if findings.is_empty() {
        0
    } else {
        1
    }
}

/// The landing gate's fence (`step "$SPIRA_GUARD_BIN" --gate .` in gate.steps, sp-ts2qr).
///
/// Refuses (exit 1) on any finding of a [`GATE_CLASSES`] class, wherever it is — there is no
/// allow-list and no flag that makes one — and names the exits (law-a-refusal-names-its-exit).
/// Exit 2 when it scanned nothing: a fence that cannot check refuses
/// (law-a-control-that-cannot-check-must-refuse). On success it prints the gate's fence line,
/// `fence: lifecycle-guard checked <n> files` (gate/DESIGN.md "Every fence proves it
/// checked").
fn gate_verdict(scanned: usize, findings: &[Finding]) -> u8 {
    if scanned == 0 {
        eprintln!(
            "lifecycle-guard: REFUSED — checked 0 files: the gate's tree has no shell, Rust or persona \
             file under the path given, so the lifecycle barrier cannot be judged. Run it from the \
             tree's root (gate.steps: step \"$SPIRA_GUARD_BIN\" --gate .)."
        );
        return 2;
    }
    let enforced: Vec<&Finding> = findings
        .iter()
        .filter(|f| GATE_CLASSES.contains(&f.class))
        .collect();
    if enforced.is_empty() {
        println!("fence: lifecycle-guard checked {scanned} files");
        return 0;
    }
    for f in &enforced {
        println!("{f}");
    }
    eprintln!(
        "lifecycle-guard: REFUSED — {} finding(s) reach a bead's state around the lifecycle machine \
         (a bd lifecycle write or status read, or a hold kept as a bd label). \
         The lifecycle machine is the only route to a bead's state (design \
         bead-lifecycle-state-machine §3.6(3)), and this gate has no allow-list. Exits: (1) read \
         or change the state through spira-lc (show / list / state / the lifecycle verbs; from Rust, \
         spira_store::lc_state) instead, or for a bead that is not a work bead (an ask, alert, \
         insight, epic) read its bd status through nonwork_pure (spira_config::nonwork), naming its kind; \
         (2) if the analyser is wrong, correct its rule in lifecycle-guard/ on this branch — the \
         tree owns its gate, so the branch is judged by the rule it carries; (3) to land without \
         a certificate, an operator sets SPIRA_LAND_UNGATED=<reason> (queue/DESIGN.md D12).",
        enforced.len()
    );
    1
}

fn run_one(root: &Path, gate: bool) -> Result<(usize, Vec<Finding>), String> {
    let (shell_files, brief_files, rust_files) = discover(root, gate)?;
    let scanned = shell_files.len() + brief_files.len() + rust_files.len();
    let mut findings = shell::scan(&shell_files, root)?.into_findings();
    findings.extend(bd_status::scan_rust(&rust_files, root));
    findings.extend(bd_close::scan_rust(&rust_files, root));
    let every: Vec<PathBuf> = shell_files
        .iter()
        .chain(&brief_files)
        .chain(&rust_files)
        .cloned()
        .collect();
    findings.extend(hold_label::scan(&every, root));
    findings.extend(bd_reopen::scan_rust(&rust_files, root));
    findings.extend(bd_status_write::scan_rust(&rust_files, root));
    Ok((scanned, findings))
}

/// Whether a directory under the scanned root is outside the tree being judged: the VCS's
/// own store and build output always (a gate tree holds `target/`, with copies of crates'
/// sources in its registry checkouts), and under `--gate` also every `tests/fixtures/`
/// directory — data a test feeds a tool, this crate's own planted violations among them,
/// never code that runs. A suite or a test module is still scanned.
fn pruned(rel: &Path, gate: bool) -> bool {
    let comps: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let Some(last) = comps.last() else {
        return false;
    };
    if last == ".git" || (comps.len() == 1 && last == "target") {
        return true;
    }
    gate && comps.len() >= 2 && last == "fixtures" && comps[comps.len() - 2] == "tests"
}

#[allow(clippy::type_complexity)]
fn discover(root: &Path, gate: bool) -> Result<(Vec<PathBuf>, Vec<PathBuf>, Vec<PathBuf>), String> {
    let mut shell_files = Vec::new();
    let mut brief_files = Vec::new();
    let mut rust_files = Vec::new();

    if root.is_file() {
        classify(root, &mut shell_files, &mut brief_files, &mut rust_files);
        return Ok((shell_files, brief_files, rust_files));
    }

    for entry in walkdir::WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| {
            !(e.file_type().is_dir()
                && pruned(e.path().strip_prefix(root).unwrap_or(e.path()), gate))
        })
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_file() {
            classify(
                entry.path(),
                &mut shell_files,
                &mut brief_files,
                &mut rust_files,
            );
        }
    }
    shell_files.sort();
    brief_files.sort();
    rust_files.sort();
    Ok((shell_files, brief_files, rust_files))
}

fn classify(
    path: &Path,
    shell_files: &mut Vec<PathBuf>,
    brief_files: &mut Vec<PathBuf>,
    rust_files: &mut Vec<PathBuf>,
) {
    if path.extension().and_then(|e| e.to_str()) == Some("sh") {
        shell_files.push(path.to_path_buf());
        return;
    }
    if path.extension().and_then(|e| e.to_str()) == Some("rs") {
        rust_files.push(path.to_path_buf());
        return;
    }
    if matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("md") | Some("rune")
    ) && brief::is_persona_path(path)
    {
        brief_files.push(path.to_path_buf());
        return;
    }
    if has_shell_shebang(path) {
        shell_files.push(path.to_path_buf());
    }
}

fn has_shell_shebang(path: &Path) -> bool {
    let Ok(content) = std::fs::read(path) else {
        return false;
    };
    if !content.starts_with(b"#!") {
        return false;
    }
    let first_line = content.split(|&b| b == b'\n').next().unwrap_or(&[]);
    let first_line = String::from_utf8_lossy(first_line);
    first_line.contains("bash") || first_line.ends_with("/sh")
}
