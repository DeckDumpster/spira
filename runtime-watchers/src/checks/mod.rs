//! The checks the engine runs for itself: `heartbeat`, `topic-feed` and the engine half of
//! `wake-audit`. They are registrations the engine reports under `checks`, not task rows.

use std::path::PathBuf;

use runtime::event::{EventKind, Registration};
use runtime::heartbeat::{self, Heartbeat};
use runtime::Wake;

pub mod topic_feed;
pub mod wake_audit;

/// What the checks read of the service's settings.
pub struct CheckConfig {
    pub heartbeat_secs: u64,
    pub ping_deadline_ms: u64,
    pub sweep_secs: u64,
    pub run_dir: PathBuf,
}

/// A check's registration and the tick it is declared with.
pub type Boot = (&'static str, &'static str, EventKind);

/// Every effect the checks ask for.
pub fn effects() -> impl Iterator<Item = &'static str> {
    [heartbeat::PING]
        .into_iter()
        .chain(topic_feed::EFFECTS.iter().copied())
        .chain(wake_audit::EFFECTS.iter().copied())
}

pub fn registrations(c: &CheckConfig) -> Vec<(Registration, Boot)> {
    let signal = [task_kernel::answers::WATCH_PUBLISH];
    let beat_ms = c.heartbeat_secs * 1000;
    let sweep_ms = c.sweep_secs * 1000;
    vec![
        (
            Heartbeat {
                interval_ms: beat_ms,
                ping_deadline_ms: c.ping_deadline_ms,
            }
            .registration()
            .with_effects(&[heartbeat::PING])
            .with_wake(Wake {
                min_gap_ms: beat_ms,
                period_ms: Some(beat_ms),
                ..Wake::default()
            }),
            Heartbeat::boot(),
        ),
        (
            topic_feed::TopicFeedWatch
                .registration()
                .with_signal_effects(&signal)
                .with_effects(topic_feed::EFFECTS)
                .with_wake(Wake {
                    files: topic_feed::watched(&c.run_dir),
                    ..Wake::default()
                }),
            topic_feed::TopicFeedWatch::boot(),
        ),
        (
            wake_audit::WakeAudit {
                interval_ms: sweep_ms,
            }
            .registration()
            .with_signal_effects(&signal)
            .with_effects(wake_audit::EFFECTS)
            .with_wake(Wake {
                reads: vec!["task-reads/"],
                min_gap_ms: sweep_ms,
                ..Wake::default()
            }),
            wake_audit::WakeAudit::boot(),
        ),
    ]
}

/// The class a check's effect runs under, when it is one of the checks'.
pub fn class(effect: &str) -> Option<runtime::pools::EffectClass> {
    use runtime::pools::EffectClass::{Host, Store};
    match effect {
        e if e == heartbeat::PING || e == topic_feed::ACTIVATING => Some(Host),
        e if e == wake_audit::READS => Some(Store),
        _ => None,
    }
}

/// Runs a check's effect; `None` when `spec` is no check's.
pub fn run<H: wake_audit::HostBinding>(
    host: &H,
    spec: &runtime::EffectSpec,
) -> Option<Result<String, String>> {
    match spec.name.as_str() {
        n if n == heartbeat::PING => Some(host.ping(spec)),
        n if n == topic_feed::ACTIVATING => Some(topic_feed::activating(host.run_dir())),
        n if n == wake_audit::READS => {
            host.watch_track(&spec.input);
            Some(host.task_reads_undeclared())
        }
        _ => None,
    }
}

