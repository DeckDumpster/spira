//! The ports against the real store, repository registry and queue.

use crate::git::GitRepo;
use crate::rule::{self, AskRecord, Ports, Prepared};
use spira_config::repos::{self, Registry};
use std::path::PathBuf;

pub struct Real {
    pub repo: String,
    pub git: GitRepo,
}

impl Real {
    pub fn for_repo(repo: &str) -> Result<Real, String> {
        let home = spira_config::resolve::locate_home_for_process()?;
        let reg = Registry::from_env_checkout(std::env::vars().collect(), &home);
        let dir = reg
            .root(repo)
            .map(PathBuf::from)
            .ok_or_else(|| format!("{repo} is not in the repo registry"))?;
        let land_ref = repos::landref(&reg, repo)
            .ok_or_else(|| format!("{repo}'s landing ref does not resolve"))?;
        Ok(Real {
            repo: repo.into(),
            git: GitRepo { dir, land_ref },
        })
    }
}

impl Ports for Real {
    fn ask(&self, id: &str) -> Result<Option<AskRecord>, String> {
        let reply = spira_store::lc_call::LcClient::configured()?
            .call(&["show-ask", id])
            .map_err(|e| format!("show-ask {id}: {e:?}"))?;
        match reply.code {
            0 => rule::parse_ask(&reply.text()).map(Some),
            1 => Ok(None),
            code => Err(format!("show-ask {id} exited {code}: {}", reply.text())),
        }
    }

    fn operator(&self) -> Result<String, String> {
        spira_config::process::cfg("SPIRA_OPERATOR_ACTOR").ok().filter(|a| !a.is_empty()).ok_or_else(|| "SPIRA_OPERATOR_ACTOR is not set, so the operator's answer cannot be told from another's".to_string())
    }

    fn exists_at_landing_ref(&self, path: &str) -> bool {
        self.git.exists_at_land_ref(path)
    }

    fn prepare(&self, ask: &str, brief: &str, message: &str) -> Result<Prepared, String> {
        self.git.prepare(ask, brief, message)
    }

    fn discard(&self, branch: &str) {
        self.git.discard(branch)
    }

    fn land(&self, branch: &str) -> Result<(), String> {
        let queue = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("queue")))
            .filter(|p| p.exists())
            .unwrap_or_else(|| "queue".into());
        let out = spira_config::bounded::bounded_for(queue, "3600")
            .args(["submit", branch, &self.repo])
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        print!("{}", String::from_utf8_lossy(&out.stdout));
        if out.status.success() {
            Ok(())
        } else {
            Err(format!(
                "queue submit {branch} {} exited {:?}: {}",
                self.repo,
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }
}
