//! What began each run of each task, kept for the last hour in whole seconds.

use std::collections::BTreeMap;

/// How long a run stays in the record.
pub const KEEP_MS: u64 = 3_600_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CauseKind {
    Boot,
    Period,
    Timer,
    Store,
    File,
    Unit,
    Forge,
    Event,
    Sweep,
    Look,
    Backstop,
    Topic,
}

impl CauseKind {
    pub const ALL: [CauseKind; 12] = [
        CauseKind::Boot,
        CauseKind::Period,
        CauseKind::Timer,
        CauseKind::Store,
        CauseKind::File,
        CauseKind::Unit,
        CauseKind::Forge,
        CauseKind::Event,
        CauseKind::Sweep,
        CauseKind::Look,
        CauseKind::Backstop,
        CauseKind::Topic,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            CauseKind::Boot => "boot",
            CauseKind::Period => "period",
            CauseKind::Timer => "timer",
            CauseKind::Store => "store",
            CauseKind::File => "file",
            CauseKind::Unit => "unit",
            CauseKind::Forge => "forge",
            CauseKind::Event => "event",
            CauseKind::Sweep => "sweep",
            CauseKind::Look => "look",
            CauseKind::Backstop => "backstop",
            CauseKind::Topic => "topic",
        }
    }
}

/// What the engine saw start a run: the kind, and the tag, key, path, unit, stream or prefix it saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunCause {
    pub kind: CauseKind,
    pub detail: String,
}

impl RunCause {
    pub fn new(kind: CauseKind, detail: impl Into<String>) -> Self {
        RunCause {
            kind,
            detail: detail.into(),
        }
    }
}

/// One task's runs in a window: by kind, and by kind and detail.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskFirings {
    pub total: u64,
    pub by_kind: BTreeMap<&'static str, u64>,
    pub by_detail: BTreeMap<(&'static str, String), u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Firings {
    pub since_ms: u64,
    /// How much time the record holds, which is less than asked when the process is younger than the window or the window is past [`KEEP_MS`].
    pub held_ms: u64,
    pub tasks: BTreeMap<String, TaskFirings>,
}

pub struct FiringLog {
    started: Option<u64>,
    runs: BTreeMap<(u64, String, CauseKind, String), u64>,
}

impl FiringLog {
    pub fn new() -> Self {
        FiringLog {
            started: None,
            runs: BTreeMap::new(),
        }
    }

    /// Starts the span the record holds from `at_ms`, the engine's start.
    pub fn begin(&mut self, at_ms: u64) {
        self.started.get_or_insert(at_ms);
    }

    pub fn record(&mut self, at_ms: u64, task: &str, cause: &RunCause) {
        self.started.get_or_insert(at_ms);
        let second = at_ms / 1000;
        *self
            .runs
            .entry((second, task.into(), cause.kind, cause.detail.clone()))
            .or_default() += 1;
        let oldest = at_ms.saturating_sub(KEEP_MS) / 1000;
        while self
            .runs
            .first_key_value()
            .is_some_and(|(k, _)| k.0 < oldest)
        {
            self.runs.pop_first();
        }
    }

    /// The runs begun in the last `window_ms` before `now_ms`, whole seconds.
    pub fn since(&self, window_ms: u64, now_ms: u64) -> Firings {
        let held_ms = window_ms
            .min(KEEP_MS)
            .min(now_ms.saturating_sub(self.started.unwrap_or(now_ms)));
        let from = now_ms.saturating_sub(window_ms.min(KEEP_MS)) / 1000;
        let mut tasks: BTreeMap<String, TaskFirings> = BTreeMap::new();
        for ((second, task, kind, detail), n) in &self.runs {
            if *second < from {
                continue;
            }
            let t = tasks.entry(task.clone()).or_default();
            t.total += n;
            *t.by_kind.entry(kind.as_str()).or_default() += n;
            *t.by_detail
                .entry((kind.as_str(), detail.clone()))
                .or_default() += n;
        }
        Firings {
            since_ms: window_ms,
            held_ms,
            tasks,
        }
    }
}

impl Default for FiringLog {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(ttpn1pn)]
    #[test]
    fn every_kind_of_cause_is_listed_once() {
        for (at, kind) in CauseKind::ALL.into_iter().enumerate() {
            let listed = match kind {
                CauseKind::Boot => 0,
                CauseKind::Period => 1,
                CauseKind::Timer => 2,
                CauseKind::Store => 3,
                CauseKind::File => 4,
                CauseKind::Unit => 5,
                CauseKind::Forge => 6,
                CauseKind::Event => 7,
                CauseKind::Sweep => 8,
                CauseKind::Look => 9,
                CauseKind::Backstop => 10,
                CauseKind::Topic => 11,
            };
            assert_eq!(listed, at, "{}", kind.as_str());
        }
    }
}
