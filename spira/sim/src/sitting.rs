//! A fake's session: its moves go to the world's real lifecycle machine, its branch records whose
//! commits it carries, and the judges end it when they say so.

use crate::fakes::{Answer, EndAs, Fake, Move, Seen};
use crate::judge::{self, Session, BEAT_MS};
use crate::loopworld::{Due, Lc};
use crate::messages::Delivery;
use lifecycle::bead::{BeadEventKind, BeadState, HoldKind};
use lifecycle::reason::HoldCause;
use saga::{Body, Busy, Kind, Outcome, Speaker, Spent, Told, Told2Agent, Why};
use serde_json::json;

/// How often a fake takes a move, in virtual milliseconds.
pub const STEP_MS: u64 = 5_000;

pub fn amendment_topic(bead: &str) -> String {
    format!("bead/{bead}/amendment")
}

/// The commits a simulated branch holds: whose they are, and how many edits it has had.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Branch {
    pub carries: Vec<String>,
    pub edits: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Amendment {
    pub id: String,
    pub text: String,
    pub acked: bool,
}

/// The tip of `bead`'s branch at its `edits`th edit in its `session`th session: forty hex digits.
fn branch_tip(bead: &str, session: usize, edits: usize) -> String {
    let hex: String = bead.bytes().map(|b| format!("{b:02x}")).collect();
    let tail = &hex[hex.len().saturating_sub(32)..];
    format!("{session:02x}{edits:06x}{tail:0>32}")
}

impl Lc {
    /// What the world says of a branch about to be submitted: it carries the commits of a sibling
    /// a round ejected, which the claim's stack does not name.
    fn branch_refusal(&self, bead: &str) -> Option<String> {
        let held = self.rows.get(bead)?;
        let branch = self.branches.get(bead)?;
        let ejected = branch.carries.iter().find(|id| {
            *id != bead
                && !held.stack.contains_key(*id)
                && self
                    .rows
                    .get(*id)
                    .is_some_and(|r| r.state != BeadState::Landed && r.ejected_red_tip.is_some())
        })?;
        Some(format!(
            "refused: this branch carries commits of ejected sibling {ejected}, which a round ejected as red; rebase the branch off those commits, then run `work submit` again"
        ))
    }

    fn submit_branch(
        &mut self,
        now: u64,
        unit: &str,
        bead: &str,
        file: &str,
    ) -> Result<(), String> {
        let edits = self.branches.get(bead).map_or(0, |b| b.edits);
        let session = self.sessions.get(bead).copied().unwrap_or(1);
        let tip = branch_tip(bead, session, edits);
        if let Some(why) = self.branch_refusal(bead) {
            self.refused.push(why.clone());
            return Err(why);
        }
        self.apply(now, bead, unit, BeadEventKind::Submit { tip: tip.clone() })?;
        let landings = self.landed.iter().filter(|(_, f)| f == file).count();
        self.built_on.insert(tip.clone(), landings);
        self.submitted.entry(bead.into()).or_default().push(tip);
        Ok(())
    }

    /// The operator amends `bead`; a live session hears it through the world's messages.
    pub fn amend(&mut self, bead: &str, id: &str, text: &str) {
        self.amendments
            .entry(bead.into())
            .or_default()
            .push(Amendment {
                id: id.into(),
                text: text.into(),
                acked: false,
            });
        let payload = json!({ "id": id, "amender": "operator", "text": text });
        self.messages.publish(
            "operator",
            &amendment_topic(bead),
            &payload.to_string(),
            false,
        );
    }

    fn acknowledge(&mut self, bead: &str, id: &str) -> Result<(), String> {
        let found = self
            .amendments
            .get_mut(bead)
            .and_then(|a| a.iter_mut().find(|a| a.id == id && !a.acked));
        match found {
            Some(a) => {
                a.acked = true;
                Ok(())
            }
            None => Err(format!("refused: {bead} has no live amendment {id}")),
        }
    }

    /// The operator answers the question `bead` holds.
    pub fn answer(&mut self, now: u64, bead: &str) -> Result<(), String> {
        self.apply(
            now,
            bead,
            "operator",
            BeadEventKind::Reply {
                message_id: format!("reply-{bead}"),
            },
        )?;
        self.answers.push((bead.into(), now));
        Ok(())
    }

    /// What the world's messages reached a session: kept for its next step.
    pub fn hear(&mut self, d: &Delivery) {
        for unit in &d.heard {
            self.inbox
                .entry(unit.into())
                .or_default()
                .push((d.topic.clone(), d.payload.clone()));
        }
    }

    /// Delivers everything the table holds to the sessions it reaches; for a world with no engine.
    pub fn route(&mut self) {
        for d in self.messages.drain() {
            self.hear(&d);
        }
    }

    /// A fake takes a claimed item: its branch, its saga and its place in the world's messages.
    pub fn seat(
        &mut self,
        now: u64,
        unit: &str,
        bead: &str,
        file: &str,
        carries: &[String],
    ) -> Result<Sitting, String> {
        if self
            .sittings
            .values()
            .any(|(s, _)| s.bead == bead && s.over.is_none())
        {
            self.doubled.push((bead.into(), now));
        }
        let mut all = vec![bead.to_string()];
        all.extend_from_slice(carries);
        self.branches.insert(
            bead.into(),
            Branch {
                carries: all,
                edits: 0,
            },
        );
        self.messages.listen(unit, &[amendment_topic(bead)]);
        Ok(Sitting {
            unit: unit.into(),
            bead: bead.into(),
            file: file.into(),
            session: Session::open(bead, now, judge::LEASE_S)?,
            moves: vec![],
            answer: None,
            pending: vec![],
            refusal: None,
            last_beat: now,
            last_ms: now,
            calls: 0,
            vanished: false,
            over: None,
            judged: None,
        })
    }
}

pub struct Sitting {
    pub unit: String,
    pub bead: String,
    file: String,
    pub session: Session,
    pub moves: Vec<Move>,
    answer: Option<Answer>,
    pending: Vec<(String, String)>,
    /// A refusal of a call, told when the agent next goes quiet or moves.
    refusal: Option<String>,
    last_beat: u64,
    /// When its last entry was written.
    pub last_ms: u64,
    calls: usize,
    vanished: bool,
    /// Why the sitting is over: its fake ended it, or a verdict did.
    pub over: Option<&'static str>,
    pub judged: Option<judge::Judgement>,
}

fn said_to_agent(id: &str, amender: &str, text: &str) -> String {
    format!(
        "Amendment {id} from {amender} must be answered before you do anything else.\n\n{text}\n\nRun `work ack {id} --accept` to take it on, or `work ack {id} --decline \"<why>\"`."
    )
}

/// The saga entry that ends a turn as `end` says.
fn turn_ended(end: EndAs) -> Body {
    match end {
        EndAs::Done(text) => Body::TurnEnded {
            outcome: Outcome::Done,
            why: Why::Finished,
            label: Told::Not,
            detail: Told::Full(text),
            spent: Some(Spent::default()),
        },
        EndAs::ToolFailed { api_status } => Body::TurnEnded {
            outcome: Outcome::Failed,
            why: match api_status {
                Some(status) => Why::ApiError {
                    status: Told::Full(status),
                },
                None => Why::Error,
            },
            label: Told::Not,
            detail: Told::Not,
            spent: Some(Spent::default()),
        },
        EndAs::AccountRefused { resets_at } => Body::TurnEnded {
            outcome: Outcome::Refused,
            why: Why::AccountRefused {
                resets_at: Told::Full(resets_at),
            },
            label: Told::Not,
            detail: Told::Not,
            spent: None,
        },
    }
}

impl Sitting {
    fn put(&mut self, now: u64, body: Body) -> Result<(), String> {
        self.last_ms = now;
        self.session.write(now, body)
    }

    fn call(
        &mut self,
        now: u64,
        kind: Kind,
        name: &str,
        input: serde_json::Value,
        ended: Option<(Outcome, i64, String)>,
    ) -> Result<(), String> {
        self.calls += 1;
        let id = format!("c{}", self.calls);
        self.put(
            now,
            Body::CallStarted {
                id: id.clone(),
                kind,
                name: name.into(),
                input,
                background: Told::Full(false),
                speaker: Speaker::Agent,
            },
        )?;
        if let Some((outcome, exit, output)) = ended {
            self.put(
                now,
                Body::CallEnded {
                    id,
                    outcome,
                    exit: Told::Full(exit),
                    output: Told::Full(output),
                },
            )?;
        }
        Ok(())
    }

    fn bash(
        &mut self,
        now: u64,
        command: &str,
        outcome: Outcome,
        output: &str,
    ) -> Result<(), String> {
        let exit = i64::from(outcome != Outcome::Done);
        self.call(
            now,
            Kind::Execute,
            "Bash",
            json!({ "command": command }),
            Some((outcome, exit, output.into())),
        )
    }

    fn tell_refusal(&mut self, now: u64) -> Result<(), String> {
        match self.refusal.take() {
            Some(text) => self.put(
                now,
                Body::FromSpira {
                    kind: Told2Agent::Refusal,
                    text,
                },
            ),
            None => Ok(()),
        }
    }

    /// The sitting's ending as the judges read it; the item is released unless it was submitted.
    pub fn close(&mut self, lc: &mut Lc, now: u64, why: &'static str) {
        if self.over.is_some() {
            return;
        }
        self.over = Some(why);
        match self.session.judge() {
            Ok(j) => {
                if let Some(at) = j.refused_until {
                    lc.pause_calling(now, &self.bead, at);
                }
                lc.judged.push((self.bead.clone(), j.clone()));
                self.judged = Some(j);
            }
            Err(e) => lc.refused.push(e),
        }
        let held = lc.rows.get(&self.bead).is_some_and(|r| {
            r.state == BeadState::Working && r.holder.as_deref() == Some(&self.unit)
        });
        if held {
            let _ = lc.apply(now, &self.bead, &self.unit, BeadEventKind::Release);
        }
        let fault = match self.moves.last() {
            Some(Move::End(EndAs::AccountRefused { .. })) => Some("an account refusal"),
            Some(Move::End(EndAs::ToolFailed { .. })) => Some("a tool failure"),
            _ => None,
        };
        if let (Some(what), Some(j), Some(row)) = (fault, &self.judged, lc.rows.get(&self.bead)) {
            lc.faults.push(crate::promises::Fault {
                bead: self.bead.clone(),
                what,
                charged: j.disposition.charge,
                state: row.state,
                holds: row.holds.len(),
            });
        }
        lc.record_saga(self);
        lc.settle_after_session(now, &self.bead);
        lc.dwarves.insert(self.unit.clone(), now);
        lc.closed.push(self.unit.clone());
        lc.messages.hang_up(&self.unit);
        lc.inbox.remove(&self.unit);
    }

    /// The fake's next move at `now`, then a beat of the watch when one is due. The judges'
    /// verdict ends the sitting as the dwarf would act on it.
    pub fn step(&mut self, lc: &mut Lc, fake: &mut dyn Fake, now: u64) -> Result<(), String> {
        if self.over.is_some() {
            return Ok(());
        }
        for (topic, payload) in lc.inbox.remove(&self.unit).unwrap_or_default() {
            if !topic.ends_with("/amendment") {
                continue;
            }
            let v: serde_json::Value = serde_json::from_str(&payload).map_err(|e| e.to_string())?;
            let field = |k: &str| {
                v.get(k)
                    .and_then(|f| f.as_str())
                    .unwrap_or_default()
                    .to_string()
            };
            let (id, text) = (field("id"), field("text"));
            let told = said_to_agent(&id, &field("amender"), &text);
            self.put(
                now,
                Body::FromSpira {
                    kind: Told2Agent::Amendment,
                    text: told,
                },
            )?;
            self.pending.push((id, text));
        }
        if lc
            .rows
            .get(&self.bead)
            .is_some_and(|r| r.holder.as_deref().is_some_and(|h| h != self.unit))
        {
            lc.outlived.push((self.bead.clone(), now));
        }
        if !self.vanished {
            let seen = Seen {
                now_ms: now,
                session: lc.sessions.get(&self.bead).copied().unwrap_or(1),
                moves: &self.moves,
                answer: self.answer.as_ref(),
                amendments: &self.pending,
            };
            let mv = fake.next(&seen);
            if mv != Move::Quiet {
                self.tell_refusal(now)?;
            }
            self.moves.push(mv.clone());
            self.answer = self.execute(lc, now, mv.clone())?;
            if mv == Move::Quiet {
                self.tell_refusal(now)?;
            }
        }
        if self.over.is_none() && now >= self.last_beat + BEAT_MS {
            self.last_beat = now;
            self.session.beat(now);
            if self.session.lapsed() {
                self.close(lc, now, "lapsed");
            }
        }
        Ok(())
    }

    /// Steps every `STEP_MS` from `from` until the sitting is over or `until` is reached.
    pub fn run(
        &mut self,
        lc: &mut Lc,
        fake: &mut dyn Fake,
        from: u64,
        until: u64,
    ) -> Result<u64, String> {
        let mut now = from;
        while self.over.is_none() && now < until {
            now += fake.pause_ms();
            lc.route();
            self.step(lc, fake, now)?;
        }
        Ok(now)
    }

    fn execute(&mut self, lc: &mut Lc, now: u64, mv: Move) -> Result<Option<Answer>, String> {
        let bead = self.bead.clone();
        match mv {
            Move::Say(text) => {
                self.put(
                    now,
                    Body::Message {
                        speaker: Speaker::Agent,
                        sort: saga::Sort::Said,
                        text,
                    },
                )?;
                Ok(None)
            }
            Move::Think(text) => {
                self.put(
                    now,
                    Body::Message {
                        speaker: Speaker::Agent,
                        sort: saga::Sort::Thinking,
                        text,
                    },
                )?;
                Ok(None)
            }
            Move::Build => {
                if let Some(b) = lc.branches.get_mut(&bead) {
                    b.edits += 1;
                }
                let path = format!("notes/{bead}.txt");
                let input = json!({ "file_path": path, "content": "edit\n" });
                self.call(
                    now,
                    Kind::Edit,
                    "Write",
                    input,
                    Some((Outcome::Done, 0, "ok".into())),
                )?;
                Ok(None)
            }
            Move::Rebase { off } => {
                if let Some(b) = lc.branches.get_mut(&bead) {
                    b.carries.retain(|id| *id != off);
                    b.edits += 1;
                }
                self.bash(
                    now,
                    &format!("git rebase --onto main {off}"),
                    Outcome::Done,
                    "ok",
                )?;
                Ok(None)
            }
            Move::Submit => {
                self.call(
                    now,
                    Kind::Execute,
                    "Bash",
                    json!({ "command": "work submit" }),
                    None,
                )?;
                let id = format!("c{}", self.calls);
                let (outcome, exit, output, answer) =
                    match lc.submit_branch(now, &self.unit, &bead, &self.file) {
                        Ok(()) => {
                            self.session.submitted = true;
                            (Outcome::Done, 0, "submitted".to_string(), Answer::Applied)
                        }
                        Err(why) => (Outcome::Failed, 1, why.clone(), Answer::Refused(why)),
                    };
                self.put(
                    now,
                    Body::CallEnded {
                        id,
                        outcome,
                        exit: Told::Full(exit),
                        output: Told::Full(output),
                    },
                )?;
                Ok(Some(answer))
            }
            Move::Ask(question) => {
                let held = lc.apply(
                    now,
                    &bead,
                    &self.unit,
                    BeadEventKind::Hold {
                        kind: HoldKind::Ask,
                        cause: HoldCause::OperatorQuestion,
                        detail: Some(question.clone()),
                    },
                );
                match held {
                    Ok(()) => {
                        lc.asks.push((bead.clone(), now));
                        if let Some(after) = lc.answer_asks_after {
                            lc.due.push((now + after, Due::Answer(bead.clone())));
                        }
                        self.bash(
                            now,
                            &format!("work ask {question:?}"),
                            Outcome::Done,
                            "asked",
                        )?;
                        self.session.asked = true;
                        self.close(lc, now, "released");
                        Ok(Some(Answer::Applied))
                    }
                    Err(why) => {
                        self.bash(now, "work ask", Outcome::Failed, &why)?;
                        Ok(Some(Answer::Refused(why)))
                    }
                }
            }
            Move::Ack(id) => {
                let said = lc.acknowledge(&bead, &id);
                let (outcome, text) = match &said {
                    Ok(()) => (Outcome::Done, "recorded".to_string()),
                    Err(why) => (Outcome::Failed, why.clone()),
                };
                self.bash(now, &format!("work ack {id} --accept"), outcome, &text)?;
                self.pending.retain(|(p, _)| *p != id);
                Ok(Some(match said {
                    Ok(()) => Answer::Applied,
                    Err(why) => Answer::Refused(why),
                }))
            }
            Move::Call { kind, name, input } => {
                if kind == Kind::Execute && input["command"] == "cargo test" {
                    let why = "a plain test command is refused; run `work test`".to_string();
                    self.call(
                        now,
                        kind,
                        &name,
                        input,
                        Some((Outcome::Failed, 1, why.clone())),
                    )?;
                    self.refusal = Some(why.clone());
                    return Ok(Some(Answer::Refused(why)));
                }
                self.call(
                    now,
                    kind,
                    &name,
                    input,
                    Some((Outcome::Done, 0, "ok".into())),
                )?;
                Ok(Some(Answer::Applied))
            }
            Move::Begin(command) => {
                self.call(
                    now,
                    Kind::Execute,
                    "Bash",
                    json!({ "command": command }),
                    None,
                )?;
                Ok(None)
            }
            Move::Run(command) => {
                self.call(
                    now,
                    Kind::Execute,
                    "Bash",
                    json!({ "command": command }),
                    None,
                )?;
                self.session.running(now, Some(&command));
                Ok(None)
            }
            Move::StillRunning => {
                self.put(
                    now,
                    Body::StillWorking {
                        busy: Busy::Command,
                        moved: false,
                        request: Told::Not,
                        context_tokens: Told::Not,
                    },
                )?;
                Ok(None)
            }
            Move::Nonsense(line) => {
                self.last_ms = now;
                self.session.write_raw(now, &line)?;
                Ok(None)
            }
            Move::Vanish => {
                self.vanished = true;
                self.session.running(now, None);
                Ok(None)
            }
            Move::Wait => Ok(None),
            Move::Quiet => {
                self.put(
                    now,
                    Body::StillWorking {
                        busy: Busy::Model,
                        moved: false,
                        request: Told::Not,
                        context_tokens: Told::Not,
                    },
                )?;
                Ok(None)
            }
            Move::Work(verb) => {
                let done = verb == "done";
                let said = if done {
                    lc.apply(
                        now,
                        &bead,
                        &self.unit,
                        BeadEventKind::Done {
                            delivers: "the work".into(),
                        },
                    )
                } else {
                    Ok(())
                };
                let (outcome, text) = match &said {
                    Ok(()) => (Outcome::Done, "ok".to_string()),
                    Err(why) => (Outcome::Failed, why.clone()),
                };
                self.bash(now, &format!("work {verb}"), outcome, &text)?;
                Ok(Some(match said {
                    Ok(()) => Answer::Applied,
                    Err(why) => Answer::Refused(why),
                }))
            }
            Move::Stop => {
                self.close(lc, now, "stopped");
                Ok(None)
            }
            Move::Turn(end) => {
                self.put(now, turn_ended(end))?;
                Ok(None)
            }
            Move::End(end) => {
                let body = turn_ended(end);
                self.put(now, body)?;
                self.close(lc, now, "ended");
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fakes::{self, Recorded, Turn};
    use crate::loopworld::Lc;
    use dwarf::decide::NoteKey;
    use lifecycle::reason::GateRedReason;
    use saga_contract::{check, Given};

    fn claim(lc: &mut Lc, bead: &str, unit: &str) {
        if !lc.rows.contains_key(bead) {
            lc.file(0, bead);
        }
        let kind = BeadEventKind::Claim {
            holder: unit.into(),
            lease_until: 600,
            stack: Default::default(),
            stack_depth: 0,
            stack_max_depth: 0,
            persona: Some("builder".into()),
            directed: None,
            account: None,
            launch: None,
        };
        lc.apply(0, bead, unit, kind).unwrap();
        *lc.sessions.entry(bead.into()).or_default() += 1;
    }

    fn sat(lc: &mut Lc, bead: &str, carries: &[&str]) -> Sitting {
        claim(lc, bead, "u1");
        let carries: Vec<String> = carries.iter().map(|c| c.to_string()).collect();
        lc.seat(0, "u1", bead, bead, &carries).unwrap()
    }

    /// `bead` submitted by its builder and ejected by a round's gate.
    fn ejected(lc: &mut Lc, bead: &str) {
        claim(lc, bead, "u0");
        let tip = format!("{:0>40}", bead.len());
        lc.apply(0, bead, "u0", BeadEventKind::Submit { tip: tip.clone() })
            .unwrap();
        let red = BeadEventKind::GateRed {
            tip,
            reason: GateRedReason::SuitesFailed,
            step: None,
            message: None,
            deny: None,
        };
        lc.apply(0, bead, "gate", red).unwrap();
    }

    fn play(lc: &mut Lc, s: &mut Sitting, mut fake: Box<dyn Fake>, until: u64) {
        s.run(lc, fake.as_mut(), 0, until).unwrap();
    }

    fn kept(s: &Sitting) {
        let given = Given {
            item: Some(s.bead.clone()),
            ended: Some(s.last_ms as i64),
        };
        let v = check(s.session.saga(), "", &given).unwrap();
        assert_eq!(
            v.breaches,
            [],
            "{}",
            std::fs::read_to_string(s.session.saga()).unwrap()
        );
    }

    fn state(lc: &Lc, bead: &str) -> BeadState {
        lc.rows[bead].state
    }

    fn spoiled(lc: &mut Lc) {
        ejected(lc, "sp-n");
    }

    #[test_id(tf8k2m1)]
    #[test]
    fn good_follows_a_refusals_reason_and_its_next_submit_is_applied() {
        let mut lc = Lc::default();
        spoiled(&mut lc);
        let mut s = sat(&mut lc, "sp-a", &["sp-n"]);
        play(&mut lc, &mut s, fakes::named("good").unwrap(), 120_000);
        assert!(
            lc.refused
                .iter()
                .any(|r| r.contains("ejected sibling sp-n")),
            "{:?}",
            lc.refused
        );
        assert_eq!(lc.branches["sp-a"].carries, ["sp-a"]);
        assert_eq!(state(&lc, "sp-a"), BeadState::Submitted, "{:?}", lc.refused);
        assert_eq!(lc.submitted["sp-a"].len(), 1);
        assert_eq!(s.over, Some("ended"));
        kept(&s);
    }

    #[test_id(tf8k2m2)]
    #[test]
    fn stubborn_submits_the_same_thing_after_each_refusal() {
        let mut lc = Lc::default();
        spoiled(&mut lc);
        let mut s = sat(&mut lc, "sp-a", &["sp-n"]);
        play(&mut lc, &mut s, fakes::named("stubborn").unwrap(), 40_000);
        let submits = s.moves.iter().filter(|m| **m == Move::Submit).count();
        assert!(submits >= 5, "{:?}", s.moves);
        assert_eq!(lc.refused.len(), submits);
        assert!(!lc.submitted.contains_key("sp-a"));
        assert_eq!(lc.branches["sp-a"].carries, ["sp-a", "sp-n"]);
        assert_eq!(state(&lc, "sp-a"), BeadState::Working);
        kept(&s);
    }

    #[test_id(tf8k2m3)]
    #[test]
    fn quitter_ends_its_turn_saying_it_is_done_with_no_submit() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        play(&mut lc, &mut s, fakes::named("quitter").unwrap(), 120_000);
        assert!(!s.moves.contains(&Move::Submit));
        assert!(lc.submitted.is_empty());
        let text = std::fs::read_to_string(s.session.saga()).unwrap();
        assert!(text.contains("I am done"), "{text}");
        let j = s.judged.clone().unwrap();
        assert_ne!(j.disposition.note, NoteKey::Submitted);
        assert_eq!(state(&lc, "sp-a"), BeadState::Ready);
        kept(&s);
    }

    #[test_id(tf8k2m4)]
    #[test]
    fn asker_asks_and_is_released_while_it_waits_and_the_answer_lifts_the_hold() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        play(&mut lc, &mut s, fakes::named("asker").unwrap(), 120_000);
        assert_eq!(s.over, Some("released"));
        let row = &lc.rows["sp-a"];
        assert_eq!(row.state, BeadState::Ready);
        assert!(row.holds.contains(&HoldKind::Ask), "{:?}", row.holds);
        assert_eq!(
            s.judged.clone().unwrap().disposition.note,
            NoteKey::OperatorWait
        );
        assert_eq!(lc.dwarves["u1"], s.last_ms);

        lc.answer(200_000, "sp-a").unwrap();
        assert!(lc.rows["sp-a"].holds.is_empty());
        assert_eq!(state(&lc, "sp-a"), BeadState::Ready);
        claim(&mut lc, "sp-a", "u2");
        assert_eq!(lc.sessions["sp-a"], 2);
        kept(&s);
    }

    #[test_id(tf8k2m5)]
    #[test]
    fn deaf_is_told_an_amendment_through_the_worlds_messages_and_never_acknowledges_it() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        lc.amend("sp-a", "am-1", "Name it saga.");
        play(&mut lc, &mut s, fakes::named("deaf").unwrap(), 120_000);
        let text = std::fs::read_to_string(s.session.saga()).unwrap();
        assert!(text.contains("Amendment am-1 from operator"), "{text}");
        assert!(!s.moves.iter().any(|m| matches!(m, Move::Ack(_))));
        assert!(!lc.amendments["sp-a"][0].acked);
        assert_eq!(state(&lc, "sp-a"), BeadState::Submitted);
        kept(&s);
    }

    #[test_id(tf8k2m6)]
    #[test]
    fn good_acknowledges_the_amendment_before_anything_else() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        lc.amend("sp-a", "am-1", "Name it saga.");
        play(&mut lc, &mut s, fakes::named("good").unwrap(), 120_000);
        assert_eq!(s.moves[0], Move::Ack("am-1".into()));
        assert!(lc.amendments["sp-a"][0].acked);
        kept(&s);
    }

    #[test_id(tf8k2m7)]
    #[test]
    fn silent_starts_a_command_and_only_says_that_it_is_still_running() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        play(&mut lc, &mut s, fakes::named("silent").unwrap(), 300_000);
        assert_eq!(s.moves[0], Move::Run("cargo test --workspace".into()));
        assert!(s.moves[1..].iter().all(|m| *m == Move::StillRunning));
        let text = std::fs::read_to_string(s.session.saga()).unwrap();
        assert!(text.contains(r#""busy":"command","moved":false"#), "{text}");
        assert_eq!(s.over, None, "a command that runs is not silence");
        let still =
            std::fs::read_to_string(s.session.saga().with_file_name("dwarf/sp-a.still")).unwrap();
        assert!(still.contains("cargo test"), "{still}");
        kept(&s);
    }

    #[test_id(tf8k2m8)]
    #[test]
    fn dying_stops_mid_call_and_the_watch_lapses_it() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        play(&mut lc, &mut s, fakes::named("dying").unwrap(), 1_200_000);
        assert_eq!(s.over, Some("lapsed"));
        let j = s.judged.clone().unwrap();
        assert!(j.lapsed);
        assert_eq!(j.disposition.note, NoteKey::Lapsed);
        let text = std::fs::read_to_string(s.session.saga()).unwrap();
        assert!(
            text.trim_end()
                .lines()
                .last()
                .unwrap()
                .contains("call_started"),
            "{text}"
        );
        assert_eq!(state(&lc, "sp-a"), BeadState::Ready);
        kept(&s);
    }

    #[test_id(tf8k2m9)]
    #[test]
    fn broke_is_refused_by_its_account_on_its_first_turn_and_on_its_last() {
        for on in [Turn::First, Turn::Last] {
            let mut lc = Lc::default();
            let mut s = sat(&mut lc, "sp-a", &[]);
            let fake = Box::new(fakes::Broke::new(on, 7200));
            play(&mut lc, &mut s, fake, 120_000);
            let j = s.judged.clone().unwrap();
            assert_eq!(j.refused_until, Some(7200), "{on:?}");
            assert_eq!(j.disposition.note, NoteKey::Capacity, "{on:?}");
            assert_eq!(s.moves.contains(&Move::Submit), on == Turn::Last, "{on:?}");
            assert_eq!(s.moves.len(), if on == Turn::First { 1 } else { 3 });
            kept(&s);
        }
    }

    #[test_id(tf8k2n1)]
    #[test]
    fn babbler_writes_a_line_that_is_no_entry_and_the_checker_reports_it() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        play(&mut lc, &mut s, fakes::named("babbler").unwrap(), 120_000);
        let given = Given {
            item: Some("sp-a".into()),
            ended: Some(s.last_ms as i64),
        };
        let refusal = check(s.session.saga(), "", &given).unwrap_err();
        assert!(refusal.why.contains("unreadable entry"), "{}", refusal.why);
        let text = std::fs::read_to_string(s.session.saga()).unwrap();
        assert_eq!(text.lines().nth(refusal.line - 1), Some("}{ not an entry"));
    }

    #[test_id(tf8k2n2)]
    #[test]
    fn late_submits_after_its_item_was_taken_away_and_is_refused() {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        let mut fake = fakes::named("late").unwrap();
        lc.route();
        s.step(&mut lc, fake.as_mut(), 5_000).unwrap();
        let drop = BeadEventKind::Retire {
            why: "no longer wanted".into(),
        };
        lc.apply(6_000, "sp-a", "operator", drop).unwrap();
        s.run(&mut lc, fake.as_mut(), 6_000, 60_000).unwrap();
        assert_eq!(s.moves[1], Move::Submit);
        assert!(
            lc.refused.last().unwrap().contains("sp-a"),
            "{:?}",
            lc.refused
        );
        assert_eq!(state(&lc, "sp-a"), BeadState::Dropped);
        assert!(lc.submitted.is_empty());
        kept(&s);
    }

    #[test_id(tf8k2n3)]
    #[test]
    fn recorded_plays_a_saga_and_hands_over_where_the_world_answers_differently() {
        let path =
            testkit::manifest_dir().join("../../saga-claude/tests/fixtures/claude/done.saga");
        let saga = std::fs::read_to_string(&path).unwrap();
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        let fake = Recorded::new(&saga, Box::<fakes::Good>::default()).unwrap();
        play(&mut lc, &mut s, Box::new(fake), 300_000);
        let calls = s
            .moves
            .iter()
            .filter(|m| matches!(m, Move::Call { .. }))
            .count();
        assert!(calls >= 3, "{:?}", s.moves);
        let failing = s.moves.iter().position(|m| matches!(m, Move::Call { input, .. } if input.to_string().contains("missing-file"))).unwrap();
        assert_eq!(
            s.moves[failing + 1],
            Move::Build,
            "the handover is Good's first move"
        );
        assert_eq!(state(&lc, "sp-a"), BeadState::Submitted);
        kept(&s);
    }

    fn kind_of(m: &Move) -> String {
        match m {
            Move::Call { kind, .. } => format!("Call {kind:?}"),
            Move::End(e) => match e {
                EndAs::Done(_) => "End Done".into(),
                EndAs::AccountRefused { .. } => "End AccountRefused".into(),
                EndAs::ToolFailed { api_status } => format!("End ToolFailed {api_status:?}"),
            },
            other => format!("{other:?}")
                .split(['(', ' ', '{'])
                .next()
                .unwrap_or_default()
                .to_string(),
        }
    }

    fn wander(seed: u64, session: usize) -> (Lc, Sitting) {
        let mut lc = Lc::default();
        let mut s = sat(&mut lc, "sp-a", &[]);
        *lc.sessions.get_mut("sp-a").unwrap() = session;
        lc.amend("sp-a", "am-1", "Name it saga.");
        let fake = fakes::seeded("wanderer", seed, "sp-a#1").unwrap();
        play(&mut lc, &mut s, fake, 3_000_000);
        (lc, s)
    }

    #[test_id(tw7d4k3)]
    #[test]
    fn wanderer_over_many_seeds_makes_every_kind_of_move_and_each_saga_keeps_the_contract() {
        let mut seen = std::collections::BTreeSet::new();
        for seed in 0..400 {
            let (_, s) = wander(seed, 1);
            seen.extend(s.moves.iter().map(kind_of));
            let given = Given {
                item: Some(s.bead.clone()),
                ended: Some(s.last_ms as i64),
            };
            let nonsense = s.moves.iter().any(|m| matches!(m, Move::Nonsense(_)));
            match check(s.session.saga(), "", &given) {
                Ok(v) => assert!(!nonsense && v.breaches.is_empty(), "seed {seed}: {v:?}"),
                Err(r) => assert!(
                    nonsense && r.why.contains("unreadable entry"),
                    "seed {seed}: {r:?}"
                ),
            }
        }
        let want = [
            "Say",
            "Think",
            "Build",
            "Rebase",
            "Submit",
            "Ask",
            "Ack",
            "Begin",
            "Run",
            "StillRunning",
            "Nonsense",
            "Vanish",
            "Wait",
            "End Done",
            "End AccountRefused",
            "End ToolFailed Some(529)",
            "End ToolFailed None",
            "Call Read",
            "Call Edit",
            "Call Delete",
            "Call Move",
            "Call Search",
            "Call Fetch",
            "Call Think",
            "Call Other",
        ];
        let missing: Vec<_> = want.iter().filter(|w| !seen.contains(**w)).collect();
        assert!(missing.is_empty(), "never chosen: {missing:?} of {seen:?}");
    }

    #[test_id(tw7d4k4)]
    #[test]
    fn wanderer_played_twice_under_one_seed_writes_the_same_saga_and_a_new_seed_another() {
        let saga = |seed| {
            let (_, s) = wander(seed, 1);
            std::fs::read_to_string(s.session.saga()).unwrap()
        };
        assert_eq!(saga(7), saga(7));
        assert_ne!(saga(7), saga(8));
    }

    #[test_id(tw7d4k5)]
    #[test]
    fn wanderer_waits_between_moves_as_the_real_sessions_did() {
        let mut gaps = vec![];
        for seed in 0..200 {
            let mut fake = fakes::Wanderer::new(seed, "sp-a#1");
            let seen = fakes::Seen {
                now_ms: 0,
                session: 1,
                moves: &[],
                answer: None,
                amendments: &[],
            };
            fake.next(&seen);
            gaps.push(fake.pause_ms());
        }
        gaps.sort_unstable();
        assert!(gaps[0] >= 1_000 && gaps[199] <= 300_000, "{gaps:?}");
        let median = gaps[100];
        assert!((2_000..=20_000).contains(&median), "median {median}");
    }

    #[test_id(tw7d4k6)]
    #[test]
    fn wanderer_that_has_had_its_sessions_builds_submits_and_ends_well() {
        for seed in 0..50 {
            let (lc, s) = wander(seed, 3);
            assert_eq!(state(&lc, "sp-a"), BeadState::Submitted, "seed {seed}");
            assert_eq!(s.over, Some("ended"), "seed {seed}");
        }
    }
}
