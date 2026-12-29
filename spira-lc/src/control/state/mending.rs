//! `mending pickup|event|compile|mend|carry|tips|moves|sweep|close-ended|list` on the control store. Every timestamp is the call's clock, never the caller's, so a mender
//! cannot move its own deadline; `sweep` is how the machine applies `Expire` to an overdue row.

use lifecycle::mending::{
    self, CheckRun, MendFacts, MendReport, MendingEventKind, MendingRow, MendingState, Reporter,
    MEND_CAP_PER_BEAD,
};
use lifecycle::Refusal;
use serde_json::Value;
use state_store::{Backend, Request};

use super::Call;
use crate::control::claimable::Inputs;
use crate::control::store::{MendingRecord, Move, Stepped, Store, ENDED};
use crate::{flag, CANNOT_TELL, REFUSED};

/// The verb this module answers.
pub const VERBS: &[&str] = &["mending"];

type Reply = Result<String, (i32, String)>;

const USAGE: &str = "usage: spira-lc mending pickup <batch> --pass N --suite S --deadline-secs D --actor A | event <batch> --pass N --suite S --kind <json> --actor A | compile <batch> --pass N --suite S --begin|--end --pid P --start T [--check --crates a,b --head H | --green] --actor A | mend <batch> --pass N --suite S --members bead:from:to,... --facts <json> --fences <json> [--returns a,b --diagnosis D] --actor A | carry <batch> --pass N --suite S --members bead:from:to,... --actor A | resolved <batch> --bead B --from F --to T --actor A | hold <batch> --bead B --actor A | tips --batch B --beads a,b | moves --batch B --beads a,b | bind <batch> --pass N --suite S --bead B --actor A | sweep --actor A | close-ended --actor A [--batch B] | list [--batch B] [--live]";

pub fn run<B: Backend>(store: &Store<B>, args: &[String], call: &Call) -> (i32, String) {
    let m = Mender {
        store,
        now: call.now,
        req: Request::new(call.request, "mending", "lc.mending"),
        inputs: call.inputs,
    };
    let rest = args.get(2..).unwrap_or_default();
    let out = match args.get(1).map(String::as_str) {
        Some("pickup") => m.pickup(rest),
        Some("event") => m.event(rest),
        Some("compile") => m.compile(rest),
        Some("bind") => m.bind(rest),
        Some("sweep") => m.sweep(rest),
        Some("list") => m.list(rest),
        Some("close-ended") => m.close_ended(rest),
        Some("mend") => m.mend(rest),
        Some("carry") => m.carry(rest),
        Some("tips") => m.tips(rest),
        Some("moves") => m.moves(rest),
        Some("resolved") => m.resolved(rest),
        Some("hold") => m.hold(rest),
        _ => Err((CANNOT_TELL, USAGE.into())),
    };
    match out {
        Ok(s) => (0, s),
        Err(e) => e,
    }
}

fn cannot(e: state_store::Error) -> (i32, String) {
    (CANNOT_TELL, format!("cannot tell: {e}"))
}

fn actor(args: &[String], verb: &str) -> Result<String, (i32, String)> {
    flag(args, "--actor").ok_or((CANNOT_TELL, format!("{verb}: --actor is required")))
}

/// `bead:from:to,...`; none is no mend.
fn moves(spec: &str) -> Option<Vec<Move>> {
    let v: Vec<Move> = spec
        .split(',')
        .filter(|m| !m.is_empty())
        .map(|m| {
            let mut p = m.split(':');
            Some((
                p.next()?.to_string(),
                p.next()?.to_string(),
                p.next()?.to_string(),
            ))
        })
        .collect::<Option<_>>()?;
    let repeated = v
        .iter()
        .enumerate()
        .any(|(i, (b, _, _))| v[..i].iter().any(|(o, _, _)| o == b));
    (!v.is_empty() && !repeated).then_some(v)
}

/// `key: value` lines, which mail's lint reads as metadata: a bare bead id on a line is refused.
fn mend_note(row: &MendingRow, report: &MendReport) -> String {
    let mut body = format!(
        "## Note\nThe mend was taken on its green checks and the round goes on.\n\n\
         batch: {}\npass: {}\nsuite: {}\n",
        row.batch_id, row.pass, row.suite
    );
    for (key, values) in [
        ("changed", &report.reasons),
        ("commits", &report.members),
        ("revert", &report.revert),
    ] {
        for v in values {
            body.push_str(&format!("{key}: {v}\n"));
        }
    }
    body
}

struct Mender<'a, B: Backend> {
    store: &'a Store<B>,
    now: i64,
    req: Request,
    inputs: &'a dyn Inputs,
}

impl<B: Backend> Mender<'_, B> {
    fn target(&self, args: &[String]) -> Result<MendingRow, (i32, String)> {
        let pass = flag(args, "--pass").and_then(|p| p.parse::<u32>().ok());
        let (Some(batch), Some(pass), Some(suite)) = (args.first(), pass, flag(args, "--suite"))
        else {
            return Err((
                CANNOT_TELL,
                "mending: <batch>, --pass N and --suite S are required".into(),
            ));
        };
        crate::mending::check_widths(batch, pass, &suite)?;
        self.store
            .mending(batch, pass, &suite)
            .map_err(cannot)?
            .map(|r| r.row)
            .ok_or((
                CANNOT_TELL,
                format!("mending: no row for {batch} pass {pass} {suite}"),
            ))
    }

    fn apply(&self, row: &MendingRow, kind: MendingEventKind, actor: &str) -> Reply {
        let stepped = self
            .store
            .mending_event(row, kind, actor, self.now, &self.req)
            .map_err(cannot)?;
        match stepped {
            Stepped::Applied(s) => Ok(s.as_str().to_string()),
            Stepped::Refused(r) => Err((REFUSED, format!("refused: {:?}", Some(r)))),
            Stepped::LostRace | Stepped::NoRow => {
                Err((REFUSED, "refused: lost the race to another writer".into()))
            }
        }
    }

    fn bind(&self, args: &[String]) -> Reply {
        let row = self.target(args)?;
        actor(args, "mending bind")?;
        let bead = flag(args, "--bead")
            .filter(|b| !b.is_empty())
            .ok_or((CANNOT_TELL, "mending bind: --bead is required".to_string()))?;
        match self
            .store
            .bind_mender(&row, &bead, self.now, &self.req)
            .map_err(cannot)?
        {
            Stepped::Applied(s) => Ok(s.as_str().to_string()),
            _ => Err((REFUSED, "refused: lost the race to another writer".into())),
        }
    }

    fn pickup(&self, args: &[String]) -> Reply {
        let row = self.target(args)?;
        let deadline_s = flag(args, "--deadline-secs")
            .and_then(|d| d.parse::<u64>().ok())
            .ok_or((
                CANNOT_TELL,
                "mending pickup: --deadline-secs N is required".to_string(),
            ))?;
        let actor = actor(args, "mending")?;
        let kind = MendingEventKind::Pickup {
            at: self.now,
            deadline_s,
        };
        self.apply(&row, kind, &actor)
    }

    fn event(&self, args: &[String]) -> Reply {
        let row = self.target(args)?;
        let actor = actor(args, "mending")?;
        let mut kind: Value = flag(args, "--kind")
            .and_then(|k| serde_json::from_str(&k).ok())
            .ok_or((
                CANNOT_TELL,
                "mending event: --kind must be a JSON mending event".to_string(),
            ))?;
        let body = kind
            .as_object_mut()
            .and_then(|m| m.values_mut().next())
            .and_then(Value::as_object_mut);
        if let Some(body) = body.filter(|b| b.contains_key("at")) {
            body.insert("at".into(), Value::from(self.now));
        }
        let kind: MendingEventKind = serde_json::from_value(kind).map_err(|e| {
            (
                CANNOT_TELL,
                format!("mending event: --kind did not parse: {e}"),
            )
        })?;
        if matches!(
            kind,
            MendingEventKind::Pickup { .. }
                | MendingEventKind::Expire { .. }
                | MendingEventKind::MenderLost { .. }
        ) {
            return Err((
                REFUSED,
                "mending event: pickup, expire and a lost mender are the machine's own".into(),
            ));
        }
        if matches!(
            kind,
            MendingEventKind::CompileStarted { .. } | MendingEventKind::CompileEnded { .. }
        ) {
            return Err((
                REFUSED,
                "mending event: a compile is reported by `work test` as it observes it".into(),
            ));
        }
        if matches!(kind, MendingEventKind::Mended { .. }) {
            return Err((
                REFUSED,
                "mending event: a mend goes through `mending mend`, which assesses the tip".into(),
            ));
        }
        self.apply(&row, kind, &actor)
    }

    fn rows(
        &self,
        keep: impl Fn(&MendingRecord) -> bool,
    ) -> Result<Vec<MendingRow>, (i32, String)> {
        let mut rows: Vec<MendingRecord> = self.store.live_mendings().map_err(cannot)?;
        rows.retain(keep);
        rows.sort_by(|a, b| {
            let k = |r: &MendingRecord| {
                (
                    r.failed_at,
                    r.row.batch_id.clone(),
                    r.row.pass,
                    r.row.suite.clone(),
                )
            };
            k(a).cmp(&k(b))
        });
        Ok(rows.into_iter().map(|r| r.row).collect())
    }

    /// The reporters of `row`'s compile whose process has ended.
    fn gone(&self, row: &MendingRow) -> Vec<Reporter> {
        row.compile
            .iter()
            .flat_map(|c| &c.reporters)
            .filter(|r| self.inputs.running_start(r.pid) != Some(r.start))
            .copied()
            .collect()
    }

    fn is_work_test(&self, r: Reporter) -> bool {
        self.inputs.running_start(r.pid) == Some(r.start)
            && self.inputs.command_line(r.pid).is_some_and(|argv| {
                let program = argv.first().map(|a| std::path::Path::new(a).file_name());
                program.flatten().is_some_and(|n| n == "work")
                    && argv.get(1).is_some_and(|v| v == "test")
            })
    }

    fn compile(&self, args: &[String]) -> Reply {
        let actor = actor(args, "mending compile")?;
        let number = |f: &str| flag(args, f).and_then(|v| v.parse::<u64>().ok());
        let pid = number("--pid").and_then(|p| u32::try_from(p).ok());
        let begins = args.iter().any(|a| a == "--begin");
        let ends = args.iter().any(|a| a == "--end");
        let (Some(pid), Some(start), true) = (pid, number("--start"), begins != ends) else {
            return Err((
                CANNOT_TELL,
                "mending compile: --begin or --end, --pid P and --start T are required".into(),
            ));
        };
        let by = Reporter { pid, start };
        let kind = if begins {
            if !self.is_work_test(by) {
                return Err((
                    REFUSED,
                    format!("mending compile: process {pid} is not a running `work test`"),
                ));
            }
            let check = match args.iter().any(|a| a == "--check") {
                true => {
                    let crates: Vec<String> = flag(args, "--crates")
                        .map(|c| {
                            c.split(',')
                                .filter(|d| !d.is_empty())
                                .map(String::from)
                                .collect()
                        })
                        .unwrap_or_default();
                    let head = flag(args, "--head").filter(|h| !h.is_empty());
                    let (false, Some(head)) = (crates.is_empty(), head) else {
                        return Err((
                            CANNOT_TELL,
                            "mending compile: --check needs --crates and --head".into(),
                        ));
                    };
                    Some(CheckRun { crates, head })
                }
                false => None,
            };
            let bound_s = match check {
                Some(_) => self.inputs.check_bound_s(),
                None => self.inputs.compile_bound_s(),
            }
            .map_err(|e| (CANNOT_TELL, format!("mending compile: {e}")))?;
            MendingEventKind::CompileStarted {
                at: self.now,
                by,
                bound_s,
                check,
            }
        } else {
            MendingEventKind::CompileEnded {
                at: self.now,
                by: vec![by],
                green: args.iter().any(|a| a == "--green"),
            }
        };
        self.apply(&self.target(args)?, kind, &actor)
    }

    fn sweep(&self, args: &[String]) -> Reply {
        let actor = actor(args, "mending sweep")?;
        for row in self.rows(|r| r.row.compile.is_some())? {
            let by = self.gone(&row);
            if !by.is_empty() {
                let kind = MendingEventKind::CompileEnded {
                    at: self.now,
                    by,
                    green: false,
                };
                let _ = self.apply(&row, kind, &actor);
            }
        }
        let now = self.now;
        let overdue = self.rows(|r| r.row.overdue(now))?;
        let expired = overdue
            .iter()
            .filter(|row| {
                self.apply(row, MendingEventKind::Expire { at: now }, &actor)
                    .is_ok()
            })
            .count();
        Ok(expired.to_string())
    }

    fn close_ended(&self, args: &[String]) -> Reply {
        let actor = actor(args, "mending close-ended")?;
        let only = flag(args, "--batch");
        let ended = |id: &str| -> Result<bool, (i32, String)> {
            Ok(match self.store.batch(id).map_err(cannot)? {
                Some((_, r)) => ENDED.contains(&r.value.row.state),
                None => false,
            })
        };
        let mut open = Vec::new();
        for row in self.rows(|r| {
            matches!(r.row.state, MendingState::Waiting | MendingState::Mending)
                && only.as_deref().is_none_or(|b| b == r.row.batch_id)
        })? {
            if ended(&row.batch_id)? {
                open.push(row);
            }
        }
        let mut closed = 0;
        let now = self.now;
        for mut row in open {
            if row.overdue(now) {
                closed += usize::from(
                    self.apply(&row, MendingEventKind::Expire { at: now }, &actor)
                        .is_ok(),
                );
                continue;
            }
            if row.triage_ended_at.is_none()
                && self
                    .apply(&row, MendingEventKind::TriageEnded { at: now }, &actor)
                    .is_ok()
            {
                let reread = self.store.mending(&row.batch_id, row.pass, &row.suite);
                row = reread.map_err(cannot)?.map_or(row, |r| r.row);
            }
            let why = lifecycle::mending::BATCH_CLOSED;
            let diagnosis = row
                .diagnosis
                .as_ref()
                .map_or(why.to_string(), |d| format!("{d}\n{why}"));
            let kind = MendingEventKind::Return {
                at: now,
                diagnosis,
                members: vec![],
            };
            closed += usize::from(self.apply(&row, kind, &actor).is_ok());
        }
        Ok(closed.to_string())
    }

    fn list(&self, args: &[String]) -> Reply {
        let only = flag(args, "--batch");
        let live = args.iter().any(|a| a == "--live");
        let mut rows: Vec<MendingRecord> = if live {
            self.store.live_mendings()
        } else {
            self.store.mendings()
        }
        .map_err(cannot)?;
        rows.retain(|r| only.as_deref().is_none_or(|b| b == r.row.batch_id));
        rows.sort_by(|a, b| {
            let k = |r: &MendingRecord| {
                (
                    r.failed_at,
                    r.row.batch_id.clone(),
                    r.row.pass,
                    r.row.suite.clone(),
                )
            };
            k(a).cmp(&k(b))
        });
        let mut out = Vec::new();
        for r in rows {
            let mut v = serde_json::to_value(&r.row).unwrap_or(Value::Null);
            v["state"] = Value::from(r.row.state.as_str());
            v["deadline"] = Value::from(r.row.deadline_at(self.now));
            v["failed_at"] = Value::from(r.failed_at);
            v["mender"] = Value::from(r.mender);
            out.push(v);
        }
        Ok(Value::Array(out).to_string())
    }

    fn refuse_logged(&self, row: &MendingRow, refusal: Refusal, actor: &str) -> (i32, String) {
        self.refuse_as("Mended", row, refusal, actor)
    }

    fn refuse_as(
        &self,
        event: &str,
        row: &MendingRow,
        refusal: Refusal,
        actor: &str,
    ) -> (i32, String) {
        let refused =
            self.store
                .refuse_mend(row, event, refusal.clone(), actor, self.now, &self.req);
        match refused {
            Ok(()) => (REFUSED, format!("refused: {refusal:?}")),
            Err(e) => cannot(e),
        }
    }

    /// A mend the machine will not take returns the failure, the reason its diagnosis.
    fn return_with(&self, row: &MendingRow, why: &str, actor: &str) -> Reply {
        let diagnosis = match &row.diagnosis {
            Some(d) => format!("{d}\n{why}"),
            None => why.to_string(),
        };
        let kind = MendingEventKind::Return {
            at: self.now,
            diagnosis,
            members: vec![],
        };
        self.apply(row, kind, actor)
    }

    fn mend(&self, args: &[String]) -> Reply {
        let row = self.target(args)?;
        let actor = actor(args, "mending")?;
        let members = flag(args, "--members").and_then(|m| moves(&m)).ok_or((
            CANNOT_TELL,
            "mending mend: --members bead:from:to,... is required".to_string(),
        ))?;
        let facts: MendFacts = flag(args, "--facts")
            .and_then(|f| serde_json::from_str(&f).ok())
            .ok_or((
                CANNOT_TELL,
                "mending mend: --facts must be the mend's JSON facts".to_string(),
            ))?;
        let fences: Vec<String> = flag(args, "--fences")
            .and_then(|f| serde_json::from_str(&f).ok())
            .ok_or((
                CANNOT_TELL,
                "mending mend: --fences must be a JSON list of fence paths".to_string(),
            ))?;
        // One answer to the suite: these members go back, and the mends of the others stand.
        let returns = match flag(args, "--returns") {
            Some(list) => {
                let ids: Vec<String> = list
                    .split(',')
                    .filter(|i| !i.is_empty())
                    .map(String::from)
                    .collect();
                let diagnosis = flag(args, "--diagnosis").filter(|d| !d.trim().is_empty());
                let (false, Some(diagnosis)) = (ids.is_empty(), diagnosis) else {
                    return Err((
                        CANNOT_TELL,
                        "mending mend: --returns needs member ids and --diagnosis".to_string(),
                    ));
                };
                if mending::merge_member(&row.suite).is_some()
                    || members.iter().any(|(b, _, _)| ids.contains(b))
                {
                    return Err((
                        REFUSED,
                        "refused: a return mends no member it sends back, and none beside a merge conflict".to_string(),
                    ));
                }
                Some((ids, diagnosis))
            }
            None => None,
        };
        let may_mend = row.state == MendingState::Mending
            || (row.state == MendingState::Waiting && mending::may_settle_unpicked(&actor));
        if !may_mend {
            let illegal = Refusal::IllegalTransition {
                state: row.state.as_str().into(),
                event: "Mended".into(),
            };
            return Err(self.refuse_logged(&row, illegal, &actor));
        }
        if row.state == MendingState::Waiting {
            let tips: Vec<&str> = members.iter().map(|(_, _, to)| to.as_str()).collect();
            if let Some(refusal) = mending::hand_fix_refusal(&facts, &tips) {
                return Err(self.refuse_logged(&row, refusal, &actor));
            }
        }
        for (bead, from, _) in &members {
            let prior: Vec<_> = self
                .store
                .mends_of(bead)
                .map_err(cannot)?
                .into_iter()
                .filter(|p| p.pass > 0)
                .collect();
            if prior.len() >= MEND_CAP_PER_BEAD {
                let diagnoses: Vec<&str> = prior
                    .iter()
                    .filter_map(|p| p.diagnosis.as_deref())
                    .collect();
                let why = format!(
                    "mend cap: {bead} was already mended {} times; diagnoses: {}",
                    prior.len(),
                    diagnoses.join(" | ")
                );
                let cap = Refusal::MendCap {
                    bead: bead.clone(),
                    mends: prior.len(),
                };
                if returns.is_some() {
                    return Err(self.refuse_logged(&row, cap, &actor));
                }
                self.return_with(&row, &why, &actor)?;
                return Err((
                    REFUSED,
                    format!("refused: {cap:?}; the failure is returned"),
                ));
            }
            if let Some(current) = prior
                .iter()
                .rfind(|p| p.batch_id == row.batch_id)
                .map(|p| p.tip.clone())
            {
                if &current != from {
                    let why = format!("fix no longer applies: {bead} moved to {current} under this mend, which was built on {from}");
                    let stale = Refusal::StaleTip {
                        bead: bead.clone(),
                        current,
                        given: from.clone(),
                    };
                    if returns.is_some() {
                        return Err(self.refuse_logged(&row, stale, &actor));
                    }
                    self.return_with(&row, &why, &actor)?;
                    return Err((
                        REFUSED,
                        format!("refused: {stale:?}; the failure is returned"),
                    ));
                }
            }
        }
        let reasons = match mending::assess(&facts, &fences) {
            Ok(reasons) => reasons,
            Err(refusal) => return Err(self.refuse_logged(&row, refusal, &actor)),
        };
        let report = MendReport::of(reasons, &members);
        let stepped = self
            .store
            .record_mend(
                &row,
                &members,
                &facts.checked,
                facts
                    .hand
                    .as_ref()
                    .filter(|_| row.state == MendingState::Waiting),
                report.as_ref(),
                returns,
                &actor,
                self.now,
                &self.req,
            )
            .map_err(cannot)?;
        match stepped {
            Stepped::Applied(s) => {
                let mut said = s.as_str().to_string();
                // Only the call that applied `Mended` gets here, so a repeat tells nothing.
                if let Some(Err(e)) = report.map(|r| self.tell_concierge(&row, &r)) {
                    let lost = format!("the mend is recorded, but the Concierge was not told: {e}");
                    eprintln!("spira-lc mending mend: {}: {lost}", row.key());
                    said = format!("{said}\n{lost}");
                }
                Ok(said)
            }
            Stepped::Refused(r) => Err((REFUSED, format!("refused: {r:?}"))),
            Stepped::LostRace | Stepped::NoRow => {
                Err((REFUSED, "refused: lost the race to another writer".into()))
            }
        }
    }

    fn tell_concierge(&self, row: &MendingRow, report: &MendReport) -> Result<(), String> {
        let env = self.inputs.mail_env()?;
        let subject = format!(
            "A mend to review: {} pass {} {}",
            row.batch_id, row.pass, row.suite
        );
        let args = mail::cmds::SendArgs {
            mailbox: "concierge",
            from: Some("Lifecycle <lifecycle@spira>"),
            subject: &subject,
            kind: "note",
            default: "",
            class: "",
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let bd = mail::bead::BdCli {
            conn_retries: env.bd_conn_retries,
        };
        mail::cmds::send_recorded(&bd, &env, &args, mend_note(row, report)).map(|_| ())
    }

    /// Records the branch moves an expired row's mender left, so the round's next pass is built
    /// on them. The row stays as it expired: the carry does not change how it settled.
    fn carry(&self, args: &[String]) -> Reply {
        let row = self.target(args)?;
        let actor = actor(args, "mending carry")?;
        let members = flag(args, "--members").and_then(|m| moves(&m)).ok_or((
            CANNOT_TELL,
            "mending carry: --members bead:from:to,... is required".to_string(),
        ))?;
        if !row.expired {
            let illegal = Refusal::IllegalTransition {
                state: row.state.as_str().into(),
                event: "Carried".into(),
            };
            return Err(self.refuse_as("Carried", &row, illegal, &actor));
        }
        let mut new = Vec::new();
        for (bead, from, to) in members {
            let all = self.store.mends_of(&bead).map_err(cannot)?;
            let current = all.iter().rfind(|m| m.batch_id == row.batch_id);
            if current.is_some_and(|m| m.tip == to) {
                continue;
            }
            if let Some(current) = current.filter(|m| m.tip != from) {
                let stale = Refusal::StaleTip {
                    bead,
                    current: current.tip.clone(),
                    given: from,
                };
                return Err(self.refuse_as("Carried", &row, stale, &actor));
            }
            let mends = all.iter().filter(|m| m.pass > 0).count();
            if mends >= MEND_CAP_PER_BEAD {
                let cap = Refusal::MendCap { bead, mends };
                return Err(self.refuse_as("Carried", &row, cap, &actor));
            }
            new.push((bead, from, to));
        }
        if new.is_empty() {
            return Ok("UNCHANGED".into());
        }
        let stepped = self
            .store
            .record_carry(&row, &new, &actor, self.now, &self.req)
            .map_err(cannot)?;
        match stepped {
            Stepped::Applied(_) => Ok("CARRIED".into()),
            Stepped::Refused(r) => Err((REFUSED, format!("refused: {r:?}"))),
            Stepped::LostRace | Stepped::NoRow => {
                Err((REFUSED, "refused: lost the race to another writer".into()))
            }
        }
    }

    fn hold(&self, args: &[String]) -> Reply {
        let (Some(batch), Some(bead)) = (args.first(), flag(args, "--bead")) else {
            return Err((CANNOT_TELL, USAGE.into()));
        };
        actor(args, "mending hold")?;
        crate::mending::check_widths(batch, 0, &mending::merge_suite(&bead))?;
        if self.store.batch(batch).map_err(cannot)?.is_none() {
            return Err((
                CANNOT_TELL,
                format!("mending hold: no batch row for {batch}"),
            ));
        }
        let wrote = self
            .store
            .hold_merge(batch, &bead, self.now, &self.req)
            .map_err(cannot)?;
        Ok(if wrote { "HELD" } else { "UNCHANGED" }.into())
    }

    fn resolved(&self, args: &[String]) -> Reply {
        let need = |f: &str| {
            flag(args, f).ok_or((CANNOT_TELL, format!("mending resolved: {f} is required")))
        };
        let (Some(batch), bead, from, to) = (
            args.first(),
            need("--bead")?,
            need("--from")?,
            need("--to")?,
        ) else {
            return Err((CANNOT_TELL, USAGE.into()));
        };
        actor(args, "mending resolved")?;
        crate::mending::check_widths(batch, 0, &mending::merge_suite(&bead))?;
        let wrote = self
            .store
            .record_resolution(batch, &bead, &from, &to, self.now, &self.req)
            .map_err(cannot)?;
        Ok(if wrote { "RESOLVED" } else { "UNCHANGED" }.into())
    }

    /// Each bead's latest mended tip in this batch, or null: a mend of another round is history.
    fn tips(&self, args: &[String]) -> Reply {
        let batch = flag(args, "--batch").ok_or((
            CANNOT_TELL,
            "mending tips: --batch <id> is required".to_string(),
        ))?;
        let beads = flag(args, "--beads").ok_or((
            CANNOT_TELL,
            "mending tips: --beads a,b is required".to_string(),
        ))?;
        let mut out = serde_json::Map::new();
        for bead in beads.split(',').filter(|b| !b.is_empty()) {
            let tip = self
                .store
                .mends_of(bead)
                .map_err(cannot)?
                .into_iter()
                .rfind(|m| m.batch_id == batch)
                .map(|m| m.tip);
            out.insert(bead.to_string(), tip.map_or(Value::Null, Value::from));
        }
        Ok(Value::Object(out).to_string())
    }

    /// Each bead's latest mend in this batch as `{cut, tip, pass, suite}` (`cut` is the tip before its first mend here), or null.
    fn moves(&self, args: &[String]) -> Reply {
        let batch = flag(args, "--batch").ok_or((
            CANNOT_TELL,
            "mending moves: --batch <id> is required".to_string(),
        ))?;
        let beads = flag(args, "--beads").ok_or((
            CANNOT_TELL,
            "mending moves: --beads a,b is required".to_string(),
        ))?;
        let mut out = serde_json::Map::new();
        for bead in beads.split(',').filter(|b| !b.is_empty()) {
            let here: Vec<_> = self
                .store
                .mends_of(bead)
                .map_err(cannot)?
                .into_iter()
                .filter(|m| m.batch_id == batch)
                .collect();
            let reply = match (here.first(), here.last()) {
                (Some(first), Some(last)) => serde_json::json!({
                    "cut": first.from_tip,
                    "tip": last.tip,
                    "pass": last.pass,
                    "suite": last.suite,
                }),
                _ => Value::Null,
            };
            out.insert(bead.to_string(), reply);
        }
        Ok(Value::Object(out).to_string())
    }
}
