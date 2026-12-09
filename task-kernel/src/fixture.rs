use std::collections::BTreeMap;
use std::path::Path;

use runtime::event::*;

use crate::Settings;

pub(crate) fn event(
    stream: &str,
    tag: &str,
    body: &str,
    at: u64,
    id: &str,
    cause: Option<&str>,
) -> Event {
    Event {
        id: EventId(id.into()),
        stream: StreamKey(stream.into()),
        kind: EventKind::new(tag, body),
        at,
        cause: cause.map(|c| EventId(c.into())),
        correlation: CorrelationId("c".into()),
    }
}

pub(crate) fn view(events: &[Event]) -> Projection {
    let mut v = Projection::default();
    events.iter().for_each(|e| v.push(e));
    v
}

pub(crate) fn requested(stream: &str, id: &str, spec: &EffectSpec) -> Event {
    let body = serde_json::json!({ "stream": stream, "spec": spec }).to_string();
    event(stream, EFFECT_REQUESTED, &body, 1, id, None)
}

pub(crate) struct Pins(pub BTreeMap<String, String>);

impl Pins {
    pub(crate) fn of(set: &[(&str, &str)]) -> Pins {
        Pins(
            set.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }
}

impl Settings for Pins {
    fn task_config(&self) -> &BTreeMap<String, String> {
        &self.0
    }
    fn run_dir(&self) -> &Path {
        Path::new("run")
    }
    fn queue_dir(&self) -> &Path {
        Path::new("queue")
    }
    fn repo_map(&self) -> &Path {
        Path::new("map")
    }
    fn wiki(&self) -> &Path {
        Path::new("wiki")
    }
    fn observing(&self, task: &str) -> bool {
        task == "watched"
    }
}

fn spec_line(s: &EffectSpec) -> String {
    format!("{}|{}|{}|{}", s.name, s.key, s.input, s.deadline_ms)
}

pub(crate) fn show(cmds: &[Command]) -> Vec<String> {
    cmds.iter()
        .map(|c| match c {
            Command::Emit(k) => format!("emit {} {}", k.tag, k.body),
            Command::EmitTo { stream, kind } => {
                format!("emit-to {} {} {}", stream.0, kind.tag, kind.body)
            }
            Command::Effect(s) => format!("effect {}", spec_line(s)),
            Command::Schedule { at, kind } => format!("schedule {at} {} {}", kind.tag, kind.body),
            Command::Note(k) => format!("note {} {}", k.tag, k.body),
            Command::Probe(s) => format!("probe {}", spec_line(s)),
            Command::Quiet(s) => format!("quiet {}", spec_line(s)),
            Command::Timer { at, kind } => format!("timer {at} {} {}", kind.tag, kind.body),
            Command::Due { at } => format!("due {at}"),
        })
        .collect()
}
