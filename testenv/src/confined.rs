//! One command on one commit under the offline isolation profile, for a caller that must not run
//! the commit's code on the host (`work`'s checks of a boxed session).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use spira_config::check_policy::Isolation;
use spira_config::toolbox::Toolbox;

use crate::offline;
use crate::runtime::{self, ContainerRuntime, RunRequest, RC_BACKEND};

/// The git a host runs beside what a container wrote: no host configuration, so no filter,
/// attribute driver or signer of anyone's is defined, and no hook.
pub fn git(dir: &Path, env: &[(&str, &Path)], args: &[&str]) -> Result<String, String> {
    let out = spira_config::bounded::bounded_for("git", "300")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", system_paths::DEV_NULL)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs(env.iter().copied())
        .current_dir(dir)
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed ({}): {}",
            args.join(" "),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// What the commit under test is checked out as: its branch, and the other refs it may read.
#[derive(Debug, Clone)]
pub struct Source {
    pub repo: PathBuf,
    pub commit: String,
    pub branch: String,
    /// (full ref name, the commit the host has it at).
    pub refs: Vec<(String, String)>,
}

/// [`offline::open_to_any_identity`] for a tree a job only reads.
pub fn readable_by_any_identity(path: &Path) -> Result<(), String> {
    offline::open_to_any_identity(path, false)
}

/// A fresh repository at `dir` holding the history of `source`'s commit and refs, and nothing else.
pub fn checkout(source: &Source, dir: &Path) -> Result<(), String> {
    let from = std::fs::canonicalize(&source.repo)
        .map_err(|e| format!("{}: {e}", source.repo.display()))?;
    let from = from.display().to_string();
    let to = dir.display().to_string();
    git(&source.repo, &[], &["init", "-q", &to])?;
    let mut fetch = vec!["fetch", "-q", "--no-tags", from.as_str(), &source.commit];
    fetch.extend(source.refs.iter().map(|(_, sha)| sha.as_str()));
    git(dir, &[], &fetch)?;
    git(
        dir,
        &[],
        &["checkout", "-q", "-B", &source.branch, &source.commit],
    )?;
    for (name, sha) in &source.refs {
        git(dir, &[], &["update-ref", name, sha])?;
    }
    Ok(())
}

pub struct Job<'a> {
    pub source: &'a Source,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub ro_mounts: Vec<(PathBuf, String)>,
    pub timeout: Duration,
}

/// What a job left: its exit status, its output, and its checkout, removed on drop. The checkout
/// holds whatever the job wrote: data, never to be run or configured from.
pub struct Ran {
    pub rc: i32,
    pub output: String,
    pub tree: PathBuf,
    _dir: RunDir,
}

struct RunDir(PathBuf, runtime::TreeRemover);

impl Drop for RunDir {
    fn drop(&mut self) {
        (self.1)(&self.0);
    }
}

pub struct Confined {
    rt: Box<dyn ContainerRuntime>,
    engine: Engine,
    /// Host-private: each job's checkout and log live below it.
    runs: PathBuf,
}

enum Engine {
    Image(String),
    /// The session's own toolchain, over a private root.
    Toolbox {
        root: PathBuf,
        tools: Toolbox,
    },
}

const TOOLBOX_TMP: &str = "rw,exec,mode=1777";

/// The image of the repository's registered offline check policy; `None` when it has none.
fn declared_image(repo: &str) -> Result<Option<String>, String> {
    let undeclared = |why: &str| {
        format!(
            "needs an image the repository does not declare ({why}; register one with `spira-config repo policy set {repo}`, under `isolation = \"offline\"`)"
        )
    };
    match spira_config::check_policy::read(repo) {
        Err(e) => Err(undeclared(&e)),
        Ok(None) => Ok(None),
        Ok(Some(p)) if p.isolation != Some(Isolation::Offline) => {
            Err(undeclared("its check policy is not offline"))
        }
        Ok(Some(p)) => p
            .check
            .first()
            .map(|c| Some(c.image.clone()))
            .ok_or_else(|| undeclared("its check policy has no check")),
    }
}

/// A root holding only the mount points and links a toolchain mounted into it needs.
fn lay_root(root: &Path, tools: &Toolbox) -> Result<(), String> {
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    let said = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    for d in ["proc", "sys", "dev", "tmp", "etc", "usr", "work"] {
        std::fs::create_dir_all(at(d)).map_err(|e| said(&at(d), e))?;
    }
    for (_, dst) in tools.ro_mounts() {
        if !Path::new(&dst).starts_with(system_paths::USR) {
            std::fs::create_dir_all(at(&dst)).map_err(|e| said(&at(&dst), e))?;
        }
    }
    for link in ["bin", "sbin", "lib", "lib32", "lib64"] {
        let to = Path::new("/").join(link);
        if let Ok(to) = std::fs::read_link(to) {
            let from = root.join(link);
            if !from.exists() && from.symlink_metadata().is_err() {
                std::os::unix::fs::symlink(&to, &from).map_err(|e| said(&from, e))?;
            }
        }
    }
    for (name, text) in [
        (
            "passwd",
            format!("root:x:0:0::/tmp:{}\n", system_paths::BIN_SH),
        ),
        ("group", "root:x:0:\n".to_string()),
        ("nsswitch.conf", "hosts: files\n".to_string()),
    ] {
        std::fs::write(at("etc").join(name), text).map_err(|e| said(&at("etc").join(name), e))?;
    }
    Ok(())
}

impl Confined {
    /// Ready to run jobs of repository `repo`, or what is missing: an image (the repository's
    /// check policy, else the session's own `toolbox`), a rootless runtime, the image on this
    /// host. Nothing is pulled.
    pub fn open(repo: &str, runs: PathBuf, toolbox: Option<Toolbox>) -> Result<Confined, String> {
        let engine = match (declared_image(repo)?, toolbox) {
            (Some(image), _) => Engine::Image(image),
            (None, Some(tools)) => Engine::Toolbox {
                root: runs.join("root"),
                tools,
            },
            (None, None) => {
                return Err(format!(
                    "needs an image the repository does not declare (it has no check policy; register one with `spira-config repo policy set {repo}`, under `isolation = \"offline\"`)"
                ))
            }
        };
        std::fs::create_dir_all(&runs).map_err(|e| format!("{}: {e}", runs.display()))?;
        let rt = runtime::select(PathBuf::new(), PathBuf::new(), runs.clone())?;
        let images = match &engine {
            Engine::Image(image) => vec![image.clone()],
            Engine::Toolbox { root, tools } => {
                lay_root(root, tools)?;
                Vec::new()
            }
        };
        rt.check_offline(&images, &runs)?;
        Ok(Confined { rt, engine, runs })
    }

    /// Runs `job` on a checkout of its own. `Err`: it did not run.
    pub fn run(&self, job: Job) -> Result<Ran, String> {
        static N: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "spira-confined-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        );
        let run = self.runs.join(&name);
        let dir = RunDir(run.clone(), self.rt.tree_remover());
        let tree = run.join("upper").join("tree");
        std::fs::create_dir_all(run.join("upper"))
            .map_err(|e| format!("{}: {e}", run.display()))
            .and_then(|()| offline::seal_off_the_host(&run))
            .and_then(|()| checkout(job.source, &tree))
            .and_then(|()| offline::open_to_any_identity(&tree, true))
            .map_err(|e| format!("cannot make its checkout of {}: {e}", job.source.commit))?;
        let (image, rootfs, tmpfs, env, ro_mounts) = match &self.engine {
            Engine::Image(image) => (image.clone(), false, Vec::new(), job.env, job.ro_mounts),
            Engine::Toolbox { root, tools } => (
                root.display().to_string(),
                true,
                vec![(system_paths::TMP.to_string(), TOOLBOX_TMP.to_string())],
                tools.env.iter().cloned().chain(job.env).collect(),
                tools.ro_mounts().into_iter().chain(job.ro_mounts).collect(),
            ),
        };
        let req = RunRequest {
            name,
            image,
            rootfs,
            tmpfs,
            mount: tree.clone(),
            workdir: system_paths::guest::WORK.into(),
            env,
            ro_mounts,
            argv: job.argv,
            timeout: Some(job.timeout),
            output: run.join("output.log"),
            ends_itself: true,
            offline: true,
            ..Default::default()
        };
        let access = self.rt.check_access(&req);
        offline::forget_probe(&req.mount);
        if !access.ok() {
            return Err(format!(
                "its container cannot use its checkout (rc {}): {}",
                access.rc,
                access.output.trim()
            ));
        }
        let ran = self.rt.run_once(&req);
        // 125 is the engine's own failure to start the container.
        if ran.rc == 125 || ran.rc == RC_BACKEND {
            return Err(format!("its container did not run: {}", ran.output.trim()));
        }
        Ok(Ran {
            rc: ran.rc,
            output: ran.output,
            tree,
            _dir: dir,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(tq4v8nz)]
    #[test]
    fn the_toolbox_root_holds_each_mount_point_and_a_root_only_passwd() {
        let d = testkit::TempDir::new("confined-root");
        let tools = Toolbox {
            dirs: vec![PathBuf::from("opt/tools")],
            mounts: vec![(PathBuf::from("reg"), "cache/registry".into())],
            env: Vec::new(),
            cargo_home: PathBuf::new(),
        };
        lay_root(&d.join("root"), &tools).unwrap();
        let root = d.join("root");
        for dir in ["tmp", "work", "opt/tools", "cache/registry"] {
            assert!(root.join(dir).is_dir(), "{dir}");
        }
        let passwd = std::fs::read_to_string(root.join("etc/passwd")).unwrap();
        assert!(passwd.starts_with("root:x:0:0:"), "{passwd}");
    }
}
