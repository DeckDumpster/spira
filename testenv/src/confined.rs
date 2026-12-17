//! One command on one commit under the offline isolation profile, for a caller that must not run
//! the commit's code on the host (`work`'s checks of a boxed session).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use spira_config::check_policy::Isolation;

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
    image: String,
    /// Host-private: each job's checkout and log live below it.
    runs: PathBuf,
}

/// The image of the repository's registered offline check policy.
fn declared_image(repo: &str) -> Result<String, String> {
    let undeclared = |why: &str| {
        format!(
            "needs an image the repository does not declare ({why}; register one with `spira-config repo policy set {repo}`, under `isolation = \"offline\"`)"
        )
    };
    match spira_config::check_policy::read(repo) {
        Err(e) => Err(undeclared(&e)),
        Ok(None) => Err(undeclared("it has no check policy")),
        Ok(Some(p)) if p.isolation != Some(Isolation::Offline) => {
            Err(undeclared("its check policy is not offline"))
        }
        Ok(Some(p)) => p
            .check
            .first()
            .map(|c| c.image.clone())
            .ok_or_else(|| undeclared("its check policy has no check")),
    }
}

impl Confined {
    /// Ready to run jobs of repository `repo`, or what is missing: a declared image, a rootless
    /// runtime, the image on this host. Nothing is pulled.
    pub fn open(repo: &str, runs: PathBuf) -> Result<Confined, String> {
        let image = declared_image(repo)?;
        std::fs::create_dir_all(&runs).map_err(|e| format!("{}: {e}", runs.display()))?;
        let rt = runtime::select(PathBuf::new(), PathBuf::new(), runs.clone())?;
        rt.check_offline(std::slice::from_ref(&image), &runs)?;
        Ok(Confined { rt, image, runs })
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
        let req = RunRequest {
            name,
            image: self.image.clone(),
            mount: tree.clone(),
            workdir: system_paths::guest::WORK.into(),
            env: job.env,
            ro_mounts: job.ro_mounts,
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
