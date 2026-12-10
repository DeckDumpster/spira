//! `deploy.verdict`'s row: its decision is the `deploy.verdict` decider's, called on the decider
//! contract. The forge observe is answered by the GitHub program; the operator note is run here.

pub mod config;
mod effects;
pub use effects::operator_note;
mod reads;
mod row;
mod runs;
pub use deciders::deploy_verdict::{
    Carry, Decide, Deploy, DeployRun, Note, Red, RepoCarry, RepoObs, Run, Snapshot, NAME, OBSERVE,
    OPERATOR_NOTE, STATE, STREAM, TICK, WATCH_ROW,
};
pub use row::{TaskRow, CLASSES};

use runtime::event::*;
use runtime::rows::Part;
use task_kernel::decide::{Decides, Wiring};

const ROW_PARTS: &[Part] = &[
    Part::Map {
        name: "repos",
        drop: &[],
    },
    Part::Field("watch"),
];
/// The shortest time between two of its looks: deliveries of one push and its checks arrive together.
pub const CADENCE_MS: u64 = 5_000;

pub fn registration(config: deciders::deploy_verdict::Config) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "deploy.verdict.heard",
        source: None,
    };
    Registration::new(NAME, Annotated(Decides::new(Decide, config, wiring)))
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("deploy.verdict/boot", STREAM, EventKind::new(TICK, ""))
}

/// Puts on a look's own wide event how many notes it sends.
struct Annotated<H>(H);

impl<H: Handler> Handler for Annotated<H> {
    fn interests(&self) -> &[EventKindTag] {
        self.0.interests()
    }

    fn handle(&self, ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        let cmds = self.0.handle(ctx, view, ev);
        if ev.stream.0 == STREAM
            && ev.kind.tag == EFFECT_SUCCEEDED
            && super::answers_observe(view, ev, OBSERVE)
        {
            let said = cmds
                .iter()
                .filter(|c| matches!(c, Command::Effect(s) if s.name == OPERATOR_NOTE))
                .count();
            ctx.event().set("deploy_verdict.said", said as u64);
        }
        cmds
    }
}

/// What this task asks of the host's effects.
pub trait HostBinding: crate::Host {
    fn operator_note(&self, input: &str) -> Result<String, String>;
}
