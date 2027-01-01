//! What a machine held when it handed over: the proof `arrive` asks for before it replaces the
//! stores of an installation that has worked.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use spira_config::carried_stops::{self, Carried};

use crate::carry::{Source, Thing};
use crate::config;
use crate::host::{Host, SHORT};
use crate::ship::sha256;

const FILE: &str = "handover.json";
/// The rows one `list` call is asked for.
const PAGE: usize = 1_000;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Record {
    /// A digest of every item's stored record. Bookkeeping that changes no item leaves it as it
    /// was.
    pub control: String,
    /// Each planning database's head commit and count of uncommitted tables.
    pub planning: BTreeMap<String, String>,
    /// The stamp of the last `world start`.
    pub started: Option<String>,
    pub stops: Carried,
    /// The mail files, by path under the mail directory.
    pub mail: BTreeSet<String>,
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

pub fn read(dir: &Path) -> Result<Option<Record>, String> {
    let path = path(dir);
    match fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn write(dir: &Path, record: &Record) -> Result<(), String> {
    let path = path(dir);
    let text = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    spira_config::write_atomic(&path, &text).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn started(run: &Path) -> Result<Option<String>, String> {
    let path = carried_stops::started_path(run);
    match fs::read_to_string(&path) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn halted(run: &Path) -> bool {
    run.join("world.halted").is_file()
}

/// The installed release's own programs.
pub struct Tools<'a> {
    pub host: &'a dyn Host,
    pub release: &'a Path,
}

impl Tools<'_> {
    pub fn path(&self, name: &str) -> Result<String, String> {
        let release = self.release.display().to_string();
        spira_config::release_env::resolve_tool(name, Some(&release))
    }

    /// A tool that must succeed; its stdout.
    pub fn must(&self, name: &str, args: &[&str], secs: u64) -> Result<String, String> {
        let program = self.path(name)?;
        let mut argv = vec![program.as_str()];
        argv.extend(args);
        self.host.must(&argv, None, secs)
    }

    fn json(&self, name: &str, args: &[&str]) -> Result<Value, String> {
        let out = self.must(name, args, SHORT)?;
        serde_json::from_str(out.trim())
            .map_err(|e| format!("`{name} {}` did not answer in JSON: {e}", args.join(" ")))
    }

    /// The digest [`Record::control`] holds, over every item the control store has.
    pub fn control(&self) -> Result<String, String> {
        let limit = PAGE.to_string();
        let mut items = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut args = vec!["list", "--bare", "--limit", &limit];
            if let Some(id) = &after {
                args.extend(["--after", id]);
            }
            let Value::Array(rows) = self.json("spira-lc", &args)? else {
                return Err("`spira-lc list` did not answer with a list".into());
            };
            for row in &rows {
                let mut row = row.clone();
                // A newer release's column is empty on an untouched record.
                if let Some(columns) = row.as_object_mut() {
                    columns.retain(|_, v| !v.is_null());
                }
                items.extend(serde_json::to_vec(&row).map_err(|e| e.to_string())?);
                items.push(b'\n');
            }
            if rows.len() < PAGE {
                return Ok(sha256(&items));
            }
            after = rows
                .last()
                .and_then(|r| r["bead_id"].as_str())
                .map(String::from);
            if after.is_none() {
                return Err("`spira-lc list` gave a row with no id".into());
            }
        }
    }

    /// The heads [`Record::planning`] holds, of the databases `dbs`.
    pub fn planning(&self, dbs: &[String]) -> Result<BTreeMap<String, String>, String> {
        let mut args = vec!["heads"];
        args.extend(dbs.iter().map(String::as_str));
        let out = self.must("lc-backup.sh", &args, SHORT)?;
        let heads: BTreeMap<String, String> = out
            .lines()
            .filter_map(|l| l.split_once(' '))
            .map(|(db, head)| (db.to_string(), head.to_string()))
            .collect();
        match dbs.iter().find(|db| !heads.contains_key(*db)) {
            Some(db) => Err(format!("`lc-backup.sh heads` did not answer for {db}")),
            None => Ok(heads),
        }
    }

    /// Whether the lease is or may be this installation's: the object naming it counts even
    /// while `lc-serve` is not yet extending it, and no answer from S3 is not a no.
    pub fn holds_lease(&self) -> Result<bool, String> {
        let said = self.json("spira-lc", &["lease", "show"])?;
        if let Some(why) = said["error"].as_str() {
            return Err(format!("`spira-lc lease show`: {why}"));
        }
        match (
            said["holds"].as_bool(),
            said["installation"].as_str(),
            said["this_installation"].as_str(),
        ) {
            (Some(holds), Some(named), Some(us)) => Ok(holds || named == us),
            _ => Err("`spira-lc lease show` does not say who holds it".into()),
        }
    }
}

/// Records the handover of a halted installation whose two stores are wholly uploaded.
pub fn handover(host: &dyn Host, toml: &Path, release: &Path) -> Result<String, String> {
    let doc = config::load(toml)?;
    let run = config::path(&doc, "run")?;
    let tools = Tools { host, release };
    let not = |why: String| format!("the handover is not recorded: {why}");
    if !halted(&run) {
        return Err(not(
            "this installation is not halted: world stop --all".into()
        ));
    }
    let dbs: Vec<String> = config::value(&doc, "lc_backup_db")
        .split_whitespace()
        .map(String::from)
        .collect();
    if dbs.is_empty() {
        return Err(not("spira.lc_backup_db names no planning database".into()));
    }
    tools
        .must("lc-backup.sh", &["complete"], SHORT)
        .map_err(|e| {
            not(format!(
                "the planning store's backup is not complete, run `lc-backup.sh run`: {e}"
            ))
        })?;
    let ship = tools
        .json("spira-lc", &["ship-status"])
        .map_err(|e| not(format!("the control store's backup cannot be told: {e}")))?;
    if !ship.get("oldest_unshipped").is_some_and(Value::is_null) {
        return Err(not(format!(
            "the control store's backup is not complete, run `spira-lc admin-ship-drain`: {ship}"
        )));
    }
    let source = Source { doc: &doc, host };
    let record = Record {
        control: tools.control().map_err(not)?,
        planning: tools.planning(&dbs).map_err(not)?,
        started: started(&run).map_err(not)?,
        stops: carried_stops::capture(&run).map_err(not)?,
        mail: source
            .collect(Thing::Mail)
            .map_err(not)?
            .files
            .into_iter()
            .map(|(rel, _)| rel)
            .collect(),
    };
    write(&run, &record).map_err(not)?;
    Ok(format!(
        "handed over: recorded in {}. Keep this machine halted.",
        path(&run).display()
    ))
}
