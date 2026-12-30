//! What `watch.runtime` decides: whether to file a runtime bump. Each wake asks the observe for the
//! repositories' pin files and the upstream support tables; on its answer, with the store's live
//! beads (a declared read), the pass of [`runtime_watch`] over that snapshot files one bump for each
//! repository and runtime pinning a release upstream no longer supports, unless a bump is already
//! in the ledger or live. End of life is judged at the turn's time.

use std::collections::BTreeMap;

use decider::{
    Arg, Ask, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request, Row, Values, Watch,
};
use serde::{Deserialize, Serialize};

pub mod runtime_watch;
pub mod upgrade;

pub use upgrade::{Config, Upgrade, NIX_CHECK};

#[cfg(test)]
mod tests;

pub const NAME: &str = "watch.runtime";
pub const STREAM: &str = "watch.runtime";
pub const TICK: &str = "watch.runtime.tick";
pub const STATE: &str = "watch.runtime.state";
pub const OBSERVE: &str = "watch.runtime.observe";
pub const FILE_BUMP: &str = "watch.runtime.file_bump";
pub const METRICS: &str = "watch.runtime.metrics";
pub const LOG: &str = "watch.runtime.log";
pub const EFFECTS: &[&str] = &[OBSERVE, FILE_BUMP, METRICS, LOG, NIX_CHECK];
/// The unit argv; no config key carries them.
/// The least time between two turns, and the poll that notices the upstream tables moving.
pub const CADENCE_MS: u64 = 6 * 3_600_000;
/// Every ref of any repository.
pub const ALL_REF_TOPICS: &str = "ref/#";
pub const PERSONA: &str = "builder";
pub const MAX_FILES: usize = 10;
/// The store's live beads, as the decider declares the read.
pub const LIVE: &str = "live";
/// The rows of the upgrade jobs the carry holds open, whatever state they have reached.
pub const JOBS: &str = "jobs";
/// Stands for no id until the carry holds a job to read.
pub const NO_JOBS: &str = "none";
const OBSERVE_DEADLINE_MS: u64 = 120_000;
pub const FILE_DEADLINE_MS: u64 = 120_000;
const ACT_DEADLINE_MS: u64 = 5_000;
/// The component name today's pass pushed its metrics and wrote its log under.
pub const COMPONENT: &str = "runtime-watch";
const TERMINAL: [&str; 4] = ["LANDED", "SUPERSEDED", "DROPPED", "DONE"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub path: String,
    #[serde(rename = "ref")]
    pub ref_: String,
    /// path → text, `None` when the file is absent at the ref.
    pub files: BTreeMap<String, Option<String>>,
    /// needle → the files naming it.
    pub naming: BTreeMap<String, Vec<String>>,
    /// The `packages` update command the repository declares at the ref.
    #[serde(default)]
    pub packages: Option<String>,
}

/// What the observe answers: each repository's pin files at its base ref and the files naming
/// each pin, and the upstream documents, each the fetched text or why it could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub repos: Vec<Repo>,
    pub rust: Result<String, String>,
    pub node: Result<String, String>,
    pub python: Result<String, String>,
}

/// The `--state` ledger: `"<repo>\t<runtime>"` → bead id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub ledger: BTreeMap<String, String>,
    /// `"<repo>\t<kind>"` → the job open and the time the next is due.
    pub upgrades: BTreeMap<String, Upgrade>,
    /// The open jobs' ids, comma-joined: what the next read of `JOBS` asks for.
    pub asking: String,
}

impl Default for Carry {
    fn default() -> Self {
        Carry {
            ledger: BTreeMap::new(),
            upgrades: BTreeMap::new(),
            asking: NO_JOBS.to_string(),
        }
    }
}

/// What `watch.runtime.file_bump` is handed; `key` is the ledger's `"<repo>\t<runtime>"`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bump {
    pub key: String,
    pub repo: String,
    pub persona: String,
    pub title: String,
    pub body: String,
    /// The upgrade kind when the job is an upgrade; empty for a runtime bump.
    #[serde(default)]
    pub kind: String,
}

/// What `watch.runtime.metrics` pushes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Metrics {
    pub cannot_check: u64,
    pub filed: u64,
    #[serde(default)]
    pub refused: u64,
}

/// Node's answer is two documents: the release schedule and the dist index.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeTexts {
    pub schedule: String,
    pub index: String,
}

/// A live bead of the store's `list --live`, as far as the bump check reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Live {
    pub bead_id: String,
    pub state: String,
    pub title: Option<String>,
    pub repo: Option<String>,
}

fn is_live(b: &Live) -> bool {
    !is_terminal_state(&b.state)
}

pub(crate) fn is_terminal_state(state: &str) -> bool {
    TERMINAL.contains(&state)
}

fn key(repo: &runtime_watch::Repo, rt: runtime_watch::Runtime) -> String {
    format!("{}\t{}", repo.name, rt.name())
}

/// The `runtime_watch::World` the snapshot, the live beads and the turn's day answer: every read is
/// one the observe or the store already made, and `file_bump` records the filing to request.
struct SnapWorld<'a> {
    snap: &'a Snapshot,
    today: String,
    open_bumps: BTreeMap<String, String>,
    persona: &'a str,
    bumps: std::cell::RefCell<Vec<Bump>>,
}

impl SnapWorld<'_> {
    fn repo(&self, r: &runtime_watch::Repo) -> Option<&Repo> {
        self.snap.repos.iter().find(|x| x.name == r.name)
    }
}

impl runtime_watch::World for SnapWorld<'_> {
    fn repos(&self) -> Vec<runtime_watch::Repo> {
        self.snap
            .repos
            .iter()
            .map(|r| runtime_watch::Repo {
                name: r.name.clone(),
                path: r.path.clone(),
                git_ref: r.ref_.clone(),
            })
            .collect()
    }

    fn read(&self, repo: &runtime_watch::Repo, file: &str) -> Result<Option<String>, String> {
        Ok(self
            .repo(repo)
            .and_then(|r| r.files.get(file).cloned().flatten()))
    }

    fn naming(&self, repo: &runtime_watch::Repo, needle: &str) -> Vec<String> {
        self.repo(repo)
            .and_then(|r| r.naming.get(needle).cloned())
            .unwrap_or_default()
    }

    fn rust(&self) -> Result<runtime_watch::RustSupport, String> {
        self.snap
            .rust
            .clone()
            .and_then(|t| runtime_watch::parse_rust_stable(&t))
            .map(|stable| runtime_watch::RustSupport { stable })
    }

    fn node(&self) -> Result<runtime_watch::EolSupport, String> {
        let pair: NodeTexts = serde_json::from_str(self.snap.node.as_ref().map_err(String::clone)?)
            .map_err(|e| format!("node answer: {e}"))?;
        runtime_watch::parse_node(&pair.schedule, &pair.index, &self.today)
    }

    fn python(&self) -> Result<runtime_watch::EolSupport, String> {
        self.snap
            .python
            .clone()
            .and_then(|t| runtime_watch::parse_python(&t, &self.today))
    }

    fn open_bump(
        &self,
        repo: &runtime_watch::Repo,
        rt: runtime_watch::Runtime,
    ) -> Result<Option<String>, String> {
        Ok(self.open_bumps.get(&key(repo, rt)).cloned())
    }

    fn file_bump(
        &self,
        repo: &runtime_watch::Repo,
        rt: runtime_watch::Runtime,
        title: &str,
        body: &str,
    ) -> Result<String, String> {
        self.bumps.borrow_mut().push(Bump {
            key: key(repo, rt),
            repo: repo.name.clone(),
            persona: self.persona.into(),
            title: title.into(),
            body: body.into(),
            kind: String::new(),
        });
        Ok(String::new())
    }

    fn today(&self) -> String {
        self.today.clone()
    }
}

/// The live bump for each `(repo, runtime)` that has one: the ledgered id when the store shows it
/// live, else the first live bead of the repository whose title names a bump of the runtime.
fn open_bumps(
    repos: &[Repo],
    ledger: &BTreeMap<String, String>,
    beads: &[Live],
) -> BTreeMap<String, String> {
    let mut open = BTreeMap::new();
    for repo in repos {
        for rt in runtime_watch::Runtime::ALL {
            let k = format!("{}\t{}", repo.name, rt.name());
            let ledgered = ledger
                .get(&k)
                .filter(|id| beads.iter().any(|b| &b.bead_id == *id && is_live(b)));
            let named = || {
                beads
                    .iter()
                    .filter(|b| is_live(b) && b.repo.as_deref() == Some(repo.name.as_str()))
                    .find(|b| b.title.as_deref().is_some_and(|t| runtime_watch::names_bump(t, rt)))
                    .map(|b| &b.bead_id)
            };
            if let Some(id) = ledgered.or_else(named) {
                open.insert(k, id.clone());
            }
        }
    }
    open
}

/// The needle of each pin the files of `repo` name, whose naming files the observe then looks up.
pub fn needles(repo: &Repo) -> Vec<String> {
    use runtime_watch::World;
    let probe = Snapshot {
        repos: vec![repo.clone()],
        rust: Err(String::new()),
        node: Err(String::new()),
        python: Err(String::new()),
    };
    let w = SnapWorld {
        snap: &probe,
        today: String::new(),
        open_bumps: BTreeMap::new(),
        persona: "",
        bumps: Default::default(),
    };
    let r = w.repos().remove(0);
    [
        runtime_watch::rust_pins(&w, &r),
        runtime_watch::node_pins(&w, &r),
        runtime_watch::python_pins(&w, &r),
    ]
    .into_iter()
    .flat_map(Result::unwrap_or_default)
    .map(|p| p.needle)
    .collect()
}

fn request(name: &str, key: String, input: String, deadline_ms: u64) -> Effect {
    Effect::Request(Request {
        name: name.into(),
        key,
        input,
        deadline_ms,
    })
}

/// The pass over `snap` and the live `beads` at `now_ms`: the bumps to file, the metrics push and
/// the `cannot check` lines.
pub fn decide(carry: &Carry, snap: &Snapshot, beads: &[Live], now_ms: u64) -> (Carry, Vec<Effect>) {
    let w = SnapWorld {
        snap,
        today: runtime_watch::civil_date((now_ms / 1000) as i64),
        open_bumps: open_bumps(&snap.repos, &carry.ledger, beads),
        persona: PERSONA,
        bumps: Default::default(),
    };
    let o = runtime_watch::pass(&w, MAX_FILES);
    let bumps = w.bumps.into_inner();
    let mut acts: Vec<Effect> = bumps
        .iter()
        .map(|b| {
            request(
                FILE_BUMP,
                format!("{NAME}:{}", b.key.replace('\t', ":")),
                serde_json::to_string(b).unwrap_or_default(),
                FILE_DEADLINE_MS,
            )
        })
        .collect();
    let m = Metrics {
        cannot_check: o.cannot_check.len() as u64,
        filed: bumps.len() as u64,
        refused: 0,
    };
    acts.push(request(
        METRICS,
        format!("{NAME}:metrics:{now_ms}"),
        serde_json::to_string(&m).unwrap_or_default(),
        ACT_DEADLINE_MS,
    ));
    acts.extend(o.cannot_check.iter().enumerate().map(|(i, c)| {
        request(
            LOG,
            format!("{NAME}:log:{now_ms}:{i}"),
            format!("{COMPONENT}: cannot check — {c}"),
            ACT_DEADLINE_MS,
        )
    }));
    (carry.clone(), acts)
}

/// The ledger once the filing `asked` succeeded with bead id `outcome`.
pub fn filed(carry: &Carry, asked_input: &str, outcome: &str) -> Carry {
    let mut next = carry.clone();
    let id = outcome.trim();
    if let (Ok(b), false) = (serde_json::from_str::<Bump>(asked_input), id.is_empty()) {
        if b.kind.is_empty() {
            next.ledger.insert(b.key, id.to_string());
        } else {
            next.upgrades.entry(b.key).or_default().job = id.to_string();
            next.asking = upgrade::asking(&next.upgrades);
        }
    }
    next
}

/// When the earliest pinned release line not yet past its end of life reaches it, in ms: the
/// start of that UTC day, which is when the pass reads the pin as stale.
pub fn next_eol(snap: &Snapshot, now_ms: u64) -> Option<u64> {
    use runtime_watch::World;
    let w = SnapWorld {
        snap,
        today: runtime_watch::civil_date((now_ms / 1000) as i64),
        open_bumps: BTreeMap::new(),
        persona: "",
        bumps: Default::default(),
    };
    let (node, python) = (w.node().ok(), w.python().ok());
    let mut ends = vec![];
    for repo in w.repos() {
        for p in runtime_watch::node_pins(&w, &repo).unwrap_or_default() {
            ends.extend(
                node.as_ref()
                    .and_then(|s| s.eol.get(p.value.split('.').next().unwrap_or("")).cloned()),
            );
        }
        for p in runtime_watch::python_pins(&w, &repo).unwrap_or_default() {
            ends.extend(python.as_ref().and_then(|s| {
                s.eol
                    .get(&p.value.split('.').take(2).collect::<Vec<_>>().join("."))
                    .cloned()
            }));
        }
    }
    let day = ends
        .into_iter()
        .filter(|end| end.as_str() > w.today.as_str())
        .min()?;
    watcher_pure::iso8601::parse_utc(&format!("{day}T00:00:00Z"))
        .and_then(|s| u64::try_from(s).ok())
        .map(|s| s * 1000)
}

/// The turn on the observe's answer `body`: nothing is decided when the live beads cannot be read.
fn observed(
    carry: &Carry,
    config: &Config,
    body: &str,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Option<Decision<Carry>> {
    let snap: Snapshot = serde_json::from_str(body).ok()?;
    let facts = facts.ok()?;
    let beads: Vec<Live> = serde_json::from_str(facts.read(LIVE).ok()?).ok()?;
    let jobs: Vec<Live> = serde_json::from_str(facts.read(JOBS).ok()?).ok()?;
    let (next, mut effects) = decide(carry, &snap, &beads, now_ms);
    let (next, filings, due) = upgrade::turn(&next, config, &snap, &beads, &jobs, now_ms);
    effects.extend(filings);
    Some(Decision {
        effects,
        carry: next,
        next_wake_ms: [next_eol(&snap, now_ms), due].into_iter().flatten().min(),
    })
}

pub struct Decide {
    asks: Vec<Ask>,
}

impl Default for Decide {
    fn default() -> Self {
        Decide {
            asks: vec![
                Ask::read(LIVE, ["list", "--live"].map(Arg::text).to_vec()),
                Ask::read(
                    JOBS,
                    vec![
                        Arg::text("list"),
                        Arg::text("--ids"),
                        Arg::carried("/asking", NO_JOBS), // not a path: a JSON pointer into the carry
                    ],
                ),
            ],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    const ROWS: &'static [Row] = &[Row::Map("ledger"), Row::Map("upgrades"), Row::Field("asking")];

    const TOPICS: &'static [&'static str] = &[ALL_REF_TOPICS];

    const WATCHES: &'static [Watch] = &[Watch::RepoMap];

    fn min_gap_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn period_ms(_: &Config) -> u64 {
        CADENCE_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Config::parse(values.get("SPIRA_UPGRADES")?)
    }

    fn declares(&self) -> &[Ask] {
        &self.asks
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let carry = input.carried;
        let unchanged = || Decision {
            effects: vec![],
            carry: carry.clone(),
            next_wake_ms: None,
        };
        match input.event {
            Event::Woke => Decision {
                effects: vec![Effect::Probe(Request {
                    name: OBSERVE.into(),
                    key: OBSERVE.into(),
                    input: String::new(),
                    deadline_ms: OBSERVE_DEADLINE_MS,
                })],
                ..unchanged()
            },
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == OBSERVE => {
                observed(carry, input.config, body, input.facts, input.now_ms).unwrap_or_else(unchanged)
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(answer),
            } if asked.name == NIX_CHECK => {
                let (next, effects, next_wake_ms) =
                    upgrade::checked(carry, &asked.input, answer, input.now_ms);
                Decision { effects, carry: next, next_wake_ms }
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(id),
            } if asked.name == FILE_BUMP => Decision {
                carry: filed(carry, &asked.input, id),
                ..unchanged()
            },
            Event::Answered {
                asked,
                outcome: Outcome::Failed(why),
            } if asked.name == FILE_BUMP => Decision {
                effects: vec![
                    request(
                        METRICS,
                        format!("{NAME}:refused:{}", input.now_ms),
                        serde_json::to_string(&Metrics {
                            refused: 1,
                            ..Metrics::default()
                        })
                        .unwrap_or_default(),
                        ACT_DEADLINE_MS,
                    ),
                    request(
                        LOG,
                        format!("{NAME}:refused:log:{}", input.now_ms),
                        format!("{COMPONENT}: filing refused — {why}"),
                        ACT_DEADLINE_MS,
                    ),
                ],
                ..unchanged()
            },
            Event::Answered { .. } | Event::Heard { .. } => unchanged(),
        }
    }
}
