//! One module per subcommand family. Every operation returns the process exit code and
//! writes only through the ports in `World` (DESIGN.md §2.2).

pub mod batch;
pub mod deploy;
pub mod forge_batch;
pub mod hand_land;
pub mod helpers;
mod in_force;
pub mod integrate;
pub mod land;
pub mod lease;
pub mod mend;
mod own_gate;
pub mod publish;
pub mod rebase;
pub mod reconcile;
pub mod revert;
pub mod round;
mod round_exec;
mod round_files;
mod round_rerun;
pub mod simple;
pub mod stage;
pub mod transition;
pub mod verdict;

use spira_store::lc_call::REFUSED;
use std::path::{Path, PathBuf};

use crate::cli::Text;
use crate::lock::{self, Acquire, Guard};
use crate::ports::{RepoCtx, Settings, World};

pub const OK: i32 = 0;
pub const FAIL: i32 = 1;
pub const USAGE: i32 = 2;
/// land-local's exit when the landing is recorded but its release was not activated.
pub const DEPLOY_FAULT: i32 = 3;
/// `land-local`'s exit when it refuses to land under an open round: nothing changed.
pub const ROUND_OPEN: i32 = 3;
/// Any verb's exit when another queue operation holds the repo's lock past the wait: try again.
pub const LOCK_BUSY: i32 = 6;
/// `round land`'s exit when the round is stacked on a round that has not landed: it waits.
pub const LAND_STACKED: i32 = 7;
/// `round land`'s exit when the round's base can no longer become the landing ref: cut it again.
pub const LAND_BASE_MOVED: i32 = 8;
/// `land-local`'s and `round land`'s exit when the release built from the head failed `release build` or `release verify`: nothing landed.
pub const LAND_RELEASE_REFUSED: i32 = 9;
/// `land-local`'s and `round land`'s exit when `release verify` failed for a cause outside the head: nothing landed, and the same head is worth landing again.
pub const LAND_RELEASE_UNANSWERED: i32 = 10;
/// `batch open` failed at a forge that answers, so the same batch would meet it again.
pub const OPEN_REFUSED: i32 = 11;

/// Resolved settings plus the named (or home) repository.
pub struct Ctx {
    pub s: Settings,
    pub r: RepoCtx,
}

impl Ctx {
    pub fn queue_file(&self, name: &str) -> PathBuf {
        self.s.queue_dir.join(&self.r.name).join(name)
    }
}

/// Resolve through seam R1; a failure of the seam itself is reported and is exit 1.
pub fn resolve(w: &World, label: &str, repo: Option<&str>) -> Result<Ctx, i32> {
    match w.lib.context(repo) {
        Ok((s, r)) => Ok(Ctx { s, r }),
        Err(e) => {
            w.err(format!(
                "queue {label}: cannot resolve the harness configuration: {e}"
            ));
            Err(FAIL)
        }
    }
}

/// The repository's checkout, or "no such repo" (exit 1).
pub fn repo_path(w: &World, label: &str, c: &Ctx) -> Result<PathBuf, i32> {
    match &c.r.path {
        Some(p) => Ok(p.clone()),
        None => {
            w.err(format!("queue {label}: no such repo: {}", c.r.name));
            Err(FAIL)
        }
    }
}

/// spira-lc is the only record: an unreachable machine is a loud refusal before anything
/// changes.
pub fn require_lc(w: &World, label: &str) -> Result<(), i32> {
    let why = if w.lc.available() {
        w.lc.probe().err()
    } else {
        Some("no spira-lc program".into())
    };
    match why {
        None => Ok(()),
        Some(e) => {
            w.err(format!(
                "queue {label}: spira-lc is unreachable ({e}) — refused, nothing changed; fix the lifecycle machine"
            ));
            Err(FAIL)
        }
    }
}

/// Ask spira-lc for the batch's fresh (state, version) and run `f` against it; rc 1 with no
/// output when the batch row does not exist there.
pub fn lc_cas<F>(w: &World, batch_id: &str, f: F) -> Result<(), (i32, String)>
where
    F: FnOnce(&str, &str) -> Result<(), (i32, String)>,
{
    if !w.lc.available() {
        return Err((2, "no spira-lc program".into()));
    }
    match w.lc.batch_state(batch_id) {
        Some((state, version)) if !state.is_empty() => f(&state, &version),
        _ => Err((1, format!("spira-lc has no readable lifecycle row for batch {batch_id} (show-batch returned none)"))),
    }
}

const DEADLINE_TRIES: u32 = 3;

fn timed_out(e: &(i32, String)) -> bool {
    e.0 == 2
}

/// `lc_cas` that survives a deadline: a write that answered "cannot tell" may have landed, so
/// each retry re-reads the row first and `applied(state)` says whether the first try took.
pub fn lc_cas_settled<F, A>(
    w: &World,
    batch_id: &str,
    f: F,
    applied: A,
) -> Result<(), (i32, String)>
where
    F: Fn(&str, &str) -> Result<(), (i32, String)>,
    A: Fn(&World) -> bool,
{
    let mut last = Err((2, "no attempt".to_string()));
    for attempt in 0..DEADLINE_TRIES {
        if attempt > 0 {
            w.clock.sleep(u64::from(attempt));
            if applied(w) {
                return Ok(());
            }
        }
        last = lc_cas(w, batch_id, &f);
        match &last {
            Err(e) if timed_out(e) => continue,
            Err(_) if attempt > 0 && applied(w) => return Ok(()),
            _ => break,
        }
    }
    last
}

/// A batch write that did not settle may have left members IN_DELIVERY behind a batch that is
/// gone or never readable; the sweep returns them whether or not the batch row exists.
pub fn converge_orphans(w: &World) {
    if !w.lc.available() {
        return;
    }
    let mut last = Ok(String::new());
    for attempt in 0..DEADLINE_TRIES {
        if attempt > 0 {
            w.clock.sleep(u64::from(attempt));
        }
        last = w.lc.requeue_orphans("queue", &|repo, batch| {
            w.scripts.round_legs_live(repo, batch)
        });
        if !matches!(&last, Err(e) if timed_out(e)) {
            break;
        }
    }
    if let Err((rc, out)) = last {
        w.err(format!(
            "queue: orphan sweep did not complete (rc={rc}): {out}"
        ));
    }
}

pub(super) fn batch_abandoned(w: &World, batch_id: &str) -> bool {
    matches!(w.lc.batch_state(batch_id), Some((s, _)) if matches!(s.as_str(), "ABANDONED" | "DISCARDED"))
}

/// An abandon already recorded is the abandon done: a terminal row answers success.
pub fn lc_abandon(
    w: &World,
    batch_id: &str,
    actor: &str,
    reason: &str,
) -> Result<(), (i32, String)> {
    lc_abandon_charging(w, batch_id, actor, reason, true)
}

/// [`lc_abandon`]; with `charged` false the round's last red is carried out by no member.
pub fn lc_abandon_charging(
    w: &World,
    batch_id: &str,
    actor: &str,
    reason: &str,
    charged: bool,
) -> Result<(), (i32, String)> {
    if w.lc.available() && batch_abandoned(w, batch_id) {
        return Ok(());
    }
    let answer = lc_cas_settled(
        w,
        batch_id,
        |s, v| {
            if charged {
                w.lc.abandon_batch(batch_id, s, v, actor, reason)
            } else {
                w.lc.abandon_batch_uncharged(batch_id, s, v, actor, reason)
            }
        },
        |w| batch_abandoned(w, batch_id),
    )
    .inspect_err(|_| converge_orphans(w));
    match answer {
        Err(_) if batch_abandoned(w, batch_id) => Ok(()),
        r => r,
    }
}

pub fn lc_eject_member(
    w: &World,
    batch_id: &str,
    bead: &str,
    actor: &str,
    reason: &str,
) -> Result<(), (i32, String)> {
    lc_eject_member_as(w, batch_id, bead, actor, reason, false)
}

/// `known_red` marks the eject of a red already known at the member's tip, the one the
/// lifecycle accepts while a local pass runs.
pub fn lc_eject_member_as(
    w: &World,
    batch_id: &str,
    bead: &str,
    actor: &str,
    reason: &str,
    known_red: bool,
) -> Result<(), (i32, String)> {
    lc_cas_settled(
        w,
        batch_id,
        |s, v| {
            w.lc.eject_member(batch_id, bead, s, v, actor, reason, known_red)
        },
        |w| matches!(w.lc.bead_row(bead), Some(r) if r.state != "IN_DELIVERY"),
    )
    .inspect_err(|(rc, _)| {
        // A refusal is left as it stands: a sweep would requeue members of a batch still running.
        if *rc != REFUSED {
            converge_orphans(w);
        }
    })
}

/// The acting identity: SPIRA_QUEUE_ACTOR, BEADS_ACTOR, dwarf-$SPIRA_DWARF, USER, unknown.
pub fn actor(w: &World) -> String {
    w.var("SPIRA_QUEUE_ACTOR")
        .or_else(|| w.var("BEADS_ACTOR"))
        .or_else(|| w.var("SPIRA_DWARF").map(|a| format!("dwarf-{a}")))
        .or_else(|| w.var("USER"))
        .unwrap_or_else(|| "unknown".into())
}

/// The czar fence: a czar session with a class set runs czar-fence.sh first.
pub fn czar_ok(w: &World) -> bool {
    if w.var("SPIRA_RUNE").as_deref() == Some("czar") {
        if let Some(class) = w.var("SPIRA_CZAR_CLASS") {
            if let Err(e) = crate::ident::check("czar class", &class) {
                w.err(format!("queue: {e}"));
                return false;
            }
            return w.scripts.czar_fence(&class);
        }
    }
    true
}

/// Take the repo's queue lock, waiting up to SPIRA_QUEUE_LOCK_WAIT seconds, or print queue.sh's
/// refusal naming the recorded holder. `held_by_caller` is SPIRA_QUEUE_LOCK_HELD=1 (land-local,
/// publish, rollback-local only).
pub fn take_lock(w: &World, label: &str, c: &Ctx, busy_suffix: &str) -> Result<Option<Guard>, i32> {
    let mut waited = 0;
    loop {
        match lock::try_lock_as(&c.s.queue_dir, &c.r.name, label) {
            Acquire::Held(g) => return Ok(Some(g)),
            Acquire::Busy if waited < c.s.verdict.lock_wait => {
                w.clock.sleep(1);
                waited += 1;
            }
            Acquire::Busy => {
                let held = lock::holder(&c.s.queue_dir, &c.r.name);
                let held = if held.is_empty() {
                    "holder not recorded".to_string()
                } else {
                    held
                };
                w.err(format!(
                    "queue {label}: another queue operation holds the lock for {}{busy_suffix} (waited {waited}s; {held})",
                    c.r.name
                ));
                return Err(LOCK_BUSY);
            }
            Acquire::Unopenable => {
                w.err(format!(
                    "queue {label}: cannot open lock file for {}",
                    c.r.name
                ));
                return Err(FAIL);
            }
        }
    }
}

pub fn lock_held_by_caller(w: &World) -> bool {
    w.env.var("SPIRA_QUEUE_LOCK_HELD").as_deref() == Some("1")
}

/// A Concierge claim binds every actor but the Concierge.
pub fn concierge_claimed(owner: &str, actor: &str) -> bool {
    owner == "concierge" && actor != "concierge"
}

/// queue_owner_refused: refused (message printed) when the batch is concierge-owned and
/// the actor is not the concierge, unless SPIRA_QUEUE_OWNER_OVERRIDE=1.
pub fn owner_refused(w: &World, owner: &str, actor: &str, label: &str) -> bool {
    if !claim_binds(w, owner, actor) {
        return false;
    }
    w.err(format!("{label}: refused — this batch is claimed by concierge; override with SPIRA_QUEUE_OWNER_OVERRIDE=1"));
    true
}

/// A Concierge claim that binds this actor, the override aside; prints nothing.
pub fn claim_binds(w: &World, owner: &str, actor: &str) -> bool {
    w.env.var("SPIRA_QUEUE_OWNER_OVERRIDE").as_deref() != Some("1")
        && concierge_claimed(owner, actor)
}

/// The text a `--reason`/`--members` option named: argv, a file, or stdin.
pub fn read_text(w: &World, t: &Text) -> Result<String, String> {
    match t {
        Text::None => Ok(String::new()),
        Text::Arg(s) => Ok(s.clone()),
        Text::File(p) => w.env.read_file(p),
        Text::Stdin => w.env.read_stdin(),
    }
}

/// The statute check on an eject's reason: the line to record with it, or the refusal. An
/// unresolvable or unreadable registry refuses; only an empty key is inert.
pub fn statute_gate(w: &World, label: &str, reason: &str) -> Result<Option<String>, i32> {
    let refuse = |m: String| {
        w.err(format!("queue {label}: refusing: {m}"));
        Err(FAIL)
    };
    let path = match w.env.config("SPIRA_STATUTE_GUARDS") {
        Ok(p) => p,
        Err(e) => return refuse(e),
    };
    if path.is_empty() {
        return Ok(None);
    }
    let registry = match w.env.read_file(Path::new(&path)) {
        Ok(r) => r,
        Err(e) => return refuse(format!("cannot read the statute registry {path}: {e}")),
    };
    match bead::statute::gate(&registry, reason, w.var(bead::statute::OVERRIDE_ENV)) {
        Ok(Some(a)) => {
            w.err(a.shown.trim_end());
            Ok(Some(a.line))
        }
        Ok(None) => Ok(None),
        Err(m) => refuse(m),
    }
}

/// Validate identifiers before any of them reaches an argv (DESIGN.md §5).
pub fn idents(w: &World, label: &str, pairs: &[(&str, &str)]) -> Result<(), i32> {
    for (k, v) in pairs {
        if let Err(e) = crate::ident::check(k, v) {
            w.err(format!("queue {label}: {e} — refused"));
            return Err(FAIL);
        }
    }
    Ok(())
}

/// Append one line to `$SPIRA_RUN/landing.log`, best-effort (as `>> … || true`).
pub fn landing_log(run: &Path, line: &str) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(run.join("landing.log"))
    {
        let _ = writeln!(f, "{line}");
    }
}

/// The rotated `landing.log.N` files under `run`, oldest first.
pub fn landing_log_rotated(run: &Path) -> Vec<PathBuf> {
    let mut found: Vec<(u64, PathBuf)> = std::fs::read_dir(run)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let n = e
                .file_name()
                .to_str()?
                .strip_prefix("landing.log.")?
                .parse::<u64>()
                .ok()?;
            Some((n, e.path()))
        })
        .collect();
    found.sort_by_key(|(n, _)| std::cmp::Reverse(*n));
    found.into_iter().map(|(_, p)| p).collect()
}

/// Count `e` in the store's stats record. A failed write is said, never fatal to the act counted.
pub fn record_stat(w: &World, e: &crate::stats::Event) {
    if let Err(why) = w.lc.record_stat(e) {
        w.err(format!("queue: the stats record did not take {e:?}: {why}"));
    }
}

/// Rename the live log to `.1` once it holds `cap_bytes`, shifting the older files up and deleting
/// those past `keep` files in all (the live one counts). Whether it rotated.
pub fn rotate_landing_log(run: &Path, cap_bytes: u64, keep: usize) -> std::io::Result<bool> {
    let live = run.join("landing.log");
    if std::fs::metadata(&live)?.len() < cap_bytes {
        return Ok(false);
    }
    let numbered = |n: u64| run.join(format!("landing.log.{n}"));
    let number = |p: &Path| {
        p.extension()
            .and_then(|e| e.to_str())
            .and_then(|e| e.parse::<u64>().ok())
    };
    for old in landing_log_rotated(run).iter() {
        if let Some(n) = number(old) {
            std::fs::rename(old, numbered(n + 1))?;
        }
    }
    std::fs::rename(&live, numbered(1))?;
    for old in landing_log_rotated(run) {
        if number(&old).is_some_and(|n| n as usize >= keep.max(1)) {
            let _ = std::fs::remove_file(old);
        }
    }
    Ok(true)
}

const COLLECTOR_KEY: &str = "SPIRA_OTEL_COLLECTOR_ENDPOINT";

/// One round event: its `QUEUE ROUND-<KIND>` line in landing.log and its OTLP record, both naming the actor,
/// then its retained `round/` topic.
/// `fields` keep their order in the line, so the free-text `reason` goes last.
pub fn round_event(
    w: &World,
    run: &Path,
    kind: &str,
    repo: &str,
    batch: &str,
    by: &str,
    fields: &[(&str, String)],
) {
    let now = w.clock.now();
    let rest: String = fields.iter().map(|(k, v)| format!(" {k}={v}")).collect();
    landing_log(
        run,
        &format!(
            "QUEUE ROUND-{} {now} repo={repo} batch={batch} by={by}{rest}",
            kind.to_uppercase()
        ),
    );
    let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(now);
    let endpoint = w.env.config(COLLECTOR_KEY).unwrap_or_default();
    spira_otel::rounds::emit(&endpoint, "queue", kind, repo, batch, by, fields, at);
    let event = crate::round_bus::payload(kind, by, now, fields);
    w.rounds
        .announce(run, repo, batch, kind, event, &|repo| open_ids(w, repo));
}

/// `act`, which may move `refname` by a script or a git command that does not say where to.
pub(super) fn saying<T>(
    w: &World,
    repo: &str,
    path: &Path,
    refname: &str,
    act: impl FnOnce() -> T,
) -> T {
    w.refs
        .around(repo, refname, || w.git.rev_parse(path, refname), act)
}

/// A fetch of `branch`, said on its remote-tracking ref.
pub(super) fn fetch(
    w: &World,
    repo: &str,
    path: &Path,
    remote: &str,
    branch: &str,
) -> Result<(), String> {
    let refname = format!("refs/remotes/{remote}/{branch}");
    saying(w, repo, path, &refname, || {
        w.git.fetch(path, remote, branch)
    })
}

/// A push of `spec`, said on the remote-tracking ref it updates.
pub(super) fn push(w: &World, repo: &str, path: &Path, remote: &str, spec: &str) -> bool {
    let to = spec.rsplit(':').next().unwrap_or(spec);
    let refname = format!(
        "refs/remotes/{remote}/{}",
        to.strip_prefix("refs/heads/").unwrap_or(to)
    );
    saying(w, repo, path, &refname, || w.lib.push(path, remote, spec))
}

/// A delete of local `branch`, clearing its `ref/` topic when `delete` answers that it is gone.
pub(super) fn deleting(w: &World, repo: &str, branch: &str, delete: impl FnOnce() -> bool) -> bool {
    w.refs
        .deleting(repo, &format!("refs/heads/{branch}"), delete)
}

/// Deletes `branch` on `remote`, clearing the remote-tracking ref's topic once the forge took it.
pub(super) fn delete_remote(
    w: &World,
    repo: &str,
    path: &Path,
    remote: &str,
    branch: &str,
) -> bool {
    w.refs
        .deleting(repo, &format!("refs/remotes/{remote}/{branch}"), || {
            w.lib.push(path, remote, &format!(":refs/heads/{branch}"))
        })
}

/// The `update_ref` port, saying the move on `ref/<repo>/<refname>` once it has happened.
pub(super) fn move_ref(
    w: &World,
    repo: &str,
    path: &Path,
    refname: &str,
    new: &str,
    old: Option<&str>,
) -> bool {
    let was = old
        .map(str::to_string)
        .or_else(|| w.git.rev_parse(path, refname));
    if !w.git.update_ref(path, refname, new, old) {
        return false;
    }
    w.refs.moved(repo, refname, was.as_deref(), new);
    true
}

fn open_ids(w: &World, repo: &str) -> Result<Vec<String>, String> {
    Ok(w.lc.open_batches(repo)?.into_iter().map(|b| b.id).collect())
}

/// The retained `round/` topic's ending for a round that closes with no [`round_event`]. It
/// writes no landing.log line.
pub fn round_closed(
    w: &World,
    run: &Path,
    kind: &str,
    repo: &str,
    batch: &str,
    by: &str,
    reason: &str,
) {
    let event =
        crate::round_bus::payload(kind, by, w.clock.now(), &[("reason", reason.to_string())]);
    w.rounds
        .close(run, repo, batch, kind, event, &|repo| open_ids(w, repo));
}

/// A bead title for a PR body line, cut to 120 characters (queue.sh's python).
pub fn title_line(rows: &[crate::model::BeadRow], id: &str) -> String {
    let t = rows
        .iter()
        .find(|r| r.id == id)
        .and_then(|r| r.title.clone())
        .unwrap_or_default();
    if t.is_empty() {
        "(title unavailable)".into()
    } else {
        t.chars().take(120).collect()
    }
}
