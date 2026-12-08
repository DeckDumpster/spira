//! What a pass pushes when it ends. One series per measure, labelled with the row or the trigger.

use spira_otel::metrics::{MetricsSink, Point};

use super::{Judgement, PassReport};

/// Every series a pass pushes; the Reconciler board row reads each.
pub const SERIES: &[&str] = &[
    "spira_reconciler_gap_open",
    "spira_reconciler_gap_size",
    "spira_reconciler_backed_off",
    "spira_reconciler_steps",
    "spira_reconciler_handoffs",
    "spira_reconciler_judgements",
    "spira_reconciler_passes",
    "spira_reconciler_pass_program_starts",
    "spira_reconciler_pass_store_calls",
    "spira_reconciler_pass_bytes_written",
    "spira_reconciler_found_by_timer",
];

pub(super) fn push(
    sink: &MetricsSink,
    report: &PassReport,
    backstop: bool,
    backed_off: impl Fn(&str) -> bool,
) {
    let count = |name, value: usize| Point::Count {
        name,
        value: value as u64,
    };
    let judged = |name: &str, outcome| {
        report
            .judged
            .iter()
            .filter(|(n, j)| n == name && *j == outcome)
            .count()
    };
    for name in &report.ran {
        let gap = report.gaps.iter().find(|(n, _)| n == name).map(|(_, g)| *g);
        sink.push(
            &[
                Point::Gauge {
                    name: "spira_reconciler_gap_open",
                    value: f64::from(gap.is_some() as u8),
                },
                Point::Gauge {
                    name: "spira_reconciler_gap_size",
                    value: gap.unwrap_or(0.0),
                },
                Point::Gauge {
                    name: "spira_reconciler_backed_off",
                    value: f64::from(backed_off(name) as u8),
                },
                count(
                    "spira_reconciler_steps",
                    report.stepped.contains(name) as usize,
                ),
                count(
                    "spira_reconciler_handoffs",
                    report.handed_off.contains(name) as usize,
                ),
            ],
            &[("row", name)],
        );
        for (outcome, j) in [
            ("effective", Judgement::Effective),
            ("ineffectual", Judgement::Ineffectual),
        ] {
            let n = judged(name, j);
            if n > 0 {
                sink.push(
                    &[count("spira_reconciler_judgements", n)],
                    &[("row", name), ("outcome", outcome)],
                );
            }
        }
    }
    sink.push(
        &[
            count("spira_reconciler_passes", 1),
            Point::Count {
                name: "spira_reconciler_pass_program_starts",
                value: report.program_starts,
            },
            Point::Count {
                name: "spira_reconciler_pass_store_calls",
                value: report.store_calls,
            },
            Point::Count {
                name: "spira_reconciler_pass_bytes_written",
                value: report.bytes_written,
            },
            count(
                "spira_reconciler_found_by_timer",
                report.found_by_timer.len(),
            ),
        ],
        &[("trigger", if backstop { "backstop" } else { "event" })],
    );
}
