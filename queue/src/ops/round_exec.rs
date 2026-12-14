//! A pass sent to a repository's named round executor: its identifier and exact inputs are on
//! the round's record before it is sent, so a certify that finds the pass again can tell whether
//! it is still the pass for this state of the round.

use spira_config::input_hash::sha256_hex;

use crate::model::Member;
use crate::ports::ExecutorContext;
use crate::records::Kv;

const PASS: &str = "exec-pass";
const STATE: &str = "exec-state";
const SEQ: &str = "exec-seq";
const INPUT: &str = "exec-in.";
const PRIOR: &str = "exec-prior.";
/// Sent, and not yet acknowledged: the executor still keeps its result.
const SENT: &str = "sent";
const ACKED: &str = "acked";
/// An input a recovered pass takes from the record: the rerun step is derived from earlier passes
/// of the round, which the recorded pass has already joined.
const FROM_RECORD: &str = "only";
const NETWORK: &str = "testenv-network";
const SECURITY: &str = "testenv-fixture-security";
const EXECUTOR: &str = "executor";

/// A snapshot's rows without its `#` header lines: the header carries the query time, which is not an input.
fn effective_rows(snapshot: &str) -> String {
    snapshot
        .split_inclusive('\n')
        .filter(|l| !l.starts_with('#'))
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Inputs(Vec<(String, String)>);

/// The registered round checks a pass of the native lane is earned under: their identity and each
/// fixture's registered digest.
pub(super) struct RoundChecks {
    pub identity: String,
    pub fixtures: Vec<(String, String)>,
}

pub(super) struct Selection<'a> {
    pub host_only: bool,
    pub only: Option<&'a str>,
    pub deny_list: &'a str,
    /// The repository's CI entry: command, image and workdir.
    pub ci: Option<(&'a str, &'a str, &'a str)>,
    pub round_checks: Option<&'a RoundChecks>,
}

impl Inputs {
    pub(super) fn of(
        base: &str,
        head: &str,
        members: &[Member],
        context: &ExecutorContext,
        selection: &Selection,
    ) -> Inputs {
        let mut v = vec![
            ("base".to_string(), base.to_string()),
            ("head".to_string(), head.to_string()),
        ];
        v.extend(
            members
                .iter()
                .map(|m| (format!("member.{}", m.id), m.tip.clone())),
        );
        v.extend([
            (
                "deny-list".to_string(),
                sha256_hex(effective_rows(selection.deny_list).as_bytes()),
            ),
            ("host-only".to_string(), selection.host_only.to_string()),
            (
                FROM_RECORD.to_string(),
                selection.only.unwrap_or("-").to_string(),
            ),
            (
                "ci-entry".to_string(),
                selection
                    .ci
                    .map_or("-".to_string(), |(c, i, w)| format!("{c}|{i}|{w}")),
            ),
            ("check-policy".to_string(), context.policy.clone()),
            ("driver".to_string(), context.driver.clone()),
            (NETWORK.to_string(), context.network.clone()),
            (SECURITY.to_string(), context.fixture_security.clone()),
            (EXECUTOR.to_string(), context.executor.clone()),
        ]);
        if let Some(rc) = selection.round_checks {
            v.extend(
                rc.fixtures
                    .iter()
                    .map(|(n, d)| (format!("fixture.{n}"), d.clone())),
            );
            v.push(("round-checks".to_string(), rc.identity.clone()));
        }
        Inputs(v)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The first input `self` and `other` disagree on, named with both values.
    fn difference(&self, other: &Inputs) -> Option<String> {
        let names = self.0.iter().chain(&other.0).map(|(n, _)| n.as_str());
        names
            .filter(|n| *n != FROM_RECORD)
            .find(|n| {
                // A profile nobody could read is evidence of no profile, not even the same one.
                let unread = [NETWORK, SECURITY].contains(n)
                    && other.get(n).is_some_and(|v| v.starts_with("unreadable"));
                unread || self.get(n) != other.get(n)
            })
            .map(|n| {
                format!(
                    "{n} ({} then, {} now)",
                    self.get(n).unwrap_or("absent"),
                    other.get(n).unwrap_or("absent")
                )
            })
    }
}

/// What this certify does about the pass the round's record names.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Plan {
    /// The recorded pass is for this state and the executor may still hold it: attach or collect.
    Recover { id: String, only: Option<String> },
    /// A pass of its own, which ends the recorded one if that is still held.
    Fresh { id: String, ends: Option<Ended> },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Ended {
    pub id: String,
    /// The executor may still be running it or keeping its result.
    pub held: bool,
    /// What differs between its inputs and the round's now; none when the round moved on past it.
    pub differs: Option<String>,
    /// The executor it was sent to; none on a record that did not name one.
    pub executor: Option<String>,
}

fn recorded_inputs(kv: &Kv) -> Inputs {
    Inputs(
        kv.lines
            .iter()
            .filter_map(|(k, v)| Some((k.strip_prefix(INPUT)?.to_string(), v.clone())))
            .collect(),
    )
}

pub(super) fn recorded_pass(kv: &Kv) -> Option<&str> {
    kv.get(PASS).filter(|p| !p.is_empty())
}

/// The executor the recorded pass was sent to.
pub(super) fn recorded_executor(kv: &Kv) -> Option<&str> {
    kv.get(&format!("{INPUT}{EXECUTOR}"))
}

/// The recorded pass of a round whose repository no longer registers an executor.
pub(super) fn unregistered(kv: &Kv) -> Option<Ended> {
    let executor = recorded_executor(kv)?;
    Some(Ended {
        id: recorded_pass(kv)?.to_string(),
        held: kv.get(STATE) == Some(SENT),
        differs: Some(format!("{EXECUTOR} ({executor} then, none now)")),
        executor: Some(executor.to_string()),
    })
}

/// `open` is a pass of the round that has no verdict yet and no process driving it.
pub(super) fn plan(kv: &Kv, batch: &str, open: bool, now: &Inputs) -> Plan {
    let next = |kv: &Kv| {
        let seq: u64 = kv.get(SEQ).and_then(|s| s.parse().ok()).unwrap_or(0) + 1;
        let batch: String = batch
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        format!("{batch}.p{seq}")
    };
    let Some(id) = recorded_pass(kv) else {
        return Plan::Fresh {
            id: next(kv),
            ends: None,
        };
    };
    let then = recorded_inputs(kv);
    let differs = then.difference(now);
    let held = kv.get(STATE) == Some(SENT);
    if open && held && differs.is_none() {
        return Plan::Recover {
            id: id.to_string(),
            only: then
                .get(FROM_RECORD)
                .filter(|o| *o != "-")
                .map(String::from),
        };
    }
    Plan::Fresh {
        id: next(kv),
        ends: Some(Ended {
            id: id.to_string(),
            held,
            differs,
            executor: then.get(EXECUTOR).map(String::from),
        }),
    }
}

fn keep_as_prior(kv: &mut Kv) {
    let Some(old) = recorded_pass(kv).map(String::from) else {
        return;
    };
    let then = recorded_inputs(kv);
    kv.lines.retain(|(k, _)| !k.starts_with(PRIOR));
    for (n, v) in &then.0 {
        kv.push(&format!("{PRIOR}{old}.{n}"), v);
    }
}

/// Takes the recorded pass off the record, so what the round earns next is not judged by it.
pub(super) fn retire(kv: &mut Kv) {
    keep_as_prior(kv);
    kv.lines.retain(|(k, _)| !k.starts_with(INPUT));
    kv.remove(PASS);
    kv.remove(STATE);
}

/// Puts the pass and its inputs on the record. The pass it supersedes stays, with the inputs it
/// was started with, as the one prior pass; an older prior is dropped.
pub(super) fn record(kv: &mut Kv, id: &str, inputs: &Inputs, supersedes: bool) {
    if supersedes {
        keep_as_prior(kv);
    }
    kv.lines.retain(|(k, _)| !k.starts_with(INPUT));
    let seq: u64 = kv.get(SEQ).and_then(|s| s.parse().ok()).unwrap_or(0);
    let recorded_seq = id
        .rsplit_once(".p")
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(seq);
    for (k, v) in [
        (PASS, id.to_string()),
        (STATE, SENT.to_string()),
        (SEQ, seq.max(recorded_seq).to_string()),
    ] {
        kv.remove(k);
        kv.push(k, &v);
    }
    for (n, v) in &inputs.0 {
        kv.push(&format!("{INPUT}{n}"), v);
    }
}

pub(super) fn acknowledged(kv: &mut Kv) {
    if recorded_pass(kv).is_none() {
        return;
    }
    kv.remove(STATE);
    kv.push(STATE, ACKED);
}

/// Whether the round's record says the executor still keeps the pass's result.
pub(super) fn kept(kv: &Kv) -> bool {
    recorded_pass(kv).is_some() && kv.get(STATE) == Some(SENT)
}

/// Why the recorded pass's evidence does not count for a round whose inputs are `now`.
pub(super) fn stale_evidence(kv: &Kv, now: &Inputs) -> Option<String> {
    let id = recorded_pass(kv)?;
    let differs = recorded_inputs(kv).difference(now)?;
    Some(format!(
        "pass {id} ran with other inputs: {differs}; its evidence is refused for this state of the round"
    ))
}

/// `next` is what happens instead, as the end of the sentence.
pub(super) fn refusal(ended: &Ended, next: &str) -> Option<String> {
    ended.differs.as_ref().map(|d| {
        format!(
            "pass {} ran with other inputs: {d}; its evidence is refused for this state of the round, and {next}",
            ended.id
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ExecutorContext {
        ExecutorContext {
            driver: "release=1;contract=c".into(),
            policy: "none".into(),
            network: "default".into(),
            fixture_security: "[\"builtin\"]".into(),
            executor: "exec/one".into(),
        }
    }

    fn inputs(head: &str, deny: &str) -> Inputs {
        let members = [Member {
            id: "sp-a".into(),
            tip: "t1".into(),
        }];
        Inputs::of(
            "b0",
            head,
            &members,
            &ctx(),
            &Selection {
                host_only: false,
                only: None,
                deny_list: deny,
                ci: None,
                round_checks: None,
            },
        )
    }

    #[test_id(ttno6lk)]
    #[test]
    fn a_round_with_no_recorded_pass_is_given_the_first_pass() {
        let plan = plan(&Kv::default(), "round-9", true, &inputs("h1", ""));
        assert_eq!(
            plan,
            Plan::Fresh {
                id: "round-9.p1".into(),
                ends: None
            }
        );
    }

    #[test_id(taey7fp)]
    #[test]
    fn an_open_pass_on_the_same_inputs_is_recovered_not_started_again() {
        let mut kv = Kv::default();
        record(&mut kv, "round-9.p1", &inputs("h1", "d"), false);
        let again = plan(&kv, "round-9", true, &inputs("h1", "d"));
        assert_eq!(
            again,
            Plan::Recover {
                id: "round-9.p1".into(),
                only: None
            }
        );
    }

    #[test_id(tc3da3x)]
    #[test]
    fn a_changed_head_or_deny_list_is_named_and_gives_a_new_identifier() {
        let mut kv = Kv::default();
        record(&mut kv, "round-9.p1", &inputs("h1", "d"), false);
        for (now, named) in [
            (inputs("h2", "d"), "head (h1 then, h2 now)"),
            (inputs("h1", "e"), "deny-list"),
        ] {
            let Plan::Fresh { id, ends: Some(e) } = plan(&kv, "round-9", true, &now) else {
                panic!("a pass on other inputs was recovered");
            };
            assert_eq!(id, "round-9.p2");
            assert!(e.held && e.differs.as_deref().unwrap().starts_with(named));
        }
    }

    #[test_id(ttkwibd)]
    #[test]
    fn a_pass_with_a_verdict_is_never_recovered_and_an_acknowledged_one_is_not_held() {
        let mut kv = Kv::default();
        record(&mut kv, "round-9.p1", &inputs("h1", ""), false);
        assert!(matches!(
            plan(&kv, "round-9", false, &inputs("h1", "")),
            Plan::Fresh { .. }
        ));
        acknowledged(&mut kv);
        let Plan::Fresh { ends: Some(e), .. } = plan(&kv, "round-9", true, &inputs("h1", ""))
        else {
            panic!("an acknowledged pass was recovered");
        };
        assert!(!e.held);
    }

    #[test_id(tft6yjx)]
    #[test]
    fn the_superseded_pass_keeps_its_original_inputs_on_the_record() {
        let mut kv = Kv::default();
        record(&mut kv, "round-9.p1", &inputs("h1", ""), false);
        record(&mut kv, "round-9.p2", &inputs("h2", ""), true);
        assert_eq!(kv.get("exec-prior.round-9.p1.head"), Some("h1"));
        assert_eq!(kv.get("exec-in.head"), Some("h2"));
        assert_eq!(kv.get("exec-pass"), Some("round-9.p2"));
        record(&mut kv, "round-9.p3", &inputs("h3", ""), true);
        assert!(kv.get("exec-prior.round-9.p1.head").is_none());
        assert_eq!(kv.get("exec-prior.round-9.p2.head"), Some("h2"));
    }
}
