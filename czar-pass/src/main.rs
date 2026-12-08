// `czar-pass --lint-default <text>`: the czar persona runs it on a proposed default before sending it.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
use std::env;
use std::process::ExitCode;

fn main() -> ExitCode {
    spira_otel::metrics::process::begin_with("czar-pass", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let code = run(&env::args().skip(1).collect::<Vec<_>>());
    spira_otel::metrics::process::finish(code);
    ExitCode::from(code as u8)
}

fn run(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("--lint-default") {
        if let Some(unknown) = args.first() {
            eprintln!("czar-pass: unknown argument {unknown:?}");
        }
        eprintln!("usage: czar-pass --lint-default <default>");
        return 2;
    }
    spira_otel::metrics::process::operation("lint-default");
    let text = args.get(1).map(String::as_str).unwrap_or("");
    if default_relaxes_a_check(text) {
        eprintln!("czar-pass: refused — a default may not disable or relax a check; restore the component, or escalate the restoration as the operator's order");
        return 1;
    }
    0
}

const RELAXING_VERBS: [&str; 17] = [
    "disable",
    "disarm",
    "silence",
    "mute",
    "suppress",
    "relax",
    "loosen",
    "lower",
    "raise",
    "bypass",
    "skip",
    "turn off",
    "switch off",
    "stop running",
    "remove",
    "delete",
    "drop",
];
const CHECK_NOUNS: [&str; 9] = [
    "check",
    "detector",
    "alarm",
    "alert",
    "watcher",
    "gate",
    "threshold",
    "grace",
    "guard",
];

/// A czar default that disarms or relaxes a check (law-never-disarm-a-check-to-proceed).
fn default_relaxes_a_check(text: &str) -> bool {
    let t = text.to_lowercase();
    RELAXING_VERBS.iter().any(|v| {
        t.match_indices(v).any(|(i, _)| {
            let rest: String = t[i + v.len()..]
                .chars()
                .take_while(|c| !".;".contains(*c))
                .take(40)
                .collect();
            CHECK_NOUNS.iter().any(|n| rest.contains(n))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t3g2e0d)]
    #[test]
    fn a_default_that_disables_or_relaxes_a_check_is_refused_and_a_restoring_one_is_not() {
        for bad in [
            "disable the queue-reconciler-stale check until spira-reconciler.timer is installed",
            "relax the grace threshold to 900s",
            "Silence the alarm",
        ] {
            assert!(default_relaxes_a_check(bad), "{bad}");
        }
        assert!(!default_relaxes_a_check(
            "enable spira-reconciler-prod.timer"
        ));
    }
}
