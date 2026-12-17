//! SESSION LEFTOVER: a container of the selected backend, volume or user unit that names the worktree or bead of a
//! session that has ended, with no live holder, gate run or round. This decider removes and stops
//! nothing: a container is first offered to the runbook that matches its page, and is paged only
//! when it still stands at a reading asked after that attempt ended.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Ask, Decider, Decision, Effect, Event, Input, Outcome, Request, Row, Values};
use serde::{Deserialize, Serialize};
use watcher_pure::facts::{
    AskKind, Attempt, Candidate, Offer, Started, Tried, DEADLINE_MS, SOP_MATCH, SOP_RESULT,
};

use crate::sentinel_wire::{heard, read, Alarm, Heard, EVERY_MS};

pub const NAME: &str = "session-leftover-check";
/// The message that asks for the host's session objects and the beads they name.
pub const READ: &str = "source-disk.leftovers.read";
const REF_PREFIX: &str = "incident:session-leftover-";

/// The runbook a container's page names, whether or not one matched it.
const RUNBOOK: &str = "sop-alarm-session-leftover-container";
/// How often an attempt in flight is asked about, and when one is given up on.
const POLL_MS: u64 = 10_000;
const ABANDON_MS: u64 = 3_600_000;

/// What was tried for a standing container. `ended_ms` is unset while the attempt runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Trial {
    pub bead: String,
    pub ended_ms: Option<u64>,
    pub said: String,
}

/// The attempt in flight: its id once the program has given one, and the beads in offer order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    pub id: Option<u64>,
    pub since_ms: u64,
    pub beads: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    pub containers: BTreeMap<String, Trial>,
    pub waiting: Option<Waiting>,
}

impl Carry {
    /// Ends the attempt in flight, giving each bead's containers what `said` says of it.
    fn end(&mut self, now_ms: u64, said: impl Fn(usize) -> String) {
        let Some(w) = self.waiting.take() else { return };
        for trial in self.containers.values_mut().filter(|t| t.ended_ms.is_none()) {
            if let Some(i) = w.beads.iter().position(|b| *b == trial.bead) {
                trial.ended_ms = Some(now_ms);
                trial.said = said(i);
            }
        }
    }

    /// Forgets the attempt in flight, so the next reading that holds its containers starts another.
    fn forget(&mut self) {
        self.waiting = None;
        self.containers.retain(|_, t| t.ended_ms.is_some());
    }
}

/// Objects newly raised in one pass; fixed, as no operator tunes how many alarms a backfill may file.
pub const CAP: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Container,
    Volume,
    Unit,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::Container => "container",
            Kind::Volume => "volume",
            Kind::Unit => "unit",
        }
    }
}

/// A host object the harness did not make for itself, with the beads it names by worktree or gate
/// tree, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Object {
    pub kind: Kind,
    pub name: String,
    pub beads: Vec<String>,
}

/// A named bead: its latest session, and whether anything live still owns it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bead {
    pub id: String,
    pub session: Option<String>,
    pub held: bool,
    pub run_live: bool,
}

/// The container backend the reading was taken from; a Docker daemon is named by its endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Backend {
    pub name: String,
    pub endpoint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub objects: Vec<Object>,
    pub beads: Vec<Bead>,
    pub noted: Vec<String>,
    pub backend: Backend,
    /// What the backend cannot show, so that an object it hides is not read as an object that is absent.
    pub unsupported: Vec<String>,
}

struct Leftover<'a> {
    object: &'a Object,
    bead: &'a Bead,
    session: &'a str,
    backend: &'a Backend,
    unsupported: &'a [String],
}

impl Backend {
    fn client(&self) -> String {
        match &self.endpoint {
            Some(endpoint) => format!("{} -H {endpoint}", self.name),
            None => self.name.clone(),
        }
    }
}

impl Leftover<'_> {
    fn reference(&self) -> String {
        format!(
            "{REF_PREFIX}{}-{}",
            self.object.kind.word(),
            self.object.name
        )
    }

    fn title(&self) -> String {
        format!(
            "SESSION LEFTOVER: {} {} of {} ({})",
            self.object.kind.word(),
            self.object.name,
            self.bead.id,
            self.session
        )
    }

    /// This container's bead as the SOP match reads it.
    fn candidate(&self) -> Candidate {
        Candidate {
            kind: AskKind::Leftover,
            row: "session-leftover".into(),
            key: format!("session-leftover|{}", self.bead.id),
            payload: format!("{}\nbead={}\n", self.title(), self.bead.id),
            evidence: String::new(),
        }
    }

    fn alarm(&self, tried: Option<&str>) -> Alarm {
        let (kind, name) = (self.object.kind.word(), &self.object.name);
        let client = self.backend.client();
        let inspect = match self.object.kind {
            Kind::Container => format!("{client} container inspect {name}"),
            Kind::Volume => format!("{client} volume inspect {name}"),
            Kind::Unit => format!("systemctl --user status {name}"),
        };
        let unsupported = if self.unsupported.is_empty() {
            String::new()
        } else {
            format!(
                "\nThe {backend} backend cannot show: {}. An object this hides may be missing from this reading.\n",
                self.unsupported.join(", "),
                backend = self.backend.name,
            )
        };
        let ending = match self.object.kind {
            Kind::Container => format!(
                "Runbook: `{RUNBOOK}`. Its command: `testenv session-reap --bead {}`.\nThe harness: {}.\nThe container still stands. Inspect it with `{inspect}`.",
                self.bead.id,
                tried.filter(|t| !t.is_empty()).unwrap_or("has no record of an attempt"),
            ),
            Kind::Volume | Kind::Unit => {
                format!("Inspect it with `{inspect}`; nothing has been removed or stopped.")
            }
        };
        let body = format!(
            "The {kind} `{name}` names {bead}, whose session {session} has ended and which has no live holder, gate run or round. A session's {backend} containers and volumes and its `systemctl --user` units live outside its control group, so ending the session did not end them.\n{unsupported}\n{ending}\n",
            bead = self.bead.id,
            session = self.session,
            backend = self.backend.name,
        );
        Alarm::raise(&self.title(), &body, 2, &self.reference(), "session-leftover")
    }
}

/// The objects of ended sessions, in kind then name order. An object is attributed to the first
/// bead it names that has a session, unless any of those beads is held or owned by a live run.
fn leftovers(seen: &Seen) -> Vec<Leftover<'_>> {
    let beads: BTreeMap<&str, &Bead> = seen.beads.iter().map(|b| (b.id.as_str(), b)).collect();
    let mut out: Vec<Leftover> = seen
        .objects
        .iter()
        .filter_map(|object| {
            let with_session: Vec<(&Bead, &str)> = object
                .beads
                .iter()
                .filter_map(|id| beads.get(id.as_str()))
                .filter_map(|b| Some((*b, b.session.as_deref()?)))
                .collect();
            if with_session.iter().any(|(b, _)| b.held || b.run_live) {
                return None;
            }
            let (bead, session) = *with_session.first()?;
            Some(Leftover {
                object,
                bead,
                session,
                backend: &seen.backend,
                unsupported: &seen.unsupported,
            })
        })
        .collect();
    out.sort_by(|a, b| (a.object.kind, &a.object.name).cmp(&(b.object.kind, &b.object.name)));
    out
}

/// Clears each held leftover alarm no longer standing; raises each standing one, a held one when
/// due and a new one only up to the cap. A new container is offered to its runbook instead, and
/// raised when it stands at a reading asked (`asked_ms`) after the attempt ended.
fn check(seen: &Seen, carry: &mut Carry, asked_ms: u64, now_ms: u64) -> Vec<Effect> {
    let found = leftovers(seen);
    let standing: BTreeSet<String> = found.iter().map(Leftover::reference).collect();
    let noted: BTreeSet<&str> = seen.noted.iter().map(String::as_str).collect();
    let ended: Vec<String> = noted
        .iter()
        .filter(|r| r.starts_with(REF_PREFIX) && !standing.contains(**r))
        .map(|r| r.to_string())
        .collect();
    let mut effects = vec![];
    if !ended.is_empty() {
        effects.push(Alarm::Clear { references: ended }.effect(now_ms));
    }
    let containers: BTreeSet<&str> = found
        .iter()
        .filter(|l| l.object.kind == Kind::Container)
        .map(|l| l.object.name.as_str())
        .collect();
    carry
        .containers
        .retain(|name, _| containers.contains(name.as_str()));
    let mut raised = 0;
    let mut untried: Vec<&Leftover> = vec![];
    for l in &found {
        let trial = carry.containers.get(&l.object.name);
        let said = trial.map(|t| t.said.as_str());
        if noted.contains(l.reference().as_str()) {
            effects.push(l.alarm(said).if_due().effect(now_ms));
            continue;
        }
        if l.object.kind == Kind::Container {
            match trial.map(|t| t.ended_ms) {
                None => {
                    untried.push(l);
                    continue;
                }
                Some(Some(ended)) if ended <= asked_ms => {}
                Some(_) => continue,
            }
        }
        if raised < CAP {
            raised += 1;
            effects.push(l.alarm(said).effect(now_ms));
        }
    }
    if carry.waiting.is_none() && !untried.is_empty() {
        effects.push(offer(&untried, carry, now_ms));
    }
    effects
}

/// One attempt for each bead with an untried container.
fn offer(untried: &[&Leftover], carry: &mut Carry, now_ms: u64) -> Effect {
    let mut beads: Vec<String> = vec![];
    let mut candidates = vec![];
    for l in untried {
        if !beads.contains(&l.bead.id) {
            beads.push(l.bead.id.clone());
            candidates.push(l.candidate());
        }
        carry.containers.insert(
            l.object.name.clone(),
            Trial {
                bead: l.bead.id.clone(),
                ..Trial::default()
            },
        );
    }
    carry.waiting = Some(Waiting {
        id: None,
        since_ms: now_ms,
        beads,
    });
    let offer = Offer {
        from: AskKind::Leftover,
        candidates,
    };
    Effect::Request(Request {
        name: SOP_MATCH.into(),
        key: format!("{NAME}:{now_ms}"),
        input: serde_json::to_string(&offer).unwrap_or_default(),
        deadline_ms: DEADLINE_MS,
    })
}

fn result_of(id: u64) -> Effect {
    Effect::Probe(Request {
        name: SOP_RESULT.into(),
        key: String::new(),
        input: id.to_string(),
        deadline_ms: DEADLINE_MS,
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decide {
    /// The answer to the offer: the attempt's id, or why nothing was started.
    fn started(carry: &mut Carry, outcome: &Outcome, now_ms: u64) -> Vec<Effect> {
        let why = match outcome {
            Outcome::Succeeded(body) => match serde_json::from_str::<Started>(body) {
                Ok(started) => {
                    if let Some(w) = carry.waiting.as_mut() {
                        w.id = Some(started.id);
                    }
                    return vec![];
                }
                Err(e) => e.to_string(),
            },
            Outcome::TimedOut {
                lost_at_restart: true,
            } => {
                carry.forget();
                return vec![];
            }
            Outcome::Failed(why) => why.clone(),
            Outcome::TimedOut { .. } | Outcome::Shadowed => format!("{SOP_MATCH} gave no answer"),
        };
        carry.end(now_ms, |_| format!("nothing was run: {why}"));
        vec![read(READ, &now_ms)]
    }

    fn result(carry: &mut Carry, asked: &str, body: &str, now_ms: u64) -> Vec<Effect> {
        let ours = carry.waiting.as_ref().and_then(|w| w.id);
        if ours.is_none() || asked.parse().ok() != ours {
            return vec![];
        }
        match serde_json::from_str::<Attempt>(body) {
            Ok(Attempt::Done(tried)) => {
                carry.end(now_ms, |i| match tried.get(i) {
                    Some(Tried { note: Some(n), .. }) => n.clone(),
                    _ => "did not say what it ran".into(),
                });
                vec![read(READ, &now_ms)]
            }
            Ok(Attempt::Unknown) => {
                carry.forget();
                vec![]
            }
            Ok(Attempt::Pending) | Err(_) => vec![],
        }
    }
}

impl Decider for Decide {
    type State = Carry;
    type Config = ();
    const ROWS: &'static [Row] = &[Row::Map("containers"), Row::Field("waiting")];
    const UNITS: &'static [&'static str] = &["*"];

    fn min_gap_ms(_: &()) -> u64 {
        EVERY_MS
    }

    fn configure(_: &Values) -> Result<(), String> {
        Ok(())
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, ()>) -> Decision<Carry> {
        let mut carry = input.carried.clone();
        let now = input.now_ms;
        let effects = match input.event {
            Event::Woke => {
                if carry
                    .waiting
                    .as_ref()
                    .is_some_and(|w| now.saturating_sub(w.since_ms) >= ABANDON_MS)
                {
                    carry.end(now, |_| "ran an attempt that never ended".into());
                }
                let poll = carry.waiting.as_ref().and_then(|w| w.id).map(result_of);
                std::iter::once(read(READ, &now)).chain(poll).collect()
            }
            Event::Answered { asked, outcome } if asked.name == SOP_MATCH => {
                Decide::started(&mut carry, outcome, now)
            }
            Event::Answered {
                asked,
                outcome: Outcome::Succeeded(body),
            } if asked.name == SOP_RESULT => Decide::result(&mut carry, &asked.input, body, now),
            event => match heard(event, READ) {
                Heard::Read {
                    asked,
                    body: Ok(body),
                } => serde_json::from_str::<Seen>(body).map_or_else(
                    |_| vec![],
                    |seen| check(&seen, &mut carry, asked.parse().unwrap_or(now), now),
                ),
                _ => vec![],
            },
        };
        Decision {
            effects,
            next_wake_ms: carry.waiting.as_ref().map(|_| now + POLL_MS),
            carry,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::ALARM;
    use decider::Asked;

    const NOW_MS: u64 = 1_000_000;

    fn object(kind: Kind, name: &str, beads: &[&str]) -> Object {
        Object {
            kind,
            name: name.into(),
            beads: beads.iter().map(|b| b.to_string()).collect(),
        }
    }

    fn ended(id: &str) -> Bead {
        Bead {
            id: id.into(),
            session: Some(format!("uuid-{id}")),
            held: false,
            run_live: false,
        }
    }

    fn quiet() -> Seen {
        Seen {
            objects: vec![],
            beads: vec![],
            noted: vec![],
            backend: Backend {
                name: "podman".into(),
                endpoint: None,
            },
            unsupported: vec![],
        }
    }

    fn turn_at(event: &Event, carried: &Carry, now_ms: u64) -> Decision<Carry> {
        Decide.decide(&Input {
            event,
            now_ms,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &(),
        })
    }

    fn turn(event: &Event) -> Decision<Carry> {
        turn_at(event, &Carry::default(), NOW_MS)
    }

    fn answered(outcome: Outcome) -> Event {
        Event::Answered {
            asked: Asked {
                name: READ.into(),
                input: "null".into(),
            },
            outcome,
        }
    }

    fn raised(d: &Decision<Carry>) -> Vec<Alarm> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    fn read_of(seen: &Seen) -> Event {
        answered(Outcome::Succeeded(serde_json::to_string(seen).unwrap()))
    }

    fn reading(seen: &Seen) -> Vec<Alarm> {
        raised(&turn(&read_of(seen)))
    }

    fn event(name: &str, input: &str, body: impl Serialize) -> Event {
        Event::Answered {
            asked: Asked {
                name: name.into(),
                input: input.into(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(&body).unwrap()),
        }
    }

    fn offered(d: &Decision<Carry>) -> Option<Offer> {
        d.effects.iter().find_map(|e| match e {
            Effect::Request(r) if r.name == SOP_MATCH => serde_json::from_str(&r.input).ok(),
            _ => None,
        })
    }

    /// The state once `first`'s attempt has ended with `note` for every candidate.
    fn ended_with(first: &Decision<Carry>, note: &str) -> Carry {
        let tried: Vec<Tried> = offered(first)
            .expect("an offer")
            .candidates
            .iter()
            .map(|_| Tried {
                handled: false,
                note: Some(note.into()),
            })
            .collect();
        let started = turn_at(
            &event(SOP_MATCH, "", Started { id: 1 }),
            &first.carry,
            NOW_MS,
        );
        turn_at(
            &event(SOP_RESULT, "1", Attempt::Done(tried)),
            &started.carry,
            NOW_MS + 1,
        )
        .carry
    }

    /// What a reading taken after its containers' attempt raises.
    fn paged(seen: &Seen) -> Vec<Alarm> {
        let first = turn(&read_of(seen));
        let after = ended_with(&first, "nothing was run: no runbook matches this title");
        raised(&turn_at(&read_of(seen), &after, NOW_MS + 2))
    }

    #[test_id(tvz7zr8)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = turn(&Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, None);
    }

    #[test_id(towphx3)]
    #[test]
    fn an_object_of_an_ended_session_raises_its_leftover_under_the_first_bead_with_a_session() {
        let seen = Seen {
            objects: vec![object(
                Kind::Volume,
                "vol-a",
                &["sp-none", "sp-a1", "sp-b2"],
            )],
            beads: vec![
                Bead {
                    session: None,
                    ..ended("sp-none")
                },
                ended("sp-a1"),
                ended("sp-b2"),
            ],
            ..quiet()
        };
        let [Alarm::Raise {
            title,
            body,
            priority: 2,
            reference,
            cause,
            if_due: false,
            escalates: false,
        }] = &reading(&seen)[..]
        else {
            panic!()
        };
        assert_eq!(
            title,
            "SESSION LEFTOVER: volume vol-a of sp-a1 (uuid-sp-a1)"
        );
        assert!(body.contains("`podman volume inspect vol-a`"), "{body}");
        assert_eq!(reference, "incident:session-leftover-volume-vol-a");
        assert_eq!(cause, "session-leftover");
    }

    #[test_id(t9bj5fm)]
    #[test]
    fn a_docker_leftover_inspects_against_the_daemon_and_lists_what_the_backend_cannot_show() {
        let seen = Seen {
            objects: vec![object(Kind::Container, "c1", &["sp-a1"])],
            beads: vec![ended("sp-a1")],
            backend: Backend {
                name: "docker".into(),
                endpoint: Some("unix:///run/user/1000/docker.sock".into()),
            },
            unsupported: vec!["the container's create command".into()],
            ..quiet()
        };
        let [Alarm::Raise {
            body, reference, ..
        }] = &paged(&seen)[..]
        else {
            panic!()
        };
        assert!(
            body.contains("`docker -H unix:///run/user/1000/docker.sock container inspect c1`"),
            "{body}"
        );
        assert!(body.contains("cannot show: the container's create command"), "{body}");
        assert_eq!(reference, "incident:session-leftover-container-c1");
        let volume = Seen {
            objects: vec![object(Kind::Volume, "v1", &["sp-a1"])],
            ..seen.clone()
        };
        let [Alarm::Raise { body, .. }] = &reading(&volume)[..] else {
            panic!()
        };
        assert!(
            body.contains("`docker -H unix:///run/user/1000/docker.sock volume inspect v1`"),
            "{body}"
        );
        let nothing = Seen {
            objects: vec![],
            noted: vec!["incident:session-leftover-volume-gone".into()],
            ..seen.clone()
        };
        assert_eq!(
            reading(&nothing),
            [Alarm::Clear {
                references: vec!["incident:session-leftover-volume-gone".into()]
            }]
        );
        let none = Seen { noted: vec![], ..nothing };
        assert!(reading(&none).is_empty());
        assert!(!paged(&Seen { unsupported: vec![], ..seen }).iter().any(|a| matches!(a, Alarm::Raise{body,..} if body.contains("cannot show"))));
    }

    #[test_id(tfmryt7)]
    #[test]
    fn the_cap_holds_back_the_twenty_first_new_leftover_but_not_one_already_held() {
        let names: Vec<String> = (0..=CAP).map(|i| format!("c{i:02}")).collect();
        let mut seen = Seen {
            objects: names
                .iter()
                .map(|n| object(Kind::Container, n, &["sp-a1"]))
                .collect(),
            beads: vec![ended("sp-a1")],
            ..quiet()
        };
        let raised = paged(&seen);
        assert_eq!(raised.len(), CAP);
        assert!(
            !raised
                .iter()
                .any(|a| matches!(a, Alarm::Raise { reference, .. } if reference.ends_with("c20"))),
            "{raised:?}"
        );
        seen.noted = vec!["incident:session-leftover-container-c00".into()];
        let again = paged(&seen);
        assert_eq!(again.len(), CAP + 1);
        assert!(matches!(&again[0], Alarm::Raise { if_due: true, .. }));
    }

    #[test_id(t51plj3)]
    #[test]
    fn an_object_of_a_held_or_run_live_bead_raises_nothing() {
        for bead in [
            Bead {
                held: true,
                ..ended("sp-a1")
            },
            Bead {
                run_live: true,
                ..ended("sp-a1")
            },
        ] {
            let seen = Seen {
                objects: vec![object(Kind::Unit, "u.service", &["sp-b2", "sp-a1"])],
                beads: vec![ended("sp-b2"), bead],
                ..quiet()
            };
            assert!(reading(&seen).is_empty());
        }
    }

    #[test_id(tuunh0i)]
    #[test]
    fn an_object_gone_clears_its_held_alarm_and_nothing_else() {
        let seen = Seen {
            objects: vec![object(Kind::Unit, "u.service", &["sp-a1"])],
            beads: vec![ended("sp-a1")],
            noted: vec![
                "incident:session-leftover-unit-u.service".into(),
                "incident:session-leftover-volume-gone".into(),
                "incident:other".into(),
            ],
            ..quiet()
        };
        let alarms = reading(&seen);
        assert_eq!(
            alarms[0],
            Alarm::Clear {
                references: vec!["incident:session-leftover-volume-gone".into()]
            }
        );
        assert!(matches!(&alarms[1..], [Alarm::Raise { if_due: true, .. }]));
    }

    #[test_id(t8uttaq)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing() {
        for outcome in [
            Outcome::Failed("leftovers.read: podman: no answer".into()),
            Outcome::TimedOut {
                lost_at_restart: true,
            },
        ] {
            assert!(turn(&answered(outcome)).effects.is_empty());
        }
    }

    fn two_of_one_bead() -> Seen {
        Seen {
            objects: vec![
                object(Kind::Container, "c1", &["sp-a1"]),
                object(Kind::Container, "c2", &["sp-a1"]),
                object(Kind::Volume, "v1", &["sp-a1"]),
            ],
            beads: vec![ended("sp-a1")],
            ..quiet()
        }
    }

    #[test_id(tkj94zt)]
    #[test]
    fn a_new_container_is_offered_once_a_bead_and_paged_only_by_a_reading_asked_after_the_attempt() {
        let seen = two_of_one_bead();
        let first = turn(&read_of(&seen));
        assert!(
            matches!(&raised(&first)[..], [Alarm::Raise { reference, .. }] if reference.ends_with("volume-v1")),
            "a volume pages at once and no container does"
        );
        let offer = offered(&first).unwrap();
        assert_eq!(offer.from, AskKind::Leftover);
        let [candidate] = &offer.candidates[..] else {
            panic!("one run for the bead: {offer:?}")
        };
        assert!(
            candidate.payload.starts_with("SESSION LEFTOVER: container c1 of sp-a1")
                && candidate.payload.contains("bead=sp-a1"),
            "{candidate:?}"
        );
        let noted = Seen {
            noted: vec!["incident:session-leftover-volume-v1".into()],
            ..seen.clone()
        };
        let again = turn_at(&read_of(&noted), &first.carry, NOW_MS + 1);
        assert!(offered(&again).is_none(), "the attempt is in flight");

        let after = ended_with(&first, "ran `x`: exit code 1");
        let stale = event(READ, &NOW_MS.to_string(), &noted);
        assert_eq!(raised(&turn_at(&stale, &after, NOW_MS + 2)).len(), 1);
        let fresh = event(READ, &(NOW_MS + 2).to_string(), &noted);
        let d = turn_at(&fresh, &after, NOW_MS + 3);
        let pages = raised(&d);
        assert_eq!(pages.len(), 3, "{pages:?}");
        let Alarm::Raise { body, .. } = &pages[0] else {
            panic!()
        };
        for part in [
            RUNBOOK,
            "`testenv session-reap --bead sp-a1`",
            "ran `x`: exit code 1",
            "`podman container inspect c1`",
        ] {
            assert!(body.contains(part), "{part}: {body}");
        }
        assert!(offered(&d).is_none(), "a standing container is not run again");
    }

    #[test_id(thnos47)]
    #[test]
    fn a_container_gone_at_the_next_reading_raises_nothing() {
        let seen = two_of_one_bead();
        let after = ended_with(&turn(&read_of(&seen)), "ran `x`: exit 0");
        let gone = Seen {
            objects: vec![],
            ..seen
        };
        let d = turn_at(&read_of(&gone), &after, NOW_MS + 2);
        assert!(raised(&d).is_empty() && offered(&d).is_none());
        assert_eq!(d.carry, Carry::default());
    }

    #[test_id(ti1tdri)]
    #[test]
    fn an_attempt_that_could_not_start_pages_saying_why_and_one_lost_to_a_restart_is_made_again() {
        let seen = Seen {
            objects: vec![object(Kind::Container, "c1", &["sp-a1"])],
            beads: vec![ended("sp-a1")],
            ..quiet()
        };
        let first = turn(&read_of(&seen));
        let end = |outcome| {
            let e = Event::Answered {
                asked: Asked {
                    name: SOP_MATCH.into(),
                    input: String::new(),
                },
                outcome,
            };
            turn_at(&e, &first.carry, NOW_MS + 1).carry
        };
        let failed = end(Outcome::Failed("source-watchers exited".into()));
        let pages = raised(&turn_at(&read_of(&seen), &failed, NOW_MS + 2));
        assert!(
            matches!(&pages[..], [Alarm::Raise { body, .. }] if body.contains("nothing was run: source-watchers exited")),
            "{pages:?}"
        );
        let lost = end(Outcome::TimedOut {
            lost_at_restart: true,
        });
        assert!(offered(&turn_at(&read_of(&seen), &lost, NOW_MS + 2)).is_some());
    }

    #[test_id(t3xr4e0)]
    #[test]
    fn a_wake_with_an_attempt_in_flight_asks_how_it_stands() {
        let first = turn(&read_of(&two_of_one_bead()));
        let started = turn_at(
            &event(SOP_MATCH, "", Started { id: 7 }),
            &first.carry,
            NOW_MS,
        );
        assert_eq!(started.next_wake_ms, Some(NOW_MS + POLL_MS));
        let woke = turn_at(&Event::Woke, &started.carry, NOW_MS + POLL_MS);
        assert!(woke
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Probe(r) if r.name == SOP_RESULT && r.input == "7")));
    }
}
