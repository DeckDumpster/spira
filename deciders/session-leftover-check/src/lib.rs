//! SESSION LEFTOVER: a container of the selected backend, volume or user unit that names the worktree or bead of a
//! session that has ended, with no live holder, gate run or round. Detect only: nothing is removed
//! or stopped.

use std::collections::{BTreeMap, BTreeSet};

use decider::{Ask, Decider, Decision, Effect, Input, Values};
use serde::{Deserialize, Serialize};

use crate::sentinel_wire::{heard, read, Alarm, Heard, EVERY_MS};

pub const NAME: &str = "session-leftover-check";
/// The message that asks for the host's session objects and the beads they name.
pub const READ: &str = "source-disk.leftovers.read";
const REF_PREFIX: &str = "incident:session-leftover-";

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

    fn alarm(&self) -> Alarm {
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
        let body = format!(
            "The {kind} `{name}` names {bead}, whose session {session} has ended and which has no live holder, gate run or round. A session's {backend} containers and volumes and its `systemctl --user` units live outside its control group, so ending the session did not end them.\n{unsupported}\nInspect it with `{inspect}`; nothing has been removed or stopped.\n",
            bead = self.bead.id,
            session = self.session,
            backend = self.backend.name,
        );
        let title = format!(
            "SESSION LEFTOVER: {kind} {name} of {} ({})",
            self.bead.id, self.session
        );
        Alarm::raise(&title, &body, 2, &self.reference(), "session-leftover")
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
/// due and a new one only up to the cap.
fn check(seen: &Seen, now_ms: u64) -> Vec<Effect> {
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
    let mut raised = 0;
    for l in &found {
        if noted.contains(l.reference().as_str()) {
            effects.push(l.alarm().if_due().effect(now_ms));
        } else if raised < CAP {
            raised += 1;
            effects.push(l.alarm().effect(now_ms));
        }
    }
    effects
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Decide;

impl Decider for Decide {
    type State = ();
    type Config = ();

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
                decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                decision.effects = vec![read(READ, &())];
            }
            Heard::Read { body: Ok(body), .. } => {
                if let Ok(seen) = serde_json::from_str::<Seen>(body) {
                    decision.effects = check(&seen, input.now_ms);
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::ALARM;
    use decider::{Asked, Event, Outcome};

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

    fn turn(event: &Event) -> Decision<()> {
        Decide.decide(&Input {
            event,
            now_ms: NOW_MS,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &(),
            config: &(),
        })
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

    fn reading(seen: &Seen) -> Vec<Alarm> {
        turn(&answered(Outcome::Succeeded(
            serde_json::to_string(seen).unwrap(),
        )))
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
            _ => None,
        })
        .collect()
    }

    #[test_id(tvz7zr8)]
    #[test]
    fn a_wake_asks_the_source_and_wakes_again() {
        let d = turn(&Event::Woke);
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        assert_eq!(p.name, READ);
        assert_eq!(d.next_wake_ms, Some(NOW_MS + EVERY_MS));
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
        }] = &reading(&seen)[..]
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
        assert!(!reading(&Seen { unsupported: vec![], ..seen }).iter().any(|a| matches!(a, Alarm::Raise{body,..} if body.contains("cannot show"))));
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
        let raised = reading(&seen);
        assert_eq!(raised.len(), CAP);
        assert!(
            !raised
                .iter()
                .any(|a| matches!(a, Alarm::Raise { reference, .. } if reference.ends_with("c20"))),
            "{raised:?}"
        );
        seen.noted = vec!["incident:session-leftover-container-c00".into()];
        let again = reading(&seen);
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
}
