//! The reconciler's reads, in this process: the live dwarves from systemd over D-Bus, the store
//! over the lc socket, the forge over HTTP, the runes and the repo map from `spira_config`. A
//! read with no in-process form is not here.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reconciler::{Host, Mail, Ref};
use spira_config::git_refs::{branch_tips, read_ref_in};
use spira_config::repos::Registry;
use spira_config::runes;
use task_kernel::world::{lc_call, World};
use unit_run::dbus::{bus_path, Conn, Val};

use crate::forge::{slug, Forge};

const SYSTEMD: &str = "org.freedesktop.systemd1";
const MANAGER_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER: &str = "org.freedesktop.systemd1.Manager";
/// A landing ref changes when its repository map row does, or when someone deletes the branch; either way a stale answer is wrong for at most this long.
const LANDREF_TTL: Duration = Duration::from_secs(600);

/// Landing refs by repo name, kept across passes: resolving one runs git.
#[derive(Default)]
pub struct Landrefs(Mutex<BTreeMap<String, (Instant, String)>>);

struct Units {
    active: BTreeMap<String, String>,
}

fn read_units(bus: Option<&str>) -> Result<Units, String> {
    let mut conn = Conn::connect(&bus.map_or_else(bus_path, |b| Ok(b.to_string()))?)?;
    let mut active = BTreeMap::new();
    let listed = conn.call(SYSTEMD, MANAGER_PATH, MANAGER, "ListUnits", None)?;
    let Some(Val::Arr(units)) = listed.first() else {
        return Err("ListUnits: unexpected reply".into());
    };
    for u in units {
        if let Val::Struct(f) = u {
            if let (Some(name), Some(state)) = (
                f.first().and_then(Val::as_str),
                f.get(3).and_then(Val::as_str),
            ) {
                active.insert(name.to_string(), state.to_string());
            }
        }
    }
    Ok(Units { active })
}

/// One lifecycle request for the reconciler: a read the view holds is answered from it (a stale
/// view refuses, it never reaches the store); anything else goes to the store's socket.
pub fn lc_read(socket: &Path, argv: &[&str]) -> Result<String, String> {
    match store_view::held_read(argv) {
        Some(held) => held.map_err(|e| e.to_string()),
        None => lc_call(socket, argv).map_err(|e| e.to_string()),
    }
}

pub struct RuntimeHost {
    pub world: World,
    pub forge: Forge,
    pub mail: Option<Arc<mail::env::Env>>,
    pub home: PathBuf,
    pub runes: String,
    pub stranded_min_age: u64,
    pub now: u64,
    pub landrefs: Arc<Landrefs>,
}

impl RuntimeHost {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        world: World,
        forge: Forge,
        mail: Option<Arc<mail::env::Env>>,
        home: PathBuf,
        runes: String,
        stranded_min_age: u64,
        now: u64,
        landrefs: Arc<Landrefs>,
    ) -> RuntimeHost {
        RuntimeHost {
            world,
            forge,
            mail,
            home,
            runes,
            stranded_min_age,
            now,
            landrefs,
        }
    }

    /// The repository registry from the map and home repo this service pinned at start, not from a
    /// second resolution of the config: `Registry::new` reads exactly the values it is handed.
    fn registry(&self) -> Registry {
        let text = fs::read_to_string(&self.world.repo_map).ok();
        let env = BTreeMap::from([("SPIRA_HOME_REPO".to_string(), self.world.home_repo.clone())]);
        Registry::new(text.as_deref(), &env, &self.home)
    }

    fn landref(&self, name: &str) -> String {
        let mut cache = self.landrefs.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((_, v)) = cache.get(name).filter(|(at, _)| at.elapsed() < LANDREF_TTL) {
            return v.clone();
        }
        let value = spira_config::repos::landref(&self.registry(), name)
            .map(|v| format!("{v}\n"))
            .unwrap_or_default();
        cache.insert(name.to_string(), (Instant::now(), value.clone()));
        value
    }
}

/// Live dwarf units now, from the user manager's own listing.
pub fn live_dwarves_now(bus: Option<&str>) -> Result<i64, String> {
    let units = read_units(bus)?;
    Ok(units
        .active
        .iter()
        .filter(|(name, state)| {
            runtime::units::is_live_dwarf(name, runtime::units::state_of_word(state))
        })
        .count() as i64)
}

static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Each distinct line once in the life of the process, since a pass a minute would repeat it
/// forever; true when this call wrote it.
fn log_once(line: String) -> bool {
    let new = SAID
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(line.clone());
    if new {
        eprintln!("{line}");
    }
    new
}

pub fn send_mail(env: Option<&mail::env::Env>, m: &Mail) -> Result<(), String> {
    let env = env.ok_or("no mail environment configured")?;
    let args = mail::cmds::SendArgs {
        mailbox: &m.mailbox,
        from: Some(reconciler_engine::mail::FROM),
        subject: &m.subject,
        kind: &m.kind,
        default: m.default.as_deref().unwrap_or(""),
        class: m.class.as_deref().unwrap_or(""),
        bead: m.bead.as_deref().unwrap_or(""),
        urgent: false,
        digest: false,
        dry_run: false,
        requested_by: "",
    };
    let bd = mail::bead::BdCli { conn_retries: 1 };
    mail::cmds::send(&bd, env, &args, m.body.clone()).map(|_| ())
}

impl Host for RuntimeHost {
    fn lc(&self, argv: &[&str]) -> Result<String, String> {
        lc_read(&self.world.lc_socket, argv)
    }

    fn certified_list(&self, repo: &Path) -> String {
        let Some(branches) = branch_tips(repo, "refs/heads/spira/") else {
            log_once(format!("spira-runtime: certified list of {}: its ref files do not say its branches; read as empty", repo.display()));
            return String::new();
        };
        let Ok(rows) = self.lc(&["list", "--state", "CERTIFIED"]) else {
            return String::new();
        };
        let Ok(rows) = serde_json::from_str::<Vec<serde_json::Value>>(&rows) else {
            return String::new();
        };
        branches
            .iter()
            .filter_map(|(b, _)| b.strip_prefix("spira/"))
            .filter_map(|id| rows.iter().find(|r| r["bead_id"] == id))
            .map(|r| {
                format!(
                    "{} {} {}\n",
                    r["bead_id"].as_str().unwrap_or(""),
                    r["tip"].as_str().unwrap_or(""),
                    r["since"].as_f64().unwrap_or(0.0) as u64
                )
            })
            .collect()
    }

    fn config(&self, argv: &[&str]) -> String {
        let roster = Some(self.runes.as_str());
        match argv {
            ["rune", "task"] => runes::spira_task_runes(&self.home, roster),
            ["rune", "reactive"] => runes::spira_reactive_runes(&self.home, roster),
            ["rune", "partitions"] => runes::rune_partitions(&self.home, roster)
                .into_iter()
                .map(|(labels, exclude)| format!("{labels}\t{exclude}\n"))
                .collect(),
            ["rune", "for-labels", labels] => runes::runes_for_labels(&self.home, labels)
                .into_iter()
                .map(|f| format!("{f}\n"))
                .collect(),
            ["repo", "landref", name] => self.landref(name),
            other => {
                log_once(format!(
                    "spira-runtime: no in-process config read for {other:?}; read as empty"
                ));
                String::new()
            }
        }
    }

    fn stranded_runners(&self, repo: &Path) -> Result<String, String> {
        let Some(slug) = slug(repo) else {
            return Ok(String::new());
        };
        let lines = self
            .forge
            .stranded_runners(&slug, self.now, self.stranded_min_age);
        self.forge.report_spend();
        Ok(lines?.into_iter().map(|l| format!("{l}\n")).collect())
    }

    fn forge_slug(&self, repo: &Path) -> Option<String> {
        slug(repo).map(|s| s.to_ascii_lowercase())
    }

    fn send_mail(&self, mail: &Mail) -> Result<(), String> {
        send_mail(self.mail.as_deref(), mail)
    }

    fn ref_sha(&self, repo: &Path, name: &str) -> Ref {
        read_ref_in(repo, name)
    }

    fn round_legs_live(&self, repo: &str, batch: &str) -> bool {
        runtime::units::SystemdUnits::connect(std::sync::Arc::new(runtime::ports::WallClock))
            .map_err(|e| e.0)
            .and_then(|u| runtime::units::live_round_units(&u, repo, batch, &|_| false))
            .map_or(true, |live| !live.is_empty())
    }
}
