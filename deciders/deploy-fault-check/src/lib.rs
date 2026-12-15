//! DEPLOY FAULT: a landing whose release deploy failed leaves a marker naming its head. While it
//! stands the landed work is not in force: alarm, and retry at most once per interval. A marker the
//! release in force already carries is cleared, a retry that failed is not repeated on unchanged
//! inputs, and a pass that cannot tell whether the release in force carries the head retries nothing.

use std::collections::BTreeMap;

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{request, DEPLOY};
use crate::sentinel_wire::{heard, read, Alarm, Heard, ALARM, EVERY_MS};

pub const NAME: &str = "deploy-fault-check";
/// The message that asks for every queue repository's deploy-fault marker and what it stands against.
pub const READ: &str = "source-disk.deploy.faults";
const PREFIX: &str = "incident:deploy-fault:";

/// The deploy faults as the source read them, and the limits the retries run under.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Seen {
    pub repos: Vec<Repo>,
    /// The host pressure band a `manager_timed_out` redrive waits on.
    pub band: BandRead,
    pub retry_secs: i64,
    pub build_timeout_secs: u64,
    pub release_bin: String,
    /// The release store, when the box names one.
    pub releases: Option<String>,
    pub noted: Vec<String>,
}

/// One queue repository directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    pub name: String,
    pub dir: String,
    pub marker: Marker,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Marker {
    Absent,
    /// A marker that is there but says nothing either way, and why.
    Unread(String),
    Fault(Box<Fault>),
}

/// Why the release machine rolled the head's activation back, when a redrive can clear it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// A read through the new release could not reach the store.
    StoreCannotTell,
    /// The user manager's daemon-reload hit its call limit.
    ManagerTimedOut,
}

impl Cause {
    pub fn parse(s: &str) -> Option<Cause> {
        match s {
            "store_cannot_tell" => Some(Cause::StoreCannotTell),
            "manager_timed_out" => Some(Cause::ManagerTimedOut),
            _ => None,
        }
    }
}

/// The host pressure band as the runtime recorded it, or why it could not be read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BandRead {
    Band(Band),
    Unreadable(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Band {
    pub cpu: f64,
    pub io: f64,
    pub cpu_over: bool,
    pub io_over: bool,
}

impl Band {
    fn clear(&self) -> bool {
        !self.cpu_over && !self.io_over
    }
}

/// Why a `manager_timed_out` redrive is not asked on this pass; none when the band reads clear.
fn band_wait(band: &BandRead) -> Option<String> {
    match band {
        BandRead::Band(b) if b.clear() => None,
        BandRead::Band(b) => Some(format!(
            "not activated: the redrive waits for host pressure to clear (cpu {} avg300{}, io {} avg300{})",
            b.cpu,
            if b.cpu_over { " over its line" } else { "" },
            b.io,
            if b.io_over { " over its line" } else { "" },
        )),
        BandRead::Unreadable(why) => Some(format!(
            "not activated: the redrive waits for the host pressure band, which could not be read: {why}"
        )),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    /// The cause the release state records for the head's rollback.
    pub cause: Option<Cause>,
    pub head: String,
    pub why: String,
    /// The marker's path.
    pub path: String,
    /// The retry stamp's text; empty when there is none.
    pub stamp: String,
    /// Whether the head's release is built in the store.
    pub built: bool,
    /// The binary a retry runs: the head's own when built, else the release binary.
    pub runs: String,
    pub spec: String,
    /// The digest of what an attempt runs against.
    pub identity: String,
    pub checkout: Result<String, String>,
    pub standing: Standing,
    /// The first unit the head's rollback failed on too that is not active, with its state.
    pub waiting: Option<(String, String)>,
    /// A live unit carrying an activation of the head.
    pub live: Option<String>,
    /// The release an activation or rollback is running for now, the head or another.
    pub activating: Option<String>,
}

/// Where a fault stands against the release in force.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The release in force already carries the head: how.
    Carried(String),
    Behind {
        current: String,
        state: String,
        repo: String,
    },
    /// Why it cannot be told.
    Cannot(String),
}

/// The `sentinel-pass.deploy` request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Act {
    Retry(Box<Retry>),
    /// The marker (while it names `head`), the retry stamp and the blind file removed.
    Clear {
        name: String,
        dir: String,
        head: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Retry {
    pub name: String,
    pub dir: String,
    pub head: String,
    /// Epoch seconds, as the stamp records the attempt.
    pub at: i64,
    pub identity: String,
    pub release_bin: String,
    pub build_timeout_secs: u64,
    /// The release store when the head's release is built in it: activated, else rebuilt.
    pub releases: Option<String>,
    pub current: String,
    pub state: String,
    pub repo: String,
    pub host_fault: bool,
    pub cause: Option<Cause>,
    /// What the answer's alarm says.
    pub why: String,
    pub path: String,
    pub checkout: Result<String, String>,
    pub spec: String,
    pub runs: String,
    pub held: bool,
}

impl Retry {
    /// Whether the rolled-back head is activated again in a unit of its own.
    pub fn redrive(&self) -> bool {
        self.host_fault || self.cause.is_some()
    }
}

/// How a retry ended, as the runner answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    /// The head's release is active: the marker is obsolete.
    Activated(String),
    /// A build or activation ran and failed.
    Failed(String),
    Not(String),
}

/// What the check keeps between turns.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// Per repository, the head and reason last said for a fault whose standing could not be told.
    pub blind: BTreeMap<String, String>,
    /// Raises that replace a held alarm, sent once its clear is answered.
    pub after_clear: BTreeMap<String, Alarm>,
}

pub fn retry_due(last: Option<i64>, now: i64, retry_secs: i64) -> bool {
    last.is_none_or(|t| now - t >= retry_secs)
}

/// The retry stamp: `<head> <epoch>`. A stamp for another head, or a bare epoch, is no attempt at
/// this one.
fn last_attempt(stamp: &str, head: &str) -> Option<i64> {
    let mut w = stamp.split_whitespace();
    match (w.next(), w.next()) {
        (Some(h), Some(t)) if h == head => t.parse().ok(),
        _ => None,
    }
}

/// The failure the stamp holds for `head` under `identity`: its lines after `<head> <epoch>`.
fn failed_under<'a>(stamp: &'a str, head: &str, identity: &str) -> Option<&'a str> {
    last_attempt(stamp, head)?;
    let mut lines = stamp.splitn(3, '\n').skip(1);
    (lines.next() == Some(identity)).then(|| lines.next().unwrap_or(""))
}

fn refused(release_bin: &str, spec: &str, runs: &str, failure: &str) -> String {
    let own = if runs == release_bin {
        String::new()
    } else {
        format!(" or {runs}")
    };
    format!("{failure}. The retry is refused until an input changes: the release binary {release_bin}{own}, or the configuration {spec}")
}

const UNDO_MARK: &str = "UNDO INCOMPLETE:";

/// The units that failed to restart on the new release and again, in the undo, on the previous
/// one. The same failure on both releases is the host's, not the release's.
pub fn host_failed_units(why: &str) -> Vec<String> {
    let Some((activation, undo)) = why.split_once(UNDO_MARK) else {
        return Vec::new();
    };
    let mut units: Vec<String> = Vec::new();
    let mut rest = undo;
    while let Some((before, after)) = rest.split_once(" on the previous release:") {
        if let Some(unit) = before
            .rsplit_once("restart ")
            .map(|(_, u)| u.trim())
            .filter(|u| !u.is_empty() && !u.contains(char::is_whitespace))
        {
            if activation.contains(&format!("{unit}: restart failed:"))
                && !units.iter().any(|x| x == unit)
            {
                units.push(unit.to_string());
            }
        }
        rest = after;
    }
    units
}

/// The first failed-unit segment of a fault's `why` (`<unit>.service: ...`), else `why` cut short.
fn first_failure(why: &str) -> String {
    why.split(" | ")
        .map(str::trim)
        .find(|seg| {
            seg.split_once(": ").is_some_and(|(t, _)| {
                !t.contains(char::is_whitespace)
                    && (t.ends_with(".service") || t.ends_with(".timer"))
            })
        })
        .map_or_else(|| why.chars().take(200).collect(), str::to_string)
}

fn reference(name: &str, head: &str) -> String {
    format!("{PREFIX}{name}:{head}")
}

/// The alarm a standing fault raises, with the last attempt's text.
fn alarm(
    name: &str,
    head: &str,
    why: &str,
    path: &str,
    checkout: &Result<String, String>,
    retried: &str,
) -> Alarm {
    let short: String = head.chars().take(12).collect();
    let title = format!(
        "LAND DEPLOY FAULT: {name} release {short} not activated — {}",
        first_failure(why)
    );
    let checkout = checkout
        .clone()
        .unwrap_or_else(|_| format!("<checkout of {name}>"));
    let body = format!(
        "{head} landed on {name} but its release was not activated: {why}\n\nCurrent is untouched, so the landed work is not in force. Last attempt: {retried}.\n\nThe marker {path} clears when the release in force contains {head}, or when this check activates {head}'s accepted release; to retry by hand: `release build {head} --repo {checkout}` then `release verify {head}` and `release activate {head}`.\n"
    );
    Alarm::raise(&title, &body, 1, &reference(name, head), "deploy-fault")
}

/// A raise that replaces the held alarm under its reference: the intake drops the body of a
/// reference it already holds, so the held one is cleared first and this is raised on its answer.
fn afresh(raise: Alarm, held: bool, state: &mut State, now_ms: u64, out: &mut Vec<Effect>) {
    let Alarm::Raise { reference, .. } = &raise else {
        return;
    };
    if held {
        out.push(
            Alarm::Clear {
                references: vec![reference.clone()],
            }
            .effect(now_ms),
        );
        state.after_clear.insert(reference.clone(), raise);
    } else {
        out.push(raise.effect(now_ms));
    }
}

impl Act {
    pub fn effect(&self, now_ms: u64) -> Effect {
        match self {
            Act::Clear { name, head, .. } => {
                request(DEPLOY, &format!("clear:{name}:{head}"), self, now_ms)
            }
            Act::Retry(r) => {
                let mut asked = request(
                    DEPLOY,
                    &format!("retry:{}:{}", r.name, r.head),
                    self,
                    now_ms,
                );
                if let Effect::Request(q) = &mut asked {
                    q.deadline_ms = (r.build_timeout_secs + 60) * 1000;
                }
                asked
            }
        }
    }
}

fn band_wait_of(cause: Option<Cause>, band: &BandRead) -> Option<String> {
    (cause == Some(Cause::ManagerTimedOut))
        .then(|| band_wait(band))
        .flatten()
}

/// What one fault asks for this turn; whether it still stands.
fn fault(
    seen: &Seen,
    repo: &Repo,
    f: &Fault,
    state: &mut State,
    now_ms: u64,
) -> (Vec<Effect>, bool) {
    let now = (now_ms / 1000) as i64;
    let (name, head) = (&repo.name, &f.head);
    let reference = reference(name, head);
    let held = seen.noted.contains(&reference);
    let raise = |retried: &str| alarm(name, head, &f.why, &f.path, &f.checkout, retried);
    let mut out = vec![];
    let (current, fault_state, checkout) = match &f.standing {
        Standing::Cannot(cannot) => {
            let said = format!("{head}\n{cannot}");
            let text = format!(
                "no retry: cannot tell whether the release in force contains {head}: {cannot}"
            );
            if state.blind.get(name) == Some(&said) {
                out.push(raise(&text).effect(now_ms));
            } else {
                state.blind.insert(name.clone(), said);
                afresh(raise(&text), held, state, now_ms, &mut out);
            }
            return (out, true);
        }
        Standing::Carried(_) => {
            state.blind.remove(name);
            let clear = Act::Clear {
                name: name.clone(),
                dir: repo.dir.clone(),
                head: head.clone(),
            };
            return (vec![clear.effect(now_ms)], false);
        }
        Standing::Behind {
            current,
            state,
            repo,
        } => (current, state, repo),
    };
    state.blind.remove(name);
    let host_units = if fault_state == "rolled_back" {
        host_failed_units(&f.why)
    } else {
        Vec::new()
    };
    let cause = f.cause.filter(|_| fault_state == "rolled_back");
    let waiting = f.waiting.as_ref().filter(|_| !host_units.is_empty());
    let last = last_attempt(&f.stamp, head);
    let redrive = !host_units.is_empty() || cause.is_some();
    let due = redrive || retry_due(last, now, seen.retry_secs);
    let activates = f.built && (redrive || matches!(fault_state.as_str(), "accepted" | "published"));
    let busy = f.activating.as_ref().filter(|_| due && activates);
    let retried = if let Some(failure) = failed_under(&f.stamp, head, &f.identity) {
        refused(&seen.release_bin, &f.spec, &f.runs, failure)
    } else if let Some(unit) = &f.live {
        format!("`release activate {head}` is still running in {unit}")
    } else if let Some((unit, unit_state)) = waiting {
        format!("not activated: waits for {unit} to be active (it is {unit_state}); its restart failed on the previous release too, so the fault is the host's")
    } else if let Some(sha) = busy {
        format!("not activated: another activation is running; retrying next pass (an activation of {sha} is running)")
    } else if let Some(wait) = band_wait_of(cause, &seen.band) {
        wait
    } else if due {
        let retry = Retry {
            name: name.clone(),
            dir: repo.dir.clone(),
            head: head.clone(),
            at: now,
            identity: f.identity.clone(),
            release_bin: seen.release_bin.clone(),
            build_timeout_secs: seen.build_timeout_secs,
            releases: seen.releases.clone().filter(|_| f.built),
            current: current.clone(),
            state: fault_state.clone(),
            repo: checkout.clone(),
            host_fault: !host_units.is_empty(),
            cause,
            why: f.why.clone(),
            path: f.path.clone(),
            checkout: f.checkout.clone(),
            spec: f.spec.clone(),
            runs: f.runs.clone(),
            held,
        };
        return (vec![Act::Retry(Box::new(retry)).effect(now_ms)], true);
    } else {
        format!(
            "retry not yet due (last attempt {}s ago, every {}s)",
            now - last.unwrap_or(now),
            seen.retry_secs
        )
    };
    (vec![raise(&retried).effect(now_ms)], true)
}

/// When to read again without a watched change: the next standing fault's retry falling due, or
/// the next pass while an activation runs, whose end nothing watched need show.
fn next_retry_ms(seen: &Seen, now_ms: u64) -> Option<u64> {
    let faults = || {
        seen.repos.iter().filter_map(|r| match &r.marker {
            Marker::Fault(f) => Some(f),
            _ => None,
        })
    };
    let running = faults().any(|f| f.activating.is_some() || f.live.is_some());
    faults()
        .filter_map(|f| last_attempt(&f.stamp, &f.head))
        .filter_map(|last| u64::try_from((last + seen.retry_secs).saturating_mul(1000)).ok())
        .filter(|at| *at > now_ms)
        .chain(running.then_some(now_ms + EVERY_MS))
        .min()
}

/// One reading: what each fault asks for, and the held alarms of faults no longer standing cleared.
fn pass(seen: &Seen, was: &State, now_ms: u64) -> (Vec<Effect>, State) {
    let mut state = was.clone();
    let mut out = vec![];
    let (mut standing, mut unread) = (Vec::new(), Vec::new());
    for repo in &seen.repos {
        match &repo.marker {
            Marker::Absent => {}
            Marker::Unread(_) => unread.push(format!("{PREFIX}{}:", repo.name)),
            Marker::Fault(f) => {
                let (effects, stands) = fault(seen, repo, f, &mut state, now_ms);
                out.extend(effects);
                if stands {
                    standing.push(reference(&repo.name, &f.head));
                }
            }
        }
    }
    state.after_clear.retain(|r, _| standing.contains(r));
    let ended: Vec<String> = seen
        .noted
        .iter()
        .filter(|r| {
            r.starts_with(PREFIX)
                && !standing.contains(r)
                && !unread.iter().any(|u| r.starts_with(u.as_str()))
        })
        .cloned()
        .collect();
    if !ended.is_empty() {
        out.push(Alarm::Clear { references: ended }.effect(now_ms));
    }
    (out, state)
}

/// A retry's end: an activation clears the marker and its held alarm, a failure replaces the alarm,
/// anything else raises it with what the attempt said.
fn retried(r: &Retry, answer: &Answer, state: &mut State, now_ms: u64) -> Vec<Effect> {
    let raise = |text: &str| alarm(&r.name, &r.head, &r.why, &r.path, &r.checkout, text);
    let mut out = vec![];
    match answer {
        Answer::Activated(_) => {
            out.push(
                Act::Clear {
                    name: r.name.clone(),
                    dir: r.dir.clone(),
                    head: r.head.clone(),
                }
                .effect(now_ms),
            );
            if r.held {
                out.push(
                    Alarm::Clear {
                        references: vec![reference(&r.name, &r.head)],
                    }
                    .effect(now_ms),
                );
            }
        }
        Answer::Failed(failure) => {
            let text = refused(&r.release_bin, &r.spec, &r.runs, failure);
            afresh(raise(&text), r.held, state, now_ms, &mut out);
        }
        Answer::Not(text) => out.push(raise(text).effect(now_ms)),
    }
    out
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = State;
    type Config = ();

    const WATCHES: &'static [decider::Watch] = &[
        decider::Watch::EachRepo(decider::Root::Queue, ""),
        decider::Watch::ReleaseDirs,
        decider::Watch::File(decider::Root::Run, "conditions/pressure-band.json"),
    ];

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, State, ()>) -> Decision<State> {
        let mut state = input.carried.clone();
        let mut decision = Decision {
            effects: vec![],
            carry: state.clone(),
            next_wake_ms: None,
        };
        match heard(input.event, READ) {
            Heard::Wake => {
                decision.effects = vec![read(READ, &())];
                return decision;
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<Seen>(body) {
                    decision.next_wake_ms = next_retry_ms(&seen, input.now_ms);
                    (decision.effects, decision.carry) = pass(&seen, &state, input.now_ms);
                }
                return decision;
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        let Event::Answered { asked, outcome } = input.event else {
            return decision;
        };
        if asked.name == DEPLOY {
            if let (Ok(Act::Retry(r)), Outcome::Succeeded(body)) =
                (serde_json::from_str::<Act>(&asked.input), outcome)
            {
                if let Ok(answer) = serde_json::from_str::<Answer>(body) {
                    decision.effects = retried(&r, &answer, &mut state, input.now_ms);
                    // The attempt may be refused for a running activation, or still running.
                    if matches!(answer, Answer::Not(_)) {
                        decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                    }
                    decision.carry = state;
                }
            }
        } else if asked.name == ALARM {
            if let Ok(Alarm::Clear { references }) = serde_json::from_str(&asked.input) {
                for r in references {
                    if let Some(raise) = state.after_clear.remove(&r) {
                        decision.effects.push(raise.effect(input.now_ms));
                    }
                }
                decision.carry = state;
            }
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::{Asked, Facts};

    const NOW_S: i64 = 1_000_000;
    const HEAD: &str = "abc123";
    const REF: &str = "incident:deploy-fault:alpha:abc123";

    fn behind(state: &str) -> Standing {
        Standing::Behind {
            current: "0ld000".into(),
            state: state.into(),
            repo: "checkout-alpha".into(),
        }
    }

    fn fault(standing: Standing, stamp: &str) -> Fault {
        Fault {
            head: HEAD.into(),
            why: "web.service: restart failed: exit 1".into(),
            path: "queue/alpha/deploy-fault".into(),
            stamp: stamp.into(),
            built: true,
            runs: "store/abc123/bin/release".into(),
            spec: "config-layer.toml".into(),
            identity: "id-1".into(),
            checkout: Ok("checkout-alpha".into()),
            standing,
            waiting: None,
            live: None,
            activating: None,
            cause: None,
        }
    }

    fn faulted(standing: Standing, stamp: &str) -> Marker {
        Marker::Fault(Box::new(fault(standing, stamp)))
    }

    fn seen(marker: Marker, noted: &[&str]) -> Seen {
        Seen {
            repos: vec![Repo {
                name: "alpha".into(),
                dir: "queue/alpha".into(),
                marker,
            }],
            band: band(false, false),
            retry_secs: 1800,
            build_timeout_secs: 600,
            release_bin: "bin/release".into(),
            releases: Some("store".into()),
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn band(cpu_over: bool, io_over: bool) -> BandRead {
        BandRead::Band(Band {
            cpu: if cpu_over { 71.5 } else { 3.0 },
            io: if io_over { 66.5 } else { 2.0 },
            cpu_over,
            io_over,
        })
    }

    fn timed_out(band: BandRead) -> Seen {
        let mut f = fault(behind("rolled_back"), &format!("{HEAD} {}", NOW_S - 10));
        f.cause = Some(Cause::ManagerTimedOut);
        let mut s = seen(Marker::Fault(Box::new(f)), &[]);
        s.band = band;
        s
    }

    #[test_id(tm7q2xa)]
    #[test]
    fn a_manager_timeout_is_redriven_at_once_when_the_band_reads_clear() {
        let d = turn(&reading(&timed_out(band(false, false))), &State::default());
        let (retry, _, _) = the_retry(&d);
        assert!(retry.redrive());
        assert_eq!(retry.cause, Some(Cause::ManagerTimedOut));
    }

    #[test_id(tm7q2xb)]
    #[test]
    fn a_manager_timeout_waits_for_host_pressure_and_says_what_the_band_reads() {
        let d = turn(&reading(&timed_out(band(true, false))), &State::default());
        assert!(deploys(&d).is_empty());
        let [alarm] = &alarms(&d)[..] else { panic!() };
        let text = body(alarm);
        assert!(text.contains("redrive waits for host pressure to clear"), "{text}");
        assert!(text.contains("cpu 71.5"), "{text}");
        assert!(!text.contains("retry not yet due"), "{text}");
    }

    #[test_id(tm7q2xc)]
    #[test]
    fn a_manager_timeout_with_an_unreadable_band_asks_nothing_and_says_why() {
        let s = timed_out(BandRead::Unreadable("band.json: gone".into()));
        let d = turn(&reading(&s), &State::default());
        assert!(deploys(&d).is_empty());
        assert!(body(&alarms(&d)[0]).contains("could not be read: band.json: gone"));
    }

    #[test_id(tm7q2xd)]
    #[test]
    fn the_band_clearing_wakes_the_check_into_a_redrive_with_no_other_change() {
        let run = std::path::Path::new("/run");
        assert!(Decide::WATCHES.iter().any(|w| matches!(
            w,
            decider::Watch::File(decider::Root::Run, p)
                if run.join(p) == spira_config::holds::band_path(run)
        )));
        let over = turn(&reading(&timed_out(band(false, true))), &State::default());
        assert!(deploys(&over).is_empty());
        assert_eq!(over.next_wake_ms, Some((NOW_S as u64 - 10 + 1800) * 1000));
        let woke = turn(&Event::Woke, &over.carry);
        assert!(matches!(&woke.effects[..], [Effect::Probe(_)]));
        let clear = turn(&reading(&timed_out(band(false, false))), &woke.carry);
        assert!(the_retry(&clear).0.redrive());
    }

    #[test_id(tm7q2xe)]
    #[test]
    fn a_failed_manager_timeout_redrive_is_not_repeated_when_the_band_is_clear() {
        let mut s = timed_out(band(false, false));
        let Marker::Fault(f) = &mut s.repos[0].marker else { panic!() };
        f.stamp = format!("{HEAD} {}\nid-1\nmanager did not answer", NOW_S - 10);
        let d = turn(&reading(&s), &State::default());
        assert!(deploys(&d).is_empty());
        assert!(body(&alarms(&d)[0]).contains("refused"));
    }

    fn answered(name: &str, input: &str, outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome,
        }
    }

    fn reading(seen: &Seen) -> Event {
        answered(
            READ,
            "null",
            Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        )
    }

    fn turn(event: &Event, carried: &State) -> Decision<State> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn asked<T: serde::de::DeserializeOwned>(d: &Decision<State>, name: &str) -> Vec<T> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == name => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn alarms(d: &Decision<State>) -> Vec<Alarm> {
        asked(d, ALARM)
    }

    fn deploys(d: &Decision<State>) -> Vec<Act> {
        asked(d, DEPLOY)
    }

    fn body(a: &Alarm) -> &str {
        match a {
            Alarm::Raise { body, .. } => body,
            Alarm::Clear { .. } => panic!("{a:?}"),
        }
    }

    /// The one retry a turn asked for, with the request's input and deadline.
    fn the_retry(d: &Decision<State>) -> (Retry, String, u64) {
        let [Effect::Request(r)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let Ok(Act::Retry(retry)) = serde_json::from_str(&r.input) else {
            panic!("{}", r.input)
        };
        (*retry, r.input.clone(), r.deadline_ms)
    }

    #[test_id(tkz0jot)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = turn(&Event::Woke, &State::default());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
        assert_eq!(Decide::min_gap_ms(&()), EVERY_MS);
    }

    #[test_id(t67ue5y)]
    #[test]
    fn a_marker_the_release_in_force_carries_asks_for_its_clear_and_raises_nothing() {
        let carried = Standing::Carried("abc123 is already current".into());
        let d = turn(
            &reading(&seen(faulted(carried, ""), &[])),
            &State::default(),
        );
        assert_eq!(
            deploys(&d),
            [Act::Clear {
                name: "alpha".into(),
                dir: "queue/alpha".into(),
                head: HEAD.into(),
            }]
        );
        assert!(alarms(&d).is_empty(), "{:?}", d.effects);
    }

    #[test_id(tq2b7p0)]
    #[test]
    fn a_retry_due_at_its_interval_asks_for_one_and_a_second_before_it_raises_the_standing_alarm() {
        let at = format!("{HEAD} {}", NOW_S - 1800);
        let due = turn(
            &reading(&seen(faulted(behind("accepted"), &at), &[])),
            &State::default(),
        );
        let (retry, _, deadline_ms) = the_retry(&due);
        assert_eq!(
            (retry.at, retry.releases.as_deref(), retry.host_fault),
            (NOW_S, Some("store"), false)
        );
        assert_eq!(deadline_ms, 660_000);
        let early = format!("{HEAD} {}", NOW_S - 1799);
        let not_yet = turn(
            &reading(&seen(faulted(behind("accepted"), &early), &[])),
            &State::default(),
        );
        assert!(deploys(&not_yet).is_empty());
        let [raised] = &alarms(&not_yet)[..] else {
            panic!("{:?}", not_yet.effects)
        };
        let Alarm::Raise {
            reference,
            priority,
            title,
            ..
        } = raised
        else {
            panic!("{raised:?}")
        };
        assert_eq!((reference.as_str(), *priority), (REF, 1));
        assert!(
            title.starts_with(
                "LAND DEPLOY FAULT: alpha release abc123 not activated — web.service: restart failed"
            ),
            "{title}"
        );
        assert!(
            body(raised).contains("retry not yet due (last attempt 1799s ago, every 1800s)"),
            "{}",
            body(raised)
        );
    }

    #[test_id(tokylvq)]
    #[test]
    fn a_failure_stamped_under_the_same_identity_refuses_the_retry_and_says_so() {
        let stamp =
            format!("{HEAD} 1\nid-1\nretry `release activate {HEAD}` failed (exit 1): boom");
        let d = turn(
            &reading(&seen(faulted(behind("accepted"), &stamp), &[])),
            &State::default(),
        );
        assert!(deploys(&d).is_empty());
        let [raised] = &alarms(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        let refused = "boom. The retry is refused until an input changes: the release binary bin/release or store/abc123/bin/release, or the configuration config-layer.toml";
        assert!(body(raised).contains(refused), "{}", body(raised));
    }

    #[test_id(tfxq5gg)]
    #[test]
    fn a_failed_retry_raises_the_alarm_with_its_failure_and_replaces_a_held_one_after_its_clear() {
        for held in [false, true] {
            let noted: &[&str] = if held { &[REF] } else { &[] };
            let first = turn(
                &reading(&seen(faulted(behind("accepted"), ""), noted)),
                &State::default(),
            );
            let (retry, input, _) = the_retry(&first);
            assert_eq!(retry.held, held);
            let failed = serde_json::to_string(&Answer::Failed("build broke".into())).unwrap();
            let d = turn(
                &answered(DEPLOY, &input, Outcome::Succeeded(failed)),
                &first.carry,
            );
            let raised = if held {
                let [clear @ Alarm::Clear { references }] = &alarms(&d)[..] else {
                    panic!("{:?}", d.effects)
                };
                assert_eq!(references, &[REF]);
                let after = turn(
                    &answered(
                        ALARM,
                        &serde_json::to_string(clear).unwrap(),
                        Outcome::Succeeded("1 cleared".into()),
                    ),
                    &d.carry,
                );
                assert!(after.carry.after_clear.is_empty());
                alarms(&after)
            } else {
                alarms(&d)
            };
            let [raise] = &raised[..] else {
                panic!("{raised:?}")
            };
            assert!(
                body(raise).contains("Last attempt: build broke. The retry is refused"),
                "{}",
                body(raise)
            );
        }
    }

    #[test_id(tqfdj4l)]
    #[test]
    fn an_activated_retry_clears_the_marker_and_its_held_alarm_and_any_other_end_raises_its_text() {
        let first = turn(
            &reading(&seen(faulted(behind("accepted"), ""), &[REF])),
            &State::default(),
        );
        let (_, input, _) = the_retry(&first);
        let answer = |a: Answer| {
            turn(
                &answered(
                    DEPLOY,
                    &input,
                    Outcome::Succeeded(serde_json::to_string(&a).unwrap()),
                ),
                &first.carry,
            )
        };
        let done = answer(Answer::Activated("succeeded".into()));
        assert!(matches!(&deploys(&done)[..], [Act::Clear { head, .. }] if head == HEAD));
        assert_eq!(
            alarms(&done),
            [Alarm::Clear {
                references: vec![REF.into()]
            }]
        );
        let not = answer(Answer::Not("another activation holds the lock".into()));
        let [raised] = &alarms(&not)[..] else {
            panic!("{:?}", not.effects)
        };
        assert!(body(raised).contains("Last attempt: another activation holds the lock."));
    }

    #[test_id(tbaxflm)]
    #[test]
    fn a_gone_marker_clears_its_held_alarm_and_an_unreadable_one_keeps_it() {
        let gone = turn(&reading(&seen(Marker::Absent, &[REF])), &State::default());
        assert_eq!(
            alarms(&gone),
            [Alarm::Clear {
                references: vec![REF.into()]
            }]
        );
        let unread = turn(
            &reading(&seen(Marker::Unread("unreadable marker".into()), &[REF])),
            &State::default(),
        );
        assert!(unread.effects.is_empty(), "{:?}", unread.effects);
        let none_held = turn(&reading(&seen(Marker::Absent, &[])), &State::default());
        assert!(none_held.effects.is_empty());
    }

    #[test_id(tjj6gt4)]
    #[test]
    fn a_standing_that_cannot_be_told_retries_nothing_and_replaces_its_alarm_only_for_a_new_reason()
    {
        let blind = |why: &str| faulted(Standing::Cannot(why.into()), "");
        let first = turn(
            &reading(&seen(blind("git failed"), &[REF])),
            &State::default(),
        );
        assert!(deploys(&first).is_empty());
        assert!(matches!(&alarms(&first)[..], [Alarm::Clear { .. }]));
        assert!(first.carry.after_clear.contains_key(REF));
        let again = turn(&reading(&seen(blind("git failed"), &[REF])), &first.carry);
        let [raised] = &alarms(&again)[..] else {
            panic!("{:?}", again.effects)
        };
        assert!(body(raised).contains(
            "no retry: cannot tell whether the release in force contains abc123: git failed"
        ));
        let new = turn(
            &reading(&seen(blind("status failed"), &[REF])),
            &again.carry,
        );
        assert!(matches!(&alarms(&new)[..], [Alarm::Clear { .. }]));
    }

    #[test_id(t1ap6zw)]
    #[test]
    fn a_rolled_back_release_waits_for_its_host_units_and_then_retries_at_once_in_its_own_unit() {
        let why = "a.service: restart failed: x | UNDO INCOMPLETE: restart a.service on the previous release: failed";
        let mut f = fault(behind("rolled_back"), &format!("{HEAD} {NOW_S}"));
        f.why = why.into();
        f.waiting = Some(("a.service".into(), "failed".into()));
        let waits = turn(
            &reading(&seen(Marker::Fault(Box::new(f.clone())), &[])),
            &State::default(),
        );
        assert!(deploys(&waits).is_empty());
        assert!(
            body(&alarms(&waits)[0]).contains("waits for a.service to be active (it is failed)")
        );
        f.waiting = None;
        let now = turn(
            &reading(&seen(Marker::Fault(Box::new(f)), &[])),
            &State::default(),
        );
        assert!(the_retry(&now).0.host_fault);
    }

    #[test_id(t1iqk5z)]
    #[test]
    fn a_rolled_back_release_whose_store_could_not_be_reached_retries_at_once_in_its_own_unit() {
        let retried = |stamp: &str, cause: Option<Cause>, state: &str| {
            let mut f = fault(behind(state), stamp);
            f.cause = cause;
            turn(
                &reading(&seen(Marker::Fault(Box::new(f)), &[])),
                &State::default(),
            )
        };
        let cause = Some(Cause::StoreCannotTell);
        for stamp in [String::new(), format!("{HEAD} {}", NOW_S - 1)] {
            let (retry, _, _) = the_retry(&retried(&stamp, cause, "rolled_back"));
            assert_eq!((retry.cause, retry.host_fault), (cause, false), "{stamp}");
            assert!(retry.redrive());
        }
        let failed = format!("{HEAD} {}\nid-1\nretry failed", NOW_S - 1);
        let d = retried(&failed, cause, "rolled_back");
        assert!(deploys(&d).is_empty());
        assert!(body(&alarms(&d)[0]).contains("The retry is refused until an input changes"));
        let other = retried(&format!("{HEAD} {}", NOW_S - 1), None, "rolled_back");
        assert!(deploys(&other).is_empty());
        assert!(body(&alarms(&other)[0]).contains("retry not yet due"));
        assert!(deploys(&retried(&format!("{HEAD} {}", NOW_S - 1), cause, "accepted")).is_empty());
    }

    fn next_pass_ms() -> u64 {
        NOW_S as u64 * 1000 + EVERY_MS
    }

    const REFUSED: &str = "The retry is refused until an input changes";

    #[test_id(trbgmxr)]
    #[test]
    fn a_retry_refused_for_a_running_activation_is_asked_again_on_the_next_reading() {
        let rolled_back = || {
            let mut f = fault(behind("rolled_back"), "");
            f.cause = Some(Cause::StoreCannotTell);
            seen(Marker::Fault(Box::new(f)), &[])
        };
        let first = turn(&reading(&rolled_back()), &State::default());
        let (_, input, _) = the_retry(&first);
        let busy = serde_json::to_string(&Answer::Not(
            "not activated: another activation is running; retrying next pass".into(),
        ))
        .unwrap();
        let answered = turn(
            &answered(DEPLOY, &input, Outcome::Succeeded(busy)),
            &first.carry,
        );
        assert!(!body(&alarms(&answered)[0]).contains(REFUSED));
        assert_eq!(answered.next_wake_ms, Some(next_pass_ms()));
        let next = turn(&reading(&rolled_back()), &answered.carry);
        assert!(alarms(&next).is_empty(), "{:?}", next.effects);
        the_retry(&next);
    }

    #[test_id(trretnc)]
    #[test]
    fn a_head_no_retry_would_activate_is_not_said_to_wait_for_a_running_activation() {
        let mut f = fault(behind("rolled_back"), "");
        f.activating = Some("beef".into());
        let d = turn(
            &reading(&seen(Marker::Fault(Box::new(f)), &[])),
            &State::default(),
        );
        the_retry(&d);
    }

    #[test_id(tbro93i)]
    #[test]
    fn an_activation_still_in_its_unit_is_looked_at_again_without_a_watched_change() {
        let mut f = fault(behind("accepted"), "");
        f.live = Some("unit".into());
        let d = turn(
            &reading(&seen(Marker::Fault(Box::new(f)), &[])),
            &State::default(),
        );
        assert_eq!(d.next_wake_ms, Some(next_pass_ms()));
    }

    #[test_id(tye4qgf)]
    #[test]
    fn a_due_retry_waits_while_an_activation_runs_and_says_which() {
        let running = |stamp: &str, built: bool| {
            let mut f = fault(behind("rolled_back"), stamp);
            f.cause = Some(Cause::StoreCannotTell);
            f.activating = Some("beef".into());
            f.built = built;
            turn(
                &reading(&seen(Marker::Fault(Box::new(f)), &[])),
                &State::default(),
            )
        };
        let waits = running("", true);
        assert!(deploys(&waits).is_empty(), "{:?}", waits.effects);
        let said = body(&alarms(&waits)[0]).to_string();
        assert!(
            said.contains("not activated: another activation is running; retrying next pass (an activation of beef is running)"),
            "{said}"
        );
        assert!(!said.contains(REFUSED), "{said}");
        assert_eq!(waits.next_wake_ms, Some(next_pass_ms()));
        the_retry(&running("", false));
        let failed = format!("{HEAD} 1\nid-1\nretry failed");
        assert!(body(&alarms(&running(&failed, true))[0]).contains(REFUSED));
    }

    #[test_id(tx4he3i)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing_and_keeps_its_carry() {
        let carried = State {
            blind: [("alpha".to_string(), "abc123\nwhy".to_string())].into(),
            ..State::default()
        };
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
            Outcome::Succeeded("not json".into()),
        ] {
            let d = turn(&answered(READ, "null", outcome), &carried);
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, carried);
        }
    }
}
