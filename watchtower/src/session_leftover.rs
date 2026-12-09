//! `session-leftover-check` — a podman container, volume or user unit that names the worktree or
//! bead of a session that has ended. Detect only: nothing is removed or stopped.

use crate::incident::{self, AlarmOutcome, Finding};
use crate::log::log;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const REF_PREFIX: &str = "incident:session-leftover-";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Container,
    Volume,
    Unit,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Container => "container",
            Kind::Volume => "volume",
            Kind::Unit => "unit",
        }
    }
}

/// One host object and the text of its definition that can name a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    pub state: Option<runtime::units::UnitState>,
}

pub trait Host {
    fn containers(&self) -> Result<Vec<Object>, String>;
    fn volumes(&self) -> Result<Vec<Object>, String>;
    fn units(&self) -> Result<Vec<Object>, String>;
}

pub trait Beads {
    /// The uuid of each bead's latest `session` fact; a bead with none is absent.
    fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String>;
    /// Whether the bead has a live holder. `Err` when that cannot be told.
    fn held(&self, bead: &str) -> Result<bool, String>;
    /// Whether a live gate run or a live round of the bead owns what it started. `Err` when that cannot be told.
    fn run_live(&self, bead: &str) -> Result<bool, String>;
}

pub struct Cfg {
    pub cap: usize,
}

/// Objects newly raised in one pass; fixed, as no operator tunes how many alarms a backfill may file.
pub const CAP: usize = 20;

fn is_live_dwarf(o: &Object) -> bool {
    o.kind == Kind::Unit
        && o.state
            .is_some_and(|st| runtime::units::is_live_dwarf(&o.name, st))
}

fn made_by_harness(o: &Object) -> bool {
    let own: &[&str] = match o.kind {
        Kind::Unit => &[runtime::units::PREFIX],
        Kind::Container | Kind::Volume => &[
            testenv::container::DEFAULT_NAME,
            testenv::container::UNIT_TARGET_VOLUME,
            testenv::warm::PREFIX,
        ],
    };
    own.iter().any(|p| o.name.starts_with(p))
}

/// The items `text` names by an identifying field: an absolute `<run>/worktree/<bead>` path or `.gate.<repo>.<repo>-<bead>` tree, each a whole path segment. An id elsewhere attributes nothing.
fn items_of_session(text: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let marker = format!(
        "{}worktree{}",
        std::path::MAIN_SEPARATOR,
        std::path::MAIN_SEPARATOR
    );
    for (at, _) in text.match_indices(&marker) {
        let rest = &text[at + marker.len()..];
        let segment = rest
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '.' || c == '-'))
            .next()
            .unwrap_or_default();
        let id = if segment.starts_with(".gate.") {
            beads_named(segment).pop()
        } else {
            testenv::reap::worktree_id(segment).map(str::to_string)
        };
        if let Some(id) = id.filter(|i| !found.contains(i)) {
            found.push(id);
        }
    }
    found
}

/// Every bead id in `text`, in order of first appearance: `sp-` after a non-alphanumeric, then its base-36 run and `.<n>` children.
pub fn beads_named(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut found: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("sp-").map(|i| i + from) {
        from = i + 3;
        if i > 0 && b[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let run = |at: usize, ok: fn(&u8) -> bool| {
            b[at..]
                .iter()
                .position(|c| !ok(c))
                .map_or(b.len(), |n| n + at)
        };
        let mut end = run(from, |c| c.is_ascii_lowercase() || c.is_ascii_digit());
        while b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(u8::is_ascii_digit) {
            end = run(end + 1, u8::is_ascii_digit);
        }
        let id = &text[i..end];
        if testenv::reap::is_bead_id(id) && !found.iter().any(|f| f == id) {
            found.push(id.to_string());
        }
    }
    found
}

struct Leftover<'a> {
    object: &'a Object,
    bead: String,
    session: String,
}

impl Leftover<'_> {
    fn reference(&self) -> String {
        format!(
            "{REF_PREFIX}{}-{}",
            self.object.kind.word(),
            self.object.name
        )
    }
}

/// The objects of ended sessions, in kind then name order. `Err` when a listing or a holder
/// read could not be made: nothing is then said about any object.
fn leftovers<'a>(objects: &'a [Object], beads: &dyn Beads) -> Result<Vec<Leftover<'a>>, String> {
    let named: Vec<(&Object, Vec<String>)> = objects
        .iter()
        .filter(|o| !made_by_harness(o) && !is_live_dwarf(o))
        .map(|o| (o, items_of_session(&o.text)))
        .filter(|(_, n)| !n.is_empty())
        .collect();
    let ids: Vec<String> = named
        .iter()
        .flat_map(|(_, n)| n.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sessions = beads.sessions(&ids)?;
    let mut held = BTreeMap::new();
    let mut out = Vec::new();
    for (object, n) in named {
        let with_session: Vec<&String> = n.iter().filter(|b| sessions.contains_key(*b)).collect();
        let mut any_held = false;
        for b in &with_session {
            if !held.contains_key(*b) {
                held.insert(
                    (*b).clone(),
                    beads.held(b).map_err(|e| format!("holder of {b}: {e}"))?,
                );
            }
            any_held |= held[*b];
            if !any_held {
                any_held = beads
                    .run_live(b)
                    .map_err(|e| format!("gate or round of {b}: {e}"))?;
            }
        }
        if let (false, Some(b)) = (any_held, with_session.first()) {
            out.push(Leftover {
                object,
                bead: (*b).clone(),
                session: sessions[*b].clone(),
            });
        }
    }
    out.sort_by(|a, b| (a.object.kind, &a.object.name).cmp(&(b.object.kind, &b.object.name)));
    Ok(out)
}

fn finding(db: &str, home_repo: &str, l: &Leftover) -> Finding {
    let body = format!(
        "The {kind} `{name}` names {bead}, whose session {session} has ended and which has no live holder, gate run or round. A session's podman containers and volumes and its `systemctl --user` units live outside its control group, so ending the session did not end them.\n\nInspect it with `{inspect}`; nothing has been removed or stopped.\n",
        kind = l.object.kind.word(),
        name = l.object.name,
        bead = l.bead,
        session = l.session,
        inspect = match l.object.kind {
            Kind::Container => format!("podman container inspect {}", l.object.name),
            Kind::Volume => format!("podman volume inspect {}", l.object.name),
            Kind::Unit => format!("systemctl --user status {}", l.object.name),
        },
    );
    let title = format!(
        "SESSION LEFTOVER: {} {} of {} ({})",
        l.object.kind.word(),
        l.object.name,
        l.bead,
        l.session
    );
    Finding::new(db, home_repo, &title, &body)
        .priority(2)
        .reference(l.reference())
        .cause("session-leftover")
}

/// One pass. The line it returns names what it raised and what the cap held back.
pub fn check(
    now: i64,
    run_dir: &Path,
    db: &str,
    home_repo: &str,
    cfg: &Cfg,
    host: &dyn Host,
    beads: &dyn Beads,
) -> String {
    let listed = (|| {
        Ok::<_, String>(
            [
                host.containers().map_err(|e| format!("containers: {e}"))?,
                host.volumes().map_err(|e| format!("volumes: {e}"))?,
                host.units().map_err(|e| format!("units: {e}"))?,
            ]
            .concat(),
        )
    })();
    let found = listed.and_then(|objects| {
        leftovers(&objects, beads).map(|l| {
            l.into_iter()
                .map(|l| finding(db, home_repo, &l))
                .collect::<Vec<_>>()
        })
    });
    let findings = match found {
        Ok(f) => f,
        Err(e) => {
            log(&format!(
                "watchtower: session-leftover-check unobservable: {e}"
            ));
            return format!("watchtower: session-leftover-check skipped — unobservable: {e}");
        }
    };
    let standing: BTreeSet<&str> = findings
        .iter()
        .filter_map(|f| f.reference.as_deref())
        .collect();
    incident::clear_ended(run_dir, |r| {
        r.starts_with(REF_PREFIX) && !standing.contains(r)
    });
    let noted: BTreeSet<String> = incident::noted(run_dir).into_iter().collect();
    let (mut raised, mut held_back) = (0, Vec::new());
    for f in &findings {
        let reference = f.reference.clone().unwrap_or_default();
        if noted.contains(&reference) {
            incident::alarm_if_due(run_dir, now, f);
        } else if raised < cfg.cap {
            raised += u32::from(incident::alarm_outcome(f) != AlarmOutcome::Failed) as usize;
        } else {
            held_back.push(reference.trim_start_matches(REF_PREFIX).to_string());
        }
    }
    let mut line = format!(
        "watchtower: session-leftover-check ran; {} standing, {raised} newly raised",
        findings.len()
    );
    if !held_back.is_empty() {
        line.push_str(&format!(
            ", {} held back by the cap of {}: {}",
            held_back.len(),
            cfg.cap,
            held_back.join(", ")
        ));
    }
    line
}

/// The host as `podman` and the user manager answer it.
pub struct RealHost {
    pub podman: String,
    pub systemctl: String,
    pub unit_dir: std::path::PathBuf,
}

fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(m) => m.iter().for_each(|(k, x)| {
            out.push(k.clone());
            strings(x, out)
        }),
        _ => {}
    }
}

/// `podman container inspect` as objects: mounts, working directory, create command, labels.
pub fn containers_of(inspect: &str) -> Result<Vec<Object>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(inspect).map_err(|e| format!("unparsed inspect: {e}"))?;
    Ok(rows
        .iter()
        .map(|r| {
            let name = r["Name"]
                .as_str()
                .or_else(|| r["Id"].as_str())
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_string();
            let mut text = Vec::new();
            for v in [
                &r["Mounts"],
                &r["Config"]["WorkingDir"],
                &r["Config"]["CreateCommand"],
                &r["Config"]["Labels"],
                &r["Config"]["Cmd"],
                &r["Config"]["Entrypoint"],
            ] {
                strings(v, &mut text);
            }
            Object {
                kind: Kind::Container,
                name,
                text: text.join("\n"),
                state: None,
            }
        })
        .collect())
}

/// `podman volume ls --format json` as objects: name and labels.
pub fn volumes_of(ls: &str) -> Result<Vec<Object>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(ls).map_err(|e| format!("unparsed volume list: {e}"))?;
    Ok(rows
        .iter()
        .map(|r| {
            let name = r["Name"].as_str().unwrap_or_default().to_string();
            let mut text = vec![name.clone()];
            strings(&r["Labels"], &mut text);
            Object {
                kind: Kind::Volume,
                name,
                text: text.join("\n"),
                state: None,
            }
        })
        .collect())
}

/// Each bead's latest session uuid from `fact list` rows, which come oldest first per bead.
pub fn latest_sessions(rows: &str) -> Result<BTreeMap<String, String>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(rows.trim()).map_err(|e| format!("fact list: {e}"))?;
    let mut out = BTreeMap::new();
    for r in rows {
        if let (Some(id), Some(v)) = (r["issue_id"].as_str(), r["new_value"].as_str()) {
            out.insert(
                id.to_string(),
                v.split_whitespace().next().unwrap_or_default().to_string(),
            );
        }
    }
    Ok(out)
}

/// `systemctl show` blocks (one per unit, blank-line separated, `Key=Value` lines) as objects.
pub fn units_of(show: &str) -> Vec<Object> {
    show.split("\n\n")
        .filter_map(|block| {
            let name = block
                .lines()
                .find_map(|l| l.strip_prefix("Id="))?
                .to_string();
            let state = block
                .lines()
                .find_map(|l| l.strip_prefix("ActiveState="))
                .map(runtime::units::state_of_word);
            Some(Object {
                kind: Kind::Unit,
                name,
                text: block.to_string(),
                state,
            })
        })
        .collect()
}

/// The lines of an installed unit file that say where it runs and what: comments cite beads without belonging to one.
pub fn unit_file_text(content: &str) -> String {
    content
        .lines()
        .filter(|l| l.starts_with("WorkingDirectory=") || l.starts_with("Exec"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn ran(label: &str, bin: &str, args: &[&str]) -> Result<String, String> {
    let out = crate::deadline::output(label, std::process::Command::new(bin).args(args))
        .map_err(|e| format!("{bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

impl Host for RealHost {
    fn containers(&self) -> Result<Vec<Object>, String> {
        let ids = ran(
            "podman ps",
            &self.podman,
            &["ps", "-a", "--no-trunc", "--format", "{{.ID}}"],
        )?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let args: Vec<&str> = ["container", "inspect", "--format", "json"]
            .into_iter()
            .chain(ids)
            .collect();
        containers_of(&ran("podman inspect", &self.podman, &args)?)
    }

    fn volumes(&self) -> Result<Vec<Object>, String> {
        volumes_of(&ran(
            "podman volume ls",
            &self.podman,
            &["volume", "ls", "--format", "json"],
        )?)
    }

    fn units(&self) -> Result<Vec<Object>, String> {
        let listed = ran(
            "systemctl list-units",
            &self.systemctl,
            &[
                "--user",
                "list-units",
                "--all",
                "--plain",
                "--no-legend",
                "--full",
                "--type=service,timer,path,socket",
            ],
        )?;
        let names: Vec<&str> = listed
            .lines()
            .filter_map(|l| l.split_whitespace().next())
            .collect();
        let mut by_name: BTreeMap<String, Object> = BTreeMap::new();
        if !names.is_empty() {
            let args: Vec<&str> = ["--user", "show", "--property=Id,ActiveState,FragmentPath,WorkingDirectory,ExecStart,ExecStartPre,Environment", "--"].into_iter().chain(names).collect();
            for o in units_of(&ran("systemctl show", &self.systemctl, &args)?) {
                by_name.insert(o.name.clone(), o);
            }
        }
        let files = match std::fs::read_dir(&self.unit_dir) {
            Ok(files) => files.flatten().collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(format!("{}: {e}", self.unit_dir.display())),
        };
        for f in files.into_iter().filter(|f| f.path().is_file()) {
            let name = f.file_name().to_string_lossy().into_owned();
            let content = unit_file_text(&std::fs::read_to_string(f.path()).unwrap_or_default());
            by_name
                .entry(name.clone())
                .or_insert(Object {
                    kind: Kind::Unit,
                    name,
                    text: String::new(),
                    state: None,
                })
                .text
                .push_str(&format!("\n{content}"));
        }
        Ok(by_name.into_values().collect())
    }
}

/// The beads whose gate tree is locked now: a gate holds `<run>/worktree/.gate.<repo>.<tree key>.lock` for its whole trial.
fn gating(run: &Path) -> Result<BTreeSet<String>, String> {
    let dir = run.join("worktree");
    let files = match std::fs::read_dir(&dir) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let locks: Vec<std::path::PathBuf> = files
        .flatten()
        .map(|f| f.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".gate.") && n.ends_with(".lock"))
        })
        .collect();
    Ok(crate::lock_holders::holders(&locks)
        .iter()
        .filter(|h| !h.suspect())
        .flat_map(|h| {
            beads_named(
                &h.lock
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect())
}

/// Whether `batches-of` answers any unfinished round naming the bead.
pub fn rounds_named(answer: &str) -> Result<bool, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(answer.trim()).map_err(|e| format!("batches-of: {e}"))?;
    Ok(!rows.is_empty())
}

/// The lifecycle machine's answers: session facts and the holder witnesses `hel` reaps by.
pub struct RealBeads {
    pub lc: spira_store::lc_call::LcClient,
    pub run: std::path::PathBuf,
}

impl Beads for RealBeads {
    fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String> {
        let mut out = BTreeMap::new();
        for chunk in ids.chunks(50) {
            let rows = self
                .lc
                .answer(&[
                    "fact",
                    "list",
                    "--raw",
                    "--ids",
                    &chunk.join(","),
                    "--kinds",
                    "session",
                ])
                .map_err(|e| e.to_string())?;
            out.extend(latest_sessions(&rows)?);
        }
        Ok(out)
    }

    fn held(&self, bead: &str) -> Result<bool, String> {
        struct Probe<'a>(
            &'a spira_store::lc_call::LcClient,
            std::cell::RefCell<Option<String>>,
        );
        impl hel::reap::ClaimProbe for Probe<'_> {
            fn probe(&self, id: &str) -> Result<Option<spira_store::lc_state::Row>, String> {
                let rows = spira_store::lc_state::list_ids_on(self.0, &[id.to_string()])
                    .inspect_err(|e| *self.1.borrow_mut() = Some(e.clone()))?;
                Ok(rows.into_iter().find(|r| r.bead_id == id))
            }
        }
        let probe = Probe(&self.lc, Default::default());
        let witness = hel::reap::holder_witnesses(&self.run, bead, &probe);
        match probe.1.into_inner() {
            Some(e) => Err(e),
            None => Ok(witness.is_some()),
        }
    }

    fn run_live(&self, bead: &str) -> Result<bool, String> {
        if gating(&self.run)?.contains(bead) {
            return Ok(true);
        }
        rounds_named(
            &self
                .lc
                .answer(&["batches-of", bead])
                .map_err(|e| e.to_string())?,
        )
    }
}
