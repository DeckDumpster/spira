//! `leftovers.read`, for `session-leftover-check`: the containers of the selected backend and volumes and user units
//! that name a bead by its worktree or gate tree, and for each named bead its latest session and
//! whether anything live still owns it. A listing or holder read that fails is the answer's error.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use deciders::session_leftover_check::{Backend as SeenBackend, Bead, Kind, Object, Seen};
use spira_config::container_backend::Backend;

use crate::sentinel::Env;

pub const FACT: &str = "leftovers.read";

/// One host object and the text of its definition that can name a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    pub state: Option<runtime::units::UnitState>,
}

pub trait Host {
    fn containers(&self) -> Result<Vec<Found>, String>;
    fn volumes(&self) -> Result<Vec<Found>, String>;
    fn units(&self) -> Result<Vec<Found>, String>;
}

pub trait Beads {
    /// The uuid of each bead's latest `session` fact; a bead with none is absent.
    fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String>;
    /// Whether the bead has a live holder. `Err` when that cannot be told.
    fn held(&self, bead: &str) -> Result<bool, String>;
    /// Whether a live gate run or a live round of the bead owns what it started. `Err` when that cannot be told.
    fn run_live(&self, bead: &str) -> Result<bool, String>;
}

fn is_live_dwarf(o: &Found) -> bool {
    o.kind == Kind::Unit
        && o.state
            .is_some_and(|st| runtime::units::is_live_dwarf(&o.name, st))
}

fn made_by_harness(o: &Found) -> bool {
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

/// The objects that name a bead, and what each named bead's session and owners are.
pub fn seen(
    host: &dyn Host,
    beads: &dyn Beads,
    backend: &Backend,
    noted: Vec<String>,
) -> Result<Seen, String> {
    let on = match backend {
        Backend::Podman => "podman".to_string(),
        Backend::Docker { endpoint } => format!("docker at {endpoint}"),
    };
    let listed = [
        host.containers()
            .map_err(|e| format!("containers ({on}): {e}"))?,
        host.volumes().map_err(|e| format!("volumes ({on}): {e}"))?,
        host.units().map_err(|e| format!("units: {e}"))?,
    ]
    .concat();
    let objects: Vec<Object> = listed
        .iter()
        .filter(|o| !made_by_harness(o) && !is_live_dwarf(o))
        .map(|o| Object {
            kind: o.kind,
            name: o.name.clone(),
            beads: items_of_session(&o.text),
        })
        .filter(|o| !o.beads.is_empty())
        .collect();
    let ids: Vec<String> = objects
        .iter()
        .flat_map(|o| o.beads.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let sessions = if ids.is_empty() {
        BTreeMap::new()
    } else {
        beads.sessions(&ids)?
    };
    let mut named = Vec::new();
    for id in ids {
        let session = sessions.get(&id).cloned();
        let held = session.is_some()
            && beads
                .held(&id)
                .map_err(|e| format!("holder of {id}: {e}"))?;
        let run_live = session.is_some()
            && !held
            && beads
                .run_live(&id)
                .map_err(|e| format!("gate or round of {id}: {e}"))?;
        named.push(Bead {
            id,
            session,
            held,
            run_live,
        });
    }
    Ok(Seen {
        objects,
        beads: named,
        noted,
        backend: SeenBackend {
            name: backend.name().into(),
            endpoint: match backend {
                Backend::Podman => None,
                Backend::Docker { endpoint } => Some(endpoint.clone()),
            },
        },
        unsupported: unsupported(backend),
    })
}

/// The observations a backend cannot provide.
fn unsupported(backend: &Backend) -> Vec<String> {
    match backend {
        Backend::Podman => vec![],
        Backend::Docker { .. } => vec!["the container's create command".into()],
    }
}

/// The host as the container backend and the user manager answer it.
pub struct RealHost {
    pub backend: Backend,
    pub systemctl: String,
    pub unit_dir: PathBuf,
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

/// `container inspect` as objects: mounts, working directory, create command, labels.
pub fn containers_of(inspect: &str) -> Result<Vec<Found>, String> {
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
            Found {
                kind: Kind::Container,
                name,
                text: text.join("\n"),
                state: None,
            }
        })
        .collect())
}

/// `volume ls --format json` as objects: name and labels. Podman prints one array, Docker one object a line.
pub fn volumes_of(ls: &str) -> Result<Vec<Found>, String> {
    let unparsed = |e: serde_json::Error| format!("unparsed volume list: {e}");
    let rows: Vec<serde_json::Value> = if ls.trim_start().starts_with('[') {
        serde_json::from_str(ls).map_err(unparsed)?
    } else {
        ls.lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<_, _>>()
            .map_err(unparsed)?
    };
    Ok(rows
        .iter()
        .map(|r| {
            let name = r["Name"].as_str().unwrap_or_default().to_string();
            let mut text = vec![name.clone()];
            strings(&r["Labels"], &mut text);
            Found {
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
pub fn units_of(show: &str) -> Vec<Found> {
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
            Some(Found {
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
    run_command(label, bin, args, std::process::Command::new(bin).args(args))
}

const DOCKER_CLIENT_ENV: [&str; 6] = [
    "DOCKER_HOST",
    "DOCKER_CONTEXT",
    "DOCKER_CERT_PATH",
    "DOCKER_TLS_VERIFY",
    "DOCKER_TLS",
    "DOCKER_API_VERSION",
];

fn docker_command(endpoint: &str, args: &[&str]) -> std::process::Command {
    let mut cmd = std::process::Command::new("docker");
    cmd.arg("-H").arg(endpoint).args(args);
    DOCKER_CLIENT_ENV.iter().for_each(|k| {
        cmd.env_remove(k);
    });
    cmd
}

fn ran_docker(label: &str, endpoint: &str, args: &[&str]) -> Result<String, String> {
    run_command(label, "docker", args, &mut docker_command(endpoint, args))
}

fn run_command(
    label: &str,
    bin: &str,
    args: &[&str],
    cmd: &mut std::process::Command,
) -> Result<String, String> {
    let out = watchtower::deadline::output(label, cmd).map_err(|e| format!("{bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The unit files under `dir`, merged into the units the manager listed: a file's run lines join
/// its unit's text, and a file the manager does not list is an object of its own.
fn with_unit_files(dir: &Path, mut by_name: BTreeMap<String, Found>) -> Result<Vec<Found>, String> {
    let files = match std::fs::read_dir(dir) {
        Ok(files) => files.flatten().collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    for f in files.into_iter().filter(|f| f.path().is_file()) {
        let name = f.file_name().to_string_lossy().into_owned();
        let content = unit_file_text(&std::fs::read_to_string(f.path()).unwrap_or_default());
        by_name
            .entry(name.clone())
            .or_insert(Found {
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

impl RealHost {
    fn client(&self, label: &str, args: &[&str]) -> Result<String, String> {
        match &self.backend {
            Backend::Podman => ran(label, "podman", args),
            Backend::Docker { endpoint } => ran_docker(label, endpoint, args),
        }
    }
}

impl Host for RealHost {
    fn containers(&self) -> Result<Vec<Found>, String> {
        let ids = self.client(
            "container ps",
            &["ps", "-a", "--no-trunc", "--format", "{{.ID}}"],
        )?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let format: &[&str] = match self.backend {
            Backend::Podman => &["--format", "json"],
            Backend::Docker { .. } => &[],
        };
        let args: Vec<&str> = ["container", "inspect"]
            .into_iter()
            .chain(format.iter().copied())
            .chain(ids)
            .collect();
        containers_of(&self.client("container inspect", &args)?)
    }

    fn volumes(&self) -> Result<Vec<Found>, String> {
        volumes_of(&self.client("volume ls", &["volume", "ls", "--format", "json"])?)
    }

    fn units(&self) -> Result<Vec<Found>, String> {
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
        let mut by_name: BTreeMap<String, Found> = BTreeMap::new();
        if !names.is_empty() {
            let args: Vec<&str> = ["--user", "show", "--property=Id,ActiveState,FragmentPath,WorkingDirectory,ExecStart,ExecStartPre,Environment", "--"].into_iter().chain(names).collect();
            for o in units_of(&ran("systemctl show", &self.systemctl, &args)?) {
                by_name.insert(o.name.clone(), o);
            }
        }
        with_unit_files(&self.unit_dir, by_name)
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
    let locks: Vec<PathBuf> = files
        .flatten()
        .map(|f| f.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".gate.") && n.ends_with(".lock"))
        })
        .collect();
    Ok(watchtower::lock_holders::holders(&locks)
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
    pub run: PathBuf,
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

pub fn read(env: &Env) -> Result<String, String> {
    let run = PathBuf::from((env.cfg)("SPIRA_RUN")?);
    let host = RealHost {
        backend: Backend::parse(
            &(env.cfg)(spira_config::container_backend::BACKEND_KEY)?,
            &(env.cfg)(spira_config::container_backend::DOCKER_HOST_KEY)?,
        )?,
        systemctl: "systemctl".into(),
        unit_dir: install::unit_drift::default_unit_dir(),
    };
    let beads = RealBeads {
        lc: spira_store::lc_call::LcClient::configured()?,
        run: run.clone(),
    };
    let seen = seen(
        &host,
        &beads,
        &host.backend,
        watchtower::incident::noted(&run),
    )
    .map_err(|e| format!("{FACT}: unobservable: {e}"))?;
    super::said(FACT, &seen)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoUserManager(Vec<Found>);

    impl Host for NoUserManager {
        fn containers(&self) -> Result<Vec<Found>, String> {
            Ok(self.0.clone())
        }
        fn volumes(&self) -> Result<Vec<Found>, String> {
            Ok(vec![])
        }
        fn units(&self) -> Result<Vec<Found>, String> {
            Err("no user manager".into())
        }
    }

    struct Fixed;

    impl Beads for Fixed {
        fn sessions(&self, ids: &[String]) -> Result<BTreeMap<String, String>, String> {
            Ok(ids
                .iter()
                .filter(|i| i.as_str() != "sp-new1")
                .map(|i| (i.clone(), format!("uuid-{i}")))
                .collect())
        }
        fn held(&self, bead: &str) -> Result<bool, String> {
            Ok(bead == "sp-held1")
        }
        fn run_live(&self, bead: &str) -> Result<bool, String> {
            assert_ne!(bead, "sp-held1", "a held bead is not asked for its runs");
            Ok(false)
        }
    }

    fn container(name: &str, text: &str) -> Found {
        Found {
            kind: Kind::Container,
            name: name.into(),
            text: text.into(),
            state: None,
        }
    }

    struct Units(Vec<Found>);

    impl Host for Units {
        fn containers(&self) -> Result<Vec<Found>, String> {
            Ok(self.0.clone())
        }
        fn volumes(&self) -> Result<Vec<Found>, String> {
            Ok(vec![])
        }
        fn units(&self) -> Result<Vec<Found>, String> {
            Ok(vec![])
        }
    }

    #[test_id(t72jz6t)]
    #[test]
    fn an_object_is_attributed_to_the_beads_its_worktree_paths_name_and_a_bare_mention_attributes_nothing(
    ) {
        let sep = std::path::MAIN_SEPARATOR;
        let wt = |id: &str| format!("{sep}run{sep}worktree{sep}{id}{sep}src");
        let host = Units(vec![
            container("named", &format!("{}\n{}", wt("sp-old1"), wt("sp-held1"))),
            container("bare", "mentions sp-old1 in a label"),
            container(testenv::container::DEFAULT_NAME, &wt("sp-old1")),
            container("fresh", &wt("sp-new1")),
        ]);
        let seen = seen(&host, &Fixed, &Backend::Podman, vec!["incident:x".into()]).unwrap();
        assert_eq!(
            seen.objects
                .iter()
                .map(|o| (o.name.as_str(), o.beads.clone()))
                .collect::<Vec<_>>(),
            [
                ("named", vec!["sp-old1".to_string(), "sp-held1".to_string()]),
                ("fresh", vec!["sp-new1".to_string()]),
            ]
        );
        assert_eq!(
            seen.beads,
            [
                Bead {
                    id: "sp-held1".into(),
                    session: Some("uuid-sp-held1".into()),
                    held: true,
                    run_live: false,
                },
                Bead {
                    id: "sp-new1".into(),
                    session: None,
                    held: false,
                    run_live: false,
                },
                Bead {
                    id: "sp-old1".into(),
                    session: Some("uuid-sp-old1".into()),
                    held: false,
                    run_live: false,
                },
            ]
        );
        assert_eq!(seen.noted, ["incident:x"]);
    }

    #[test_id(t89y3l2)]
    #[test]
    fn a_listing_that_fails_makes_the_whole_reading_an_error() {
        let err = seen(&NoUserManager(vec![]), &Fixed, &Backend::Podman, vec![]).unwrap_err();
        assert!(err.starts_with("units: "), "{err}");
    }

    const DOCKER_ENDPOINT: &str = "unix:///run/user/4242/docker.sock";

    fn docker() -> Backend {
        Backend::Docker {
            endpoint: DOCKER_ENDPOINT.into(),
        }
    }

    struct Listed(Vec<Found>, Vec<Found>);

    impl Host for Listed {
        fn containers(&self) -> Result<Vec<Found>, String> {
            Ok(self.0.clone())
        }
        fn volumes(&self) -> Result<Vec<Found>, String> {
            Ok(self.1.clone())
        }
        fn units(&self) -> Result<Vec<Found>, String> {
            Ok(vec![Found {
                kind: Kind::Unit,
                name: "u.service".into(),
                text: "WorkingDirectory=/r/worktree/sp-old1".into(),
                state: None,
            }])
        }
    }

    #[test_id(t3x0luy)]
    #[test]
    fn docker_output_yields_the_container_and_volume_of_an_ended_session_and_names_the_create_command_unsupported(
    ) {
        let inspect = r#"[{"Id":"abc","Name":"/old","Mounts":[{"Source":"/r/worktree/sp-old1/src"}],"Config":{"WorkingDir":"/w","Labels":{},"Cmd":["sh"],"Entrypoint":null}}]"#;
        let ls = "{\"Name\":\"vol\",\"Labels\":\"a=b,path=/r/worktree/sp-old1\"}\n{\"Name\":\"other\",\"Labels\":\"\"}\n";
        let host = Listed(containers_of(inspect).unwrap(), volumes_of(ls).unwrap());
        let seen = seen(&host, &Fixed, &docker(), vec![]).unwrap();
        assert_eq!(
            seen.objects
                .iter()
                .map(|o| (o.kind, o.name.as_str()))
                .collect::<Vec<_>>(),
            [
                (Kind::Container, "old"),
                (Kind::Volume, "vol"),
                (Kind::Unit, "u.service")
            ]
        );
        assert_eq!(seen.backend.name, "docker");
        assert_eq!(seen.backend.endpoint.as_deref(), Some(DOCKER_ENDPOINT));
        assert_eq!(seen.unsupported, ["the container's create command"]);
        let podman = super::seen(&host, &Fixed, &Backend::Podman, vec![]).unwrap();
        assert!(podman.unsupported.is_empty());
        assert_eq!(podman.backend.endpoint, None);
    }

    #[test_id(tyj5gmn)]
    #[test]
    fn the_docker_client_is_bound_to_the_configured_endpoint_whatever_the_environment_holds() {
        let cmd = docker_command(DOCKER_ENDPOINT, &["volume", "ls"]);
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["-H", DOCKER_ENDPOINT, "volume", "ls"]);
        let mut removed: Vec<_> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        let mut expected = DOCKER_CLIENT_ENV.to_vec();
        expected.sort();
        removed.sort();
        assert_eq!(removed, expected);
    }

    #[test_id(tod4yyk)]
    #[test]
    fn the_harness_own_docker_container_stays_excluded_and_a_container_with_no_worktree_field_is_not_attributed(
    ) {
        let inspect = format!(
            r#"[{{"Id":"abc","Name":"/hidden","Config":{{"Labels":{{}}}}}},{{"Id":"def","Name":"/{}x","Mounts":[{{"Source":"/r/worktree/sp-old1"}}]}}]"#,
            testenv::container::DEFAULT_NAME
        );
        let host = Listed(containers_of(&inspect).unwrap(), vec![]);
        let seen = seen(&host, &Fixed, &docker(), vec![]).unwrap();
        assert!(
            seen.objects.iter().all(|o| o.kind == Kind::Unit),
            "{:?}",
            seen.objects
        );
        assert!(!seen.unsupported.is_empty());
    }

    struct DaemonDown;

    impl Host for DaemonDown {
        fn containers(&self) -> Result<Vec<Found>, String> {
            Err("docker ps: cannot connect".into())
        }
        fn volumes(&self) -> Result<Vec<Found>, String> {
            Ok(vec![])
        }
        fn units(&self) -> Result<Vec<Found>, String> {
            Ok(vec![])
        }
    }

    #[test_id(tqpigl3)]
    #[test]
    fn a_daemon_that_does_not_answer_is_an_error_naming_the_backend_and_endpoint() {
        let err = seen(&DaemonDown, &Fixed, &docker(), vec![]).unwrap_err();
        assert!(
            err.contains("docker") && err.contains(DOCKER_ENDPOINT),
            "{err}"
        );
    }

    #[test_id(tyk67vm)]
    #[test]
    fn unit_files_join_the_listed_units_and_an_unlisted_file_is_a_unit_of_its_own() {
        let dir = testkit::TempDir::new("source-leftovers");
        std::fs::write(
            dir.path().join("a.service"),
            "# sp-zz9 cited\nWorkingDirectory=wd\nExecStart=run",
        )
        .unwrap();
        std::fs::write(dir.path().join("b.service"), "ExecStart=other").unwrap();
        let listed = units_of("Id=a.service\nActiveState=inactive");
        let by_name = listed.into_iter().map(|o| (o.name.clone(), o)).collect();
        let units = with_unit_files(dir.path(), by_name).unwrap();
        assert_eq!(
            units
                .iter()
                .map(|u| (u.name.as_str(), u.text.as_str()))
                .collect::<Vec<_>>(),
            [
                (
                    "a.service",
                    "Id=a.service\nActiveState=inactive\nWorkingDirectory=wd\nExecStart=run"
                ),
                ("b.service", "\nExecStart=other"),
            ]
        );
        assert!(with_unit_files(&dir.path().join("absent"), BTreeMap::new())
            .unwrap()
            .is_empty());
    }
}
