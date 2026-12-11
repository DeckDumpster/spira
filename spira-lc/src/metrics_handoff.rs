//! Where a request's metric pushes leave from. lc-serve installs a queue, so no answer waits
//! on the metrics sink; a one-shot process installs none and pushes before it exits.

use std::sync::OnceLock;
use std::time::Duration;

use spira_otel::metrics::{MetricsSink, Point, QueuedMetrics};

static QUEUE: OnceLock<QueuedMetrics> = OnceLock::new();

/// Whether this installed the queue: a second install leaves the first.
pub fn install(sink: MetricsSink) -> bool {
    QUEUE.set(sink.queued()).is_ok()
}

/// Queues onto the installed sink; with none installed, pushes to `sink` before returning.
pub fn push(sink: &MetricsSink, points: &[Point], labels: &[(&str, &str)]) {
    match QUEUE.get() {
        Some(queue) => queue.push(points, labels),
        None => sink.push(points, labels),
    }
}

pub fn flush(bound: Duration) {
    if let Some(queue) = QUEUE.get() {
        queue.flush(bound);
    }
}
