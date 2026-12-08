//! `spira_containment_check` (`spira/lib.sh`), ported — see wave4-decomposition.md (c) #5. A
//! non-`prod` instance (a fixture, a scratch second instance) is confined to
//! `SPIRA_WORKSPACES` and may name no checkout with a real (network) remote, so a test
//! instance can never accidentally reach across to an operator's real repository. `prod`
//! itself, or an unset instance, is unconstrained — the map exists for the box that runs more
//! than one instance side by side.
//!
//! Folded into [`crate::resolve::resolve`] itself (not a function a caller must remember to
//! call): "when the repo registry moves to spira-config, the check must move into resolve, so
//! that it still fires for every process" (wave4-decomposition.md (c) #5).

use crate::bounded::Counted as _;
use std::collections::BTreeSet;
use std::path::Path;

/// One row of the repo-map: `name|path|...` (trailing columns are the repo registry's own
/// business, not this check's — only `name` and `path` are read here, matching
/// `spira_containment_check`'s own `while IFS='|' read -r name path rest` destructuring).
fn parse_rows(text: &str) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.splitn(3, '|');
        let name = parts.next().unwrap_or("").trim().to_string();
        let path = parts.next().unwrap_or("").trim().to_string();
        if name.is_empty() || name.starts_with('#') || path.is_empty() {
            continue;
        }
        rows.push((name, path));
    }
    rows
}

/// `_spira_remote_is_real` (lib.sh): a URL is "real" (network-reachable, and so forbidden on
/// a confined instance) unless it is a local filesystem path — absolute, or `file://`.
pub fn remote_is_real(url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    !(url.starts_with('/') || url.starts_with("file:///"))
}

/// The canonical form of `path` if it resolves (matches bash's `cd "$path" && pwd -P`),
/// falling back to the literal string when it does not exist yet — the same fallback
/// `spira_containment_check` takes for an entry that names a path not yet checked out.
fn canonical_or_literal(path: &str) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| path.to_string())
}

fn is_under(path: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return true; // no workspaces root configured — nothing to confine against
    }
    path == root || path.starts_with(&format!("{root}/"))
}

/// Every `(fetch)` remote URL git reports for the checkout at `path`, or an empty vec if
/// `path` is not a git checkout at all (`git -C path rev-parse --git-dir` failing is not an
/// error here — most registered repos are plain directories at the fixture tier).
pub(crate) fn fetch_remotes(path: &str) -> Vec<String> {
    let is_repo = crate::bounded::bounded("git")
        .args(["-C", path, "rev-parse", "--git-dir"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !is_repo {
        return Vec::new();
    }
    // batch-job: git history or network operation, as long as the repository is large
    let out = std::process::Command::new("git")
        .args(["-C", path, "remote", "-v"])
        .counted()
        .output();
    let Ok(out) = out else { return Vec::new() };
    out.stdout
        .split(|&b| b == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter(|line| line.contains("(fetch)"))
        .filter_map(|line| line.split_whitespace().nth(1))
        .map(str::to_string)
        .collect()
}

/// `spira_containment_check` itself. `instance` is `SPIRA_INSTANCE` as resolved (never empty
/// by the time this runs — `resolve` defaults it to `prod`). `workspaces` is the resolved
/// `SPIRA_WORKSPACES`. `repo_map_text` is the content of the resolved `SPIRA_REPO_MAP` file,
/// or `None` if it does not exist (checked by the caller, which already has the path) — "no
/// map to check" is not a violation.
///
/// Returns every violation found (not just the first — an operator fixing one should not have
/// to re-run to find the next), or `Ok(())`. The bash original exits the whole process; this
/// port returns the decision instead and leaves exiting to the caller, so a library consumer
/// (a future in-process `resolve()` caller) can choose how to fail rather than this function
/// taking the process down under it.
pub fn check(
    instance: &str,
    workspaces: &str,
    repo_map_text: Option<&str>,
) -> Result<(), Vec<String>> {
    check_with(instance, workspaces, repo_map_text, &fetch_remotes)
}

fn check_with(
    instance: &str,
    workspaces: &str,
    repo_map_text: Option<&str>,
    remotes_of: &dyn Fn(&str) -> Vec<String>,
) -> Result<(), Vec<String>> {
    if instance.is_empty() || instance == "prod" {
        return Ok(());
    }
    let Some(text) = repo_map_text else {
        return Ok(());
    };

    let mut violations = Vec::new();
    // De-duplicate identical messages across rows is unnecessary (bash doesn't either) — a
    // distinct violation per registered checkout is exactly the granularity an operator wants.
    for (name, path) in parse_rows(text) {
        if !workspaces.is_empty() {
            let resolved = canonical_or_literal(&path);
            if !is_under(&resolved, workspaces) {
                violations.push(format!(
                    "spira: containment: instance {instance} is confined to {workspaces} — {name} ({path}) is outside it"
                ));
            }
        }
        for url in remotes_of(&path) {
            if remote_is_real(&url) {
                violations.push(format!(
                    "spira: containment: instance {instance} may not have a real remote — {name} ({path}) has {url}"
                ));
                break; // one reported remote per checkout, same as the bash `break`
            }
        }
    }
    let violations = violations_sorted_unique(violations);
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations)
    }
}

/// A single explicit path (an env-pinned `SPIRA_RUN`) judged against the same confinement
/// as a repo-map row: refused, named, when a confined instance's `path` is outside
/// `workspaces`. `prod` or an unset instance is unconstrained.
pub fn check_path(instance: &str, workspaces: &str, key: &str, path: &str) -> Result<(), String> {
    if instance.is_empty() || instance == "prod" || workspaces.is_empty() {
        return Ok(());
    }
    if is_under(&canonical_or_literal(path), workspaces) {
        return Ok(());
    }
    Err(format!(
        "spira: containment: instance {instance} is confined to {workspaces} — {key} ({path}) is outside it"
    ))
}

/// Stable order for test assertions and for a human reading the refusal — bash's own loop
/// order (map-file order) is preserved by NOT sorting; this only drops exact duplicates,
/// which cannot occur from distinct rows but keeps the function honest if the map ever
/// repeats a checkout.
fn violations_sorted_unique(v: Vec<String>) -> Vec<String> {
    let mut seen = BTreeSet::new();
    v.into_iter().filter(|m| seen.insert(m.clone())).collect()
}

/// Reads `SPIRA_REPO_MAP` at `path`, returning `None` when it does not exist — "no map to
/// check" is not a violation, matching `spira_containment_check`'s own `[ -f "$SPIRA_REPO_MAP"
/// ] || return 0`.
pub fn read_repo_map(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tmsjk1u)]
    #[test]
    fn prod_or_unset_instance_is_always_allowed() {
        let r = testkit::TempDir::new("spira-config-containment-prod")
            .display()
            .to_string();
        let map = format!("x|{r}/outside\n");
        assert_eq!(check("prod", &format!("{r}/ws"), Some(&map)), Ok(()));
        assert_eq!(check("", &format!("{r}/ws"), Some(&map)), Ok(()));
    }

    fn no_remotes(_: &str) -> Vec<String> {
        Vec::new()
    }

    // covers: UC-config-store-preflight-16
    #[test_id(twznfrx)]
    #[test]
    fn a_confined_instance_refuses_a_repo_outside_its_workspace_and_names_it() {
        let root = testkit::TempDir::new("spira-config-containment-outside");
        let r = root.display().to_string();
        let ws = format!("{r}/ws");
        let map = format!("inside|{r}/ws/inside\noutside|{r}/elsewhere/outside\n");
        let err = check_with("test", &ws, Some(&map), &no_remotes).unwrap_err();
        assert_eq!(err.len(), 1, "{err:?}");
        assert!(
            err[0].contains("outside") && err[0].contains(&format!("{r}/elsewhere/outside")),
            "{err:?}"
        );
        assert_eq!(
            check_with(
                "test",
                &ws,
                Some(&format!("inside|{r}/ws/inside\n")),
                &no_remotes
            ),
            Ok(()),
            "positive control"
        );
    }

    // covers: UC-config-store-preflight-16
    #[test_id(tvj8c3n)]
    #[test]
    fn a_confined_instance_refuses_a_repo_with_a_network_remote_but_not_a_local_one() {
        let root = testkit::TempDir::new("spira-config-containment-remotes");
        let r = root.display().to_string();
        let net = format!("{r}/ws/net");
        let local_origin = format!("{r}/ws/local-origin");
        let remotes = |path: &str| {
            if path == net {
                vec!["https://example.invalid/x.git".to_string()]
            } else {
                vec![local_origin.clone()]
            }
        };
        let map = format!("net|{r}/ws/net\nlocal|{r}/ws/local\n");
        let err = check_with("test", &format!("{r}/ws"), Some(&map), &remotes).unwrap_err();
        assert_eq!(err.len(), 1, "{err:?}");
        assert!(
            err[0].contains("net") && err[0].contains("example.invalid"),
            "{err:?}"
        );
    }

    // covers: UC-config-store-preflight-16
    #[test_id(ttfunxc)]
    #[test]
    fn a_symlink_inside_the_workspace_is_judged_by_where_it_points() {
        let d = testkit::TempDir::new("spira-config-containment-links");
        let ws = d.path().join("ws");
        let outside = d.path().join("outside");
        std::fs::create_dir_all(ws.join("real")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("escapes")).unwrap();
        std::os::unix::fs::symlink(ws.join("real"), ws.join("stays")).unwrap();
        let root = ws.canonicalize().unwrap();
        let root = root.to_str().unwrap();
        let map = |name: &str| format!("{name}|{}/{name}\n", root);
        assert!(
            check_with("test", root, Some(&map("escapes")), &no_remotes).is_err(),
            "a link pointing out is outside"
        );
        assert_eq!(
            check_with("test", root, Some(&map("stays")), &no_remotes),
            Ok(()),
            "a link pointing in is inside"
        );
    }

    // covers: UC-config-store-preflight-16
    #[test_id(tnkovtc)]
    #[test]
    fn a_workspace_of_slash_confines_nothing_and_a_sibling_prefix_is_not_inside() {
        let r = testkit::TempDir::new("spira-config-containment-under")
            .display()
            .to_string();
        assert!(is_under(&format!("{r}/anywhere/at/all"), "/"));
        assert!(is_under(&format!("{r}/ws/a"), &format!("{r}/ws/")));
        assert!(
            !is_under(&format!("{r}/ws-other/a"), &format!("{r}/ws")),
            "a shared name prefix is not containment"
        );
    }

    // covers: UC-config-store-preflight-16
    #[test_id(t4a2pyy)]
    #[test]
    fn prod_is_not_confined_even_with_an_outside_path_and_a_network_remote() {
        let remotes = |_: &str| vec!["https://example.invalid/x.git".to_string()];
        let r = testkit::TempDir::new("spira-config-containment-prod-remote")
            .display()
            .to_string();
        assert_eq!(
            check_with(
                "prod",
                &format!("{r}/ws"),
                Some(&format!("x|{r}/elsewhere\n")),
                &remotes
            ),
            Ok(())
        );
    }

    #[test_id(tus3ouf)]
    #[test]
    fn no_map_is_not_a_violation() {
        assert_eq!(check("test", "ws", None), Ok(()));
    }

    #[test_id(tzyx1sj)]
    #[test]
    fn remote_is_real_matches_lib_sh() {
        assert!(!remote_is_real(""));
        let r = testkit::TempDir::new("spira-config-containment-remote")
            .display()
            .to_string();
        assert!(!remote_is_real(&format!("{r}/abs/path")));
        assert!(!remote_is_real(&format!("file://{r}/abs/path")));
        assert!(remote_is_real("https://example.invalid/x.git"));
        assert!(remote_is_real("git@example.invalid:x/y.git"));
        assert!(remote_is_real("ssh://example.invalid/x.git"));
    }
}
