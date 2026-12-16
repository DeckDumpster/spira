//! DEPLOY FAULT: a landing whose release deploy failed leaves a marker naming its head. While it
//! stands the landed work is not in force: retry at most once per interval. A marker the release in
//! force already carries is cleared, a retry that failed is not repeated on unchanged inputs, and a
//! pass that cannot tell whether the release in force carries the head retries nothing.

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Values};
use serde::{Deserialize, Serialize};

use crate::host_checks_wire::{request, DEPLOY};
use crate::sentinel_wire::{heard, read, Heard, EVERY_MS};

pub const NAME: &str = "deploy-fault-check";
/// The message that asks for every queue repository's deploy-fault marker and what it stands against.
pub const READ: &str = "source-disk.deploy.faults";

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

/// Whether a `manager_timed_out` redrive waits for the band to read clear.
fn band_waits(cause: Option<Cause>, band: &BandRead) -> bool {
    cause == Some(Cause::ManagerTimedOut) && !matches!(band, BandRead::Band(b) if b.clear())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    /// The cause the release state records for the head's rollback.
    pub cause: Option<Cause>,
    pub head: String,
    pub why: String,
    /// The retry stamp's text; empty when there is none.
    pub stamp: String,
    /// Whether the head's release is built in the store.
    pub built: bool,
    /// The digest of what an attempt runs against.
    pub identity: String,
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

/// Whether the stamp records a failure of `head` under `identity`, its line after `<head> <epoch>`.
fn failed_under(stamp: &str, head: &str, identity: &str) -> bool {
    last_attempt(stamp, head).is_some() && stamp.split('\n').nth(1) == Some(identity)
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

/// The retry one fault asks for this turn, or the clear of a marker that no longer stands.
fn fault(seen: &Seen, repo: &Repo, f: &Fault, now_ms: u64) -> Option<Effect> {
    let now = (now_ms / 1000) as i64;
    let (name, head) = (&repo.name, &f.head);
    let (current, fault_state, checkout) = match &f.standing {
        Standing::Cannot(_) => return None,
        Standing::Carried(_) => {
            let clear = Act::Clear {
                name: name.clone(),
                dir: repo.dir.clone(),
                head: head.clone(),
            };
            return Some(clear.effect(now_ms));
        }
        Standing::Behind {
            current,
            state,
            repo,
        } => (current, state, repo),
    };
    let host_units = if fault_state == "rolled_back" {
        host_failed_units(&f.why)
    } else {
        Vec::new()
    };
    let cause = f.cause.filter(|_| fault_state == "rolled_back");
    let waiting = f.waiting.is_some() && !host_units.is_empty();
    let redrive = !host_units.is_empty() || cause.is_some();
    let due = redrive || retry_due(last_attempt(&f.stamp, head), now, seen.retry_secs);
    let activates = f.built && (redrive || matches!(fault_state.as_str(), "accepted" | "published"));
    if failed_under(&f.stamp, head, &f.identity)
        || f.live.is_some()
        || waiting
        || (activates && f.activating.is_some())
        || band_waits(cause, &seen.band)
        || !due
    {
        return None;
    }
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
    };
    Some(Act::Retry(Box::new(retry)).effect(now_ms))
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

/// One reading: what each fault asks for.
fn pass(seen: &Seen, now_ms: u64) -> Vec<Effect> {
    seen.repos
        .iter()
        .filter_map(|repo| match &repo.marker {
            Marker::Fault(f) => fault(seen, repo, f, now_ms),
            Marker::Absent | Marker::Unread(_) => None,
        })
        .collect()
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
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

    fn decide(&self, input: &Input<'_, (), ()>) -> Decision<()> {
        let mut decision = Decision {
            effects: vec![],
            carry: (),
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
                    decision.effects = pass(&seen, input.now_ms);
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
                match serde_json::from_str::<Answer>(body) {
                    Ok(Answer::Activated(_)) => {
                        let clear = Act::Clear {
                            name: r.name,
                            dir: r.dir,
                            head: r.head,
                        };
                        decision.effects = vec![clear.effect(input.now_ms)];
                    }
                    // The attempt may be refused for a running activation, or still running.
                    Ok(Answer::Not(_)) => {
                        decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                    }
                    Ok(Answer::Failed(_)) | Err(_) => {}
                }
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
            stamp: stamp.into(),
            built: true,
            identity: "id-1".into(),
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

    fn seen(marker: Marker) -> Seen {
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
        let mut s = seen(Marker::Fault(Box::new(f)));
        s.band = band;
        s
    }

    #[test_id(tm7q2xa)]
    #[test]
    fn a_manager_timeout_is_redriven_at_once_when_the_band_reads_clear() {
        let d = turn(&reading(&timed_out(band(false, false))), &());
        let (retry, _, _) = the_retry(&d);
        assert!(retry.redrive());
        assert_eq!(retry.cause, Some(Cause::ManagerTimedOut));
    }

    #[test_id(tm7q2xb)]
    #[test]
    fn a_manager_timeout_waits_for_host_pressure() {
        let d = turn(&reading(&timed_out(band(true, false))), &());
        assert!(deploys(&d).is_empty());
    }

    #[test_id(tm7q2xc)]
    #[test]
    fn a_manager_timeout_with_an_unreadable_band_asks_nothing() {
        let s = timed_out(BandRead::Unreadable("band.json: gone".into()));
        let d = turn(&reading(&s), &());
        assert!(deploys(&d).is_empty());
    }

    #[test_id(tm7q2xd)]
    #[test]
    fn the_band_clearing_wakes_the_check_into_a_redrive_with_no_other_change() {
        let run = std::path::Path::new("run");
        assert!(Decide::WATCHES.iter().any(|w| matches!(
            w,
            decider::Watch::File(decider::Root::Run, p)
                if run.join(p) == spira_config::holds::band_path(run)
        )));
        let over = turn(&reading(&timed_out(band(false, true))), &());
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
        let d = turn(&reading(&s), &());
        assert!(deploys(&d).is_empty());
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

    fn turn(event: &Event, carried: &()) -> Decision<()> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn asked<T: serde::de::DeserializeOwned>(d: &Decision<()>, name: &str) -> Vec<T> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == name => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn deploys(d: &Decision<()>) -> Vec<Act> {
        asked(d, DEPLOY)
    }

    /// The one retry a turn asked for, with the request's input and deadline.
    fn the_retry(d: &Decision<()>) -> (Retry, String, u64) {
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
        let d = turn(&Event::Woke, &());
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
        assert_eq!(Decide::min_gap_ms(&()), EVERY_MS);
    }

    #[test_id(t67ue5y)]
    #[test]
    fn a_marker_the_release_in_force_carries_asks_for_its_clear() {
        let carried = Standing::Carried("abc123 is already current".into());
        let d = turn(&reading(&seen(faulted(carried, ""))), &());
        assert_eq!(
            deploys(&d),
            [Act::Clear {
                name: "alpha".into(),
                dir: "queue/alpha".into(),
                head: HEAD.into(),
            }]
        );
    }

    #[test_id(tq2b7p0)]
    #[test]
    fn a_retry_due_at_its_interval_asks_for_one_and_a_second_before_it_asks_for_none() {
        let at = format!("{HEAD} {}", NOW_S - 1800);
        let due = turn(&reading(&seen(faulted(behind("accepted"), &at))), &());
        let (retry, _, deadline_ms) = the_retry(&due);
        assert_eq!(
            (retry.at, retry.releases.as_deref(), retry.host_fault),
            (NOW_S, Some("store"), false)
        );
        assert_eq!(deadline_ms, 660_000);
        let early = format!("{HEAD} {}", NOW_S - 1799);
        let not_yet = turn(&reading(&seen(faulted(behind("accepted"), &early))), &());
        assert!(deploys(&not_yet).is_empty());
        assert_eq!(not_yet.next_wake_ms, Some((NOW_S as u64 + 1) * 1000));
    }

    #[test_id(tokylvq)]
    #[test]
    fn a_failure_stamped_under_the_same_identity_refuses_the_retry() {
        let stamp =
            format!("{HEAD} 1\nid-1\nretry `release activate {HEAD}` failed (exit 1): boom");
        let d = turn(&reading(&seen(faulted(behind("accepted"), &stamp))), &());
        assert!(deploys(&d).is_empty());
    }

    #[test_id(tqfdj4l)]
    #[test]
    fn an_activated_retry_clears_the_marker_and_a_failed_or_unfinished_one_keeps_it() {
        let first = turn(&reading(&seen(faulted(behind("accepted"), ""))), &());
        let (_, input, _) = the_retry(&first);
        let answer = |a: Answer| {
            turn(
                &answered(
                    DEPLOY,
                    &input,
                    Outcome::Succeeded(serde_json::to_string(&a).unwrap()),
                ),
                &(),
            )
        };
        let done = answer(Answer::Activated("succeeded".into()));
        assert!(matches!(&deploys(&done)[..], [Act::Clear { head, .. }] if head == HEAD));
        let not = answer(Answer::Not("another activation holds the lock".into()));
        assert!(deploys(&not).is_empty());
        let failed = answer(Answer::Failed("build broke".into()));
        assert!(deploys(&failed).is_empty());
        assert_eq!(failed.next_wake_ms, None);
    }

    #[test_id(tjj6gt4)]
    #[test]
    fn a_standing_that_cannot_be_told_retries_nothing() {
        let blind = faulted(Standing::Cannot("git failed".into()), "");
        let d = turn(&reading(&seen(blind)), &());
        assert!(deploys(&d).is_empty());
    }

    #[test_id(t1ap6zw)]
    #[test]
    fn a_rolled_back_release_waits_for_its_host_units_and_then_retries_at_once_in_its_own_unit() {
        let why = "a.service: restart failed: x | UNDO INCOMPLETE: restart a.service on the previous release: failed";
        let mut f = fault(behind("rolled_back"), &format!("{HEAD} {NOW_S}"));
        f.why = why.into();
        f.waiting = Some(("a.service".into(), "failed".into()));
        let waits = turn(&reading(&seen(Marker::Fault(Box::new(f.clone())))), &());
        assert!(deploys(&waits).is_empty());
        f.waiting = None;
        let now = turn(&reading(&seen(Marker::Fault(Box::new(f)))), &());
        assert!(the_retry(&now).0.host_fault);
    }

    #[test_id(t1iqk5z)]
    #[test]
    fn a_rolled_back_release_whose_store_could_not_be_reached_retries_at_once_in_its_own_unit() {
        let retried = |stamp: &str, cause: Option<Cause>, state: &str| {
            let mut f = fault(behind(state), stamp);
            f.cause = cause;
            turn(&reading(&seen(Marker::Fault(Box::new(f)))), &())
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
        let other = retried(&format!("{HEAD} {}", NOW_S - 1), None, "rolled_back");
        assert!(deploys(&other).is_empty());
        assert!(deploys(&retried(&format!("{HEAD} {}", NOW_S - 1), cause, "accepted")).is_empty());
    }

    fn next_pass_ms() -> u64 {
        NOW_S as u64 * 1000 + EVERY_MS
    }

    #[test_id(trbgmxr)]
    #[test]
    fn a_retry_refused_for_a_running_activation_is_asked_again_on_the_next_reading() {
        let rolled_back = || {
            let mut f = fault(behind("rolled_back"), "");
            f.cause = Some(Cause::StoreCannotTell);
            seen(Marker::Fault(Box::new(f)))
        };
        let first = turn(&reading(&rolled_back()), &());
        let (_, input, _) = the_retry(&first);
        let busy = serde_json::to_string(&Answer::Not(
            "not activated: another activation is running; retrying next pass".into(),
        ))
        .unwrap();
        let answered = turn(&answered(DEPLOY, &input, Outcome::Succeeded(busy)), &());
        assert_eq!(answered.next_wake_ms, Some(next_pass_ms()));
        the_retry(&turn(&reading(&rolled_back()), &()));
    }

    #[test_id(trretnc)]
    #[test]
    fn a_head_no_retry_would_activate_is_not_said_to_wait_for_a_running_activation() {
        let mut f = fault(behind("rolled_back"), "");
        f.activating = Some("beef".into());
        let d = turn(
            &reading(&seen(Marker::Fault(Box::new(f)))),
            &(),
        );
        the_retry(&d);
    }

    #[test_id(tbro93i)]
    #[test]
    fn an_activation_still_in_its_unit_is_looked_at_again_without_a_watched_change() {
        let mut f = fault(behind("accepted"), "");
        f.live = Some("unit".into());
        let d = turn(
            &reading(&seen(Marker::Fault(Box::new(f)))),
            &(),
        );
        assert_eq!(d.next_wake_ms, Some(next_pass_ms()));
    }

    #[test_id(tye4qgf)]
    #[test]
    fn a_due_retry_waits_while_an_activation_runs() {
        let running = |stamp: &str, built: bool| {
            let mut f = fault(behind("rolled_back"), stamp);
            f.cause = Some(Cause::StoreCannotTell);
            f.activating = Some("beef".into());
            f.built = built;
            turn(&reading(&seen(Marker::Fault(Box::new(f)))), &())
        };
        let waits = running("", true);
        assert!(deploys(&waits).is_empty(), "{:?}", waits.effects);
        assert_eq!(waits.next_wake_ms, Some(next_pass_ms()));
        the_retry(&running("", false));
        let failed = format!("{HEAD} 1\nid-1\nretry failed");
        assert!(deploys(&running(&failed, true)).is_empty());
    }

    #[test_id(tx4he3i)]
    #[test]
    fn a_source_reported_down_asks_for_nothing() {
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
            Outcome::Succeeded("not json".into()),
        ] {
            let d = turn(&answered(READ, "null", outcome), &());
            assert!(d.effects.is_empty(), "{:?}", d.effects);
        }
    }
}
