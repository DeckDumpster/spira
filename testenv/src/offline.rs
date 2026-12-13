//! What the offline isolation profile hands a check: a private checkout and private fixture
//! copies that whatever identity the runtime maps the container to can use, and the probe that
//! proves it before the check starts.

use crate::runtime::RunRequest;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

const PROBE_WROTE: &str = ".git/spira-access-probe";
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
/// `$1` is the checkout, the rest are the fixtures; the shell's own message names a refusal.
const PROBE_SCRIPT: &str = r#"set -e
cd "$1"
: < .git/HEAD
[ -w . ] || { echo "$1: Permission denied" >&2; exit 1; }
: > .git/spira-access-probe
shift
for f; do
  if [ -d "$f" ]; then
    [ -r "$f" ] && [ -x "$f" ] || { echo "$f: Permission denied" >&2; exit 1; }
  else
    : < "$f"
  fi
done"#;

/// The container that runs [`PROBE_SCRIPT`] with the mounts, identity and confinement of the
/// check `req` describes.
pub fn probe(req: &RunRequest) -> RunRequest {
    let mut argv = vec![
        "-c".to_string(),
        PROBE_SCRIPT.into(),
        "sh".into(),
        req.workdir.clone(),
    ];
    argv.extend(req.ro_mounts.iter().map(|(_, at)| at.clone()));
    RunRequest {
        name: format!("{}-access", req.name),
        argv,
        env: Vec::new(),
        timeout: Some(PROBE_TIMEOUT),
        ..req.clone()
    }
}

/// The image's own entrypoint would otherwise take the probe's words as its arguments.
pub fn with_sh_entrypoint(mut args: Vec<String>) -> Vec<String> {
    args.splice(1..1, ["--entrypoint".to_string(), "sh".to_string()]);
    args
}

pub fn forget_probe(checkout: &Path) {
    let _ = fs::remove_file(checkout.join(PROBE_WROTE));
}

/// Gives every identity read (and, with `write`, write) access to the tree at `path`. A symlink
/// is left alone: following one would change a file outside the tree.
pub fn open_to_any_identity(path: &Path, write: bool) -> Result<(), String> {
    let said = |e: std::io::Error| format!("{}: {e}", path.display());
    let meta = fs::symlink_metadata(path).map_err(said)?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    let mode = meta.permissions().mode();
    let mut add = if write { 0o666 } else { 0o444 };
    if meta.is_dir() {
        // The owner keeps write, so the run directory can be removed.
        add |= 0o311;
    } else if mode & 0o100 != 0 {
        add |= 0o111;
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode | add)).map_err(said)?;
    if meta.is_dir() {
        for entry in fs::read_dir(path).map_err(said)? {
            open_to_any_identity(&entry.map_err(said)?.path(), write)?;
        }
    }
    Ok(())
}

/// Keeps the host's other users out of `runs`, which no container traverses, so that what is
/// below it may be open to every identity; the run directory below is passable to the helper
/// that removes it.
pub fn seal_off_the_host(run_dir: &Path) -> Result<(), String> {
    let set = |dir: &Path, mode: u32| {
        fs::set_permissions(dir, fs::Permissions::from_mode(mode))
            .map_err(|e| format!("{}: {e}", dir.display()))
    };
    let runs = run_dir
        .parent()
        .ok_or_else(|| format!("{}: has no parent", run_dir.display()))?;
    set(runs, 0o700)?;
    set(run_dir, 0o755)?;
    set(&run_dir.join("upper"), 0o755)
}

/// A copy of the file or directory `from` at `to`, readable by every identity.
pub fn readable_copy(from: &Path, to: &Path) -> Result<(), String> {
    let parent = to
        .parent()
        .ok_or_else(|| format!("{}: has no parent", to.display()))?;
    fs::create_dir_all(parent)
        .and_then(|()| crate::testdb::copy_tree(from, to))
        .map_err(|e| format!("cannot copy {} to {}: {e}", from.display(), to.display()))?;
    open_to_any_identity(to, false)?;
    fs::set_permissions(parent, fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("{}: {e}", parent.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tw0zzxz)]
    #[test]
    fn opening_a_checkout_never_changes_what_a_tracked_symlink_points_at() {
        let d = testkit::TempDir::new("offline-open-symlink");
        let (outside, tree) = (d.join("outside"), d.join("tree"));
        fs::write(&outside, "o").unwrap();
        fs::create_dir(&tree).unwrap();
        testkit::write_exe(tree.join("run"), "r");
        fs::set_permissions(&outside, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join("link")).unwrap();
        open_to_any_identity(&tree, true).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&tree.join("run")), 0o777);
        assert_eq!(mode(&outside), 0o600);
    }

    #[test_id(t07qgbc)]
    #[test]
    fn the_probe_is_confined_and_mounted_as_the_check_is_on_both_backends() {
        let req = RunRequest {
            name: "n".into(),
            image: "i".into(),
            mount: "tree".into(),
            workdir: "w".into(),
            ro_mounts: vec![("copy".into(), "fix".into())],
            argv: vec!["check".into()],
            offline: true,
            ..Default::default()
        };
        let p = probe(&req);
        assert_eq!(p.name, "n-access");
        for args in [
            crate::runtime::podman_run_args(&p),
            crate::docker::create_args(&p, "i"),
        ] {
            let args = with_sh_entrypoint(args);
            assert_eq!(args[1..3], ["--entrypoint", "sh"], "{args:?}");
            for want in [
                "tree:w:Z",
                "copy:fix:ro,z",
                "none",
                "ALL",
                "no-new-privileges",
            ] {
                assert!(args.iter().any(|a| a == want), "{want}: {args:?}");
            }
            assert_eq!(args.last().map(String::as_str), Some("fix"));
            assert!(
                !args.iter().any(|a| a == "check" || a == "--user"),
                "{args:?}"
            );
        }
    }

    #[test_id(ttqu4u7)]
    #[test]
    fn a_read_only_fixture_directory_is_copied_and_the_copy_can_be_removed() {
        let d = testkit::TempDir::new("offline-copy-read-only");
        let (from, to) = (d.join("from"), d.join("run/fixtures/data"));
        fs::create_dir(&from).unwrap();
        fs::write(from.join("a"), "a").unwrap();
        let was = fs::metadata(&from).unwrap().permissions();
        fs::set_permissions(&from, fs::Permissions::from_mode(0o500)).unwrap();
        readable_copy(&from, &to).unwrap();
        assert_eq!(fs::read_to_string(to.join("a")).unwrap(), "a");
        fs::remove_dir_all(d.join("run")).unwrap();
        fs::set_permissions(&from, was).unwrap();
    }
}
