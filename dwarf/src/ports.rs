//! The four things this program talks to, as traits, so the run can be driven by fakes:
//! the bead store (`Bd`), lib.sh (`Seam`), git (`Git`) and every other program (`Exec`).
//! The model session has its own port (`session::Launcher`).

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::RwLock;
use std::time::Duration;

use crate::util::{self, Out, Spec};

/// `bdq <args>`.
pub trait Bd: Send + Sync {
    fn bd(&self, args: &[String]) -> Out;
    /// The bead as `work <id> show` prints it.
    fn text(&self, id: &str) -> Out {
        self.bd(&[String::from("show"), id.to_string()])
    }
}

/// One lib.sh function through the fixed seam script (seam.rs).
pub trait Seam: Send + Sync {
    fn call(&self, func: &str, args: &[String]) -> Out;
}

/// `git -C <dir> <args>`.
pub trait Git: Send + Sync {
    fn git(&self, dir: &Path, args: &[&str]) -> Out;
}

/// Any other program (spira-claim, world.sh, sop, python3, …).
pub trait Exec: Send + Sync {
    fn exec(&self, prog: &str, args: &[String], stdin: Option<Vec<u8>>, cwd: Option<&Path>) -> Out;
}

pub fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| x.to_string()).collect()
}

/// The two environments a child can be given, plus what this dwarf exported on top.
///
/// A lib.sh function ran INSIDE dwarf.sh, so the seam gets the unit's ORIGINAL environment
/// (conf.sh re-derives from it exactly as it did at startup) plus the dwarf's exports. A
/// script or the model was a CHILD of dwarf.sh, so it gets conf.sh's exported environment
/// (the snapshot) plus the same exports.
pub struct Env {
    pub original: BTreeMap<String, String>,
    pub child_base: BTreeMap<String, String>,
    exports: RwLock<BTreeMap<String, Option<String>>>,
    /// `PATH`/`SPIRA_RELEASE` for the lib.sh seam, from the declared release
    /// (`release_env::child_path_env_for_process`). Unset, the seam refuses.
    seam_path: Vec<(String, String)>,
}

impl Env {
    pub fn new(original: BTreeMap<String, String>, child_base: BTreeMap<String, String>) -> Env {
        Env {
            original,
            child_base,
            exports: RwLock::new(BTreeMap::new()),
            seam_path: Vec::new(),
        }
    }
    pub fn with_seam_path(mut self, seam_path: Vec<(String, String)>) -> Env {
        self.seam_path = seam_path;
        self
    }
    pub fn set(&self, k: &str, v: &str) {
        self.exports
            .write()
            .unwrap()
            .insert(k.into(), Some(v.into()));
    }
    pub fn unset(&self, k: &str) {
        self.exports.write().unwrap().insert(k.into(), None);
    }
    fn apply(&self, mut base: BTreeMap<String, String>) -> BTreeMap<String, String> {
        for (k, v) in self.exports.read().unwrap().iter() {
            match v {
                Some(v) => {
                    base.insert(k.clone(), v.clone());
                }
                None => {
                    base.remove(k);
                }
            }
        }
        base
    }
    pub fn child(&self) -> BTreeMap<String, String> {
        self.apply(self.child_base.clone())
    }
    /// The unit's original environment plus the exports, with `PATH`/`SPIRA_RELEASE` built from
    /// the declared release, never the original `PATH`.
    pub fn seam(&self) -> Result<BTreeMap<String, String>, String> {
        if self.seam_path.is_empty() {
            return Err(format!(
                "the lib.sh seam has no declared PATH — {} names the release it is built from",
                spira_config::RELEASE_ENV
            ));
        }
        let mut m = self.apply(self.original.clone());
        m.extend(self.seam_path.iter().cloned());
        Ok(m)
    }
    /// A variable as the lib.sh seam sees it: the unit's original environment under this dwarf's exports.
    pub fn seam_var(&self, k: &str) -> Option<String> {
        match self.exports.read().unwrap().get(k) {
            Some(v) => v.clone(),
            None => self.original.get(k).cloned(),
        }
    }
    pub fn get_export(&self, k: &str) -> Option<String> {
        self.exports.read().unwrap().get(k).cloned().flatten()
    }
}

// ---- real implementations ------------------------------------------------------------

pub struct RealGit<'a> {
    pub env: &'a Env,
}

impl Git for RealGit<'_> {
    fn git(&self, dir: &Path, args: &[&str]) -> Out {
        let mut a = vec!["-C".to_string(), dir.display().to_string()];
        a.extend(args.iter().map(|x| x.to_string()));
        let env = self.env.child();
        util::run(Spec {
            prog: "git",
            args: a,
            env: Some(&env),
            cwd: None,
            stdin: None,
            timeout: None,
        })
    }
}

#[cfg(test)]
pub struct CliGit;

#[cfg(test)]
impl Git for CliGit {
    fn git(&self, dir: &Path, args: &[&str]) -> Out {
        let o = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .unwrap();
        Out {
            code: o.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
        }
    }
}

pub struct RealExec<'a> {
    pub env: &'a Env,
    pub timeout: Option<Duration>,
}

impl Exec for RealExec<'_> {
    fn exec(&self, prog: &str, args: &[String], stdin: Option<Vec<u8>>, cwd: Option<&Path>) -> Out {
        let env = self.env.child();
        util::run(Spec {
            prog,
            args: args.to_vec(),
            env: Some(&env),
            cwd,
            stdin,
            timeout: self.timeout,
        })
    }
}
