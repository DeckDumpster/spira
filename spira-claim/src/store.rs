//! The only I/O: reading the store through the lifecycle service ([`LcClient`],
//! in-process over its socket), and config through spira-config. Every read is bounded in
//! time and in argv size. DESIGN.md §2 "Data in".

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use crate::events::{self, EventRow};
use lifecycle::bead::BeadState;
use spira_store::lc_call::{LcClient, LcError};

use crate::rank::{self, LifecycleRow, ReadyRow};

thread_local! {
    static CLAIM_VIEW_FROM_VIEWS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// `f` with this thread's claim views answered by the process's watched views. For a reader that
/// only counts: the verdict also rests on stops and runes no store key reports, so a held one can
/// be [`store_view::WINDOW_HOLD`] behind them, which a reader that acts must not be.
pub fn claim_view_from_views<T>(f: impl FnOnce() -> T) -> T {
    let before = CLAIM_VIEW_FROM_VIEWS.with(|c| c.replace(true));
    let out = f();
    CLAIM_VIEW_FROM_VIEWS.with(|c| c.set(before));
    out
}

/// Ids per `content events` request and per `plan items --ids` call: keeps the argv bounded.
pub const EVENT_CHUNK: usize = 200;
pub const LIST_CHUNK: usize = 100;

#[derive(Clone)]
pub struct Store {
    /// The lifecycle service: every verb it serves goes here, no process launched.
    pub lc: LcClient,
    /// The `spira-lc` CLI, for the verbs the socket does not serve (`close`, `reopen`).
    pub lc_bin: String,
    pub timeout: Duration,
    /// The process's held lifecycle rows, when it keeps the store's watch.
    pub views: Option<std::sync::Arc<store_view::Projection>>,
    /// Set from raising the readiness alert until a clear of it is taken.
    pub readiness_alert: AlertRaised,
}

/// Shared by every [`Store`] a process makes, so a later pass knows what an earlier one raised.
pub type AlertRaised = std::sync::Arc<std::sync::atomic::AtomicBool>;

fn process_alert() -> AlertRaised {
    static RAISED: std::sync::OnceLock<AlertRaised> = std::sync::OnceLock::new();
    RAISED.get_or_init(AlertRaised::default).clone()
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store")
            .field("lc_socket", &self.lc.is_socket())
            .field("lc_bin", &self.lc_bin)
            .field("timeout", &self.timeout)
            .finish()
    }
}

/// Values from spira.toml through spira-config's ONE DOOR (per Ryan 2026-10-05, one source
/// of config): `spira_config::process::cfg`/`cfg_parse`, `$SPIRA_TOML` resolved once per
/// process — never parsed here, never an env override, never a caller-supplied default.
/// Every field here is a registered key (`spira/conf.d/SPIRA_*`); [`load_config`] reads each
/// one exactly once, at construction, and is the ONLY place in this crate that may.
#[derive(Debug, Clone, Default)]
pub struct Config {
    /// `spira.db` (`SPIRA_DB`) — `None` when declared "" ("no database for this run"). bdq
    /// reads it itself; this copy only gates writes and keys the ready cache.
    pub db: Option<String>,
    pub stack_max_depth: u32,
    #[allow(dead_code)]
    pub submitted_label: String,
    /// `spira.run` — the runtime directory (`unpoison`: ask history, audit log).
    pub run: String,
    /// `spira.scope_label`.
    pub scope_label: String,
    /// `spira.no_loop_label` (conf.d/SPIRA_NO_LOOP_LABEL).
    pub no_loop_label: String,
    /// `spira.queue_wait_label` — one of `rune_exclude`'s shared exclusions.
    pub queue_wait_label: String,
    /// `spira.open_children_label` — ditto.
    pub open_children_label: String,
    /// `spira.runes` (`SPIRA_RUNES`, a list) — the roster override `rune-exclude`/
    /// `rune-ready`/`bulk-ready-by-rune` pass to `spira_config::runes::spira_runes`;
    /// "" means no override (per Ryan 2026-10-05: no direct env read — `roster` used to
    /// read `SPIRA_RUNES` itself).
    pub runes: String,
    /// `SPIRA_INCIDENT_LABEL` — an incident never stacks on a fix that has not landed.
    pub incident_label: String,
    /// The labels that mark an item a repair; read under a bias and to rank a rune's waiting work.
    pub repair_labels: RepairLabels,
    /// `SPIRA_PILGRIM_LABEL` — a pilgrimage never stacks on a fix that has not landed.
    pub pilgrim_label: String,
    /// `SPIRA_SKULD_LABEL` — a Skuld session runs the release and never stacks on a blocker that has not landed.
    pub skuld_label: String,
    /// `SPIRA_QUEUE_DIR` — where each repo's `integrations` record lives; a member it names is not claimable.
    pub queue_dir: String,
    /// `SPIRA_DWARF_BUILD_BASE` — where the build folders whose leases decide whether a repository is full live.
    pub build_base: String,
    /// `SPIRA_DWARF_BUILD_FOLDERS_PER_REPO` — the most build folders one repository may hold leased.
    pub build_ceiling: usize,
    /// `SPIRA_HOME_REPO` — the repository a bead that names none builds in.
    pub home_repo: String,
    /// `SPIRA_LC_STORE_PATH` is set: the control store is where readiness is published.
    pub control_store: bool,
}

/// The labels that mark an item a repair, read from the configuration when asked for: a claim
/// with no bias never asks.
#[derive(Clone)]
pub struct RepairLabels(std::sync::Arc<dyn Fn() -> Result<Vec<String>, String> + Send + Sync>);

impl std::fmt::Debug for RepairLabels {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("RepairLabels")
    }
}

impl Default for RepairLabels {
    fn default() -> Self {
        Self(std::sync::Arc::new(|| {
            Self::KEYS
                .iter()
                .map(|key| spira_config::process::cfg(key))
                .collect()
        }))
    }
}

impl RepairLabels {
    pub const KEYS: [&'static str; 3] = bias_pure::REPAIR_LABEL_KEYS;

    /// The labels as `read` answers, in place of the configuration.
    pub fn answering(
        read: impl Fn() -> Result<Vec<String>, String> + Send + Sync + 'static,
    ) -> Self {
        Self(std::sync::Arc::new(read))
    }

    /// The labels, or the first key that does not resolve, named.
    pub fn get(&self) -> Result<Vec<String>, String> {
        (self.0)()
    }
}

/// Every field of [`Config`], each its own `cfg`/`cfg_parse` call — `Err` names the first
/// key that would not resolve and refuses; the caller (`dispatch`) turns that into
/// `Outcome::cannot_tell` rather than guessing a value for any of the rest.
pub fn load_config() -> Result<Config, String> {
    if let Some(held) = TICK_CONFIG.with(|t| t.borrow().as_ref().and_then(Clone::clone)) {
        return Ok(held);
    }
    let config = read_config()?;
    TICK_CONFIG.with(|t| {
        if let Some(held) = t.borrow_mut().as_mut() {
            *held = Some(config.clone());
        }
    });
    Ok(config)
}

fn read_config() -> Result<Config, String> {
    let db = spira_config::process::cfg("SPIRA_DB")?;
    Ok(Config {
        db: (!db.is_empty()).then_some(db),
        stack_max_depth: spira_config::process::cfg_parse("SPIRA_STACK_MAX_DEPTH")?,
        submitted_label: spira_config::process::cfg("SPIRA_SUBMITTED_LABEL")?,
        run: spira_config::process::cfg("SPIRA_RUN")?,
        scope_label: spira_config::process::cfg("SPIRA_SCOPE_LABEL")?,
        no_loop_label: spira_config::process::cfg("SPIRA_NO_LOOP_LABEL")?,
        queue_wait_label: spira_config::process::cfg("SPIRA_QUEUE_WAIT_LABEL")?,
        open_children_label: spira_config::process::cfg("SPIRA_OPEN_CHILDREN_LABEL")?,
        runes: spira_config::process::cfg("SPIRA_RUNES")?,
        incident_label: spira_config::process::cfg("SPIRA_INCIDENT_LABEL")?,
        repair_labels: RepairLabels::default(),
        pilgrim_label: spira_config::process::cfg("SPIRA_PILGRIM_LABEL")?,
        skuld_label: spira_config::process::cfg("SPIRA_SKULD_LABEL")?,
        queue_dir: spira_config::process::cfg("SPIRA_QUEUE_DIR")?,
        build_base: spira_config::process::cfg(spira_config::build_dir::BASE_ENV)?,
        build_ceiling: spira_config::process::cfg_parse(spira_config::build_dir::CEILING_ENV)?,
        home_repo: spira_config::process::cfg("SPIRA_HOME_REPO")?,
        control_store: !spira_config::process::cfg("SPIRA_LC_STORE_PATH")?.is_empty(),
    })
}

impl Store {
    pub fn new(timeout_s: u64) -> Result<Store, String> {
        let lc_bin = spira_store::lifecycle_row::lc_bin()?;
        let timeout = Duration::from_secs(timeout_s.max(1));
        Ok(Store::of_process(
            LcClient::for_bin(&lc_bin)?.within(timeout),
            lc_bin,
            timeout,
        ))
    }

    /// A store whose requests `lc` answers itself, holding no view of the process's own.
    pub fn answered_by(lc: LcClient, timeout: Duration) -> Store {
        Store {
            lc,
            lc_bin: String::new(),
            timeout,
            views: None,
            readiness_alert: process_alert(),
        }
    }

    /// A store sharing what every other one in this process holds.
    pub(crate) fn of_process(lc: LcClient, lc_bin: String, timeout: Duration) -> Store {
        Store {
            lc,
            lc_bin,
            timeout,
            views: store_view::shared(),
            readiness_alert: process_alert(),
        }
    }

    /// One lifecycle request; any exit code is an answer. `Err` only when there is none.
    pub fn lc_full<S: AsRef<str>>(&self, args: &[S]) -> Result<Ran, String> {
        match self.lc.call(args) {
            Ok(r) => Ok(Ran {
                code: r.code,
                stdout: r.out,
                stderr: r.err,
            }),
            Err(
                LcError::Refused(m)
                | LcError::Fault(m)
                | LcError::ReadEnded(m)
                | LcError::NotRunning(m)
                | LcError::ContentUnreachable(m),
            ) => Err(m),
        }
    }

    /// One lifecycle request's stdout on exit 0, else an error naming its first line of reason.
    pub fn lc_run<S: AsRef<str>>(&self, args: &[S]) -> Result<String, String> {
        let r = self.lc_full(args)?;
        if r.code != 0 {
            return Err(format!("exit {}: {}", r.code, first_reason(&r)));
        }
        Ok(r.stdout)
    }

    /// [`lc_full`](Self::lc_full) with `stdin` as the request body.
    pub fn lc_stdin<S: AsRef<str>>(&self, args: &[S], stdin: &str) -> Result<Ran, String> {
        match self.lc.call_stdin(args, stdin) {
            Ok(r) => Ok(Ran {
                code: r.code,
                stdout: r.out,
                stderr: r.err,
            }),
            Err(
                LcError::Refused(m)
                | LcError::Fault(m)
                | LcError::ReadEnded(m)
                | LcError::NotRunning(m)
                | LcError::ContentUnreachable(m),
            ) => Err(m),
        }
    }

    /// Every folded event for `ids`, one query per [`EVENT_CHUNK`] ids: bd's own rows (its
    /// claim/close/reopen events and the history written before the move) and the facts the
    /// harness has appended to the lifecycle log since.
    pub fn events(&self, ids: &[String]) -> Result<Vec<EventRow>, String> {
        let mut out = Vec::new();
        for chunk in ids.chunks(EVENT_CHUNK) {
            let args = [
                "content".to_string(),
                "events".into(),
                "--id".into(),
                chunk.join(","),
            ];
            let text = self
                .lc_run(&args)
                .map_err(|e| format!("spira-lc content events: {e}"))?;
            out.extend(events::parse_rows(&text)?);
            out.extend(self.facts(chunk)?);
        }
        Ok(out)
    }

    pub fn facts(&self, ids: &[String]) -> Result<Vec<EventRow>, String> {
        let args = [
            "fact".to_string(),
            "list".into(),
            "--ids".into(),
            ids.join(","),
        ];
        let text = self
            .lc_run(&args)
            .map_err(|e| format!("spira-lc fact list: {e}"))?;
        events::parse_rows(&text)
    }

    /// `spira-lc plan <args>`'s `items`, as JSON array text. No `items` is an error, never
    /// zero rows.
    pub fn plan(&self, args: &[&str]) -> Result<String, String> {
        let what = format!("spira-lc plan {}", args.first().unwrap_or(&""));
        let argv: Vec<String> = std::iter::once("plan")
            .chain(args.iter().copied())
            .map(str::to_string)
            .collect();
        let text = self.read_held(&argv).map_err(|e| format!("{what}: {e}"))?;
        let v: serde_json::Value =
            serde_json::from_str(text.trim()).map_err(|e| format!("{what}: not JSON: {e}"))?;
        match v.get("items") {
            Some(items @ serde_json::Value::Array(_)) => Ok(items.to_string()),
            _ => Err(format!("{what}: no items array")),
        }
    }

    /// `spira-lc list-asks`: the open asks, from their control-plane records.
    pub fn open_asks(&self) -> Result<String, String> {
        self.lc_run(&["list-asks"])
            .map_err(|e| format!("spira-lc list-asks: {e}"))
    }

    /// The plan rows of `ids`, every status, chunked.
    pub fn items_by_ids(&self, ids: &[String]) -> Result<Vec<ReadyRow>, String> {
        let mut out = Vec::new();
        for chunk in ids.chunks(LIST_CHUNK) {
            out.extend(rank::parse_ready(&self.plan(&[
                "items",
                "--ids",
                &chunk.join(","),
            ])?)?);
        }
        Ok(out)
    }

    pub fn children(&self, epic: &str) -> Result<Vec<ReadyRow>, String> {
        rank::parse_ready(&self.plan(&["children", "--ids", epic])?)
    }

    /// The lifecycle rows in `states`. Never the whole store: it holds every bead ever.
    pub fn lifecycle_in_states(
        &self,
        states: &[&str],
    ) -> Result<HashMap<String, LifecycleRow>, String> {
        self.lc_list(&["--state", &states.join(",")], true)
    }

    /// The lifecycle rows of exactly `ids`, one `spira-lc list --ids` per [`EVENT_CHUNK`].
    pub fn lifecycle_of(&self, ids: &[String]) -> Result<HashMap<String, LifecycleRow>, String> {
        let mut out = HashMap::new();
        let Some(views) = self.views.as_ref() else {
            for chunk in ids.chunks(EVENT_CHUNK) {
                out.extend(self.lc_list(&["--ids", &chunk.join(",")], false)?);
            }
            return Ok(out);
        };
        let rows = views
            .ids_answer(ids)
            .map_err(|e| format!("spira-lc list: {e}"))?
            .value; // BDQ_READ_CONSIDERED="the held-view door: a projection answer, no bdq"
        out.extend(crate::rank::parse_lifecycle(
            &serde_json::Value::Array(rows).to_string(),
        )?);
        Ok(out)
    }

    /// The claim view of every READY and REWORK bead, answered by the control store from the
    /// lifecycle rows when it is asked.
    pub fn claim_view(&self) -> Result<ClaimView, String> {
        if let Some(held) = TICK.with(|t| t.borrow().as_ref().and_then(Clone::clone)) {
            return Ok(held);
        }
        let view = self.claim_view_asked()?;
        TICK.with(|t| {
            if let Some(held) = t.borrow_mut().as_mut() {
                *held = Some(view.clone());
            }
        });
        Ok(view)
    }

    fn claim_view_asked(&self) -> Result<ClaimView, String> {
        let argv = ["claimable".to_string()];
        let text = if CLAIM_VIEW_FROM_VIEWS.with(std::cell::Cell::get) {
            self.read_held(&argv)
        } else {
            self.lc_run(&argv)
        };
        let text = text.map_err(|e| format!("spira-lc claimable: {e}"))?;
        let v: serde_json::Value = serde_json::from_str(text.trim())
            .map_err(|e| format!("spira-lc claimable: not JSON: {e}"))?;
        let content_error = v
            .get("content_error")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string);
        let beads = v
            .get("beads")
            .and_then(serde_json::Value::as_array)
            .ok_or("spira-lc claimable: no beads array")?;
        let rows =
            serde_json::Value::Array(beads.iter().map(|b| b["row"].clone()).collect()).to_string();
        let mut lifecycle = rank::parse_lifecycle(&rows)?;
        let rows = beads
            .iter()
            .map(|b| {
                let id = b["bead_id"].as_str().ok_or("spira-lc claimable: a bead with no bead_id")?.to_string();
                let word = b["verdict"].as_str().unwrap_or_default();
                let verdict = crate::verdicts::Kind::from_word(word).ok_or_else(|| format!("spira-lc claimable: {id} has the verdict {word:?}, which this build does not know"))?;
                let runes = b["runes"].as_array().map(|r| r.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
                let lifecycle = lifecycle.remove(&id).ok_or_else(|| format!("spira-lc claimable: {id} has no row"))?;
                let content = match b.get("content").filter(|c| !c.is_null()) {
                    Some(c) => Ok(Some(rank::parse_ready(&c.to_string()).map_err(|e| format!("spira-lc claimable: {id}: {e}"))?.remove(0))),
                    None => content_error.clone().map_or(Ok(None), Err),
                };
                let express = rank::express_ids(&serde_json::Value::Array(vec![b["row"].clone()]).to_string())?.contains(&id);
                let ready_but_for_scope = b["ready_but_for_scope"].as_bool().unwrap_or(false);
                let ready_since = [b["row"]["since"].clone(), b["row"]["unheld_at"].clone()]
                    .iter()
                    .filter_map(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok()))
                    .chain(b["claimable_since"].as_str().and_then(crate::ready::rfc3339_epoch))
                    .max();
                Ok(ViewRow { id, verdict, runes, ready_but_for_scope, lifecycle, content, express, ready_since })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let bias = match v.get("bias").filter(|b| !b.is_null()) {
            Some(b) => Some(
                serde_json::from_value(b.clone())
                    .map_err(|e| format!("spira-lc claimable: bias: {e}"))?,
            ),
            None => None,
        };
        let parents = match v.get("parents").filter(|p| !p.is_null()) {
            Some(p) => rank::parse_ready(&p.to_string())
                .map_err(|e| format!("spira-lc claimable: parents: {e}"))?,
            None => Vec::new(),
        };
        Ok(ClaimView {
            rows,
            bias,
            parents: parents.into_iter().map(|r| (r.id.clone(), r)).collect(),
        })
    }

    pub fn express_ids(&self) -> Result<std::collections::BTreeSet<String>, String> {
        Ok(self
            .lc_list(&["--express", "--live"], true)?
            .into_keys()
            .collect())
    }

    /// `list <filter>`: from the held view when `held` and this process keeps one (a stale view
    /// refuses; it never falls through to the store), else from the store.
    fn lc_list(
        &self,
        filter: &[&str],
        held: bool,
    ) -> Result<HashMap<String, LifecycleRow>, String> {
        let argv: Vec<&str> = std::iter::once("list")
            .chain(filter.iter().copied())
            .collect();
        let text = match self
            .views
            .as_ref()
            .filter(|_| held)
            .and_then(|v| v.list_answer(&argv))
        {
            Some(answer) => answer.map_err(|e| format!("spira-lc list: {e}"))?,
            None => self
                .lc_run(&argv)
                .map_err(|e| format!("spira-lc list: {e}"))?,
        };
        crate::rank::parse_lifecycle(&text)
    }

    /// A planning read from the held view when this process keeps one (a stale view refuses),
    /// else from the store.
    fn read_held(&self, argv: &[String]) -> Result<String, String> {
        let words: Vec<&str> = argv.iter().map(String::as_str).collect();
        match self
            .views
            .as_ref()
            .filter(|v| v.watching())
            .and_then(|_| store_view::held_read(&words))
        {
            Some(held) => held.map_err(|e| e.to_string()),
            None => self.lc_run(argv),
        }
    }

    /// The planning plane's watermark, read before the rows it orders.
    pub fn planning_watermark(&self) -> Result<u64, String> {
        let text = self
            .read_held(&["plan".to_string(), "watermark".into()])
            .map_err(|e| format!("spira-lc plan watermark: {e}"))?;
        let v: serde_json::Value = serde_json::from_str(text.trim())
            .map_err(|e| format!("spira-lc plan watermark: not JSON: {e}"))?;
        v["watermark"]
            .as_u64()
            .ok_or_else(|| "spira-lc plan watermark: no watermark".to_string())
    }

    /// The beads that wait on, or descend from, any of `ids`: the sources of the planning
    /// plane's edges into them that block, and its parent-child edges.
    pub fn dependents_of(
        &self,
        ids: &[String],
    ) -> Result<std::collections::BTreeSet<String>, String> {
        let mut out = std::collections::BTreeSet::new();
        for chunk in ids.chunks(LIST_CHUNK) {
            let argv =
                ["plan", "edges", "--ids", &chunk.join(","), "--dependents"].map(String::from);
            let text = self
                .read_held(&argv)
                .map_err(|e| format!("spira-lc plan edges: {e}"))?;
            let v: serde_json::Value = serde_json::from_str(text.trim())
                .map_err(|e| format!("spira-lc plan edges: not JSON: {e}"))?;
            let edges = v
                .get("edges")
                .and_then(serde_json::Value::as_array)
                .ok_or("spira-lc plan edges: no edges array")?;
            for e in edges {
                let kind = e["type"].as_str().unwrap_or("");
                if kind == "parent-child"
                    || spira_config::edges::blocks(spira_config::edges::Edge::Dep(kind))
                {
                    out.extend(e["issue_id"].as_str().map(str::to_string));
                }
            }
        }
        Ok(out)
    }

    /// Hands one readiness pass to the control store.
    pub fn lc_publish_readiness(&self, payload: &str) -> Result<(), String> {
        let r = self
            .lc
            .call_stdin(&["publish-readiness"], payload)
            .map_err(|e| format!("spira-lc publish-readiness: {e}"))?;
        match r.code {
            0 => Ok(()),
            c => Err(format!("spira-lc publish-readiness: exit {c}: {}", r.why())),
        }
    }

    /// Raises the alert for a refused readiness publish; the store counts each return as a flap.
    pub fn alert_readiness_refused(&self, why: &str) -> Result<(), String> {
        let message = format!("readiness not published\n\n{why}");
        // Marked first: a set whose reply was lost may still have landed.
        self.readiness_alert.store(true, Ordering::SeqCst);
        self.lc_verb(
            &[
                "condition",
                "set",
                READINESS_ALERT,
                "--type",
                "Alert",
                "--reason",
                "Firing",
                "--message",
                &message,
                "--status",
                "True",
                "--owner",
                CONDITION_OWNER,
            ],
            &[0],
        )
    }

    /// After an accepted publish: clears the alert if this process raised it or the watched
    /// view shows it firing (another process, or this one before a restart); else sends nothing.
    pub fn settle_readiness_alert(&self) -> Result<(), String> {
        if !self.readiness_alert.load(Ordering::SeqCst) && !self.readiness_alert_held_firing()? {
            return Ok(());
        }
        self.lc_verb(
            &[
                "condition",
                "clear",
                READINESS_ALERT,
                "--reason",
                "Cleared",
                "--message",
                "readiness published again",
                "--owner",
                CONDITION_OWNER,
            ],
            &[0],
        )?;
        self.readiness_alert.store(false, Ordering::SeqCst);
        Ok(())
    }

    /// Only a watched view is asked: it holds the answer until a condition changes, where an
    /// unwatched one would read the store on every pass.
    fn readiness_alert_held_firing(&self) -> Result<bool, String> {
        let Some(views) = self.views.as_ref().filter(|v| v.watching()) else {
            return Ok(false);
        };
        let what = "spira-lc condition list";
        let reply = views
            .answer(&["condition", "list", "--owner", CONDITION_OWNER])
            .map_err(|e| format!("{what}: {e}"))?
            .value;
        if reply.code != 0 {
            return Err(format!("{what}: exit {}: {}", reply.code, reply.why()));
        }
        let v: serde_json::Value =
            serde_json::from_str(reply.out.trim()).map_err(|e| format!("{what}: not JSON: {e}"))?;
        let rows = v["conditions"]
            .as_array()
            .ok_or_else(|| format!("{what}: no conditions array"))?;
        Ok(rows
            .iter()
            .any(|c| c["key"] == READINESS_ALERT && c["status"] == "True"))
    }

    /// The machine's return-to-rework, through the one client of `spira-lc reopen`.
    pub fn lc_reopen(&self, id: &str, cause: &str, actor: &str) -> Result<(), String> {
        spira_store::lifecycle_row::reopen_with(&self.lc_bin, id, cause, actor)
    }

    /// `spira-lc release <id> <actor>`: hand back a claim this caller holds. Only a WORKING
    /// row has a claim to hand back; any other state is left unwritten, because the machine
    /// would refuse the Release and record the refusal on the bead's timeline.
    pub fn release_claim(&self, id: &str, actor: &str) -> Result<(), String> {
        let rows = self.lifecycle_of(&[id.to_string()])?;
        if rows.get(id).is_some_and(|r| r.state == BeadState::Working) {
            return self.lc_verb(&["release", id, actor], &[0, 1, 3]);
        }
        Ok(())
    }

    fn lc_verb(&self, args: &[&str], ok: &[i32]) -> Result<(), String> {
        let r = self.lc_full(args)?;
        if ok.contains(&r.code) {
            return Ok(());
        }
        Err(format!(
            "spira-lc {} exit {}: {}",
            args[0],
            r.code,
            first_reason(&r)
        ))
    }
}

/// The first non-empty line a failed answer gave, stderr first (a socket answer has only stdout).
fn first_reason(r: &Ran) -> &str {
    r.stderr
        .lines()
        .chain(r.stdout.lines())
        .find(|l| !l.trim().is_empty())
        .unwrap_or("no output")
}

thread_local! {
    static TICK: std::cell::RefCell<Option<Option<ClaimView>>> = const { std::cell::RefCell::new(None) };
    static TICK_CONFIG: std::cell::RefCell<Option<Option<Config>>> = const { std::cell::RefCell::new(None) };
}

/// Holds the first claim view and config this thread reads until it is dropped: every verb of
/// one tick answers from one `claimable` call and one read of the config. Not nestable; a tick is one thread's work.
pub struct TickView;

impl TickView {
    pub fn begin() -> TickView {
        TICK.with(|t| *t.borrow_mut() = Some(None));
        TICK_CONFIG.with(|t| *t.borrow_mut() = Some(None));
        TickView
    }

    /// The earliest time after `now` at which a bead of the held view leaves a snooze or a
    /// deferral: the clock alone then changes what is claimable. `now` itself when the view
    /// still calls a bead snoozed whose snooze is over. `None` without a held view.
    pub fn next_due(now: i64) -> Option<i64> {
        TICK.with(|t| {
            let held = t.borrow();
            let rows = held.as_ref()?.as_ref()?;
            let deferred = |r: &ViewRow| {
                r.content
                    .as_ref()
                    .ok()?
                    .as_ref()?
                    .defer_until
                    .as_deref()
                    .and_then(crate::ready::rfc3339_epoch)
            };
            let rows = &rows.rows;
            let overtaken = rows.iter().any(|r| {
                r.verdict == crate::verdicts::Kind::Snoozed && r.lifecycle.snoozed_until.is_none()
            });
            if overtaken {
                return Some(now);
            }
            rows.iter()
                .flat_map(|r| [r.lifecycle.snoozed_until, deferred(r)])
                .flatten()
                .filter(|t| *t > now)
                .min()
        })
    }
}

impl Drop for TickView {
    fn drop(&mut self) {
        TICK.with(|t| *t.borrow_mut() = None);
        TICK_CONFIG.with(|t| *t.borrow_mut() = None);
    }
}

/// The claim view: each READY and REWORK bead's answer, and under a bias the bias and the
/// content of each candidate's parent that is not itself a candidate.
#[derive(Debug, Clone, Default)]
pub struct ClaimView {
    pub rows: Vec<ViewRow>,
    pub bias: Option<spira_store::bias::Bias>,
    pub parents: std::collections::BTreeMap<String, ReadyRow>,
}

/// One bead of the claim view: its verdict, the runes that would take it, and
/// the lifecycle row the view judged it from.
#[derive(Debug, Clone)]
pub struct ViewRow {
    pub id: String,
    pub verdict: crate::verdicts::Kind,
    pub runes: Vec<String>,
    /// An out-of-scope row that nothing but its labels keeps from a claim.
    pub ready_but_for_scope: bool,
    pub lifecycle: LifecycleRow,
    /// The plan row `claimable` carried: what ranking and scope read. `None` is a bead the content store holds no plan row for; an `Err` is a content store that could not be read.
    pub content: Result<Option<ReadyRow>, String>,
    pub express: bool,
    /// The latest of the row's state entry, its last blocker landing and its last hold lifting.
    pub ready_since: Option<i64>,
}

/// The condition key a refused readiness publish raises.
pub const READINESS_ALERT: &str = "claim-readiness-refused";
const CONDITION_OWNER: &str = "claim";

/// What a finished child said: its exit code (-1 when killed by a signal) and both streams.
#[derive(Debug, Clone, Default)]
pub struct Ran {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_store::lc_call::{Reply, Transport};
    use std::sync::{Arc, Mutex};

    /// The lifecycle service as a test double: every request recorded, each answered by `reply`.
    struct Scripted {
        seen: Mutex<Vec<Vec<String>>>,
        reply: fn(&[String]) -> Reply,
    }

    impl Transport for Scripted {
        fn exchange(
            &self,
            argv: &[String],
            stdin: Option<&str>,
            _d: Duration,
        ) -> Result<Reply, String> {
            let mut argv = argv.to_vec();
            argv.extend(stdin.map(|b| format!("stdin={b}")));
            self.seen.lock().unwrap().push(argv.clone());
            Ok((self.reply)(&argv))
        }
    }

    fn store_over(reply: fn(&[String]) -> Reply) -> (Store, Arc<Scripted>) {
        store_over_views(reply, None)
    }

    fn store_over_views(
        reply: fn(&[String]) -> Reply,
        views: Option<Arc<store_view::Projection>>,
    ) -> (Store, Arc<Scripted>) {
        let t = Arc::new(Scripted {
            seen: Mutex::new(Vec::new()),
            reply,
        });
        let st = Store {
            lc: LcClient::over(t.clone(), true),
            lc_bin: "nonexistent/spira-lc".into(),
            timeout: Duration::from_secs(1),
            views,
            readiness_alert: Default::default(),
        };
        (st, t)
    }

    #[test_id(tzof51h)]
    #[test]
    fn lifecycle_reads_and_writes_go_through_the_service_not_a_program() {
        let (st, t) = store_over(|argv| match argv[0].as_str() {
            "list" => Reply {
                code: 0,
                out: r#"[{"bead_id":"sp-a","state":"WORKING","version":1,"holds":[]}]"#.into(),
                err: String::new(),
                read_ended: false,
            },
            "fact" | "list-asks" => Reply {
                code: 0,
                out: "[]".into(),
                err: String::new(),
                read_ended: false,
            },
            _ => Reply {
                code: 0,
                out: String::new(),
                err: String::new(),
                read_ended: false,
            },
        });
        assert!(st
            .lifecycle_of(&["sp-a".into()])
            .unwrap()
            .contains_key("sp-a"));
        assert!(st.facts(&["sp-a".into()]).unwrap().is_empty());
        assert_eq!(st.open_asks().unwrap(), "[]");
        st.release_claim("sp-a", "dwarf-x").unwrap();
        let seen = t.seen.lock().unwrap().clone();
        assert_eq!(seen[0], ["list", "--ids", "sp-a"]);
        assert_eq!(seen[1], ["fact", "list", "--ids", "sp-a"]);
        assert_eq!(seen[2], ["list-asks"]);
        assert_eq!(seen.last().unwrap(), &["release", "sp-a", "dwarf-x"]);
    }

    #[test_id(th74uyk)]
    #[test]
    fn a_store_with_a_loaded_view_answers_state_and_express_reads_without_the_socket() {
        let held = Arc::new(Scripted {
            seen: Mutex::new(Vec::new()),
            reply: |argv| {
                match argv[0].as_str() {
                "rc" => Reply { code: 0, out: r#"{"ok":{"items":[],"list_rev":3}}"#.into(), err: String::new(), read_ended: false },
                _ => Reply { code: 0, out: r#"[{"bead_id":"sp-a","state":"READY","version":1,"holds":[],"express":"1","updated_at":4000000000},{"bead_id":"sp-b","state":"LANDED","version":1,"holds":[],"express":"0","updated_at":4000000000},{"bead_id":"sp-c","state":"REWORK","version":1,"holds":[],"express":"0","updated_at":4000000000}]"#.into(), err: String::new(), read_ended: false },
            }
            },
        });
        let view = Arc::new(store_view::Projection::new(
            LcClient::over(held.clone(), true),
            Duration::from_secs(60),
            Arc::new(std::time::Instant::now),
        ));
        view.load().unwrap();
        let (st, t) = store_over_views(
            |_| Reply {
                code: 0,
                out: "[]".into(),
                err: String::new(),
                read_ended: false,
            },
            Some(view),
        );
        let ready = st.lifecycle_in_states(&["READY", "REWORK"]).unwrap();
        assert_eq!(
            ready
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            ["sp-a".to_string(), "sp-c".to_string()].into()
        );
        assert_eq!(st.express_ids().unwrap(), ["sp-a".to_string()].into());
        assert!(
            t.seen.lock().unwrap().is_empty(),
            "the held view answered: {:?}",
            t.seen.lock().unwrap()
        );
        assert!(st
            .lifecycle_of(&["sp-a".into()])
            .unwrap()
            .contains_key("sp-a"));
        assert!(
            t.seen.lock().unwrap().is_empty(),
            "a held row is not asked of the socket"
        );
        st.lifecycle_of(&["sp-a".into(), "sp-z".into()]).unwrap();
        assert!(
            t.seen.lock().unwrap().is_empty(),
            "the view asks for the id it does not hold, not the store's socket"
        );
        assert_eq!(
            held.seen
                .lock()
                .unwrap()
                .last()
                .map(|a| a.join(" "))
                .as_deref(),
            Some("list --ids sp-z"),
            "only the id the view does not hold is asked"
        );
    }

    #[test_id(tzywfhu)]
    #[test]
    fn a_store_with_no_view_asks_the_socket_for_state_and_express_reads() {
        let (st, t) = store_over(|_| Reply {
            code: 0,
            out: "[]".into(),
            err: String::new(),
            read_ended: false,
        });
        st.lifecycle_in_states(&["READY", "REWORK"]).unwrap();
        st.express_ids().unwrap();
        assert_eq!(
            *t.seen.lock().unwrap(),
            [
                vec!["list", "--state", "READY,REWORK"],
                vec!["list", "--express", "--live"]
            ]
        );
    }

    #[test_id(tqvd8zf)]
    #[test]
    fn a_socket_refusal_names_its_reason_from_stdout() {
        let (st, _) = store_over(|_| Reply {
            code: 3,
            out: "refused: no such bead\n".into(),
            err: String::new(),
            read_ended: false,
        });
        let e = st.lc_run(&["list-asks"]).unwrap_err();
        assert_eq!(e, "exit 3: refused: no such bead");
    }

    #[test_id(t6c6ewd)]
    #[test]
    fn bead_metadata_reads_content_through_the_service() {
        let (st, t) = store_over(|_| Reply {
            code: 0,
            out: r#"[{"id":"sp-a","metadata":{"thrash_tip":"abc"}}]"#.into(),
            err: String::new(),
            read_ended: false,
        });
        assert_eq!(
            crate::counters::bead_metadata(&st, "sp-a", "thrash_tip"),
            "abc"
        );
        assert_eq!(
            t.seen.lock().unwrap()[0],
            ["content", "show", "sp-a", "--long", "--json"]
        );
    }

    #[test_id(trfwsvk)]
    #[test]
    fn events_read_content_events_then_facts_per_chunk_without_spawning_bdq() {
        let (st, t) = store_over(|argv| {
            match (argv[0].as_str(), argv.get(1).map(String::as_str)) {
            ("content", Some("events")) => Reply {
                code: 0,
                out: r#"[{"issue_id":"sp-a","event_type":"claimed","new_value":"d1","created_at":"2026-01-01 00:00:00"},{"issue_id":"sp-a","event_type":"closed","new_value":"","created_at":"2026-01-02 00:00:00"}]"#.into(),
                err: String::new(), read_ended: false
            },
            ("fact", Some("list")) => Reply { code: 0, out: r#"[{"issue_id":"sp-a","event_type":"requeued","new_value":"x","created_at":"2026-01-03 00:00:00"}]"#.into(), err: String::new(), read_ended: false },
            _ => Reply { code: 0, out: "[]".into(), err: String::new(), read_ended: false },
        }
        });
        assert_eq!(st.events(&["sp-a".into()]).unwrap().len(), 3);
        assert_eq!(
            *t.seen.lock().unwrap(),
            vec![
                vec!["content", "events", "--id", "sp-a"],
                vec!["fact", "list", "--ids", "sp-a"]
            ]
        );
        t.seen.lock().unwrap().clear();
        let ids: Vec<String> = (0..EVENT_CHUNK + 1).map(|i| format!("sp-{i}")).collect();
        st.events(&ids).unwrap();
        let seen = t.seen.lock().unwrap();
        let shape: Vec<(&str, usize)> = seen
            .iter()
            .map(|a| (a[0].as_str(), a[a.len() - 1].split(',').count()))
            .collect();
        assert_eq!(
            shape,
            vec![("content", 200), ("fact", 200), ("content", 1), ("fact", 1)]
        );
    }

    #[test_id(tn4k978)]
    #[test]
    fn events_surface_a_failed_content_events_read_as_err() {
        let (st, _t) = store_over(|_| Reply {
            code: 1,
            out: String::new(),
            err: "boom".into(),
            read_ended: false,
        });
        assert!(st.events(&["sp-a".into()]).is_err());
    }
}
