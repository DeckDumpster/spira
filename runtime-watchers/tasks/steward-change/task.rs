//! `steward-change`'s row: its decision is the `steward-change` decider's, called on the decider
//! contract with the lifecycle reads it declares; here are the runners of its observe and act.

mod observe;
mod reads;
mod row;
pub use deciders::steward_change::{
    Action, Asked, Blind, Carry, Decide, Item, Row, Snapshot, ACT, CADENCE_MS, NAME, OBSERVE,
    STATE, STREAM, TICK,
};
pub use bead::steward::checkout_of;
pub use observe::{act, count_landed, observe, Git, Looking, RepoOf};
pub use row::{TaskRow, CLASSES};

use decider::Decider;
use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

use super::{answers_observe, carried};

const ROW_PARTS: &[Part] = &[
    Part::Field("through"),
    Part::Field("unselected"),
    Part::Field("owing"),
    Part::Field("watch"),
    Part::Field("moved"),
    Part::Field("since"),
    Part::Field("until"),
    Part::Field("ids"),
];

pub fn registration() -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "steward-change.heard",
        source: None,
    };
    Registration::new(
        NAME,
        Annotated(Decides::new(
            decide,
            deciders::steward_change::Config,
            wiring,
        )),
    )
    .with_facts(&asks)
    .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("steward-change/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many tips are held overdue after it.
struct Annotated<H>(H);

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let cmds = self.0.handle(ctx, view, ev);
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && answers_observe(view, ev, OBSERVE)
        {
            let after = cmds
                .iter()
                .find_map(|c| match c {
                    Command::Emit(k) | Command::Note(k) if k.tag == STATE => {
                        serde_json::from_str::<Carry>(&k.body).ok()
                    }
                    _ => None,
                })
                .unwrap_or_else(|| carried(view, &ev.stream, STATE));
            ctx.event()
                .set("steward_change.overdue", after.watch.held.len() as u64);
        }
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn steward_change_act(&self, input: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use decider::{Arg, Ask, Facts};
    use runtime::facts::FactSource;
    use runtime::taskrig::TaskRig;
    use std::sync::{Arc, Mutex};

    /// A store in memory: head 5, `sp-m` moved after it, nothing in flight; each states read's
    /// argv is kept.
    #[derive(Default)]
    struct Store(Arc<Mutex<Vec<Vec<String>>>>);

    impl FactSource for Store {
        fn fetch(&self, _: &str, asks: &[Ask]) -> Result<Facts, String> {
            let mut facts = Facts::default();
            for ask in asks {
                let Ask::Read { fact, argv } = ask else {
                    continue;
                };
                let argv: Vec<String> = argv
                    .iter()
                    .map(|a| match a {
                        Arg::Text(t) => t.clone(),
                        Arg::Carried { pointer, .. } => format!("unsettled {pointer}"),
                        Arg::Ids(_) => unreachable!("this row reads no ids of another fact"),
                    })
                    .collect();
                let printed = match fact.as_str() {
                    "head" => r#"{"seq":5,"keys":[]}"#.to_string(),
                    "moved" if argv[2] == "5" => r#"{"seq":6,"keys":["sp-m"]}"#.to_string(),
                    "moved" => r#"{"seq":6,"keys":[]}"#.to_string(),
                    "states" => {
                        self.0.lock().unwrap().push(argv);
                        "[]".to_string()
                    }
                    _ => "[]".to_string(),
                };
                facts.reads.insert(fact.clone(), printed);
            }
            Ok(facts)
        }
    }

    #[test_id(t8ngspk)]
    #[test]
    fn the_row_asks_its_states_read_with_the_ids_its_last_turn_carried() {
        let store = Store::default();
        let read = store.0.clone();
        let mut rig = TaskRig::new(1, registration())
            .unwrap()
            .with_facts(Arc::new(store))
            .double(OBSERVE, |_| Ok("{}".into()));
        let (_, stream, tick) = boot();
        rig.tick(stream, tick.clone()).unwrap();
        rig.tick(stream, tick).unwrap();
        rig.advance(0).unwrap();
        let read = read.lock().unwrap().clone();
        let asked: Vec<String> = read.iter().map(|a| a.join(" ")).collect();
        assert_eq!(
            asked[0], "list --bare --ids ",
            "nothing is carried before the first turn"
        );
        assert!(
            asked.iter().any(|a| a == "list --bare --ids sp-m"),
            "{asked:?}"
        );
    }

    #[test_id(tbzpfz8)]
    #[test]
    fn the_row_keeps_every_field_the_decider_carries_and_names_the_actor_and_span_the_store_s_readers_do(
    ) {
        let parts: Vec<&str> = ROW_PARTS
            .iter()
            .map(|p| match p {
                Part::Field(name) => *name,
                Part::Map { name, .. } => name,
            })
            .collect();
        let rows: Vec<&str> = Decide::ROWS
            .iter()
            .map(|r| match r {
                decider::Row::Field(name) | decider::Row::Map(name) => *name,
            })
            .collect();
        assert_eq!(parts, rows);
        let carried = serde_json::to_value(Carry::default()).unwrap();
        let mut fields: Vec<&str> = carried
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        let mut kept = parts.clone();
        kept.sort_unstable();
        assert_eq!(
            fields, kept,
            "a carried field outside the parts is lost at a restart"
        );
        assert_eq!(NAME, bead::steward::DISPATCHER);
        assert_eq!(
            deciders::steward_change::EVENT_SEQ_SPAN,
            task_kernel::shape::EVENT_SEQ_SPAN
        );
    }
}
