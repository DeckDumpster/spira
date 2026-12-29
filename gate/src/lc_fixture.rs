//! A disposable lifecycle for the gate's tests: the gate's certify and row-read calls are
//! answered by the same caller verb `spira-lc certify` runs, over `lifecycle::bead::apply`,
//! against an in-memory row, in this process. It spawns no binary.

use crate::recording::Called;
use lifecycle::bead::{BeadEvent, BeadState, LifecycleRow};
use serde_json::{json, Value};
use spira_lc::{run_caller, CallerMachine};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// What the next certify call comes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reply {
    Normal,
    /// The write applies and its reply is lost.
    DropAfterApplying,
    /// The call is lost before it reaches the store.
    DropBeforeApplying,
}

#[derive(Default)]
struct Store {
    row: Option<LifecycleRow>,
    /// The kind of each transition the store applied.
    applied: Vec<String>,
}

fn opt(v: &Option<String>) -> Value {
    v.clone().map(Value::String).unwrap_or(Value::Null)
}

impl CallerMachine for Store {
    fn call(&mut self, args: &[String]) -> (i32, String) {
        let flag = |name: &str| {
            args.iter()
                .position(|a| a == name)
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_default()
        };
        match args[0].as_str() {
            "show" => match &self.row {
                Some(r) if r.bead_id == args[1] => {
                    let holds: Vec<&str> = r.holds.iter().map(|h| h.as_str()).collect();
                    let row = json!({
                        "bead_id": r.bead_id, "state": r.state.as_str(), "tip": opt(&r.tip),
                        "gate_key": opt(&r.gate_key), "holder": opt(&r.holder),
                        "lease_until": Value::Null,
                        "holds": serde_json::to_string(&holds).unwrap(), "reason": opt(&r.reason),
                        "version": r.version.to_string(), "dwarf_phase": Value::Null,
                        "disposition": Value::Null, "disposition_note": opt(&r.disposition_note),
                        "ejected_red_tip": opt(&r.ejected_red_tip),
                    });
                    (0, json!({"bead": row, "delivery": null}).to_string())
                }
                _ => (1, "{}".into()),
            },
            "event" => {
                let Some(row) = self.row.as_ref() else {
                    return (2, "no row".into());
                };
                let kind = flag("--kind");
                let ev = BeadEvent {
                    expect: BeadState::from_str(&flag("--expect")).unwrap(),
                    version: flag("--version").parse().unwrap(),
                    kind: serde_json::from_str(&kind).unwrap(),
                    actor: flag("--actor"),
                    at: None,
                };
                let o = lifecycle::bead::apply(row, &ev);
                if let Some(refusal) = o.refusal {
                    return (3, format!("refused: {refusal:?}"));
                }
                self.applied.push(kind);
                self.row = Some(o.row);
                (0, String::new())
            }
            other => panic!("the fixture does not answer {other}"),
        }
    }
}

pub struct LcFixture {
    store: RefCell<Store>,
    replies: RefCell<VecDeque<Reply>>,
    unreachable: Cell<bool>,
    certify_calls: Cell<usize>,
    row_reads: Cell<usize>,
}

impl LcFixture {
    pub fn with_row(bead: &str, state: BeadState, tip: &str) -> LcFixture {
        let mut r = LifecycleRow::filed(bead);
        r.state = state;
        r.tip = Some(tip.to_string());
        LcFixture {
            store: RefCell::new(Store {
                row: Some(r),
                applied: Vec::new(),
            }),
            replies: RefCell::new(VecDeque::new()),
            unreachable: Cell::new(false),
            certify_calls: Cell::new(0),
            row_reads: Cell::new(0),
        }
    }
    pub fn without_row() -> LcFixture {
        let f = LcFixture::with_row("-", BeadState::Submitted, "-");
        f.store.borrow_mut().row = None;
        f
    }
    pub fn certified(self, gate_key: &str) -> LcFixture {
        if let Some(r) = self.store.borrow_mut().row.as_mut() {
            r.state = BeadState::Certified;
            r.gate_key = Some(gate_key.to_string());
        }
        self
    }
    /// A red at the row's tip was withdrawn at `at`.
    pub fn withdrawn(self, at: i64) -> LcFixture {
        if let Some(r) = self.store.borrow_mut().row.as_mut() {
            let tip = r.tip.clone().unwrap_or_default();
            r.withdrawn = Some(lifecycle::bead::Withdrawal { tip, at });
        }
        self
    }
    /// The replies of the next certify calls, in order; later calls are answered normally.
    pub fn replies(self, replies: &[Reply]) -> LcFixture {
        self.replies.borrow_mut().extend(replies.iter().copied());
        self
    }
    pub fn unreachable(self) -> LcFixture {
        self.unreachable.set(true);
        self
    }
    pub fn transitions(&self) -> Vec<String> {
        self.store.borrow().applied.clone()
    }
    pub fn certify_calls(&self) -> usize {
        self.certify_calls.get()
    }
    pub fn row_reads(&self) -> usize {
        self.row_reads.get()
    }
    pub fn state(&self) -> Option<(String, String, Option<String>)> {
        self.store.borrow().row.as_ref().map(|r| {
            (
                r.state.as_str().to_string(),
                r.tip.clone().unwrap_or_default(),
                r.gate_key.clone(),
            )
        })
    }

    pub fn certify(&self, args: &[&str]) -> Called {
        self.certify_calls.set(self.certify_calls.get() + 1);
        if self.unreachable.get() {
            return Err("spira-lc did not run: unreachable".into());
        }
        let reply = self
            .replies
            .borrow_mut()
            .pop_front()
            .unwrap_or(Reply::Normal);
        if reply == Reply::DropBeforeApplying {
            return Err("spira-lc was cut at its deadline".into());
        }
        let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let a = run_caller("certify", &args, &mut *self.store.borrow_mut());
        match reply {
            Reply::DropAfterApplying => Err("spira-lc was cut at its deadline".into()),
            _ => Ok((a.code, a.stdout)),
        }
    }
    pub fn row(&self, bead: &str) -> Called {
        self.row_reads.set(self.row_reads.get() + 1);
        if self.unreachable.get() {
            return Err("spira-lc did not run: unreachable".into());
        }
        Ok(self
            .store
            .borrow_mut()
            .call(&["show".to_string(), bead.to_string()]))
    }
}
