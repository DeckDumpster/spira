//! What a machine must have before anything is claimed: each entry is tried, and a lack names the
//! command that fixes it. Install's preflight, `doctor` and `world start` all run these.

use crate::ports::{DeclaredDisk, World};
use crate::{fail, installing, ok, warn, Line};
use std::path::{Path, PathBuf};

pub const TITLE: &str = "machine needs";

/// A branch no repository has, so asking to open a pull request from it opens none.
const NO_SUCH_BRANCH: &str = "spira-doctor-permission-probe-no-such-branch";

pub fn check_needs(w: &dyn World) -> Vec<Line> {
    let mut lines = check_settings(w);
    lines.extend(check_github(w));
    lines.extend(check_sandbox(w));
    lines.extend(check_round_image(w));
    lines.extend(check_declared_disks(w));
    lines
}

/// A test fixture (`SPIRA_OPERATED=0`) is told what it lacks and not stopped by it.
fn lack(w: &dyn World, msg: impl Into<String>, fix: impl Into<String>) -> Line {
    if w.env("SPIRA_OPERATED").is_some_and(|v| v == "0") {
        warn(msg, fix)
    } else {
        fail(msg, fix)
    }
}

fn config_file(w: &dyn World) -> String {
    w.env("SPIRA_TOML")
        .and_then(|spec| spec.rsplit(':').next().map(str::to_string))
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| "\"$SPIRA_TOML\"".to_string())
}

pub fn check_settings(w: &dyn World) -> Vec<Line> {
    let settings = match w.required_settings() {
        Ok(s) => s,
        Err(e) => {
            return vec![lack(
                w,
                format!("cannot read the config key registry: {e}"),
                "",
            )]
        }
    };
    let file = config_file(w);
    let mut lines: Vec<Line> = settings
        .iter()
        .filter(|(_, v)| v.trim().is_empty())
        .map(|(key, _)| {
            let field = spira_config::registry::field_of(key);
            lack(
                w,
                format!("required setting spira.{field} has no value"),
                format!("spira-config set spira.{field} <value> {file}"),
            )
        })
        .collect();
    if lines.is_empty() {
        lines.push(ok(format!(
            "all {} required settings have a value",
            settings.len()
        )));
    }
    lines
}

/// `owner/repo` of a github.com remote URL; `None` for any other host.
pub fn github_slug(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let rest = rest.split_once('@').map_or(rest, |(_, r)| r);
    let path = rest
        .strip_prefix("github.com:")
        .or_else(|| rest.strip_prefix("github.com/"))?;
    let path = path.trim_end_matches('/').trim_end_matches(".git");
    (path.split('/').count() == 2 && path.split('/').all(|s| !s.is_empty()))
        .then(|| path.to_string())
}

/// Asks GitHub to open a pull request from a branch that does not exist: it checks the
/// permission first, so "Validation Failed" (422) is the sign-in being allowed.
pub fn check_github(w: &dyn World) -> Vec<Line> {
    let mut lines = Vec::new();
    for name in w.repo_names() {
        let url = match w.publish_url(&name) {
            Ok(Some(url)) => url,
            Ok(None) => continue,
            Err(e) => {
                lines.push(warn(
                    format!("{name}: cannot tell where it publishes: {e}"),
                    "",
                ));
                continue;
            }
        };
        let Some(slug) = github_slug(&url) else {
            continue;
        };
        let dir = PathBuf::from(w.repo_field(&name, "path").unwrap_or_default());
        let (head, base) = (
            format!("head={NO_SUCH_BRANCH}"),
            format!("base={NO_SUCH_BRANCH}"),
        );
        let endpoint = format!("repos/{slug}/pulls");
        let args = [
            "api",
            "-X",
            "POST",
            endpoint.as_str(),
            "-f",
            "title=probe",
            "-f",
            head.as_str(),
            "-f",
            base.as_str(),
        ];
        lines.push(match w.gh(&dir, &args) {
            Err(e) => lack(
                w,
                format!("{name}: {e}"),
                "Install gh, or set spira.gh to it.",
            ),
            Ok((code, said)) => judge_github(w, &name, &slug, code, &said),
        });
    }
    lines
}

fn judge_github(w: &dyn World, name: &str, slug: &str, code: i32, said: &str) -> Line {
    let allowed = format!("{name}: the gh sign-in may open a pull request in {slug}");
    if code == 0 || said.contains("HTTP 422") {
        ok(allowed)
    } else if said.contains("rate limit") {
        warn(format!("{name}: cannot ask GitHub about {slug}"), said)
    } else if code == 4 || said.contains("HTTP 401") || said.contains("gh auth login") {
        lack(
            w,
            format!("{name}: gh is not signed in, so no pull request can be opened in {slug}"),
            "gh auth login",
        )
    } else if said.contains("HTTP 403") || said.contains("HTTP 404") {
        lack(
            w,
            format!("{name}: the gh sign-in may not open a pull request in {slug}"),
            format!("gh auth refresh -h github.com -s repo, or give its token Pull requests: write on {slug}\n{said}"),
        )
    } else {
        warn(
            format!("{name}: cannot ask GitHub about {slug} (gh exited {code})"),
            said,
        )
    }
}

pub fn check_sandbox(w: &dyn World) -> Vec<Line> {
    let Err(why) = w.sandbox() else {
        return vec![ok("a sandbox starts")];
    };
    let restricted = w
        .read_file(Path::new(system_paths::APPARMOR_USERNS_RESTRICTION))
        .is_some_and(|v| v.trim() == "1");
    let fix = if restricted {
        "echo kernel.apparmor_restrict_unprivileged_userns=0 | sudo tee /etc/sysctl.d/60-spira-userns.conf && sudo sysctl --system"
    } else {
        "sudo apt install bubblewrap, and allow this user to create user namespaces"
    };
    vec![lack(w, why, fix)]
}

/// The harness image a landing round of a `queue.local` repository that declares one runs in.
pub fn check_round_image(w: &dyn World) -> Vec<Line> {
    let mut lines = Vec::new();
    for name in w.repo_names() {
        if w.repo_field(&name, "land").as_deref() != Some("queue.local") {
            continue;
        }
        let (Some(path), Some(base)) = (w.repo_field(&name, "path"), w.repo_field(&name, "base"))
        else {
            continue;
        };
        let tree = Path::new(&path);
        if !w.ref_has_file(tree, &base, "spira/testenv/Containerfile") {
            continue;
        }
        let build = format!(
            "In a checkout of {base}: cd {path} && {}",
            spira_config::recipe::HAND_BUILD
        );
        lines.push(match w.round_image(&name, tree, &base) {
            Ok(said) if said == "present" => ok(format!("{name}: the landing-test image is there")),
            Ok(said) if said.contains("executor=") => lack(
                w,
                format!("{name}: its round executor lacks the landing-test image ({said})"),
                format!("Build it on the executor (round-lima: round-lima setup --tree {path})"),
            ),
            Ok(said) => lack(
                w,
                format!("{name}: the landing-test image is not there ({said})"),
                build,
            ),
            Err(e) => lack(
                w,
                format!("{name}: cannot tell whether the landing-test image is there: {e}"),
                build,
            ),
        });
    }
    lines
}

/// The `[disk]` name of a placement root: `SPIRA_CARGO_HOME` is `cargo_home`, `podman graphroot`
/// is `podman_graphroot`, and every `SPIRA_DWARF_BUILD_BASE <dir>` is `dwarf_build_base`.
pub fn disk_name(root: &str) -> String {
    let end = [" (", " /"]
        .iter()
        .filter_map(|m| root.find(m))
        .min()
        .unwrap_or(root.len());
    let name = &root[..end];
    name.strip_prefix("SPIRA_")
        .unwrap_or(name)
        .to_ascii_lowercase()
        .replace(' ', "_")
}

/// A declared root that lands elsewhere is a lack; an undeclared one only warns.
pub fn check_declared_disks(w: &dyn World) -> Vec<Line> {
    let declared = w.disk_declarations();
    let file = config_file(w);
    let mut lines = Vec::new();
    let mut undeclared: Vec<String> = Vec::new();
    let mut known: Vec<String> = Vec::new();
    for (root, path) in w.placement_roots() {
        let name = disk_name(&root);
        known.push(name.clone());
        let Some(disks) = declared.get(&name) else {
            if !undeclared.contains(&name) {
                undeclared.push(name);
            }
            continue;
        };
        let change = format!(
            "or declare where it is: spira-config set disk.{name} <mount point|memory> {file}"
        );
        let Some(path) = path else {
            // What install has yet to set up cannot be asked where it lands.
            let msg = format!("{root}: declared on {disks}, but cannot tell where it lands");
            lines.push(if installing(w) {
                warn(msg, "")
            } else {
                lack(w, msg, "Set its path, or start the program that owns it.")
            });
            continue;
        };
        let found: Vec<DeclaredDisk> = disks
            .split(',')
            .map(|d| w.on_declared_disk(&path, d.trim()))
            .collect();
        let at = path.display();
        lines.push(if found.contains(&DeclaredDisk::Yes) {
            ok(format!("{root}: {at} is on {disks}, as declared"))
        } else if let Some(DeclaredDisk::Unknown(why)) = found.first() {
            lack(
                w,
                format!("{root}: cannot tell where {at} lands: {why}"),
                change,
            )
        } else if found.iter().all(|f| *f == DeclaredDisk::NotMounted) {
            lack(
                w,
                format!("{root}: declared on {disks}, which is not mounted"),
                format!("sudo mount {disks}, {change}"),
            )
        } else {
            lack(
                w,
                format!("{root}: {at} is not on {disks}, where it is declared"),
                format!("Move {at} onto {disks}, {change}"),
            )
        });
    }
    if !undeclared.is_empty() {
        lines.push(warn(
            format!("no disk is declared for: {}", undeclared.join(", ")),
            format!("spira-config set disk.<name> <mount point|memory> {file}"),
        ));
    }
    for name in declared.keys().filter(|n| !known.contains(n)) {
        lines.push(warn(format!("disk.{name} names no root"), ""));
    }
    lines
}
