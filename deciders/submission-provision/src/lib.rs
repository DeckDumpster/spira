use conditions::{asked_with, digest_id, resend, Change, Standing, Watching};
use decider::{
    Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values, Watch, PUBLISH,
};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "submission-provision";
pub const OBSERVE: &str = "submission-provision.observe";
pub const CERT_RENEW: &str = "submission-provision.cert_renew";
pub const CONFIG_SET: &str = "submission-provision.config_set";
pub const PASSWORD_WRITE: &str = "submission-provision.password_write";
pub const FIREWALL_OPEN: &str = "submission-provision.firewall_open";
pub const UNIT_RESTART: &str = "submission-provision.unit_restart";

/// The scheduler source a restart reloads.
pub const SUBMISSION_SOURCE: &str = "submission";

/// The shortest time between two passes, and the wait before a pass that found no tailnet
/// address or name looks again.
pub const MIN_GAP_MS: u64 = 120_000;
pub const OBSERVE_DEADLINE_MS: u64 = 30_000;
pub const RENEW_DAYS: u32 = 30;
pub const DAY_MS: u64 = 86_400_000;

pub const KEYS: &[&str] = &[
    "SPIRA_TAILSCALE",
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

/// The submission directory as a runner expands it; `~` is the runner's `$HOME`.
pub const DIR: &str = "~/.config/spira/submission";
const DIR_UNDER_HOME: &str = ".config/spira/submission";

const TAILSCALE_DOWN: &str =
    "tailscale is not up: no tailnet address, certificate or firewall rule to provision";
const TAILSCALE: &str = "tailscale";
const PASSWORD: &str = "password";
const OPERATOR: &str = "operator/";

fn deadline(name: &str) -> u64 {
    match name {
        CERT_RENEW => 120_000,
        CONFIG_SET | FIREWALL_OPEN => 10_000,
        PASSWORD_WRITE => 5_000,
        UNIT_RESTART => 30_000,
        _ => 5_000,
    }
}

/// The configured `submission_*` values; an empty one is one to set.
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
    /// The scheduler source a restart reloads.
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

/// Carried: the machine, what is held on the broker, and the settings still being set.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub state: State,
    pub watch: Watching,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
}

/// `config_set`'s input: one `spira.<key> <value>` for the spec's last layer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSet {
    pub key: String,
    pub value: String,
}

impl ConfigSet {
    fn id(&self) -> String {
        format!("{}={}", self.key, self.value)
    }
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

/// What `cert_renew` answered: renewed, unchanged, or the operator note it needs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Renewal {
    #[serde(default)]
    pub renewed: bool,
    #[serde(default)]
    pub note: Option<String>,
}

pub fn renewal_of(body: &str) -> Renewal {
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

/// Whether the certificate is due: none obtained yet, its expiry unreadable, or under
/// [`RENEW_DAYS`] left.
pub fn renew_due(obtained: bool, days: Option<i64>) -> bool {
    !obtained || days.is_none_or(|d| d < i64::from(RENEW_DAYS))
}

/// The five values provisioning sets when they are empty, in the order it sets them, each with
/// the value it would set: `(config key, default)`.
pub fn defaults(
    cert: &str,
    key: &str,
    user: &str,
    rcpt_domain: &str,
    addr: &str,
) -> [(&'static str, String); 5] {
    let pick = |cur: &str, default: String| {
        if cur.is_empty() {
            default
        } else {
            cur.to_string()
        }
    };
    [
        ("submission_cert", pick(cert, format!("{DIR}/cert.pem"))),
        ("submission_key", pick(key, format!("{DIR}/key.pem"))),
        ("submission_password_file", format!("{DIR}/password")),
        ("submission_from", format!("{user}@{rcpt_domain}")),
        ("submission_addr", addr.to_string()),
    ]
}

/// (year, month, day) of a count of days since 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// The civil date of an epoch second.
pub fn the_day(now: i64) -> String {
    let (y, m, d) = civil(now.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// One thing asked of a program, by effect name.
struct Act {
    effect: &'static str,
    key: String,
    input: String,
}

impl Act {
    fn new(effect: &'static str, key: String, input: String) -> Act {
        Act { effect, key, input }
    }

    fn effect(self) -> Effect {
        Effect::Request(Request {
            deadline_ms: deadline(self.effect),
            name: self.effect.to_string(),
            key: self.key,
            input: self.input,
        })
    }
}

fn json<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

fn no_source_line(p: &Plan) -> String {
    format!(
        "password source unusable: {} has no entry for {}",
        p.users_file, p.user
    )
}

/// The address submission listens on: the configured one, else the tailnet's.
fn want_addr(snap: &Snapshot) -> String {
    if snap.plan.addr.is_empty() {
        snap.tailnet_ip.clone().unwrap_or_default()
    } else {
        snap.plan.addr.clone()
    }
}

/// What the topic holds once `snap` is observed. A tailnet that is down hides the rest, so it
/// ends none of them.
pub fn observed_standing(watch: &Watching, snap: &Snapshot) -> Vec<Standing> {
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
        && renew_due(snap.cert_days.is_some(), snap.cert_days.map(i64::from));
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
pub fn renewed_standing(watch: &Watching, note: Option<&str>) -> Vec<Standing> {
    let mut held: Vec<Standing> = watch
        .held
        .iter()
        .filter(|h| !h.id.starts_with(OPERATOR))
        .cloned()
        .collect();
    held.extend(note.map(|n| watch.kept(&digest_id(OPERATOR, n), "all", || n.to_string())));
    held
}

/// A `config_set` for each empty value.
fn sets(snap: &Snapshot) -> Vec<Act> {
    let p = &snap.plan;
    let defaults = defaults(&p.cert, &p.key, &p.user, &p.rcpt_domain, &want_addr(snap));
    [&p.cert, &p.key, &p.password_file, &p.from, &p.addr]
        .into_iter()
        .zip(defaults)
        .filter(|(cur, _)| cur.is_empty())
        .map(|(_, (k, v))| {
            let set = ConfigSet {
                key: format!("spira.{k}"),
                value: v,
            };
            Act::new(CONFIG_SET, set.id(), json(&set))
        })
        .collect()
}

/// The password file and the firewall rule.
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
                acts.push(Act::new(
                    PASSWORD_WRITE,
                    format!("password/{password_file}"),
                    json(&w),
                ));
            }
        }
    }
    if let (Firewall::Closed, Some(iface), false) = (snap.firewall, &snap.iface, addr.is_empty()) {
        let f = FirewallOpen {
            iface: iface.clone(),
            port: p.port.clone(),
        };
        acts.push(Act::new(
            FIREWALL_OPEN,
            format!("{iface}/{}", p.port),
            json(&f),
        ));
    }
}

fn restart(day: &str) -> Act {
    Act::new(
        UNIT_RESTART,
        format!("restart/{day}"),
        SUBMISSION_SOURCE.to_string(),
    )
}

/// The snapshot's passes: no tailnet address does nothing; a due certificate is renewed first
/// and the rest waits on its outcome; otherwise the empty values are set, the password and
/// firewall mended, and a set restarts the source once every set is done.
fn observed(carry: &Carry, snap: &Snapshot) -> (Carry, Vec<Act>) {
    let mut next = Carry {
        state: State::Idle,
        pending: vec![],
        ..carry.clone()
    };
    if snap.tailnet_ip.is_none() {
        return (next, vec![]);
    }
    if let Some(name) = &snap.dns_name {
        if renew_due(snap.cert_days.is_some(), snap.cert_days.map(i64::from)) {
            next.state = State::Renewing;
            let acts = vec![Act::new(
                CERT_RENEW,
                format!("cert/{name}/{}", snap.day),
                json(snap),
            )];
            return (next, acts);
        }
    }
    finish(next, snap, false)
}

/// Sets (only once a certificate exists), the password and firewall, and the restart: now when
/// nothing is set and `renewed`, after the sets otherwise.
fn finish(mut next: Carry, snap: &Snapshot, renewed: bool) -> (Carry, Vec<Act>) {
    let mut acts = vec![];
    let sets = if snap.cert_days.is_some() {
        sets(snap)
    } else {
        vec![]
    };
    password_and_firewall(snap, &mut acts);
    next.pending = sets.iter().map(|a| a.key.clone()).collect();
    next.state = if !sets.is_empty() {
        State::Setting
    } else if renewed {
        acts.push(restart(&snap.day));
        State::Restarting
    } else {
        State::Idle
    };
    acts.extend(sets);
    (next, acts)
}

/// The sets once the renewal's files exist; `renewed` false leaves nothing to restart for.
fn after_renewal(carry: &Carry, snap: &Snapshot, renewed: bool) -> (Carry, Vec<Act>) {
    let renewed_snap = Snapshot {
        cert_days: snap.cert_days.or(Some(0)),
        ..snap.clone()
    };
    finish(
        Carry {
            state: State::Setting,
            ..carry.clone()
        },
        &renewed_snap,
        renewed,
    )
}

/// Whole days until the certificate falls due for renewal; `None` when there is none or it is
/// due already.
fn days_until_renewal(snap: &Snapshot) -> Option<u64> {
    let days = i64::from(snap.cert_days?);
    let due = |left: i64| renew_due(true, Some(left));
    (!due(days)).then(|| (1..=days).find(|n| due(days - n)).unwrap_or(days) as u64)
}

#[derive(Default)]
pub struct Decide {
    asks: Vec<Ask>,
}

impl Decide {
    fn idle(carry: &Carry) -> Carry {
        Carry {
            state: State::Idle,
            pending: vec![],
            ..carry.clone()
        }
    }

    fn acted(
        input: &Input<'_, Carry, bool>,
        mut next: Carry,
        acts: Vec<Act>,
        held: Option<Vec<Standing>>,
        wake: Option<u64>,
    ) -> Decision<Carry> {
        let mut effects: Vec<Effect> = acts.into_iter().map(Act::effect).collect();
        if let Some(held) = held {
            effects.extend(
                next.watch
                    .pass(NAME, held, input.now_ms)
                    .map(Effect::Publish),
            );
        }
        Decision {
            carry: next,
            effects,
            next_wake_ms: wake,
        }
    }

    /// With Tailscale off the task asks nothing of the host and publishes nothing but the release
    /// of a tailnet condition it held while Tailscale was on.
    fn off(input: &Input<'_, Carry, bool>) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let held: Vec<Standing> = carry
            .watch
            .held
            .iter()
            .filter(|h| !h.id.starts_with(TAILSCALE))
            .cloned()
            .collect();
        let effects = carry
            .watch
            .pass(NAME, held, input.now_ms)
            .map(Effect::Publish)
            .into_iter()
            .collect();
        Decision {
            carry,
            effects,
            next_wake_ms: None,
        }
    }

    fn answered(
        input: &Input<'_, Carry, bool>,
        name: &str,
        request: &str,
        body: Option<&str>,
        lost: bool,
    ) -> Decision<Carry> {
        let (carry, now) = (input.carried, input.now_ms);
        let unchanged = || Decision {
            carry: carry.clone(),
            effects: vec![],
            next_wake_ms: None,
        };
        match (carry.state, name, body) {
            (_, OBSERVE, Some(body)) => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(body) else {
                    return unchanged();
                };
                let held = observed_standing(&carry.watch, &snap);
                let renew = days_until_renewal(&snap).map(|days| now + days * DAY_MS);
                let look_again = (snap.cert_days.is_none()
                    && (snap.tailnet_ip.is_none() || snap.dns_name.is_none()))
                .then_some(now + MIN_GAP_MS);
                let (next, acts) = observed(carry, &snap);
                Self::acted(input, next, acts, Some(held), renew.or(look_again))
            }
            (State::Renewing, CERT_RENEW, body) => {
                let Ok(snap) = serde_json::from_str::<Snapshot>(request) else {
                    return unchanged();
                };
                let Some(body) = body else {
                    return Self::acted(input, Self::idle(carry), vec![], None, None);
                };
                let renewal = renewal_of(body);
                let held = renewed_standing(&carry.watch, renewal.note.as_deref());
                let (next, acts) = if snap.cert_days.is_none() && !renewal.renewed {
                    (Self::idle(carry), vec![])
                } else {
                    after_renewal(carry, &snap, renewal.renewed)
                };
                Self::acted(input, next, acts, Some(held), None)
            }
            (State::Setting, CONFIG_SET, _) if lost => {
                Self::acted(input, Self::idle(carry), vec![], None, None)
            }
            (State::Setting, CONFIG_SET, _) => {
                let done = serde_json::from_str::<ConfigSet>(request)
                    .map(|c| c.id())
                    .unwrap_or_default();
                let mut next = carry.clone();
                next.pending.retain(|p| *p != done);
                if !next.pending.is_empty() {
                    return Self::acted(input, next, vec![], None, None);
                }
                next.state = State::Restarting;
                let day = the_day((now / 1000) as i64);
                Self::acted(input, next, vec![restart(&day)], None, None)
            }
            (State::Restarting, UNIT_RESTART, _) => {
                Self::acted(input, Self::idle(carry), vec![], None, None)
            }
            _ => unchanged(),
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = bool;

    const ROWS: &'static [Row] = &[
        Row::Field("state"),
        Row::Field("watch"),
        Row::Field("pending"),
    ];
    const WATCHES: &'static [Watch] = &[Watch::Home(DIR_UNDER_HOME), Watch::System("ufw/ufw.conf")];

    fn min_gap_ms(_: &bool) -> u64 {
        MIN_GAP_MS
    }

    fn period_ms(_: &bool) -> u64 {
        MIN_GAP_MS
    }

    fn configure(values: &Values) -> Result<bool, String> {
        KEYS.iter().try_for_each(|k| values.get(k).map(|_| ()))?;
        values.flag("SPIRA_TAILSCALE")
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, bool>) -> Decision<Carry> {
        let carry = input.carried;
        if !*input.config {
            return Self::off(input);
        }
        let mut decision = match input.event {
            Event::Woke => Decision {
                carry: carry.clone(),
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.to_string(),
                    key: OBSERVE.to_string(),
                    input: asked_with(
                        serde_json::to_value(carry).unwrap_or_default(),
                        NAME,
                        &carry.watch.published,
                    ),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                next_wake_ms: None,
            },
            Event::Heard { .. } => Decision {
                carry: carry.clone(),
                effects: vec![],
                next_wake_ms: None,
            },
            Event::Answered { asked, outcome } => match outcome {
                Outcome::Shadowed => Decision {
                    carry: carry.clone(),
                    effects: vec![],
                    next_wake_ms: None,
                },
                _ if asked.name == PUBLISH => Decision {
                    carry: carry.clone(),
                    effects: matches!(
                        outcome,
                        Outcome::TimedOut {
                            lost_at_restart: true
                        }
                    )
                    .then(|| serde_json::from_str::<Change>(&asked.input).ok())
                    .flatten()
                    .and_then(|lost| resend(&lost, &carry.watch.published))
                    .map(Effect::Publish)
                    .into_iter()
                    .collect(),
                    next_wake_ms: None,
                },
                _ => Self::answered(
                    input,
                    &asked.name,
                    &asked.input,
                    match outcome {
                        Outcome::Succeeded(body) => Some(body.as_str()),
                        _ => None,
                    },
                    matches!(
                        outcome,
                        Outcome::TimedOut {
                            lost_at_restart: true
                        }
                    ),
                ),
            },
        };
        if let Event::Answered { outcome, .. } = input.event {
            let retry = matches!(
                outcome,
                Outcome::Failed(_)
                    | Outcome::TimedOut {
                        lost_at_restart: false
                    }
            );
            if retry {
                let at = input.now_ms + MIN_GAP_MS;
                decision.next_wake_ms = Some(decision.next_wake_ms.map_or(at, |w| w.min(at)));
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests;
