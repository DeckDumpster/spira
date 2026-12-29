//! `dwarf script-holders`: which live processes are executing the scripts named on stdin, one a
//! line, for `spira/script-running-guard.sh`. A script counts as executed by a shell that has it
//! among its arguments and by any process that holds it open.

use std::path::{Path, PathBuf};

use spira_provider_sdk::process;

pub const VERB: &str = "script-holders";

const SHELLS: [&str; 6] = ["bash", "sh", "dash", "zsh", "ksh", "ash"];

/// The scripts a shell's argument list names, resolved against its working directory.
fn named_by_shell(argv: &[&str], cwd: &Path) -> Vec<PathBuf> {
    let Some((program, args)) = argv.split_first() else {
        return Vec::new();
    };
    let name = Path::new(program).file_name().unwrap_or_default();
    if !SHELLS.contains(&name.to_string_lossy().trim_start_matches('-')) {
        return Vec::new();
    }
    args.iter()
        .filter(|a| !a.is_empty() && !a.starts_with('-'))
        .filter_map(|a| cwd.join(a).canonicalize().ok())
        .collect()
}

/// Whether `pid` executes `script`; a process that has ended or may not be read does not.
fn executes(pid: u32, script: &Path) -> bool {
    let line = process::cmdline(pid).unwrap_or_default();
    let line = String::from_utf8_lossy(&line);
    let argv: Vec<&str> = line.split('\0').collect();
    let cwd = process::cwd(pid).unwrap_or_else(|| PathBuf::from("/"));
    named_by_shell(&argv, &cwd).iter().any(|p| p == script)
        || process::open_files(pid)
            .unwrap_or_default()
            .iter()
            .any(|p| p == script)
}

/// `<pid>[,<pid>...]<TAB><script>` for each script that a live process executes.
pub fn main(_: &[String]) -> i32 {
    let scripts = match std::io::read_to_string(std::io::stdin()) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("dwarf {VERB}: {e}");
            return 1;
        }
    };
    let pids: Vec<u32> = process::all()
        .into_iter()
        .filter(|p| *p != std::process::id())
        .collect();
    if pids.is_empty() {
        eprintln!("dwarf {VERB}: the running processes cannot be read");
        return 1;
    }
    for script in scripts.lines().filter(|l| !l.is_empty()) {
        let Ok(path) = Path::new(script).canonicalize() else {
            continue;
        };
        let held: Vec<String> = pids
            .iter()
            .filter(|p| executes(**p, &path))
            .map(u32::to_string)
            .collect();
        if !held.is_empty() {
            println!("{}\t{script}", held.join(","));
        }
    }
    0
}
