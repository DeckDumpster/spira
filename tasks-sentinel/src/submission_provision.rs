//! # submission-provision — contract
//!
//! Pattern P4 (calendar tick) from [[scheduler-consolidation-2026-11-03]] §3, family A row
//! `submission-provision`. The `provision.rs` line numbers below cite the one-shot
//! provisioning driver this task replaced. Paths are relative to `spira-releases/current`.
//!
//! ## Tick
//!
//! `OnCalendar=daily` plus `OnBootSec=2min` (`spira-submission-provision-prod.timer`). Becomes
//! `Calendar("daily").next_after(now)` (S8) with one boot tick 2 min after scheduler start.
//! Single-flight. No event wakes it.
//!
//! ## Observe
//!
//! The probe `submission.provision.observe` returns a `Snapshot`:
//!
//! | Field | Source today |
//! |---|---|
//! | `plan` (configured `submission_*` values, users file, dir, unit) | `Plan::from_spira` (`provision.rs:64-84`) — pinned settings, not a fork |
//! | `tailnet_ip` | `tailscale ip -4` (`provision.rs:252`, parsed `provision.rs:87`) |
//! | `dns_name` | `tailscale status --json` (`provision.rs:253`, `provision.rs:92`) |
//! | `cert_days` | parse of the cert file (`provision.rs:233-237`) |
//! | `password` state | `password_state` (`provision.rs:203`) over the users file |
//! | `iface` | `ip -o -4 addr show` (`provision.rs:324`, `provision.rs:99`) |
//! | `firewall` | `/etc/ufw/ufw.conf` + `sudo -n ufw status` (`provision.rs:152-163`) |
//!
//! No store verb exists for any of this: it is host state, read by the `host` class. Exempt
//! from law-a-watcher-asks-the-component-that-decides because the deciding component is the
//! host itself (tailscale, ufw).
//!
//! ## Decide
//!
//! `provision(host, plan)` (`provision.rs:245-362`) interleaves reads and writes through the
//! `Host` trait. The port splits it: `decide(snapshot) -> Vec<Act>`, pure, with the same
//! branches —
//!
//! 1. no tailnet ip → note only (`provision.rs:254-256`);
//! 2. cert missing or `< RENEW_DAYS=30` days → `cert.renew` (`provision.rs:10`, `provision.rs:282`);
//! 3. cert obtained → `config.set` for each empty `submission_cert|key|password_file|from|addr`
//!    (`provision.rs:307-318`);
//! 4. password drifted/missing/mode → `password.write` (`provision.rs:323-336`);
//! 5. firewall `Closed` → `firewall.open` (`provision.rs:339-345`);
//! 6. any set or renewal → `unit_restart`, which reloads the scheduler's `submission` source.
//!
//! Step 3 depends on the outcome of step 2 (files present after `tailscale cert`), so decide
//! runs twice: once on the snapshot, once on `cert.renew`'s outcome. Carried state: none.
//! Fixtures: the existing `provision.rs` tests over a fake `Host`.
//!
//! ## Act
//!
//! | Effect | Class | Deadline | Idempotency key | Refuses |
//! |---|---|---|---|---|
//! | `submission-provision.cert_renew` | host | 120 s (unit `TimeoutStartSec`) | `cert/<dns_name>/<day>` | `needs_operator` → note, not error (`provision.rs:15-17`, `provision.rs:285`) |
//! | `submission-provision.config_set` | host | 10 s | `spira.<key>=<value>` | non-empty current value (only empties are set, `provision.rs:315`) |
//! | `submission-provision.password_write` | host | 5 s | digest of the derived line | no users file (`NoSource`, `provision.rs:326`) |
//! | `submission-provision.firewall_open` | host | 10 s | `<iface>/<port>` | ufw absent or already open (`provision.rs:345`) |
//! | `submission-provision.unit_restart` | host | 30 s | `restart/<day>` | nothing set or renewed; any source but `submission` |
//!
//! `config_set` today forks the release's `spira-config set spira.<key> <value> <layer>`
//! (`provision.rs:82`, `provision.rs:259`) — a Spira→Spira child; it becomes a library call into
//! `spira-config`. `unit_restart` once restarted the retired `spira-submission` unit; it is now
//! the `submission` source's reload (`tasks::g::submission::reload`): the source reads its config
//! anew, in this process. The certificate, key and password need no reload at all — the listener
//! reads them per connection.
//!
//! ## Topics
//!
//! A note is a condition, retained on `watch/submission-provision/all` while the tailnet is
//! down, the password source is unusable or the certificate waits on the operator.
//!
//! ## Silence
//!
//! A daily tick whose decide yields only "certificate has N days left" (`provision.rs:302`)
//! emits nothing.
//!
//! ## Replaces
//!
//! - Timer + service `spira-submission-provision-prod.{timer,service}`; no watchd row.
//! - Children: `tailscale` ×2–3, `ip`, `sudo -n ufw` ×1–2, `systemctl --user restart`,
//!   `spira-config set` ×≤5 (all `RealHost::run`, `provision.rs:27-37`). Catalogue says
//!   "(param)"; the code forks `spira-config` (Spira→Spira) and `systemctl` (S6) too.
//! - Pins: `SPIRA_SUBMISSION_PORT|ADDR|CERT|KEY|PASSWORD_FILE|FROM|USER|RCPT_DOMAIN|USERS_FILE`,
//!   `SPIRA_INSTANCE`, the toml spec layer (`provision.rs:66-82`).
//!
//! ## Reverse
//!
//! Release rollback restores the timer. `Observe` mode shadows every act (the effects are all
//! idempotent host writes), so a misbehaving port is safe to leave in Observe.
//!

use std::collections::BTreeMap;

use runtime::event::*;
use serde::{Deserialize, Serialize};

use task_kernel::shape::{self as kit, Act, Shape};
use task_kernel::watch_topics::{self, Standing, Watched};

/// The scheduler source this task asks to reload.
pub const SUBMISSION_SOURCE: &str = "submission";

pub const NAME: &str = "submission-provision";
pub const STREAM: &str = "task.submission-provision";
pub const TICK: EventKindTag = "submission-provision.tick";
pub const STATE: EventKindTag = "submission-provision.state";
/// The contract names the probe `submission.provision.observe` and every act
/// `submission-provision.*`; the probe takes the acts' prefix so the task has one.
pub const OBSERVE: &str = "submission-provision.observe";
pub const CERT_RENEW: &str = "submission-provision.cert_renew";
pub const CONFIG_SET: &str = "submission-provision.config_set";
pub const PASSWORD_WRITE: &str = "submission-provision.password_write";
pub const FIREWALL_OPEN: &str = "submission-provision.firewall_open";
pub const UNIT_RESTART: &str = "submission-provision.unit_restart";
pub const WATCH_PUBLISH: &str = task_kernel::answers::WATCH_PUBLISH;

/// The shortest time between two passes, and the wait before a pass that found no tailnet address or name looks again.
pub const MIN_GAP_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
/// `RENEW_DAYS` (`provision.rs:10`).
pub const RENEW_DAYS: u32 = 30;

pub const ACTS: &[(&str, u64)] = &[
    (CERT_RENEW, 120_000),
    (CONFIG_SET, 10_000),
    (PASSWORD_WRITE, 5_000),
    (FIREWALL_OPEN, 10_000),
    (UNIT_RESTART, 30_000),
    (WATCH_PUBLISH, 10_000),
];
pub const EMITS: &[EventKindTag] = &[];
pub const EFFECTS: &[&str] = &[
    OBSERVE,
    CERT_RENEW,
    CONFIG_SET,
    PASSWORD_WRITE,
    FIREWALL_OPEN,
    UNIT_RESTART,
    WATCH_PUBLISH,
];
pub const KEYS: &[&str] = &[
    "SPIRA_SUBMISSION_PORT",
    "SPIRA_SUBMISSION_ADDR",
    "SPIRA_SUBMISSION_CERT",
    "SPIRA_SUBMISSION_KEY",
    "SPIRA_SUBMISSION_PASSWORD_FILE",
    "SPIRA_SUBMISSION_FROM",
    "SPIRA_SUBMISSION_USER",
    "SPIRA_SUBMISSION_RCPT_DOMAIN",
    "SPIRA_SUBMISSION_USERS_FILE",
    "SPIRA_INSTANCE",
];
pub const UNREGISTERED: &[&str] = &[];

pub const SHAPE: Shape = Shape {
    name: NAME,
    stream: STREAM,
    tick: TICK,
    state: STATE,
    observe: OBSERVE,
    observe_deadline_ms: OBSERVE_DEADLINE_MS,
};

/// The configured `submission_*` values (`Plan::from_spira`); an empty one is one to set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub port: String,
    pub addr: String,
    pub cert: String,
    pub key: String,
    pub password_file: String,
    pub from: String,
    pub user: String,
    pub rcpt_domain: String,
    pub users_file: String,
    /// The scheduler source a restart reloads (`tasks::g::submission::NAME`); the
    /// `spira-submission` unit it once named is retired.
    pub unit: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Password {
    #[default]
    Ok,
    Drifted,
    Missing,
    Mode,
    NoSource,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Firewall {
    #[default]
    Open,
    Closed,
    Absent,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub plan: Plan,
    pub tailnet_ip: Option<String>,
    pub dns_name: Option<String>,
    /// Days the certificate has left; `None` when there is none.
    pub cert_days: Option<u32>,
    pub password: Password,
    pub iface: Option<String>,
    pub firewall: Firewall,
    /// The day this snapshot was taken, for the `cert/<dns_name>/<day>` and `restart/<day>` keys.
    pub day: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Idle,
    Observing,
    Renewing,
    Setting,
    Restarting,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Tick,
    NothingToDo,
    CertDue,
    Sets,
    Renewed,
    SetsDone,
    SetsDoneUnchanged,
    Restarted,
    /// A `config_set` asked for while the renewal's outcome is still out.
    ConfigSet,
}

pub static TABLE: &[(State, Trigger, State)] = &[
    (State::Idle, Trigger::Tick, State::Observing),
    (State::Observing, Trigger::NothingToDo, State::Idle),
    (State::Observing, Trigger::CertDue, State::Renewing),
    (State::Observing, Trigger::Sets, State::Setting),
    (State::Renewing, Trigger::Renewed, State::Setting),
    (State::Setting, Trigger::SetsDone, State::Restarting),
    (State::Setting, Trigger::SetsDoneUnchanged, State::Idle),
    (State::Restarting, Trigger::Restarted, State::Idle),
];

/// Carried: the machine and what is held on the broker.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: State,
    pub watch: Watched,
}

pub fn step(state: State, event: Trigger) -> Result<State, String> {
    TABLE
        .iter()
        .find(|(s, e, _)| *s == state && *e == event)
        .map(|(_, _, to)| *to)
        .ok_or_else(|| {
            format!(
                "{NAME}: {event:?} is not legal in state {}",
                serde_json::to_string(&state)
                    .unwrap_or_default()
                    .trim_matches('"')
            )
        })
}

/// The submission directory as the scheduler's `$HOME` places it; `~` is expanded by the
/// `config_set` and `password_write` runners, so `decide` stays pure.
const DIR: &str = "~/.config/spira/submission";

/// `config_set`'s input: one `spira.<key> <value>` for the spec's last layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSet {
    pub key: String,
    pub value: String,
}

/// `password_write`'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordWrite {
    pub users_file: String,
    pub user: String,
    pub password_file: String,
}

/// `firewall_open`'s input.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirewallOpen {
    pub iface: String,
    pub port: String,
}

const TAILSCALE_DOWN: &str =
    "tailscale is not up: no tailnet address, certificate or firewall rule to provision";

fn no_source_line(p: &Plan) -> String {
    format!(
        "password source unusable: {} has no entry for {}",
        p.users_file, p.user
    )
}

const TAILSCALE: &str = "tailscale";
const PASSWORD: &str = "password";
const OPERATOR: &str = "operator/";

/// What the topic holds once `snap` is observed. A tailnet that is down hides the rest, so it
/// ends none of them.
fn observed_standing(watch: &Watched, snap: &Snapshot) -> Vec<Standing> {
    let others = |drop: &[&str]| {
        watch
            .held
            .iter()
            .filter(|h| !drop.iter().any(|d| h.id.starts_with(d)))
            .cloned()
            .collect::<Vec<_>>()
    };
    if snap.tailnet_ip.is_none() {
        let mut held = others(&[TAILSCALE]);
        held.push(watch.kept(TAILSCALE, "all", || TAILSCALE_DOWN.into()));
        return held;
    }
    let renewing = snap.dns_name.is_some()
        && spira_submission::provision::renew_due(
            snap.cert_days.is_some(),
            snap.cert_days.map(i64::from),
        );
    let mut held = others(if renewing {
        &[TAILSCALE, PASSWORD]
    } else {
        &[TAILSCALE, PASSWORD, OPERATOR]
    });
    if snap.password == Password::NoSource
        && !snap.plan.users_file.is_empty()
        && !want_addr(snap).is_empty()
    {
        held.push(watch.kept(PASSWORD, "all", || no_source_line(&snap.plan)));
    }
    held
}

/// What the topic holds once a renewal has answered: the operator's note, or none.
fn renewed_standing(watch: &Watched, note: Option<&str>) -> Vec<Standing> {
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| !h.id.starts_with(OPERATOR))
        .cloned()
        .collect();
    held.extend(note.map(|n| {
        watch.kept(
            &task_kernel::watch_topics::digest_id(OPERATOR, n),
            "all",
            || n.to_string(),
        )
    }));
    held
}

/// The address submission listens on: the configured one, else the tailnet's.
fn want_addr(snap: &Snapshot) -> String {
    if snap.plan.addr.is_empty() {
        snap.tailnet_ip.clone().unwrap_or_default()
    } else {
        snap.plan.addr.clone()
    }
}

/// Branch 3: a `config_set` for each empty value, by `spira_submission::provision::defaults`.
fn sets(snap: &Snapshot) -> Vec<Act> {
    let p = &snap.plan;
    let defaults = spira_submission::provision::defaults(
        std::path::Path::new(DIR),
        &p.cert,
        &p.key,
        &p.user,
        &p.rcpt_domain,
        &want_addr(snap),
    );
    [&p.cert, &p.key, &p.password_file, &p.from, &p.addr]
        .into_iter()
        .zip(defaults)
        .filter(|(cur, _)| cur.is_empty())
        .map(|(_, (k, v))| {
            Act::new(CONFIG_SET, format!("spira.{k}={v}")).with_input(
                serde_json::to_string(&ConfigSet {
                    key: format!("spira.{k}"),
                    value: v,
                })
                .unwrap_or_default(),
            )
        })
        .collect()
}

/// Branches 4 and 5: the password file and the firewall rule.
fn password_and_firewall(snap: &Snapshot, acts: &mut Vec<Act>) {
    let p = &snap.plan;
    let addr = want_addr(snap);
    let password_file = if p.password_file.is_empty() {
        format!("{DIR}/password")
    } else {
        p.password_file.clone()
    };
    if !p.users_file.is_empty() && !addr.is_empty() {
        match snap.password {
            Password::Ok | Password::NoSource => {}
            Password::Drifted | Password::Missing | Password::Mode => {
                let w = PasswordWrite {
                    users_file: p.users_file.clone(),
                    user: p.user.clone(),
                    password_file: password_file.clone(),
                };
                acts.push(
                    Act::new(PASSWORD_WRITE, format!("password/{password_file}"))
                        .with_input(serde_json::to_string(&w).unwrap_or_default()),
                );
            }
        }
    }
    if let (Firewall::Closed, Some(iface), false) = (snap.firewall, &snap.iface, addr.is_empty()) {
        let f = FirewallOpen {
            iface: iface.clone(),
            port: p.port.clone(),
        };
        acts.push(
            Act::new(FIREWALL_OPEN, format!("{iface}/{}", p.port))
                .with_input(serde_json::to_string(&f).unwrap_or_default()),
        );
    }
}

/// The submission listener is the scheduler's `submission` source, so the restart is that
/// source's reload, never a unit; the effect keeps its contract name.
fn restart(snap: &Snapshot) -> Act {
    Act::new(UNIT_RESTART, format!("restart/{}", snap.day))
        .with_input(SUBMISSION_SOURCE.to_string())
}

/// Branches 1, 2, 4, 5 and 6 of `provision` over the snapshot. A due certificate is renewed
/// first and the rest waits on its outcome (`after_renewal`); otherwise the empty values are
/// set, the password and firewall mended, and a set restarts the unit once every set is done.
pub fn decide(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let mut next = Carry {
        state: State::Idle,
        watch: carry.watch.clone(),
    };
    if snap.tailnet_ip.is_none() {
        return (next, vec![]);
    }
    let mut acts = vec![];
    if let Some(name) = &snap.dns_name {
        if spira_submission::provision::renew_due(
            snap.cert_days.is_some(),
            snap.cert_days.map(i64::from),
        ) {
            next.state = State::Renewing;
            acts.push(
                Act::new(CERT_RENEW, format!("cert/{name}/{}", snap.day))
                    .with_input(serde_json::to_string(snap).unwrap_or_default()),
            );
            return (next, acts);
        }
    }
    finish(next, snap, false, acts)
}

/// Sets (only once a certificate exists), the password and firewall, and the restart: now when
/// nothing is set and `renewed`, after the sets otherwise.
fn finish(
    mut next: Carry,
    snap: &Snapshot,
    renewed: bool,
    mut acts: Vec<Act>,
) -> (Carry, Vec<Act>) {
    let sets = if snap.cert_days.is_some() {
        sets(snap)
    } else {
        vec![]
    };
    password_and_firewall(snap, &mut acts);
    next.state = if !sets.is_empty() {
        State::Setting
    } else if renewed {
        acts.push(restart(snap));
        State::Restarting
    } else {
        State::Idle
    };
    acts.extend(sets);
    (next, acts)
}

/// Branch 3, on `cert_renew`'s outcome: a `config_set` for each empty cert, key, password
/// file, from and addr, now that the files exist.
pub fn after_renewal(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    after_renewal_with(carry, snap, true)
}

/// [`after_renewal`] when the renewal may have left the certificate unchanged: then, with
/// nothing to set, there is nothing to restart either.
pub fn after_renewal_with(carry: &Carry, snap: &Snapshot, renewed: bool) -> (Carry, Vec<Act>) {
    let renewed_snap = Snapshot {
        cert_days: snap.cert_days.or(Some(0)),
        ..snap.clone()
    };
    finish(
        Carry {
            state: State::Setting,
            watch: carry.watch.clone(),
        },
        &renewed_snap,
        renewed,
        vec![],
    )
}

/// What `cert_renew` answered: renewed, unchanged, or the operator note it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renewal {
    #[serde(default)]
    pub renewed: bool,
    #[serde(default)]
    pub note: Option<String>,
}

fn renewal_of(body: &str) -> Renewal {
    if body.trim() == "renewed" {
        return Renewal {
            renewed: true,
            note: None,
        };
    }
    serde_json::from_str(body).unwrap_or(Renewal {
        renewed: false,
        note: Some(body.to_string()),
    })
}

/// Whether every `config_set` asked since the carry was last recorded has an outcome.
fn sets_done(view: &Projection, ev: &Event) -> bool {
    let events = view.events(&ev.stream);
    let from = events
        .iter()
        .rposition(|e| e.kind.tag == STATE)
        .map_or(0, |i| i + 1);
    let asked: Vec<&EventId> = events[from..]
        .iter()
        .filter(|e| {
            e.kind.tag == EFFECT_REQUESTED
                && serde_json::from_str::<serde_json::Value>(&e.kind.body)
                    .ok()
                    .is_some_and(|v| v["spec"]["name"] == CONFIG_SET)
        })
        .map(|e| &e.id)
        .collect();
    let answered: Vec<&EventId> = events[from..]
        .iter()
        .filter(|e| {
            [EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT].contains(&e.kind.tag.as_str())
        })
        .filter_map(|e| e.cause.as_ref())
        .chain(ev.cause.as_ref())
        .collect();
    asked.iter().all(|a| answered.contains(a))
}

// ---------------------------------------------------------------------------------------------
// Runners, run by the surfaces program. Host reads (`tailscale`, `ip`, `ufw`) go through the
// process port of [`Ports`]; the config write is `spira_config` in that process.

/// What the runners read and run on the host through.
pub struct Ports<'a> {
    pub proc: &'a dyn runtime::ports::Proc,
    /// The pinned config.
    pub cfg: &'a dyn Fn(&str) -> Result<String, String>,
    /// `$HOME`, the root of the submission directory; none refuses what needs it.
    pub home: Option<std::path::PathBuf>,
    /// Epoch seconds.
    pub now: i64,
    /// The system configuration directory `ufw.conf` is read under.
    pub etc: &'a std::path::Path,
}

struct ProcHost<'a>(&'a Ports<'a>);

impl spira_submission::provision::Host for ProcHost<'_> {
    // batch-job: tailscale cert blocks on certificate issuance (spira-submission's provision carried the same mark)
    fn run(&self, argv: &[&str]) -> Result<String, String> {
        let (prog, args) = argv.split_first().ok_or("empty command")?;
        let spec = runtime::ports::ProcSpec {
            prog: prog.to_string(),
            args: args.iter().map(|a| a.to_string()).collect(),
            stdin: vec![],
            deadline: std::time::Duration::from_secs(110),
        };
        let out = self.0.proc.run(&spec)?;
        match out.code {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
            code => Err(format!(
                "{} exited {}: {}",
                argv.join(" "),
                code.map_or("signal".into(), |c| c.to_string()),
                String::from_utf8_lossy(&out.stderr).trim()
            )),
        }
    }

    fn now(&self) -> i64 {
        self.0.now
    }
}

impl Ports<'_> {
    fn home(&self) -> Result<std::path::PathBuf, String> {
        self.home
            .clone()
            .filter(|h| !h.as_os_str().is_empty())
            .ok_or_else(|| "HOME is unset: the submission directory has no root".to_string())
    }

    fn expand(&self, p: &str) -> Result<String, String> {
        Ok(match p.strip_prefix("~/") {
            Some(rest) => self.home()?.join(rest).display().to_string(),
            None => p.to_string(),
        })
    }
}

/// The submission directory the certificate, key and password files live in; `None` without a `$HOME`.
pub fn submission_dir() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME").filter(|h| !h.is_empty())?;
    DIR.strip_prefix("~/")
        .map(|rest| std::path::Path::new(&home).join(rest))
}

fn the_day(now: i64) -> String {
    let (y, m, d) = task_kernel::civil::civil(now.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// The configured values, the tailnet, the certificate, the password file, the interface and
/// the firewall, read on the host.
pub fn observe(ports: &Ports) -> Result<String, String> {
    use spira_submission::provision as p;
    let get = |k: &str| (ports.cfg)(k).map(|v| v.trim().to_string());
    let plan = Plan {
        port: get("SPIRA_SUBMISSION_PORT")?,
        addr: get("SPIRA_SUBMISSION_ADDR")?,
        cert: get("SPIRA_SUBMISSION_CERT")?,
        key: get("SPIRA_SUBMISSION_KEY")?,
        password_file: get("SPIRA_SUBMISSION_PASSWORD_FILE")?,
        from: get("SPIRA_SUBMISSION_FROM")?,
        user: get("SPIRA_SUBMISSION_USER")?,
        rcpt_domain: get("SPIRA_SUBMISSION_RCPT_DOMAIN")?,
        users_file: get("SPIRA_SUBMISSION_USERS_FILE")?,
        unit: SUBMISSION_SOURCE.to_string(),
    };
    let host = ProcHost(ports);
    let now = p::Host::now(&host);
    let tailnet_ip = p::Host::run(&host, &["tailscale", "ip", "-4"])
        .ok()
        .and_then(|o| p::tailnet_ip(&o));
    let dns_name = p::Host::run(&host, &["tailscale", "status", "--json"])
        .ok()
        .and_then(|o| p::dns_name(&o));
    let dir = p::dir_under(&ports.home()?);
    let cert = if plan.cert.is_empty() {
        dir.join("cert.pem")
    } else {
        plan.cert.clone().into()
    };
    let key = if plan.key.is_empty() {
        dir.join("key.pem")
    } else {
        plan.key.clone().into()
    };
    let cert_days = if cert.is_file() && key.is_file() {
        p::cert_days(&cert, now).map(|d| d.clamp(0, i64::from(u32::MAX)) as u32)
    } else {
        None
    };
    let password_file = if plan.password_file.is_empty() {
        dir.join("password").display().to_string()
    } else {
        plan.password_file.clone()
    };
    let password = match p::password_state_of(&plan.users_file, &plan.user, &password_file) {
        p::Password::Ok => Password::Ok,
        p::Password::Missing => Password::Missing,
        p::Password::Mode => Password::Mode,
        p::Password::Drifted => Password::Drifted,
        p::Password::NoSource(_) => Password::NoSource,
    };
    let iface = tailnet_ip.as_ref().and_then(|ip| {
        p::Host::run(&host, &["ip", "-o", "-4", "addr", "show"])
            .ok()
            .and_then(|o| p::iface_for(ip, &o))
    });
    let firewall = match &iface {
        None => Firewall::Absent,
        Some(i) => {
            let lib_plan = p::Plan {
                addr: plan.addr.clone(),
                cert: String::new(),
                password_file: String::new(),
                user: plan.user.clone(),
                port: plan
                    .port
                    .parse()
                    .map_err(|e| format!("SPIRA_SUBMISSION_PORT does not parse: {e}"))?,
                users_file: String::new(),
                ufw_conf: ports.etc.join("ufw").join("ufw.conf"),
            };
            match p::firewall_state(&host, &lib_plan, i) {
                p::Firewall::Closed => Firewall::Closed,
                p::Firewall::Open => Firewall::Open,
                p::Firewall::Absent => Firewall::Absent,
                p::Firewall::Unknown(e) => return Err(format!("cannot read the firewall: {e}")),
            }
        }
    };
    serde_json::to_string(&Snapshot {
        plan,
        tailnet_ip,
        dns_name,
        cert_days,
        password,
        iface,
        firewall,
        day: the_day(now),
    })
    .map_err(|e| e.to_string())
}

/// `tailscale cert` into the submission directory. Operator-needed is an answer, not an error.
pub fn cert_renew(ports: &Ports, input: &str) -> Result<String, String> {
    use spira_submission::provision as p;
    let snap: Snapshot =
        serde_json::from_str(input).map_err(|e| format!("{CERT_RENEW}: bad input: {e}"))?;
    let name = snap
        .dns_name
        .clone()
        .ok_or_else(|| format!("{CERT_RENEW}: no tailnet name — refused"))?;
    let dir = p::dir_under(&ports.home()?);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let _ = std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let cert = if snap.plan.cert.is_empty() {
        dir.join("cert.pem").display().to_string()
    } else {
        snap.plan.cert.clone()
    };
    let key = if snap.plan.key.is_empty() {
        dir.join("key.pem").display().to_string()
    } else {
        snap.plan.key.clone()
    };
    let before = (std::fs::read(&cert).ok(), std::fs::read(&key).ok());
    let out = match p::Host::run(
        &ProcHost(ports),
        &[
            "tailscale",
            "cert",
            "--cert-file",
            &cert,
            "--key-file",
            &key,
            &name,
        ],
    ) {
        Err(e) if p::needs_operator(&e) => Renewal {
            renewed: false,
            note: Some(format!("{} (tailscale cert {name}: {e})", p::OPERATOR_NOTE)),
        },
        Err(e) => return Err(format!("tailscale cert {name}: {e}")),
        Ok(_) => {
            let _ =
                std::fs::set_permissions(&key, std::os::unix::fs::PermissionsExt::from_mode(0o600));
            Renewal {
                renewed: (std::fs::read(&cert).ok(), std::fs::read(&key).ok()) != before,
                note: None,
            }
        }
    };
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

/// `spira-config set spira.<key> <value> <layer>`, as `spira_config::set_paths_in_file` on the
/// spec's last layer. Only an empty value is set.
pub fn config_set(ports: &Ports, input: &str) -> Result<String, String> {
    let c: ConfigSet =
        serde_json::from_str(input).map_err(|e| format!("{CONFIG_SET}: bad input: {e}"))?;
    let env_key = format!(
        "SPIRA_{}",
        c.key.trim_start_matches("spira.").to_ascii_uppercase()
    );
    if (ports.cfg)(&env_key).is_ok_and(|v| !v.trim().is_empty()) {
        return Err(format!("{CONFIG_SET}: {} is already set — refused", c.key));
    }
    let spec = spira_config::process::spec()?;
    let layer = spec.rsplit(':').next().unwrap_or("").to_string();
    let value = ports.expand(&c.value)?;
    spira_config::set_paths_in_file(std::path::Path::new(&layer), &[(&c.key, &value)])?;
    Ok(format!("set {} = {value}", c.key))
}

/// The password file, mode 0600, derived from the users file.
pub fn password_write(ports: &Ports, input: &str) -> Result<String, String> {
    let w: PasswordWrite =
        serde_json::from_str(input).map_err(|e| format!("{PASSWORD_WRITE}: bad input: {e}"))?;
    let file = ports.expand(&w.password_file)?;
    spira_submission::provision::write_password(&w.users_file, &w.user, &file)?;
    Ok(format!("wrote {file} from {}", w.users_file))
}

/// `sudo -n ufw allow in on <iface> to any port <port> proto tcp`.
pub fn firewall_open(ports: &Ports, input: &str) -> Result<String, String> {
    let f: FirewallOpen =
        serde_json::from_str(input).map_err(|e| format!("{FIREWALL_OPEN}: bad input: {e}"))?;
    let port: u16 = f
        .port
        .parse()
        .map_err(|e| format!("{FIREWALL_OPEN}: port {}: {e}", f.port))?;
    let cmd = spira_submission::provision::allow_command(&f.iface, port);
    let argv: Vec<&str> = cmd.iter().map(String::as_str).collect();
    spira_submission::provision::Host::run(&ProcHost(ports), &argv)
        .map(|_| format!("opened {port}/tcp on {}", f.iface))
}

/// The listener is the scheduler's `submission` source: the restart asks that source to reload,
/// reading its config anew. No unit, and no restart of the scheduler.
pub fn unit_restart<E: Needs>(e: &E, input: &str) -> Result<String, String> {
    e.reload_source(input.trim())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmissionProvision {
    pub pinned: BTreeMap<String, String>,
}

impl SubmissionProvision {
    pub fn new(pinned: BTreeMap<String, String>) -> Self {
        SubmissionProvision { pinned }
    }

    pub fn from_settings<S: task_kernel::Settings>(settings: &S) -> Self {
        Self::new(kit::pin(settings, NAME, KEYS))
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, kit::Retrying::new(self, &SHAPE, MIN_GAP_MS))
            .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
    }

    /// The boot tick is the first pass.
    pub fn boot() -> (&'static str, &'static str, EventKind) {
        (
            "submission-provision/boot",
            STREAM,
            EventKind::new(TICK, "boot"),
        )
    }
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Field("state"),
    runtime::rows::Part::Field("watch"),
];

impl Handler for SubmissionProvision {
    fn interests(&self) -> &[EventKindTag] {
        &[TICK, EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        if ev.stream.0 != STREAM {
            return vec![];
        }
        let carry: Carry = kit::carry(&SHAPE, view);
        if ev.kind.tag == TICK {
            let input = watch_topics::asked_with(
                serde_json::to_value(&carry).unwrap_or_default(),
                NAME,
                &carry.watch.published,
            );
            return kit::on_tick(&SHAPE, input);
        }
        if let Some(again) = watch_topics::again(view, ev, &carry.watch.published) {
            return vec![Command::Effect(again)];
        }
        let Some(spec) = task_kernel::answers::answered_spec(view, ev) else {
            return vec![];
        };
        let ok = ev.kind.tag == EFFECT_SUCCEEDED;
        let mut standing = None;
        let mut renew_in_days = None;
        let mut look_again = false;
        let (mut next, mut acts) = match (carry.state, spec.name.as_str()) {
            (_, OBSERVE) if ok => match serde_json::from_str::<Snapshot>(&ev.kind.body) {
                Ok(snap) => {
                    standing = Some(observed_standing(&carry.watch, &snap));
                    renew_in_days = days_until_renewal(&snap);
                    look_again = snap.cert_days.is_none()
                        && (snap.tailnet_ip.is_none() || snap.dns_name.is_none());
                    decide(&carry, &snap)
                }
                Err(_) => return vec![],
            },
            (State::Renewing, CERT_RENEW) => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(&spec.input) else {
                    return vec![];
                };
                if !ok {
                    (
                        Carry {
                            state: State::Idle,
                            ..carry.clone()
                        },
                        vec![],
                    )
                } else {
                    let r = renewal_of(&ev.kind.body);
                    standing = Some(renewed_standing(&carry.watch, r.note.as_deref()));
                    if snap.cert_days.is_none() && !r.renewed {
                        (
                            Carry {
                                state: State::Idle,
                                ..carry.clone()
                            },
                            vec![],
                        )
                    } else {
                        after_renewal_with(&carry, &snap, r.renewed)
                    }
                }
            }
            // Whether the value was written is unknown: no restart on it, and the next observe decides again.
            (State::Setting, CONFIG_SET) if task_kernel::answers::lost_at_restart(ev) => (
                Carry {
                    state: State::Idle,
                    ..carry.clone()
                },
                vec![],
            ),
            (State::Setting, CONFIG_SET) if sets_done(view, ev) => {
                // The restart reloads the scheduler's own submission source.
                let snap = Snapshot {
                    day: the_day(ev.at as i64 / 1000),
                    ..Snapshot::default()
                };
                (
                    Carry {
                        state: State::Restarting,
                        ..carry.clone()
                    },
                    vec![restart(&snap)],
                )
            }
            (State::Restarting, UNIT_RESTART) => (
                Carry {
                    state: State::Idle,
                    ..carry.clone()
                },
                vec![],
            ),
            _ => return vec![],
        };
        if let Some(held) = standing {
            acts.extend(next.watch.pass(NAME, held, ev.at).map(Act::from));
        }
        let mut out = kit::commands(&SHAPE, ACTS, EMITS, &carry, &next, acts);
        out.extend(renew_in_days.map(|days| Command::Due {
            at: ev.at + days * DAY_MS,
        }));
        out.extend(look_again.then_some(Command::Due {
            at: ev.at + MIN_GAP_MS,
        }));
        out
    }
}

pub const DAY_MS: u64 = 86_400_000;

/// Whole days until the certificate falls due for renewal; `None` when there is none or it is due already.
fn days_until_renewal(snap: &Snapshot) -> Option<u64> {
    let days = i64::from(snap.cert_days?);
    let due = |left: i64| spira_submission::provision::renew_due(true, Some(left));
    (!due(days)).then(|| (1..=days).find(|n| due(days - n)).unwrap_or(days) as u64)
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// Asks the running source to reload.
    fn reload_source(&self, source: &str) -> Result<String, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Work,
        signal: &[],
        boot: SubmissionProvision::boot,
        cadence_ms: |_| MIN_GAP_MS,
        files: submission_files::<S>,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[(UNIT_RESTART, |e, _, s| unit_restart(e, &s.input))],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| SubmissionProvision::from_settings(s).registration(),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    (
        "submission-provision.cert_renew",
        runtime::pools::EffectClass::Host,
    ),
    (
        "submission-provision.config_set",
        runtime::pools::EffectClass::Host,
    ),
    (
        "submission-provision.firewall_open",
        runtime::pools::EffectClass::Host,
    ),
    (
        "submission-provision.observe",
        runtime::pools::EffectClass::Store,
    ),
    (
        "submission-provision.password_write",
        runtime::pools::EffectClass::Host,
    ),
    (
        "submission-provision.unit_restart",
        runtime::pools::EffectClass::Host,
    ),
];

fn submission_files<S: task_kernel::Settings>(_: &S) -> Vec<std::path::PathBuf> {
    let ufw = std::path::PathBuf::from(format!("{}/ufw/ufw.conf", system_paths::ETC));
    match submission_dir() {
        Some(dir) => vec![dir, ufw],
        None => vec![ufw],
    }
}
#[cfg(test)]
mod decision_tests {
    use super::*;
    use runtime::taskrig::TaskRig;

    fn full_plan() -> Plan {
        Plan {
            port: "587".into(),
            addr: "100.64.0.9".into(),
            cert: "c.pem".into(),
            key: "k.pem".into(),
            password_file: "pw".into(),
            from: "f@x".into(),
            user: "u".into(),
            rcpt_domain: "x".into(),
            users_file: "users".into(),
            unit: "submission".into(),
        }
    }

    fn snap() -> Snapshot {
        Snapshot {
            plan: full_plan(),
            tailnet_ip: Some("100.64.0.9".into()),
            dns_name: Some("host.ts.net".into()),
            cert_days: Some(60),
            iface: Some("tailscale0".into()),
            day: "2026-12-09".into(),
            ..Snapshot::default()
        }
    }

    fn effects(acts: &[Act]) -> Vec<&str> {
        acts.iter().map(|a| a.effect.as_str()).collect()
    }

    #[test_id(tpy3cdw)]
    #[test]
    fn the_state_table_renews_before_it_sets_and_refuses_a_restart_from_idle() {
        assert_eq!(
            step(State::Observing, Trigger::CertDue),
            Ok(State::Renewing)
        );
        assert_eq!(step(State::Renewing, Trigger::Renewed), Ok(State::Setting));
        assert_eq!(
            step(State::Setting, Trigger::SetsDoneUnchanged),
            Ok(State::Idle)
        );
        let refused = step(State::Idle, Trigger::Restarted).unwrap_err();
        assert!(
            refused.contains("idle") && refused.starts_with(NAME),
            "{refused}"
        );
    }

    #[test_id(two4cm6)]
    #[test]
    fn with_the_tailnet_down_nothing_is_provisioned() {
        let s = Snapshot {
            tailnet_ip: None,
            ..snap()
        };
        let (next, acts) = decide(&Carry::default(), &s);
        assert!(acts.is_empty());
        assert_eq!(next.state, State::Idle);
    }

    #[test_id(t4okiaw)]
    #[test]
    fn a_missing_certificate_is_renewed_first_under_a_key_naming_the_host_and_day() {
        let s = Snapshot {
            cert_days: None,
            ..snap()
        };
        let (next, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [CERT_RENEW]);
        assert_eq!(acts[0].key, "cert/host.ts.net/2026-12-09");
        assert_eq!(next.state, State::Renewing);
    }

    #[test_id(t1pmx0h)]
    #[test]
    fn a_certificate_with_under_the_renew_window_left_is_renewed_and_one_at_the_window_is_not() {
        let near = Snapshot {
            cert_days: Some(RENEW_DAYS - 1),
            ..snap()
        };
        assert_eq!(effects(&decide(&Carry::default(), &near).1), [CERT_RENEW]);
        let ok = Snapshot {
            cert_days: Some(RENEW_DAYS),
            ..snap()
        };
        assert!(decide(&Carry::default(), &ok).1.is_empty());
    }

    #[test_id(t8t3bou)]
    #[test]
    fn a_certificate_cannot_be_renewed_without_a_dns_name_so_decide_goes_on_to_the_rest() {
        let s = Snapshot {
            cert_days: Some(1),
            dns_name: None,
            ..snap()
        };
        assert!(decide(&Carry::default(), &s).1.is_empty());
    }

    #[test_id(tdt1bj0)]
    #[test]
    fn each_empty_config_value_is_set_to_its_default_and_a_set_one_is_left() {
        let mut s = snap();
        s.plan.cert = String::new();
        s.plan.from = String::new();
        let (next, acts) = decide(&Carry::default(), &s);
        assert_eq!(effects(&acts), [CONFIG_SET, CONFIG_SET]);
        let keys: Vec<String> = acts
            .iter()
            .map(|a| serde_json::from_str::<ConfigSet>(&a.input).unwrap().key)
            .collect();
        assert_eq!(keys, ["spira.submission_cert", "spira.submission_from"]);
        assert_eq!(acts[1].key, "spira.submission_from=u@x");
        assert_eq!(next.state, State::Setting);
    }

    #[test_id(tmfceiq)]
    #[test]
    fn an_empty_addr_is_set_to_the_tailnet_address() {
        let mut s = snap();
        s.plan.addr = String::new();
        let (_, acts) = decide(&Carry::default(), &s);
        assert_eq!(acts[0].key, "spira.submission_addr=100.64.0.9");
    }

    #[test_id(tzjzdx7)]
    #[test]
    fn values_are_not_set_before_a_certificate_exists() {
        let mut s = snap();
        s.plan.cert = String::new();
        s.dns_name = None;
        s.cert_days = None;
        assert!(decide(&Carry::default(), &s).1.is_empty());
    }

    #[test_id(t67ffxp)]
    #[test]
    fn a_drifted_missing_or_wrong_mode_password_is_written_and_an_ok_or_sourceless_one_is_not() {
        for (state, writes) in [
            (Password::Drifted, true),
            (Password::Missing, true),
            (Password::Mode, true),
            (Password::Ok, false),
            (Password::NoSource, false),
        ] {
            let s = Snapshot {
                password: state,
                ..snap()
            };
            let acts = decide(&Carry::default(), &s).1;
            assert_eq!(
                effects(&acts).contains(&PASSWORD_WRITE),
                writes,
                "{state:?}"
            );
        }
    }

    #[test_id(tmazx6q)]
    #[test]
    fn the_password_is_written_from_the_users_file_to_the_configured_file() {
        let s = Snapshot {
            password: Password::Drifted,
            ..snap()
        };
        let acts = decide(&Carry::default(), &s).1;
        let w: PasswordWrite = serde_json::from_str(&acts[0].input).unwrap();
        assert_eq!(
            (
                w.users_file.as_str(),
                w.user.as_str(),
                w.password_file.as_str()
            ),
            ("users", "u", "pw")
        );
        assert_eq!(acts[0].key, "password/pw");
    }

    #[test_id(tb37tos)]
    #[test]
    fn a_closed_firewall_is_opened_on_the_interface_and_port_and_an_open_or_absent_one_is_not() {
        let closed = Snapshot {
            firewall: Firewall::Closed,
            ..snap()
        };
        let acts = decide(&Carry::default(), &closed).1;
        assert_eq!(effects(&acts), [FIREWALL_OPEN]);
        assert_eq!(acts[0].key, "tailscale0/587");
        for state in [Firewall::Open, Firewall::Absent] {
            let s = Snapshot {
                firewall: state,
                ..snap()
            };
            assert!(decide(&Carry::default(), &s).1.is_empty(), "{state:?}");
        }
        let no_iface = Snapshot {
            iface: None,
            ..closed
        };
        assert!(decide(&Carry::default(), &no_iface).1.is_empty());
    }

    #[test_id(t59rxyv)]
    #[test]
    fn after_a_renewal_with_nothing_to_set_the_source_is_restarted_at_once() {
        let (next, acts) = after_renewal(&Carry::default(), &snap());
        assert_eq!(effects(&acts), [UNIT_RESTART]);
        assert_eq!(acts[0].key, "restart/2026-12-09");
        assert_eq!(acts[0].input, SUBMISSION_SOURCE);
        assert_eq!(next.state, State::Restarting);
    }

    #[test_id(twnf1sp)]
    #[test]
    fn a_renewal_that_changed_nothing_restarts_nothing_and_goes_idle() {
        let (next, acts) = after_renewal_with(&Carry::default(), &snap(), false);
        assert!(acts.is_empty());
        assert_eq!(next.state, State::Idle);
    }

    #[test_id(tnpjkan)]
    #[test]
    fn after_a_renewal_the_empty_values_are_set_and_the_restart_waits_for_the_sets() {
        let mut s = snap();
        s.plan.key = String::new();
        s.cert_days = None;
        let (next, acts) = after_renewal(&Carry::default(), &s);
        assert_eq!(effects(&acts), [CONFIG_SET]);
        assert_eq!(next.state, State::Setting);
    }

    #[test_id(tcmgl3l)]
    #[test]
    fn a_renewal_answer_is_read_as_renewed_a_structured_reply_or_an_operator_note() {
        assert_eq!(
            renewal_of(" renewed\n"),
            Renewal {
                renewed: true,
                note: None
            }
        );
        assert_eq!(
            renewal_of(r#"{"renewed":false,"note":"run sudo"}"#),
            Renewal {
                renewed: false,
                note: Some("run sudo".into())
            }
        );
        assert_eq!(renewal_of("odd text").note.as_deref(), Some("odd text"));
    }

    #[test_id(tgf6j49)]
    #[test]
    fn the_next_renewal_check_is_the_whole_days_until_the_certificate_falls_due() {
        let at = |days| Snapshot {
            cert_days: days,
            ..snap()
        };
        assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS))), Some(1));
        assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS - 1))), None);
        assert_eq!(days_until_renewal(&at(Some(RENEW_DAYS + 10))), Some(11));
        assert_eq!(days_until_renewal(&at(None)), None);
    }

    #[test_id(tenzs92)]
    #[test]
    fn the_day_names_are_civil_dates_of_the_epoch_second() {
        assert_eq!(the_day(0), "1970-01-01");
        assert_eq!(the_day(86_400 * 365 + 5), "1971-01-01");
    }

    #[test_id(t8attxs)]
    #[test]
    fn a_password_with_no_entry_in_the_users_file_is_held_standing_only_with_an_address_to_serve() {
        let s = Snapshot {
            password: Password::NoSource,
            ..snap()
        };
        let watch = Watched::default();
        let held = observed_standing(&watch, &s);
        assert!(held.iter().any(|h| h.id.starts_with(PASSWORD)), "{held:?}");
        let quiet = Snapshot {
            plan: Plan {
                users_file: String::new(),
                ..s.plan.clone()
            },
            ..s.clone()
        };
        assert!(observed_standing(&watch, &quiet).is_empty());
    }

    #[test_id(tew6tia)]
    #[test]
    fn a_tailnet_that_is_down_is_held_standing_in_place_of_everything_else() {
        let s = Snapshot {
            tailnet_ip: None,
            ..snap()
        };
        let held = observed_standing(&Watched::default(), &s);
        assert_eq!(held.len(), 1);
        assert!(held[0].id.starts_with(TAILSCALE));
    }

    #[test_id(t05itwr)]
    #[test]
    fn a_renewal_that_needs_the_operator_holds_that_note_and_a_later_clean_one_drops_it() {
        let held = renewed_standing(&Watched::default(), Some("run sudo"));
        assert_eq!(held.len(), 1);
        assert!(held[0].id.starts_with(OPERATOR));
        assert!(renewed_standing(&Watched::default(), None).is_empty());
    }

    fn rig(snapshot: &Snapshot, renew: &'static str) -> TaskRig {
        let json = serde_json::to_string(snapshot).unwrap();
        TaskRig::new(1, SubmissionProvision::new(BTreeMap::new()).registration())
            .unwrap()
            .double(OBSERVE, move |_| Ok(json.clone()))
            .double(CERT_RENEW, move |_| Ok(renew.into()))
            .double(CONFIG_SET, |_| Ok("set".into()))
            .double(PASSWORD_WRITE, |_| Ok("written".into()))
            .double(FIREWALL_OPEN, |_| Ok("opened".into()))
            .double(UNIT_RESTART, |_| Ok("reloaded".into()))
            .double(WATCH_PUBLISH, |_| Ok("published".into()))
    }

    fn boot(rig: &mut TaskRig) {
        let (_, stream, kind) = SubmissionProvision::boot();
        rig.tick(stream, kind).unwrap();
    }

    fn asked(rig: &TaskRig, name: &str) -> usize {
        rig.requested().iter().filter(|q| q.name == name).count()
    }

    #[test_id(tkexo52)]
    #[test]
    fn a_healthy_snapshot_asks_to_observe_and_nothing_else_beyond_the_standing_topic() {
        let mut rig = rig(&snap(), "renewed");
        boot(&mut rig);
        assert_eq!(asked(&rig, OBSERVE), 1);
        for name in [
            CERT_RENEW,
            CONFIG_SET,
            PASSWORD_WRITE,
            FIREWALL_OPEN,
            UNIT_RESTART,
        ] {
            assert_eq!(asked(&rig, name), 0, "{name}");
        }
    }

    #[test_id(tl0sjbx)]
    #[test]
    fn a_due_certificate_is_renewed_and_a_renewal_restarts_the_source_once() {
        let s = Snapshot {
            cert_days: Some(1),
            ..snap()
        };
        let mut rig = rig(&s, "renewed");
        boot(&mut rig);
        assert_eq!(asked(&rig, CERT_RENEW), 1);
        assert_eq!(asked(&rig, UNIT_RESTART), 1);
    }

    #[test_id(t2m6h8i)]
    #[test]
    fn a_renewal_that_changed_nothing_restarts_nothing() {
        let s = Snapshot {
            cert_days: Some(1),
            ..snap()
        };
        let mut rig = rig(&s, r#"{"renewed":false,"note":null}"#);
        boot(&mut rig);
        assert_eq!(asked(&rig, CERT_RENEW), 1);
        assert_eq!(asked(&rig, UNIT_RESTART), 0);
    }

    #[test_id(teecgge)]
    #[test]
    fn the_restart_waits_until_every_value_has_been_set() {
        let mut s = snap();
        s.plan.cert = String::new();
        s.plan.key = String::new();
        let mut rig = rig(&s, "renewed");
        boot(&mut rig);
        assert_eq!(asked(&rig, CONFIG_SET), 2);
        assert_eq!(asked(&rig, UNIT_RESTART), 1);
    }

    #[test_id(t9ws5hw)]
    #[test]
    fn an_observe_that_timed_out_leaves_the_task_asking_for_nothing_more() {
        let mut rig = TaskRig::new(1, SubmissionProvision::new(BTreeMap::new()).registration())
            .unwrap()
            .timing_out();
        let (_, stream, kind) = SubmissionProvision::boot();
        rig.tick(stream, kind).unwrap();
        let asked: Vec<&str> = rig.requested().iter().map(|q| q.name.as_str()).collect();
        assert_eq!(asked, [OBSERVE]);
    }
}
