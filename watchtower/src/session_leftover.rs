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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::incident::recorder;

    const RUN: &str = "r/run";
    const UUID: &str = "0b9d6f3a-1c2e-4f5a-8b7c-9d0e1f2a3b4c";

    struct Listings {
        containers: Result<Vec<Object>, String>,
        volumes: Vec<Object>,
        units: Vec<Object>,
    }

    impl Host for Listings {
        fn containers(&self) -> Result<Vec<Object>, String> {
            self.containers.clone()
        }
        fn volumes(&self) -> Result<Vec<Object>, String> {
            Ok(self.volumes.clone())
        }
        fn units(&self) -> Result<Vec<Object>, String> {
            Ok(self.units.clone())
        }
    }

    #[derive(Default)]
    struct World {
        held: bool,
        blind: bool,
        run_live: bool,
        run_blind: bool,
    }

    impl Beads for World {
        fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String> {
            Ok(ids
                .iter()
                .filter(|i| *i == "sp-aaaaaa")
                .map(|i| (i.clone(), UUID.to_string()))
                .collect())
        }
        fn held(&self, _: &str) -> Result<bool, String> {
            if self.blind {
                return Err("the lifecycle machine did not answer".into());
            }
            Ok(self.held)
        }
        fn run_live(&self, _: &str) -> Result<bool, String> {
            if self.run_blind {
                return Err("the gate lock directory did not answer".into());
            }
            Ok(self.run_live)
        }
    }

    fn obj(kind: Kind, name: &str, text: &str) -> Object {
        Object {
            kind,
            name: name.into(),
            text: text.into(),
            state: None,
        }
    }

    fn leftover_world() -> Listings {
        Listings {
            containers: Ok(vec![obj(
                Kind::Container,
                "viz-server",
                &format!("{RUN}/worktree/sp-aaaaaa/out:/out"),
            )]),
            volumes: vec![],
            units: vec![obj(
                Kind::Unit,
                "viz.service",
                &format!("WorkingDirectory={RUN}/worktree/sp-aaaaaa"),
            )],
        }
    }

    fn pass(dir: &testkit::TempDir, host: &Listings, held: bool, cap: usize) -> String {
        recorder::start();
        check(
            0,
            dir.path(),
            "db",
            "spira",
            &Cfg { cap },
            host,
            &World {
                held,
                ..Default::default()
            },
        )
    }

    #[test_id(tfpe9xh)]
    #[test]
    fn a_container_and_a_unit_of_an_ended_session_each_raise_naming_kind_object_bead_and_session() {
        let dir = testkit::TempDir::new("wt-leftover");
        pass(&dir, &leftover_world(), false, 20);
        let text = recorder::raised_text();
        for (reference, kind, name) in [
            (
                "incident:session-leftover-container-viz-server",
                "container",
                "viz-server",
            ),
            (
                "incident:session-leftover-unit-viz.service",
                "unit",
                "viz.service",
            ),
        ] {
            let one = text
                .lines()
                .find(|l| l.starts_with(reference))
                .unwrap_or_else(|| panic!("{reference} not raised: {text}"));
            assert!(
                one.contains(kind)
                    && one.contains(name)
                    && one.contains("sp-aaaaaa")
                    && one.contains(UUID),
                "{one}"
            );
        }
        assert_eq!(text.matches("SESSION LEFTOVER").count(), 2, "{text}");
    }

    #[test_id(tdctnjw)]
    #[test]
    fn a_live_holder_raises_nothing_and_clears_an_alarm_raised_before() {
        let dir = testkit::TempDir::new("wt-leftover-held");
        std::fs::write(
            dir.join("incident-alarms.tsv"),
            "incident:session-leftover-unit-viz.service\t1\t1\ta\nincident:other\t1\t1\tb\n",
        )
        .unwrap();
        pass(&dir, &leftover_world(), true, 20);
        assert_eq!(recorder::raised_text(), "");
        assert_eq!(
            recorder::calls(),
            [recorder::Call::Cleared(
                "incident:session-leftover-unit-viz.service".into()
            )]
        );
    }

    fn grafana_world() -> Listings {
        Listings {
            containers: Ok(vec![obj(
                Kind::Container,
                "spira-grafana-load-1",
                &format!("{RUN}/worktree/.gate.spira.spira-sp-aaaaaa/out:/out"),
            )]),
            volumes: vec![],
            units: vec![],
        }
    }

    fn pass_with(dir: &testkit::TempDir, host: &Listings, world: &World) -> String {
        recorder::start();
        check(0, dir.path(), "db", "spira", &Cfg { cap: 20 }, host, world)
    }

    #[test_id(t041hls)]
    #[test]
    fn a_container_of_a_live_gate_run_or_round_raises_nothing_and_raises_once_it_has_ended() {
        let dir = testkit::TempDir::new("wt-leftover-run");
        pass_with(
            &dir,
            &grafana_world(),
            &World {
                run_live: true,
                ..Default::default()
            },
        );
        assert_eq!(recorder::raised_text(), "");
        pass_with(&dir, &grafana_world(), &World::default());
        assert_eq!(
            recorder::raised_text().matches("SESSION LEFTOVER").count(),
            1
        );
    }

    #[test_id(tlz3cub)]
    #[test]
    fn a_live_run_clears_an_alarm_raised_before() {
        let dir = testkit::TempDir::new("wt-leftover-run-clear");
        std::fs::write(
            dir.join("incident-alarms.tsv"),
            "incident:session-leftover-container-spira-grafana-load-1\t1\t1\ta\n",
        )
        .unwrap();
        pass_with(
            &dir,
            &grafana_world(),
            &World {
                run_live: true,
                ..Default::default()
            },
        );
        assert_eq!(
            recorder::calls(),
            [recorder::Call::Cleared(
                "incident:session-leftover-container-spira-grafana-load-1".into()
            )]
        );
    }

    #[test_id(txytkib)]
    #[test]
    fn a_run_that_cannot_be_read_is_unobservable_and_raises_and_clears_nothing() {
        let dir = testkit::TempDir::new("wt-leftover-run-blind");
        std::fs::write(
            dir.join("incident-alarms.tsv"),
            "incident:session-leftover-container-spira-grafana-load-1\t1\t1\ta\n",
        )
        .unwrap();
        let line = pass_with(
            &dir,
            &grafana_world(),
            &World {
                run_blind: true,
                ..Default::default()
            },
        );
        assert!(
            line.contains("unobservable") && line.contains("did not answer"),
            "{line}"
        );
        assert_eq!(recorder::calls(), []);
    }

    #[test_id(t4kbbrr)]
    #[test]
    fn a_locked_gate_tree_names_its_bead_and_an_unlocked_one_does_not() {
        use std::os::unix::io::AsRawFd;
        let dir = testkit::TempDir::new("wt-leftover-gating");
        let wt = dir.join("worktree");
        std::fs::create_dir_all(&wt).unwrap();
        let (held, free) = (
            wt.join(".gate.spira.spira-sp-aaaaaa.lock"),
            wt.join(".gate.spira.spira-sp-bbbbbb.lock"),
        );
        let f = std::fs::File::create(&held).unwrap();
        std::fs::write(&free, "").unwrap();
        std::fs::write(
            wt.join(".gate.spira.spira-sp-aaaaaa.lock.holder"),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        assert_eq!(
            gating(dir.path()).unwrap().into_iter().collect::<Vec<_>>(),
            ["sp-aaaaaa"]
        );
    }

    #[test_id(tu3i52z)]
    #[test]
    fn the_real_run_read_is_true_for_a_locked_gate_tree_or_an_unfinished_round_and_unreadable_otherwise(
    ) {
        use crate::lc::scripted::scripted_by;
        use std::os::unix::io::AsRawFd;
        let dir = testkit::TempDir::new("wt-leftover-real-run");
        let wt = dir.join("worktree");
        std::fs::create_dir_all(&wt).unwrap();
        let beads = |answer: (i32, &str), run: &std::path::Path| RealBeads {
            lc: scripted_by(&[("batches-of", answer.0, answer.1)]).1,
            run: run.to_path_buf(),
        };
        let none = (0, "[]");
        assert_eq!(beads(none, dir.path()).run_live("sp-aaaaaa"), Ok(false));
        assert_eq!(
            beads(
                (0, r#"[{"batch_id":"b1","state":"GREEN","version":"3"}]"#),
                dir.path()
            )
            .run_live("sp-aaaaaa"),
            Ok(true)
        );
        assert!(beads((2, ""), dir.path()).run_live("sp-aaaaaa").is_err());
        let lock = wt.join(".gate.spira.spira-sp-aaaaaa.lock");
        let f = std::fs::File::create(&lock).unwrap();
        assert_eq!(
            unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            0
        );
        std::fs::write(
            wt.join(".gate.spira.spira-sp-aaaaaa.lock.holder"),
            "999999999\n",
        )
        .unwrap();
        assert_eq!(
            beads(none, dir.path()).run_live("sp-aaaaaa"),
            Ok(false),
            "a lock whose recorded holder is gone is a leaked lock, not a live gate"
        );
        std::fs::write(
            wt.join(".gate.spira.spira-sp-aaaaaa.lock.holder"),
            format!("{}\n", std::process::id()),
        )
        .unwrap();
        assert_eq!(beads(none, dir.path()).run_live("sp-aaaaaa"), Ok(true));
        let file = dir.join("not-a-dir");
        std::fs::write(&file, "").unwrap();
        assert!(beads(none, &file).run_live("sp-aaaaaa").is_err());
    }

    #[test_id(t2n6iil)]
    #[test]
    fn batches_of_answers_name_a_live_round_only_when_they_list_one() {
        assert_eq!(
            rounds_named(r#"[{"batch_id":"b1","state":"OPEN","version":"3"}]"#),
            Ok(true)
        );
        assert_eq!(rounds_named("[]"), Ok(false));
        assert!(rounds_named("not json").is_err());
    }

    #[test_id(t8j1f2m)]
    #[test]
    fn what_the_harness_made_and_what_names_no_bead_raise_nothing() {
        let dir = testkit::TempDir::new("wt-leftover-own");
        let host = Listings {
            containers: Ok(vec![
                obj(Kind::Container, "spira-testenv", "x/sp-aaaaaa"),
                obj(Kind::Container, "plain", "srv/data"),
            ]),
            volumes: vec![
                obj(Kind::Volume, "spira-testenv-state", "sp-aaaaaa"),
                obj(
                    Kind::Volume,
                    "spira-unit-cargo-target-spira-sp-aaaaaa",
                    "spira-unit-cargo-target-spira-sp-aaaaaa",
                ),
                obj(Kind::Volume, "spira-warm-0-1-2-cargo-reg", "sp-aaaaaa"),
            ],
            units: vec![obj(
                Kind::Unit,
                "spira-run-gate.worker-1-sp-aaaaaa.service",
                "sp-aaaaaa",
            )],
        };
        let line = pass(&dir, &host, false, 20);
        assert_eq!(recorder::raised_text(), "", "{line}");
    }

    #[test_id(tpr5k0d)]
    #[test]
    fn an_object_naming_a_bead_with_no_session_fact_raises_nothing() {
        let dir = testkit::TempDir::new("wt-leftover-nosession");
        let host = Listings {
            containers: Ok(vec![obj(Kind::Container, "c", "sp-bbbbbb")]),
            volumes: vec![],
            units: vec![],
        };
        pass(&dir, &host, false, 20);
        assert_eq!(recorder::raised_text(), "");
    }

    #[test_id(tn3x7qa)]
    #[test]
    fn a_listing_that_fails_is_unobservable_and_raises_and_clears_nothing() {
        let dir = testkit::TempDir::new("wt-leftover-blind");
        std::fs::write(
            dir.join("incident-alarms.tsv"),
            "incident:session-leftover-unit-viz.service\t1\t1\ta\n",
        )
        .unwrap();
        let host = Listings {
            containers: Err("podman did not answer".into()),
            ..leftover_world()
        };
        let line = pass(&dir, &host, false, 20);
        assert!(
            line.contains("unobservable") && line.contains("podman did not answer"),
            "{line}"
        );
        assert_eq!(recorder::calls(), []);
    }

    #[test_id(tb7r1ky)]
    #[test]
    fn a_holder_that_cannot_be_read_is_unobservable_and_raises_and_clears_nothing() {
        let dir = testkit::TempDir::new("wt-leftover-nolc");
        std::fs::write(
            dir.join("incident-alarms.tsv"),
            "incident:session-leftover-unit-viz.service\t1\t1\ta\n",
        )
        .unwrap();
        recorder::start();
        let line = check(
            0,
            dir.path(),
            "db",
            "spira",
            &Cfg { cap: 20 },
            &leftover_world(),
            &World {
                blind: true,
                ..Default::default()
            },
        );
        assert!(
            line.contains("unobservable") && line.contains("did not answer"),
            "{line}"
        );
        assert_eq!(recorder::calls(), []);
    }

    #[test_id(t2c8wnd)]
    #[test]
    fn the_latest_of_a_beads_session_facts_names_its_session() {
        let rows = r#"[{"issue_id":"sp-a","event_type":"session","new_value":"old-uuid builder p w"},{"issue_id":"sp-a","event_type":"session","new_value":"new-uuid builder p w"},{"issue_id":"sp-b","event_type":"session","new_value":"b-uuid ops p w"}]"#;
        let got = latest_sessions(rows).unwrap();
        assert_eq!(
            (got["sp-a"].as_str(), got["sp-b"].as_str()),
            ("new-uuid", "b-uuid")
        );
        assert!(latest_sessions("not json").is_err());
    }

    #[test_id(tx5hq3e)]
    #[test]
    fn an_object_naming_two_beads_is_attributed_to_the_one_named_first() {
        let dir = testkit::TempDir::new("wt-leftover-two");
        struct Two;
        impl Beads for Two {
            fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String> {
                Ok(ids
                    .iter()
                    .map(|i| (i.clone(), format!("uuid-{i}")))
                    .collect())
            }
            fn held(&self, _: &str) -> Result<bool, String> {
                Ok(false)
            }
            fn run_live(&self, _: &str) -> Result<bool, String> {
                Ok(false)
            }
        }
        let host = Listings {
            containers: Ok(vec![obj(
                Kind::Container,
                "c",
                "r/worktree/sp-zzzzzz/out sp-aaaaaa",
            )]),
            volumes: vec![],
            units: vec![],
        };
        recorder::start();
        check(0, dir.path(), "db", "spira", &Cfg { cap: 20 }, &host, &Two);
        let text = recorder::raised_text();
        assert!(
            text.contains("sp-zzzzzz")
                && text.contains("uuid-sp-zzzzzz")
                && !text.contains("uuid-sp-aaaaaa"),
            "{text}"
        );
    }

    #[test_id(tgw0b6e)]
    #[test]
    fn more_objects_than_the_cap_raise_the_cap_and_name_the_rest() {
        let dir = testkit::TempDir::new("wt-leftover-cap");
        let many = (0..5)
            .map(|i| {
                obj(
                    Kind::Volume,
                    &format!("v{i}"),
                    &format!("{RUN}/worktree/sp-aaaaaa"),
                )
            })
            .collect();
        let host = Listings {
            containers: Ok(vec![]),
            volumes: many,
            units: vec![],
        };
        let line = pass(&dir, &host, false, 2);
        assert_eq!(
            recorder::raised_text().matches("SESSION LEFTOVER").count(),
            2
        );
        assert!(
            line.contains("3 held back")
                && line.contains("volume-v2")
                && line.contains("volume-v4")
                && !line.contains("volume-v1,"),
            "{line}"
        );
    }

    #[test_id(tq9v2ls)]
    #[test]
    fn podman_and_systemctl_answers_become_objects_carrying_their_mounts_labels_and_exec_lines() {
        let c = containers_of(r#"[{"Name":"viz","Mounts":[{"Source":"r/worktree/sp-aaaaaa/o","Destination":"/o"}],"Config":{"WorkingDir":"w","Labels":{"k":"v"},"CreateCommand":["podman","run"]}}]"#).unwrap();
        assert_eq!(
            (
                c[0].name.as_str(),
                c[0].text.contains("r/worktree/sp-aaaaaa/o")
            ),
            ("viz", true)
        );
        let v = volumes_of(r#"[{"Name":"data-sp-aaaaaa","Labels":{}}]"#).unwrap();
        assert_eq!(beads_named(&v[0].text).len(), 1);
        let u = units_of("Id=a.service\nActiveState=active\nExecStart=bin/x sp-aaaaaa\n\nId=b.service\nFragmentPath=h/b.service\n");
        assert_eq!(
            (u[0].state, u[1].state),
            (Some(runtime::units::UnitState::Active), None)
        );
        assert_eq!(
            u.iter().map(|o| o.name.as_str()).collect::<Vec<_>>(),
            ["a.service", "b.service"]
        );
        assert!(containers_of("not json").is_err());
        let file = unit_file_text("# the fix of sp-aaaaaa\n[Service]\nWorkingDirectory=r/worktree/sp-bbbbbb\nExecStart=bin/x\nDescription=sp-cccccc\n");
        assert_eq!(beads_named(&file), ["sp-bbbbbb"]);
    }

    #[test_id(tm4h8zc)]
    #[test]
    fn bead_ids_are_read_from_paths_names_and_exec_lines_only_at_a_word_start() {
        let found = beads_named("r/worktree/sp-9e9q43/x ExecStart=run --bead=sp-aaaaaa. xsp-bbbbbb sp-cc1.2 spira-run-gate.worker-1-sp-dddddd.service");
        assert_eq!(found, ["sp-9e9q43", "sp-aaaaaa", "sp-cc1.2", "sp-dddddd"]);
    }

    fn sessions_of_both() -> impl Beads {
        struct Both;
        impl Beads for Both {
            fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String> {
                Ok(ids
                    .iter()
                    .map(|i| (i.clone(), format!("uuid-{i}")))
                    .collect())
            }
            fn held(&self, _: &str) -> Result<bool, String> {
                Ok(false)
            }
            fn run_live(&self, _: &str) -> Result<bool, String> {
                Ok(false)
            }
        }
        Both
    }

    #[test_id(tddlayj)]
    #[test]
    fn an_active_dwarf_unit_is_no_leftover_whatever_it_names_and_an_inactive_one_still_is() {
        use runtime::units::UnitState;
        let name = "spira-dwarf-builder-directed-1796580397.service";
        let text = format!("WorkingDirectory={RUN}/worktree/sp-aaaaaa\nExecStart=dwarf builder --directed sp-aaaaaa --by concierge --reason \"the rows landed by sp-bbbbbb push no metrics\"");
        for (state, raised) in [
            (UnitState::Active, 0),
            (UnitState::Activating, 0),
            (UnitState::Deactivating, 0),
            (UnitState::Failed, 1),
            (UnitState::Inactive, 1),
        ] {
            let dir = testkit::TempDir::new("wt-leftover-dwarf");
            let host = Listings {
                containers: Ok(vec![]),
                volumes: vec![],
                units: vec![Object {
                    state: Some(state),
                    ..obj(Kind::Unit, name, &text)
                }],
            };
            recorder::start();
            check(
                0,
                dir.path(),
                "db",
                "spira",
                &Cfg { cap: 20 },
                &host,
                &sessions_of_both(),
            );
            assert_eq!(
                recorder::raised_text().matches("SESSION LEFTOVER").count(),
                raised,
                "{state:?}"
            );
        }
    }

    #[test_id(tdnncor)]
    #[test]
    fn a_container_naming_an_item_only_in_a_free_text_argument_is_no_leftover() {
        let dir = testkit::TempDir::new("wt-leftover-free-container");
        let host = Listings {
            containers: Ok(vec![obj(
                Kind::Container,
                "c",
                "podman\nrun\n--label=note=fixes sp-bbbbbb see worktree/sp-bbbbbb\nimg",
            )]),
            volumes: vec![],
            units: vec![],
        };
        recorder::start();
        check(
            0,
            dir.path(),
            "db",
            "spira",
            &Cfg { cap: 20 },
            &host,
            &sessions_of_both(),
        );
        assert_eq!(recorder::raised_text(), "");
    }

    #[test_id(tqj0hqe)]
    #[test]
    fn a_unit_with_a_worktree_and_a_free_text_item_is_attributed_to_the_worktree_item() {
        let dir = testkit::TempDir::new("wt-leftover-free-unit");
        let text = format!("WorkingDirectory={RUN}/worktree/sp-aaaaaa\nExecStart=bin/x --reason \"after sp-bbbbbb\"");
        let host = Listings {
            containers: Ok(vec![]),
            volumes: vec![],
            units: vec![obj(Kind::Unit, "viz.service", &text)],
        };
        recorder::start();
        check(
            0,
            dir.path(),
            "db",
            "spira",
            &Cfg { cap: 20 },
            &host,
            &sessions_of_both(),
        );
        let text = recorder::raised_text();
        assert_eq!(text.matches("SESSION LEFTOVER").count(), 1, "{text}");
        assert!(
            text.contains("uuid-sp-aaaaaa") && !text.contains("sp-bbbbbb"),
            "{text}"
        );
    }
}
