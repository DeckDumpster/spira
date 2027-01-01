//! `spira-move arrive`: from an installed release to a Spira that is ready to start and halted.
//! Each step is recorded when it is done and can be run again until then; a finished move changes
//! nothing on a second run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use spira_config::{carried_stops, concierge_record, writers, SpiraToml};
use state_store_sqlite::durability::revlog::{LATEST, REVLOG};
use state_store_sqlite::durability::ship;

use crate::bucket::Bucket;
use crate::carry::{Project, Source, Thing, PROJECTS_FILE, SESSION_FILE, SETTINGS_FILE, THINGS};
use crate::fetch::{self, Fetch};
use crate::handover::{self, Record, Tools};
use crate::host::{Host, LONG, SHORT};
use crate::merge::{merge, reroot, Homes};
use crate::place::{move_aside, move_to, put, under};
use crate::ship::{Entry, Manifest, FILES};
use crate::{config, projects};

pub const HALT_WHY: &str = "moving: loading the stores";
const LC_UNIT: &str = "lc-serve.service";
/// How often, and how long apart, the store is asked whether it serves.
const SERVES_TRIES: u32 = 60;
/// What a refused machine is told to do to hand over.
const HAND_OVER: &str = "to hand it over: `world stop --all`, `lc-backup.sh run`, `spira-lc admin-ship-drain`, `spira-move handover`";

pub struct Arrive<'a> {
    pub host: &'a dyn Host,
    /// The one config file the install wrote.
    pub toml: PathBuf,
    pub from: String,
    pub to: String,
    pub home: String,
    /// Where the user's units are, and the program that runs them.
    pub unit_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub supervisor: Vec<String>,
    /// The installed release.
    pub release: PathBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Journal {
    pub from: String,
    pub to: String,
    pub done: BTreeSet<String>,
    /// What a person has to look at, kept for every later report.
    pub named: Vec<String>,
    /// Each project's directory on this machine.
    pub dirs: BTreeMap<String, String>,
}

/// The last step: with it recorded the move is complete.
const LAST: &str = "image";

pub struct Report {
    /// `doctor --needs` passes and nothing stands against a start.
    pub ready: bool,
    pub text: String,
}

struct Run<'a, 'b> {
    a: &'b Arrive<'a>,
    /// `<run>/move`: the journal, the download, what was built and what was replaced.
    work: PathBuf,
    run: PathBuf,
    journal: Journal,
}

pub fn arrive(a: &Arrive) -> Result<Report, String> {
    let doc = config::load(&a.toml)?;
    let run = config::path(&doc, "run")?;
    let work = run.join("move");
    let journal = read_journal(&work)?;
    // A finished move asked for with other addresses is over: this is the next one.
    let next = journal.as_ref().is_some_and(|j| {
        j.done.contains(LAST)
            && (j.from.as_str(), j.to.as_str()) != (a.from.as_str(), a.to.as_str())
    });
    let journal = journal.filter(|_| !next);
    let first = journal.is_none();
    let mut r = Run {
        a,
        journal: journal.unwrap_or_else(|| Journal {
            from: a.from.clone(),
            to: a.to.clone(),
            ..Journal::default()
        }),
        work,
        run,
    };
    if (r.journal.from.as_str(), r.journal.to.as_str()) != (a.from.as_str(), a.to.as_str()) {
        return Err(format!(
            "this move was begun from {} to {}; go on with those",
            r.journal.from, r.journal.to
        ));
    }
    let complete = r.journal.done.contains(LAST);
    if !complete {
        r.guard(first)?;
        if next {
            // Kept whole: the journal, the download and what that move replaced.
            move_aside(a.host, &r.work, &r.run.join("move.earlier"))?;
        }
        fs::create_dir_all(&r.work).map_err(|e| format!("{}: {e}", r.work.display()))?;
        r.save()?;
        r.step("fetch", Run::fetch)?;
        r.step("projects", Run::projects)?;
        r.step("settings", Run::settings)?;
        r.step("install", Run::install)?;
        r.step("halt", Run::halt)?;
        r.step("restore", Run::restore)?;
        r.step("load", Run::load)?;
        r.step("records", Run::records)?;
        r.step(LAST, Run::image)?;
    }
    r.report(complete)
}

fn read_journal(work: &Path) -> Result<Option<Journal>, String> {
    let path = work.join("journal.json");
    match fs::read(&path) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

impl Run<'_, '_> {
    fn tools(&self) -> Tools<'_> {
        Tools {
            host: self.a.host,
            release: &self.a.release,
        }
    }

    /// A tool of the release, run whatever it exits with.
    fn ask(&self, name: &str, args: &[&str], secs: u64) -> Result<crate::host::Ran, String> {
        let program = self.tools().path(name)?;
        let mut argv = vec![program.as_str()];
        argv.extend(args);
        Ok(self.a.host.run(&argv, None, secs))
    }

    /// A tool of the release that must succeed; its stdout.
    fn must(&self, name: &str, args: &[&str], secs: u64) -> Result<String, String> {
        self.tools().must(name, args, secs)
    }

    fn save(&self) -> Result<(), String> {
        let path = self.work.join("journal.json");
        let text = serde_json::to_string_pretty(&self.journal).map_err(|e| e.to_string())?;
        spira_config::write_atomic(&path, &text).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn step(&mut self, name: &str, go: fn(&mut Self) -> Result<(), String>) -> Result<(), String> {
        if self.journal.done.contains(name) {
            return Ok(());
        }
        eprintln!("spira-move: {name}");
        go(self).map_err(|e| format!("{name}: {e}\nRun the same command again to go on."))?;
        self.journal.done.insert(name.to_string());
        self.save()
    }

    fn name(&mut self, line: String) {
        if !self.journal.named.contains(&line) {
            self.journal.named.push(line);
        }
    }

    /// Never replaces work that no other machine has.
    fn guard(&self, first: bool) -> Result<(), String> {
        self.nothing_lost()?;
        if first {
            if self.a.from.trim_end_matches('/') == self.a.to.trim_end_matches('/') {
                return Err("--to is --from: the new backup address has to be a new one".into());
            }
            if !Bucket::parse(&self.a.to)?.unused(self.a.host, &fetch::KINDS)? {
                return Err(format!(
                    "{} has been uploaded to before; name an address nothing ever was",
                    self.a.to
                ));
            }
        }
        Ok(())
    }

    /// Whether this move has begun to move this machine's stores aside.
    fn replacing(&self) -> bool {
        self.journal.done.contains("replacing") || self.journal.done.contains("aside")
    }

    /// The handover this machine stands on; kept with the move once its stores are being replaced.
    fn record(&self) -> Result<Option<Record>, String> {
        if self.replacing() {
            if let Some(kept) = handover::read(&self.work)? {
                return Ok(Some(kept));
            }
        }
        handover::read(&self.run)
    }

    /// A machine that has worked must have handed over, and done nothing since.
    fn nothing_lost(&self) -> Result<(), String> {
        let started = handover::started(&self.run)?;
        let Some(record) = self.record()? else {
            let stamp = carried_stops::started_path(&self.run);
            if started.is_some() {
                return Err(format!(
                    "this installation has been started ({}) and holds no record of a handover; its stores are not replaced; {HAND_OVER}",
                    stamp.display()
                ));
            }
            let store = config::path(&self.doc()?, "lc_store_path")?;
            if !self.replacing() && store.exists() {
                let live = self.served(|r| {
                    let out = r.must("spira-lc", &["list", "--live", "--bare"], SHORT)?;
                    serde_json::from_str::<Vec<serde_json::Value>>(out.trim())
                        .map_err(|e| e.to_string())
                })?;
                if !live.is_empty() {
                    return Err(format!(
                        "this installation holds {} live item(s) and no record of a handover; its stores are not replaced; {HAND_OVER}",
                        live.len()
                    ));
                }
            }
            return Ok(());
        };
        if !handover::halted(&self.run) {
            return Err(format!(
                "this installation is not halted, so it is active; its stores are not replaced; {HAND_OVER}"
            ));
        }
        if started != record.started {
            return Err(format!(
                "this installation has been started since it handed over; its stores are not replaced; {HAND_OVER}"
            ));
        }
        if self.replacing() {
            return Ok(());
        }
        if !config::value(&self.doc()?, "lease_url").is_empty()
            && self.served(|r| r.tools().holds_lease())?
        {
            return Err("this installation holds the active-installation lease, so it is active; its stores are not replaced; `spira-lc lease release`".into());
        }
        let mut changed = Vec::new();
        if self.served(|r| r.tools().control())? != record.control {
            changed.push("items in the control store");
        }
        // While an install is unfinished its own writes cannot be told from work.
        let installing =
            self.journal.done.contains("installing") && !self.journal.done.contains("install");
        let dbs: Vec<String> = record.planning.keys().cloned().collect();
        if !installing && self.served(|r| r.tools().planning(&dbs))? != record.planning {
            changed.push("the planning store");
        }
        if !changed.is_empty() {
            return Err(format!(
                "{} changed since this installation handed over, so it may hold work no other machine has; its stores are not replaced. If that work is to be given up, or has been carried over: {HAND_OVER}",
                changed.join(" and ")
            ));
        }
        Ok(())
    }

    /// `ask`, and once more with the stores' units started: a halted machine's may be stopped.
    fn served<T>(&self, ask: impl Fn(&Self) -> Result<T, String>) -> Result<T, String> {
        ask(self)
            .or_else(|e| {
                let dolt = config::value(&self.doc()?, "dolt_unit");
                if ![dolt.as_str(), LC_UNIT]
                    .iter()
                    .all(|u| self.a.unit_dir.join(u).is_file())
                {
                    return Err(e);
                }
                self.unit(&["start", &dolt])?;
                self.unit(&["start", LC_UNIT])?;
                self.wait_serving()?;
                ask(self)
            })
            .map_err(|e| {
                format!(
                    "cannot tell what this installation holds, so its stores are not replaced: {e}"
                )
            })
    }

    fn wait_serving(&self) -> Result<(), String> {
        let mut tries = 0;
        while let Err(e) = self.must("spira-lc", &["ship-status"], SHORT) {
            tries += 1;
            if tries >= SERVES_TRIES {
                return Err(format!("{LC_UNIT} does not serve: {e}"));
            }
            self.a.host.pause(Duration::from_secs(1));
        }
        Ok(())
    }

    fn offbox(&self) -> PathBuf {
        self.work.join("offbox")
    }

    fn manifest(&self) -> Result<Option<Manifest>, String> {
        fetch::read_manifest(&self.offbox())
    }

    fn entry(&self, thing: Thing) -> Result<Option<Entry>, String> {
        Ok(self.manifest()?.and_then(|m| m.things.get(&thing).cloned()))
    }

    fn blob(&self, entry: &Entry, rel: &str) -> Result<Vec<u8>, String> {
        let sum = entry
            .files
            .get(rel)
            .ok_or_else(|| format!("the backup names no {rel}"))?;
        let bytes = fs::read(self.offbox().join(FILES).join(sum)).map_err(|e| e.to_string())?;
        if &crate::ship::sha256(&bytes) != sum {
            return Err(format!(
                "{rel}: the download differs from what was uploaded"
            ));
        }
        Ok(bytes)
    }

    fn doc(&self) -> Result<SpiraToml, String> {
        config::load(&self.a.toml)
    }

    /// The databases the old machine backed up, else this one's.
    fn databases(&self) -> Result<Vec<String>, String> {
        let mut said = String::new();
        if let Some(e) = self.entry(Thing::Settings)? {
            let text =
                String::from_utf8(self.blob(&e, SETTINGS_FILE)?).map_err(|e| e.to_string())?;
            let old: toml::Table = spira_config::parse_foreign(&text)?;
            said = old
                .get("spira")
                .and_then(|s| s.get("lc_backup_db"))
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        }
        if said.is_empty() {
            said = config::value(&self.doc()?, "lc_backup_db");
        }
        Ok(said.split_whitespace().map(String::from).collect())
    }

    fn fetch(&mut self) -> Result<(), String> {
        let bucket = Bucket::parse(&self.a.from)?;
        let into = self.offbox();
        let f = Fetch {
            bucket: &bucket,
            host: self.a.host,
            into: &into,
        };
        let manifest = f.carried()?;
        for thing in THINGS {
            let why = match &manifest {
                None => "it was made before backups carried them".to_string(),
                Some(m) if m.things.contains_key(&thing) => continue,
                Some(m) => m.lacking.get(&thing).cloned().unwrap_or_default(),
            };
            self.name(format!("the backup lacks {}: {why}", thing.what()));
        }
        f.control()?;
        for db in self.databases()? {
            f.planning(&db)?;
        }
        if !f.registry()? {
            self.name("the backup holds no copy of the test registry".into());
        }
        Ok(())
    }

    fn carried_projects(&self) -> Result<Vec<Project>, String> {
        match self.entry(Thing::Projects)? {
            Some(e) => {
                serde_json::from_slice(&self.blob(&e, PROJECTS_FILE)?).map_err(|e| e.to_string())
            }
            None => Ok(Vec::new()),
        }
    }

    fn old_home(&self) -> Result<String, String> {
        Ok(self.manifest()?.map(|m| m.home).unwrap_or_default())
    }

    fn projects(&mut self) -> Result<(), String> {
        let here = self.doc()?;
        let old_home = self.old_home()?;
        let written = writers::read(&self.a.toml)?;
        for p in self.carried_projects()? {
            // A checkout named at this machine's install is where that project is.
            let answered = written.contains_key(&format!("repo.{}.path", p.name));
            let dir = match here.repo.get(&p.name) {
                Some(r) if answered => r.path.clone(),
                _ => reroot(&p.path, &old_home, &self.a.home),
            };
            for line in projects::connect(self.a.host, &p, Path::new(&dir))? {
                self.name(line);
            }
            self.journal.dirs.insert(p.name, dir);
        }
        Ok(())
    }

    /// The old machine's settings with its project tables, as one table.
    fn old_table(&self) -> Result<toml::Table, String> {
        let mut old = match self.entry(Thing::Settings)? {
            Some(e) => spira_config::parse_foreign::<toml::Table>(
                &String::from_utf8(self.blob(&e, SETTINGS_FILE)?).map_err(|e| e.to_string())?,
            )?,
            None => toml::Table::new(),
        };
        for p in self.carried_projects()? {
            let tables = [("repo", Some(p.section)), ("publish", p.publish)];
            for (kind, table) in tables {
                let Some(mut table) = table else {
                    continue;
                };
                if let (Some(t), Some(dir)) = (table.as_table_mut(), self.journal.dirs.get(&p.name))
                {
                    if kind == "repo" {
                        t.insert("path".into(), dir.clone().into());
                    }
                }
                let all = old
                    .entry(kind)
                    .or_insert_with(|| toml::Value::Table(toml::Table::new()));
                if let Some(all) = all.as_table_mut() {
                    all.insert(p.name.clone(), table);
                }
            }
        }
        Ok(old)
    }

    /// Changes the config file's keys, and records them as a program's.
    fn write_config(
        &self,
        edit: impl FnOnce(&toml::Table) -> (toml::Table, Vec<String>),
    ) -> Result<(), String> {
        let path = &self.a.toml;
        let at = |e: std::io::Error| format!("{}: {e}", path.display());
        let _lock = spira_config::lock_config(path).map_err(at)?;
        let text = fs::read_to_string(path).map_err(at)?;
        let old = spira_config::validate(&text)?;
        let (table, wrote) = edit(&config::table(&old)?);
        let new = spira_config::validate(&toml::to_string(&table).map_err(|e| e.to_string())?)?;
        if !wrote.is_empty() {
            let out = spira_config::edit_text(&text, &old, &new)?;
            spira_config::validate(&out)?;
            spira_config::write_atomic(path, &out).map_err(at)?;
            let wrote: Vec<_> = wrote
                .iter()
                .map(|p| (p.as_str(), writers::Writer::Program))
                .collect();
            writers::record(path, &out, &wrote)?;
        }
        match config::value(&new, "repo_map") {
            map if map.is_empty() || new.repo.is_empty() => Ok(()),
            map => spira_config::repos::sync_map(&new, Path::new(&map)),
        }
    }

    fn settings(&mut self) -> Result<(), String> {
        let written = writers::read(&self.a.toml)?;
        if written.is_empty() {
            return Err(format!(
                "{} records nothing as answered at this machine's install, so what to keep cannot be told",
                self.a.toml.display()
            ));
        }
        let old = self.old_table()?;
        let old_home = self.old_home()?;
        let homes = Homes {
            old: &old_home,
            new: &self.a.home,
        };
        let mut named = Vec::new();
        self.write_config(|new| {
            let m = merge(
                new,
                &written,
                &old,
                &homes,
                &|p| Path::new(p).exists(),
                &|t| {
                    let text = toml::to_string(t).map_err(|e| e.to_string())?;
                    spira_config::validate(&text).map(drop)
                },
            );
            named = m.named;
            (m.table, m.wrote)
        })?;
        for line in named {
            self.name(line);
        }
        Ok(())
    }

    fn install(&mut self) -> Result<(), String> {
        // Asked last thing before the install may write, and recorded so a rerun can tell.
        if !self.journal.done.contains("installing") {
            self.nothing_lost()?;
            self.journal.done.insert("installing".into());
            self.save()?;
        }
        let instance = config::value(&self.doc()?, "instance");
        let ran = self.ask("spira-install", &[&instance], LONG)?;
        match ran.code {
            // 3 is installed; what it found not ready is what `doctor --needs` reports below.
            0 | 3 => {}
            code => return Err(format!("spira-install exited {code}: {}", ran.said())),
        }
        // What the install itself wrote to the planning store is not work done here.
        if let Some(mut record) = handover::read(&self.run)? {
            let dbs: Vec<String> = record.planning.keys().cloned().collect();
            record.planning = self.served(|r| r.tools().planning(&dbs))?;
            handover::write(&self.run, &record)?;
        }
        Ok(())
    }

    fn halt(&mut self) -> Result<(), String> {
        self.must("world", &["stop", "--all", "--why", HALT_WHY], SHORT)
            .map(drop)
    }

    fn built(&self) -> PathBuf {
        self.work.join("restored")
    }

    fn restore(&mut self) -> Result<(), String> {
        let (from, built) = (self.offbox(), self.built());
        match fs::remove_dir_all(&built) {
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(format!("{}: {e}", built.display()))
            }
            _ => {}
        }
        fs::create_dir_all(&built).map_err(|e| e.to_string())?;
        let out = built.join("control.db").display().to_string();
        let latest = from.join(LATEST);
        let (flag, source) = match latest.is_file() && !from.join(REVLOG).is_dir() {
            true => ("--latest", latest),
            false => ("--from", from.clone()),
        };
        let source = source.display().to_string();
        self.must(
            "spira-lc",
            &["admin-restore", flag, &source, "--out", &out],
            LONG,
        )?;
        let (from, into) = (
            from.display().to_string(),
            built.join("dolt").display().to_string(),
        );
        for db in self.databases()? {
            let args = ["restore", "--from", &from, "--db", &db, "--into", &into];
            self.must("lc-backup.sh", &args, LONG)?;
        }
        Ok(())
    }

    fn unit(&self, args: &[&str]) -> Result<(), String> {
        let mut argv: Vec<&str> = self.a.supervisor.iter().map(String::as_str).collect();
        argv.extend(args);
        self.a.host.must(&argv, None, SHORT).map(drop)
    }

    /// The user's units that run this installation, timers and sockets first so nothing restarts.
    fn units(&self) -> Result<Vec<String>, String> {
        let releases = config::value(&self.doc()?, "releases");
        let at = |e: std::io::Error| format!("{}: {e}", self.a.unit_dir.display());
        let kinds = ["timer", "path", "socket", "service"];
        let mut units = Vec::new();
        for entry in fs::read_dir(&self.a.unit_dir).map_err(at)? {
            let path = entry.map_err(at)?.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(kind) = name
                .rsplit_once('.')
                .and_then(|(_, k)| kinds.iter().position(|x| *x == k))
            else {
                continue;
            };
            let text = fs::read_to_string(&path).unwrap_or_default();
            // A template is not a running unit, and a timer or socket names no release.
            let ours = !releases.is_empty() && text.contains(&releases);
            if !name.contains("@.") {
                units.push((kind, name.to_string(), ours));
            }
        }
        let mine: BTreeSet<String> = units
            .iter()
            .filter(|u| u.2)
            .filter_map(|u| u.1.rsplit_once('.').map(|(stem, _)| stem.to_string()))
            .collect();
        units.retain(|u| u.1.rsplit_once('.').is_some_and(|(s, _)| mine.contains(s)));
        units.sort();
        let mut units: Vec<String> = units.into_iter().map(|u| u.1).collect();
        // The database's unit need not name a release, and stops after what talks to it.
        let dolt = config::value(&self.doc()?, "dolt_unit");
        units.retain(|u| *u != dolt);
        if self.a.unit_dir.join(&dolt).is_file() {
            units.push(dolt);
        }
        Ok(units)
    }

    /// The database's unit refuses a manual stop; allowed for this one stop and put back.
    fn stop_unit(&self, unit: &str) -> Result<(), String> {
        if self.unit(&["stop", unit]).is_ok() {
            return Ok(());
        }
        let dir = self.a.runtime_dir.join(format!("systemd/user/{unit}.d"));
        let allow = dir.join("spira-move.conf");
        fs::create_dir_all(&dir)
            .and_then(|()| fs::write(&allow, "[Unit]\nRefuseManualStop=no\n"))
            .map_err(|e| format!("{}: {e}", allow.display()))?;
        let stopped = self
            .unit(&["daemon-reload"])
            .and_then(|()| self.unit(&["stop", unit]));
        fs::remove_file(&allow).map_err(|e| format!("{}: {e}", allow.display()))?;
        self.unit(&["daemon-reload"])?;
        stopped
    }

    /// The files of this installation that a loaded store replaces.
    fn replaced(&self, doc: &SpiraToml) -> Result<Vec<PathBuf>, String> {
        let store = config::path(doc, "lc_store_path")?;
        let stem = store
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let dir = store.parent().unwrap_or(Path::new("/"));
        let mut out: Vec<PathBuf> = match fs::read_dir(dir) {
            Ok(rd) => rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .and_then(|n| n.strip_prefix(stem.as_str()))
                        .is_some_and(|rest| rest.starts_with(['.', '-']))
                })
                .collect(),
            Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        };
        let shipping = Some(config::value(doc, "lc_ship_dir")).filter(|s| !s.is_empty());
        out.push(ship::dir_at(shipping, &self.run));
        // Copies of the store that every reader asks first.
        out.push(self.run.join("lc-backup"));
        out.push(self.run.join("statutes"));
        out.push(PathBuf::from(config::value(doc, "memories_cache")));
        out.retain(|p| !p.as_os_str().is_empty());
        out.sort();
        Ok(out)
    }

    fn registry_path(&self, doc: &SpiraToml) -> PathBuf {
        config::path_or(
            doc,
            "test_registry_path",
            self.run.join("test-registry.sqlite"),
        )
    }

    fn load(&mut self) -> Result<(), String> {
        // Asked again here: the download and the install take long.
        if !self.replacing() {
            self.nothing_lost()?;
        }
        for unit in self.units()? {
            self.stop_unit(&unit)?;
        }
        let doc = self.doc()?;
        let data = config::path(&doc, "dolt_data")?;
        let store = config::path(&doc, "lc_store_path")?;
        let dbs = self.databases()?;
        let built = self.built();
        let before = self.work.join("before");
        let registry = self.registry_path(&doc);
        let new_registry = self.offbox().join(fetch::REGISTRY_FILE);
        let metadata = config::path(&doc, "db")?.join(".beads/metadata.json");

        // Recorded apart: run again after a store is in place, this would move that one aside.
        if !self.journal.done.contains("aside") {
            self.journal.done.insert("replacing".into());
            self.save()?;
            let record = handover::path(&self.run);
            move_aside(self.a.host, &record, &handover::path(&self.work))?;
            // Lifted elsewhere since, they would otherwise stand beside what is restored.
            if let Some(record) = self.record()? {
                for rel in carried_stops::unchanged(&self.run, &record.stops)? {
                    move_aside(self.a.host, &self.run.join(&rel), &before.join(&rel))?;
                }
            }
            let mut files = self.replaced(&doc)?;
            files.extend(dbs.iter().map(|db| data.join(db)));
            if new_registry.is_file() {
                for suffix in ["", "-wal", "-shm"] {
                    files.push(PathBuf::from(format!("{}{suffix}", registry.display())));
                }
            }
            for file in files {
                if let Some(name) = file.file_name() {
                    move_aside(self.a.host, &file, &before.join(name))?;
                }
            }
            if metadata.is_file() {
                let text = fs::read(&metadata).map_err(|e| e.to_string())?;
                put(
                    self.a.host,
                    &before.join("metadata.json"),
                    &text,
                    &before.join("metadata"),
                )?;
            }
            self.journal.done.insert("aside".into());
            self.save()?;
        }
        let control = built.join("control.db");
        if control.is_file() {
            move_to(self.a.host, &control, &store)?;
        }
        for db in &dbs {
            let from = built.join("dolt").join(db);
            if from.is_dir() {
                move_to(self.a.host, &from, &data.join(db))?;
            }
        }
        if new_registry.is_file() {
            let bytes = fs::read(&new_registry).map_err(|e| e.to_string())?;
            put(self.a.host, &registry, &bytes, &before.join("registry"))?;
        }
        point_at(&metadata, &dbs)?;

        let sync = self.run.join("backup-sync").display().to_string();
        let url = self.a.to.clone();
        self.write_config(|old| {
            let mut t = old.clone();
            let mut wrote = Vec::new();
            if let Some(spira) = t.get_mut("spira").and_then(|s| s.as_table_mut()) {
                let has_sync = spira
                    .get("lc_backup_sync_dir")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty());
                let mut set = vec![("lc_backup_url", url)];
                if !has_sync {
                    set.push(("lc_backup_sync_dir", sync));
                }
                for (key, value) in set {
                    spira.insert(key.into(), value.into());
                    wrote.push(format!("spira.{key}"));
                }
            }
            (t, wrote)
        })?;

        let dolt = config::value(&doc, "dolt_unit");
        self.unit(&["start", &dolt])?;
        for account in ["admin-provision-reader", "admin-provision-writer"] {
            self.must("spira-lc", &[account], SHORT)?;
        }
        self.unit(&["start", LC_UNIT])?;
        self.wait_serving()?;
        self.must("spira-lc", &["skew-check"], SHORT).map(drop)
    }

    fn records(&mut self) -> Result<(), String> {
        let doc = self.doc()?;
        let before = self.work.join("before");
        for (thing, root) in [
            (Thing::Reviews, cr::record::root(&self.run)),
            (Thing::Mail, config::path(&doc, "mail")?),
        ] {
            let Some(entry) = self.entry(thing)? else {
                continue;
            };
            let aside = before.join(thing.what().replace(' ', "-"));
            if thing == Thing::Mail {
                self.unsent_mail(&doc, &entry, &root, &aside)?;
            }
            for dir in &entry.dirs {
                let to = under(&root, dir)?;
                fs::create_dir_all(&to).map_err(|e| format!("{}: {e}", to.display()))?;
            }
            for rel in entry.files.keys() {
                let bytes = self.blob(&entry, rel)?;
                put(
                    self.a.host,
                    &under(&root, rel)?,
                    &bytes,
                    &under(&aside, rel)?,
                )?;
            }
        }
        self.conversation(&doc)
    }

    /// Moves aside the messages here that the other machine no longer has where they are: one it
    /// read or archived, and one this machine held at its handover that is gone there.
    fn unsent_mail(
        &self,
        doc: &SpiraToml,
        theirs: &Entry,
        root: &Path,
        aside: &Path,
    ) -> Result<(), String> {
        let handed = self.record()?.map(|r| r.mail).unwrap_or_default();
        let messages: BTreeSet<_> = theirs.files.keys().filter_map(|k| message(k)).collect();
        let source = Source {
            doc,
            host: self.a.host,
        };
        for (rel, _) in source.collect(Thing::Mail)?.files {
            let moved = message(&rel).is_some_and(|m| messages.contains(&m));
            if !theirs.files.contains_key(&rel) && (moved || handed.contains(&rel)) {
                move_aside(self.a.host, &under(root, &rel)?, &under(aside, &rel)?)?;
            }
        }
        Ok(())
    }

    fn conversation(&mut self, doc: &SpiraToml) -> Result<(), String> {
        let Some(entry) = self.entry(Thing::Conversation)? else {
            return Ok(());
        };
        if !entry.files.contains_key(SESSION_FILE) {
            return Ok(());
        }
        let said: BTreeMap<String, String> =
            serde_json::from_slice(&self.blob(&entry, SESSION_FILE)?).map_err(|e| e.to_string())?;
        let of = |k: &str| said.get(k).cloned().unwrap_or_default();
        let (id, old_cwd, old_folder) = (of("id"), of("cwd"), of("folder"));
        // The session runs in the wiki or a checkout; wherever that is now, it goes on there.
        let checkout = self
            .carried_projects()?
            .into_iter()
            .find(|p| p.path == old_cwd)
            .and_then(|p| self.journal.dirs.get(&p.name).cloned());
        let old_wiki = self
            .old_table()?
            .get("spira")
            .and_then(|s| s.get("wiki"))
            .and_then(|w| w.as_str())
            .map(String::from);
        let wiki = Some(config::value(doc, "wiki"))
            .filter(|w| !w.is_empty() && old_wiki.as_deref() == Some(old_cwd.as_str()));
        let cwd = match wiki.or(checkout) {
            Some(dir) => dir,
            None => reroot(&old_cwd, &self.old_home()?, &self.a.home),
        };
        let folder = if old_folder == mangle(&old_cwd) {
            mangle(&cwd)
        } else {
            self.name(format!(
                "the Concierge's conversation is kept in {old_folder}, which is not named for {old_cwd}: check that it resumes"
            ));
            old_folder
        };
        if !Path::new(&cwd).is_dir() {
            self.name(format!(
                "the Concierge's conversation ran in {old_cwd}; {cwd} is not here"
            ));
        }
        let projects = under(&config::path(doc, "token_projects")?, &folder)?;
        let aside = self.work.join("before/conversation");
        for rel in entry.files.keys().filter(|k| *k != SESSION_FILE) {
            let bytes = self.blob(&entry, rel)?;
            put(
                self.a.host,
                &under(&projects, rel)?,
                &bytes,
                &under(&aside, rel)?,
            )?;
        }
        let record = format!("{id}\n{cwd}\n");
        put(
            self.a.host,
            &concierge_record::file(&self.run),
            record.as_bytes(),
            &aside.join("session-record"),
        )
    }

    fn image(&mut self) -> Result<(), String> {
        let doc = config::table(&self.doc()?)?;
        let repos = doc.get("repo").and_then(|r| r.as_table());
        for (name, repo) in repos.into_iter().flatten() {
            let text = |k: &str| repo.get(k).and_then(|v| v.as_str()).unwrap_or_default();
            let (path, base) = (PathBuf::from(text("path")), text("base"));
            if text("mode") != "queue.local" || base.is_empty() || !path.is_dir() {
                continue;
            }
            let recipe = format!("{base}:{}", spira_config::recipe::CONTAINERFILE);
            if self.a.host.git(&path, &["cat-file", "-e", &recipe]).code != 0 {
                continue;
            }
            let tree = self.work.join(format!("image-{name}"));
            let at = tree.display().to_string();
            if !tree.exists() {
                let add = ["git", "worktree", "add", "-q", "--detach", &at, base];
                self.a.host.must(&add, Some(&path), LONG)?;
            }
            let look = ["container", "image", "--no-build", "--tree", &at];
            let found = self.ask("testenv", &look, SHORT)?;
            let built = match found.code {
                0 => Ok(String::new()),
                c if c == spira_config::recipe::IMAGE_ABSENT_RC => {
                    self.must("testenv", &["container", "image", "--tree", &at], LONG)
                }
                c => Err(format!("testenv exited {c}: {}", found.said())),
            };
            self.a.host.must(
                &["git", "worktree", "remove", "--force", &at],
                Some(&path),
                SHORT,
            )?;
            built.map_err(|e| format!("{name}: the landing-test image: {e}"))?;
        }
        Ok(())
    }

    /// The file the backup's unit reads the upload credential from.
    fn upload_credential(&self) -> Option<PathBuf> {
        let unit = fs::read_to_string(self.a.release.join("systemd/lc-backup.service")).ok()?;
        let file = unit
            .lines()
            .find_map(|l| l.strip_prefix("EnvironmentFile="))?;
        Some(PathBuf::from(
            file.trim_start_matches('-').replace("%h", &self.a.home),
        ))
    }

    fn supply(&self) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for thing in THINGS {
            out.extend(self.entry(thing)?.into_iter().flat_map(|e| e.left_out));
        }
        if let Some(f) = self.upload_credential().filter(|f| !f.is_file()) {
            out.push(format!(
                "the backup's upload credential, in {}",
                f.display()
            ));
        }
        out.push("the agent's own sign-in: no backup holds it".into());
        out.push("the forge's sign-in (gh), and the ssh key the remotes are reached with".into());
        Ok(out)
    }

    fn report(&mut self, complete: bool) -> Result<Report, String> {
        let commits = self.ask("spira-lc", &["admin-restore", "check"], LONG)?;
        let needs = self.ask("doctor", &["--needs"], LONG)?;
        let status = self.ask("world", &["status"], SHORT)?;
        let refusal = carried_stops::refusal(&self.run)?;
        let ready = needs.code == 0 && refusal.is_none();
        let mut text = Vec::new();
        if complete {
            text.push("This move was already complete; nothing was changed.".to_string());
        }
        let mut section = |title: &str, lines: Vec<String>| {
            if !lines.is_empty() {
                text.push(format!("{title}:\n  {}", lines.join("\n  ")));
            }
        };
        section("Look at these", self.journal.named.clone());
        section("For a person to supply", self.supply()?);
        section(
            "Commits (start again at the first start when missing)",
            commits.said().lines().map(String::from).collect(),
        );
        let mut stops: Vec<String> = status.said().lines().map(String::from).collect();
        stops.extend(
            refusal.map(|why| format!("could not all be carried, so nothing will start: {why}")),
        );
        section("Reserved, stopped and halted", stops);
        section(
            "What this machine needs",
            needs.said().lines().map(String::from).collect(),
        );
        text.push(match ready {
            true => "Ready to start, and halted. Start it with: world start".to_string(),
            false => "Not ready to start. Fix what is named above and run this again.".to_string(),
        });
        Ok(Report {
            ready,
            text: text.join("\n"),
        })
    }
}

/// A maildir file's mailbox and message name, whatever its flags and whether it was read.
fn message(rel: &str) -> Option<(&str, &str)> {
    let (dir, file) = rel.rsplit_once('/')?;
    let (mailbox, sub) = dir.rsplit_once('/')?;
    matches!(sub, "new" | "cur").then(|| (mailbox, file.split(':').next().unwrap_or(file)))
}

/// The client's name for the folder it keeps a directory's sessions in.
pub fn mangle(dir: &str) -> String {
    dir.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Names the loaded database in the beads store's own record, when it is under another name.
fn point_at(metadata: &Path, dbs: &[String]) -> Result<(), String> {
    let at = |e: String| format!("{}: {e}", metadata.display());
    let text = match fs::read_to_string(metadata) {
        Ok(t) => t,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(at(e.to_string())),
    };
    let mut doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| at(e.to_string()))?;
    let named = doc["dolt_database"].as_str().unwrap_or_default();
    match dbs.first() {
        Some(db) if !dbs.iter().any(|d| d == named) => {
            doc["dolt_database"] = db.clone().into();
            let text = serde_json::to_string_pretty(&doc).map_err(|e| at(e.to_string()))?;
            fs::write(metadata, text).map_err(|e| at(e.to_string()))
        }
        _ => Ok(()),
    }
}
