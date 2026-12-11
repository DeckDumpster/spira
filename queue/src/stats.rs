//! `queue stats` — caught/escaped/batch/cost totals from the record the acts that count them keep
//! in the control store (DESIGN.md §3.5).

use state_store::{Compare, Item, Object, Txn};

use crate::batches::Door;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub caught: u64,
    pub escaped: u64,
    pub batches: u64,
    pub members: u64,
    pub cost: u64,
    pub local_batches: u64,
    pub local_red: u64,
}

/// The key of the one record the counts live in: a read is one `get`, however many events were
/// counted.
pub const KEY: &str = "queue-stats/totals";

const TRIES: usize = 8;

/// One counted act, recorded by the act that performs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Caught,
    Escaped,
    GateCost {
        seconds: u64,
    },
    /// An opened batch; `verdict` is the local gate's, `None` for one a CI run judged.
    Batch {
        members: u64,
        verdict: Option<String>,
        cost_seconds: u64,
    },
}

impl Stats {
    fn apply(&mut self, e: &Event) {
        match e {
            Event::Caught => self.caught += 1,
            Event::Escaped => self.escaped += 1,
            Event::GateCost { seconds } => self.cost += seconds,
            Event::Batch {
                members,
                verdict,
                cost_seconds,
            } => {
                self.batches += 1;
                self.members += members;
                self.cost += cost_seconds;
                if let Some(v) = verdict {
                    self.local_batches += 1;
                    if v == "red" {
                        self.local_red += 1;
                    }
                }
            }
        }
    }

    fn of(item: &Item) -> Stats {
        let n = |k: &str| item.value.data.get(k).and_then(|v| v.as_u64()).unwrap_or(0);
        Stats {
            caught: n("caught"),
            escaped: n("escaped"),
            batches: n("batches"),
            members: n("members"),
            cost: n("cost"),
            local_batches: n("local_batches"),
            local_red: n("local_red"),
        }
    }

    fn data(&self) -> serde_json::Value {
        serde_json::json!({
            "caught": self.caught,
            "escaped": self.escaped,
            "batches": self.batches,
            "members": self.members,
            "cost": self.cost,
            "local_batches": self.local_batches,
            "local_red": self.local_red,
        })
    }
}

/// The counts the store holds; all zero while nothing was recorded.
pub fn read(d: &dyn Door) -> Result<Stats, String> {
    Ok(d.get(KEY)?.as_ref().map(Stats::of).unwrap_or_default())
}

/// Adds `e` to the record, compared on the revision it was read at so concurrent acts each count.
pub fn record(d: &dyn Door, e: &Event) -> Result<(), String> {
    for _ in 0..TRIES {
        let item = d.get(KEY)?;
        let mut stats = item.as_ref().map(Stats::of).unwrap_or_default();
        stats.apply(e);
        let t = Txn::new()
            .when(Compare::ModRev(
                KEY.into(),
                item.as_ref().map(|i| i.mod_rev),
            ))
            .put(KEY, Object::new(stats.data()));
        if d.txn(&t, "queue.stats")?.succeeded {
            return Ok(());
        }
    }
    Err(format!("{KEY} moved under each of {TRIES} writes"))
}

pub fn render(s: &Stats) -> String {
    let avg = s.cost.checked_div(s.members).unwrap_or(0);
    let pct = (s.local_red * 100)
        .checked_div(s.local_batches)
        .unwrap_or(0);
    format!(
        "caught:          {}\nescaped:         {}\nbatches:         {} ({} members)\nlocal_red_rate:  {}/{} ({}%)\ncost:            {}s avg per branch\n",
        s.caught, s.escaped, s.batches, s.members, s.local_red, s.local_batches, pct, avg
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batches::mem::MemDoor;

    #[test_id(tqhen76)]
    #[test]
    fn empty_store_is_all_zero() {
        let d = MemDoor::default();
        assert_eq!(
            render(&read(&d).unwrap()),
            "caught:          0\nescaped:         0\nbatches:         0 (0 members)\nlocal_red_rate:  0/0 (0%)\ncost:            0s avg per branch\n"
        );
    }

    #[test_id(tapzoa8)]
    #[test]
    fn local_and_ci_batches_are_costed_differently() {
        let d = MemDoor::default();
        let local = |members, v: &str, cost_seconds| Event::Batch {
            members,
            verdict: Some(v.into()),
            cost_seconds,
        };
        for e in [
            Event::Caught,
            Event::GateCost { seconds: 30 },
            local(2, "red", 100),
            local(2, "green", 0),
            Event::Batch {
                members: 1,
                verdict: None,
                cost_seconds: 50,
            },
            Event::Escaped,
        ] {
            record(&d, &e).unwrap();
        }
        let s = read(&d).unwrap();
        assert_eq!(
            s,
            Stats {
                caught: 1,
                escaped: 1,
                batches: 3,
                members: 5,
                cost: 180,
                local_batches: 2,
                local_red: 1
            }
        );
        let r = render(&s);
        assert!(r.contains("batches:         3 (5 members)"));
        assert!(r.contains("local_red_rate:  1/2 (50%)"));
        assert!(r.contains("cost:            36s avg per branch"));
    }
}
