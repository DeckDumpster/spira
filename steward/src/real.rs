//! The ports against the real store, repository registry and queue.

use crate::departure;
use crate::git::GitRepo;
use crate::overrule;
use crate::rule::{self, AskRecord, Draft, ItemRecord, Ports};
use spira_config::change_pass::{self, Facts};
use spira_config::fact_kind::{FactKind, STEWARD_DEPARTURE, STEWARD_DEPARTURE_ENTRY};
use spira_config::repos::{self, Registry};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

/// Set by an agent session in the environment of what it runs.
const SESSION_MARKS: [&str; 2] = ["CLAUDECODE", "AI_AGENT"];

/// Whether a person is at their own terminal: no agent session's mark, and stdin a terminal.
pub fn at_own_terminal(terminal: bool, set: &dyn Fn(&str) -> bool) -> bool {
    terminal && !SESSION_MARKS.iter().any(|m| set(m))
}

fn store(argv: &[&str], stdin: Option<&str>) -> Result<String, String> {
    let client = spira_store::lc_call::LcClient::configured()?;
    let reply = match stdin {
        Some(body) => client.call_stdin(argv, body),
        None => client.call(argv),
    }
    .map_err(|e| format!("spira-lc {argv:?}: {e:?}"))?;
    if reply.code != 0 {
        return Err(format!(
            "spira-lc {argv:?} exited {}: {}",
            reply.code,
            reply.text()
        ));
    }
    Ok(reply.out)
}

fn shown(id: &str) -> Result<(bead::ShowRow, u8), String> {
    let out = store(&["content", "show", id, "--json"], None)?;
    let row = bead::parse_show_row(&out).ok_or_else(|| format!("no such item {id}"))?;
    let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| format!("{id}: {e}"))?;
    let priority = v.get(0).unwrap_or(&v)["priority"].as_u64().unwrap_or(2);
    Ok((row, u8::try_from(priority).unwrap_or(2)))
}

/// The repository an item's `repo:` label names.
pub fn repo_of(id: &str) -> Result<String, String> {
    shown(id)?
        .0
        .labels
        .iter()
        .find_map(|l| l.strip_prefix("repo:"))
        .map(str::to_string)
        .ok_or_else(|| format!("{id} names no repository"))
}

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
            0 => rule::parse_ask(&reply.out).map(Some),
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

    fn item(&self, id: &str) -> Result<Option<ItemRecord>, String> {
        let reply = spira_store::lc_call::LcClient::configured()?
            .call(&["list", "--ids", id])
            .map_err(|e| format!("list --ids {id}: {e:?}"))?;
        if reply.code != 0 {
            return Err(format!(
                "list --ids {id} exited {}: {}",
                reply.code,
                reply.text()
            ));
        }
        let Some(mut item) = rule::parse_item(&reply.out, id, testenv::batch::now_epoch() as i64)?
        else {
            return Ok(None);
        };
        if item.held_by.is_none() {
            let run = spira_config::process::cfg("SPIRA_RUN")?;
            if hel::reap::holder_alive(Path::new(&run), id) {
                item.held_by = Some(format!("a process recorded under {run}"));
            }
        }
        Ok(Some(item))
    }

    fn foreign_commits(&self, item: &str) -> Result<usize, String> {
        self.git.foreign_commits(item)
    }

    fn checked_out(&self, item: &str) -> Result<Option<String>, String> {
        self.git.checked_out(item)
    }

    fn draft(&self, brief: &str, message: &str) -> Result<Draft, String> {
        self.git.draft(brief, message)
    }

    fn publish(&self, item: &str, draft: &Draft) -> Result<String, String> {
        self.git.publish(item, draft)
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

impl rule::OwnItem for Real {
    fn current_brief(&self) -> Result<Option<String>, String> {
        overrule::Ports::landing_brief(self)
    }

    fn filed_as(&self, repo: &str, title: &str) -> Result<Option<String>, String> {
        let label = format!("repo:{repo}");
        let argv = [
            "content", "list", "--all", "--limit", "0", "--label", &label, "--title", title,
            "--json",
        ];
        let out = store(&argv, None)?;
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(out.trim()).map_err(|e| format!("content list: {e}"))?;
        Ok(rows
            .iter()
            .find(|r| r["title"].as_str() == Some(title))
            .and_then(|r| r["id"].as_str())
            .map(str::to_string))
    }

    fn file_own_item(&self, repo: &str, title: &str, body: &str) -> Result<String, String> {
        file(&ruling_filing(title, repo, 2, bead::steward::RULER), body)
    }

    fn on_landing_ref(&self, item: &str) -> Result<bool, String> {
        self.git.on_land_ref(item)
    }

    fn ruled_brief(&self, ask: &str, item: &str) -> Result<Option<String>, String> {
        self.git.ruled_brief(ask, item)
    }

    fn hold_own(&self, item: &str, why: &str) -> Result<(), String> {
        departure::Ports::hold(self, item, why)
    }

    fn release_own(&self, item: &str) -> Result<(), String> {
        departure::Ports::release(self, item)
    }

    fn other_work(&self, item: &str) -> Result<usize, String> {
        self.git.other_work(item)
    }

    fn hand_over(&self, item: &str, tip: &str) -> Result<(), String> {
        let argv = [
            "certify",
            item,
            tip,
            "submit",
            "queue-submit",
            bead::steward::RULER,
        ];
        store(&argv, None).map(drop)
    }
}

impl overrule::Ports for Real {
    fn content(&self, id: &str) -> Result<overrule::Content, String> {
        let (row, priority) = shown(id)?;
        Ok(overrule::Content {
            notes: row.notes,
            metadata: row.metadata,
            priority,
        })
    }

    fn facts(&self, id: &str) -> Result<Facts, String> {
        let kinds = change_pass::KINDS.map(FactKind::as_str).join(",");
        change_pass::facts_from_list(&store(
            &["fact", "list", "--ids", id, "--kinds", &kinds],
            None,
        )?)
    }

    fn branch_tip(&self, item: &str) -> Result<Option<String>, String> {
        self.git.tip(&format!("{}{item}", crate::BRANCH_PREFIX))
    }

    fn landing_brief(&self) -> Result<Option<String>, String> {
        bead::steward::brief_in(&self.git.dir, &self.git.land_ref)
    }

    fn own_act(&self) -> bool {
        at_own_terminal(std::io::stdin().is_terminal(), &|k| {
            std::env::var_os(k).is_some_and(|v| !v.is_empty())
        })
    }

    fn session(&self) -> String {
        ["BEADS_ACTOR", "USER"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
            .unwrap_or_else(|| "unknown".into())
    }

    fn today(&self) -> String {
        spira_otel::utc_date(std::time::SystemTime::now())
    }

    fn fact(&self, id: &str, kind: FactKind, actor: &str, cause: &str) -> Result<(), String> {
        let argv = [
            "fact",
            "add",
            id,
            "--kind",
            kind.as_str(),
            "--actor",
            actor,
            "--cause",
            cause,
        ];
        store(&argv, None).map(drop)
    }

    fn set_metadata(&self, id: &str, key: &str, value: &str) -> Result<(), String> {
        let pair = format!("{key}={value}");
        store(&["content", "update", id, "--set-metadata", &pair], None).map(drop)
    }

    fn note(&self, id: &str, text: &str) -> Result<(), String> {
        store(
            &[
                "content",
                "note",
                id,
                "--stdin",
                "--writer",
                "steward-overrule",
            ],
            Some(text),
        )
        .map(drop)
    }

    fn absolve(
        &self,
        id: &str,
        tip: &str,
        actor: &str,
        reason: &str,
        evidence: &str,
    ) -> Result<(), String> {
        store(&["absolve", id, tip, actor, reason, evidence, tip], None).map(drop)
    }

    fn file_ruling_item(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        priority: u8,
    ) -> Result<String, String> {
        file(
            &ruling_filing(title, repo, priority, bead::steward::OVERRULER),
            body,
        )
    }

    fn holder(&self, item: &str) -> Result<Option<String>, String> {
        let reply = spira_store::lc_call::LcClient::configured()?
            .call(&["skuld-apply", "--find", item])
            .map_err(|e| format!("skuld-apply --find {item}: {e:?}"))?;
        match reply.code {
            0 => Ok(Some(reply.out.trim().to_string())),
            rule::REFUSED => Ok(None),
            code => Err(format!(
                "skuld-apply --find {item} exited {code}: {}",
                reply.text()
            )),
        }
    }

    fn apply_held(&self, request: &str) -> Result<(), String> {
        store(&["skuld-apply", request], None).map(drop)
    }

    fn count(&self, product: &str) {
        spira_otel::metrics::process::count("spira_steward_overrules", 1, &[("product", product)]);
    }
}

impl departure::Ports for Real {
    fn bead(&self, id: &str) -> Result<departure::Content, String> {
        let out = store(&["content", "show", id, "--json"], None)?;
        let (row, priority) = shown(id)?;
        let v: serde_json::Value = serde_json::from_str(&out).map_err(|e| format!("{id}: {e}"))?;
        let v = v.get(0).unwrap_or(&v);
        let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
        Ok(departure::Content {
            title: text("title"),
            description: text("description"),
            external_ref: text("external_ref"),
            metadata: row.metadata,
            priority,
        })
    }

    fn departure_facts(&self, item: &str) -> Result<Facts, String> {
        let kinds = [STEWARD_DEPARTURE, STEWARD_DEPARTURE_ENTRY]
            .map(FactKind::as_str)
            .join(",");
        change_pass::facts_from_list(&store(
            &["fact", "list", "--ids", item, "--kinds", &kinds],
            None,
        )?)
    }

    fn landing_brief(&self) -> Result<Option<String>, String> {
        overrule::Ports::landing_brief(self)
    }

    fn record(&self, item: &str, kind: FactKind, cause: &str) -> Result<(), String> {
        overrule::Ports::fact(self, item, kind, bead::steward::OVERRULER, cause)
    }

    fn file_entry_item(
        &self,
        repo: &str,
        title: &str,
        body: &str,
        priority: u8,
    ) -> Result<String, String> {
        overrule::Ports::file_ruling_item(self, repo, title, body, priority)
    }

    fn withdraw(&self, item: &str) -> Result<(), String> {
        self.git.withdraw(item)
    }

    fn hold(&self, item: &str, why: &str) -> Result<(), String> {
        let argv = [
            "hold",
            item,
            "manual",
            "--reason",
            why,
            "--purpose",
            "sequence",
        ];
        store(&argv, None).map(drop)
    }

    fn release(&self, item: &str) -> Result<(), String> {
        store(&["unhold", item, "manual"], None).map(drop)
    }
}

/// The store request that files the item a ruling lands on, its body on stdin.
pub fn ruling_filing(title: &str, repo: &str, priority: u8, actor: &str) -> Vec<String> {
    let priority = priority.to_string();
    [
        "work",
        "-",
        "file",
        title,
        "--for",
        "builder",
        "--repo",
        repo,
        "--priority",
        &priority,
        "--body-file",
        "-",
        "--actor",
        actor,
    ]
    .map(String::from)
    .to_vec()
}

/// Files the item and answers its id.
fn file(request: &[String], body: &str) -> Result<String, String> {
    let argv: Vec<&str> = request.iter().map(String::as_str).collect();
    store(&argv, Some(body))?
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "work file printed no id".to_string())
}
