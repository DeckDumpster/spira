//! `overrides.apply`: one `overrides.sh apply` pass under a deadline, started only when something
//! the pass reads has changed since the last success.

use std::path::Path;
use std::process::Stdio;

/// What the last successful `overrides.sh apply` pass read.
pub type Held = std::sync::Mutex<Option<String>>;

/// One `overrides.sh apply` pass under `timeout`; a failed override fails the pass, and its
/// stdout and stderr together say which. With none declared in `dir` nothing runs, and no child
/// starts while nothing the pass reads has changed since the last success.
pub fn apply(dir: &Path, held: &Held) -> Result<String, String> {
    apply_with(Path::new("overrides.sh"), dir, held)
}

fn apply_with(program: &Path, dir: &Path, held: &Held) -> Result<String, String> {
    if !spira_config::overrides::declared(dir)? {
        return Ok(String::new());
    }
    // Read before the child: what changes while it runs must differ at the next look.
    let inputs = inputs_key(dir);
    let key = inputs.clone().zip(layers_key()).map(|(i, l)| i + &l);
    if key.is_some() && *held.lock().unwrap_or_else(|e| e.into_inner()) == key {
        return Ok(String::new());
    }
    let read = layers_text();
    // FORK-EDGE: overrides.sh is 223 lines of shell (over the ~100-line port bound).
    let ran = spira_config::bounded::bounded(program)
        .arg("apply")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("overrides.sh: {e}"));
    let out = match ran {
        Ok(out) => out,
        Err(e) => {
            *held.lock().unwrap_or_else(|e| e.into_inner()) = None;
            return Err(e);
        }
    };
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    // apply() may touch a layer, so the new stamps are held; new content, whoever wrote it, is
    // not, and gets one more pass.
    *held.lock().unwrap_or_else(|e| e.into_inner()) = inputs
        .zip(layers_key())
        .filter(|_| out.status.success() && layers_text() == read)
        .map(|(i, l)| i + &l);
    if out.status.success() {
        Ok(said.trim().to_string())
    } else {
        Err(apply_failure(out.status.code(), said.trim()))
    }
}

/// Never empty: a killed or unstartable call prints nothing, so the exit code carries the cause.
fn apply_failure(code: Option<i32>, said: &str) -> String {
    let what = match code {
        Some(124) => format!(
            "overrides.sh apply killed at its {}s deadline",
            spira_config::bounded::CALL_TIMEOUT_SECS
        ),
        Some(126) => "overrides.sh apply could not start (exit 126: not executable)".to_string(),
        Some(127) => "overrides.sh apply could not start (exit 127: not found)".to_string(),
        code => format!("overrides.sh apply exited {}", code.unwrap_or(-1)),
    };
    if said.is_empty() {
        what
    } else {
        format!("{what}: {said}")
    }
}

fn stamp(p: &Path) -> Option<String> {
    let m = std::fs::metadata(p).ok()?;
    let ns = m
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    Some(format!("{ns}:{}", m.len()))
}

/// The config layers a pass depends on.
fn layers() -> Option<Vec<String>> {
    let spec = spira_config::process::spec().ok()?;
    Some(
        spec.split(':')
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
    )
}

/// Each config layer's stamp. `None` when one cannot be read, so the pass runs.
fn layers_key() -> Option<String> {
    use std::fmt::Write;
    let mut key = String::new();
    for layer in layers()? {
        write!(key, "{layer}={};", stamp(Path::new(&layer))?).ok()?;
    }
    Some(key)
}

fn layers_text() -> Option<Vec<Vec<u8>>> {
    layers()?.iter().map(|l| std::fs::read(l).ok()).collect()
}

/// What else an apply pass depends on: each declared spec, the landing ref's sha and the resolved
/// release. `None` when any part cannot be read, so the pass runs.
fn inputs_key(dir: &Path) -> Option<String> {
    use std::fmt::Write;
    let mut specs: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .into_iter()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| !n.starts_with('.') && n.ends_with(".override"))
        })
        .collect();
    specs.sort();
    let mut key = String::new();
    for spec in &specs {
        write!(key, "{}={};", spec.display(), stamp(spec)?).ok()?;
    }
    let home = spira_config::resolve::locate_home_for_process().ok()?;
    let reg = spira_config::repos::Registry::from_env(std::env::vars().collect(), &home);
    let repo = reg.root(reg.home_repo())?;
    let landref = if spira_config::git_refs::sha_of(Path::new(&repo), "local/main").is_some() {
        "local/main".to_string()
    } else {
        spira_config::repos::landref(&reg, &repo)?
    };
    write!(
        key,
        "{landref}={};",
        spira_config::git_refs::sha_of(Path::new(&repo), &landref)?
    )
    .ok()?;
    let release = spira_config::process::fresh(&["SPIRA_RELEASE".to_string()])
        .ok()?
        .remove("SPIRA_RELEASE")
        .filter(|r| !r.is_empty())?;
    write!(key, "{};", std::fs::canonicalize(release).ok()?.display()).ok()?;
    Some(key)
}
