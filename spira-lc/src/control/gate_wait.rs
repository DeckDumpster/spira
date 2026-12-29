//! An item whose gate gave way to a host round, recorded by the gate worker so the wait alarm can
//! say what it waits for. `gate-wait gave-way <bead> <tip> <repo>` and `gate-wait started <bead>`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use state_store::{Backend, Object, Request, Result, Txn};

use super::keys;
use super::store::{batch_key, Store};
use crate::{CANNOT_TELL, REFUSED};

pub const VERB: &str = "gate-wait";

/// A record excuses its item's wait, so only the program that moves gates may write one.
const WRITER: &str = "worker-git";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GaveWay {
    pub tip: String,
    /// The round it last gave way to.
    pub round: String,
    /// How often this tip's gate has given way.
    pub times: u32,
    /// Its gate has not started again since.
    pub waiting: bool,
}

impl<B: Backend> Store<B> {
    pub fn gave_way(&self, bead: &str) -> Result<Option<GaveWay>> {
        Ok(self
            .contract()
            .get(&keys::gave_way(bead))?
            .and_then(|i| serde_json::from_value(i.value.data).ok()))
    }

    fn put_gave_way(&self, bead: &str, record: &GaveWay, req: &Request) -> Result<()> {
        let value = serde_json::to_value(record).unwrap_or_default();
        let t = Txn::new().put(&keys::gave_way(bead), Object::new(value));
        self.contract().txn(&t, req).map(|_| ())
    }

    /// Round ids are stamped when cut and the slot is taken in the order asked, so the round
    /// on the host is the first of the repository's open ones.
    fn round_on_host(&self, repo: &str) -> Result<String> {
        Ok(self
            .open_batches()?
            .iter()
            .filter_map(|(key, _)| batch_key(key))
            .filter(|(r, _)| *r == repo)
            .map(|(_, id)| id.to_string())
            .min()
            .unwrap_or_else(|| "unrecorded".to_string()))
    }

    pub fn record_gave_way(&self, bead: &str, tip: &str, repo: &str, req: &Request) -> Result<()> {
        let before = self.gave_way(bead)?.filter(|g| g.tip == tip);
        let record = GaveWay {
            tip: tip.to_string(),
            round: self.round_on_host(repo)?,
            times: before.map_or(0, |g| g.times).saturating_add(1),
            waiting: true,
        };
        self.put_gave_way(bead, &record, req)
    }

    pub fn record_gate_started(&self, bead: &str, req: &Request) -> Result<()> {
        match self.gave_way(bead)? {
            Some(g) if g.waiting => self.put_gave_way(
                bead,
                &GaveWay {
                    waiting: false,
                    ..g
                },
                req,
            ),
            _ => Ok(()),
        }
    }
}

pub fn run<B: Backend>(
    store: &Store<B>,
    args: &[String],
    request: &str,
    caller: &str,
) -> (i32, String) {
    let program = caller.split('/').next().unwrap_or("");
    if program != WRITER {
        return (
            REFUSED,
            format!("{VERB}: {caller} may not record it; only {WRITER} does"),
        );
    }
    let req = Request::new(request, program, "lc.gate-wait");
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let done = match args.as_slice() {
        [_, "gave-way", bead, tip, repo] => store.record_gave_way(bead, tip, repo, &req),
        [_, "started", bead] => store.record_gate_started(bead, &req),
        _ => {
            return (
                CANNOT_TELL,
                format!("cannot tell: usage: {VERB} gave-way <bead> <tip> <repo> | started <bead>"),
            )
        }
    };
    match done {
        Ok(()) => (0, json!({ "recorded": Value::from(args[1]) }).to_string()),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {e}")),
    }
}
