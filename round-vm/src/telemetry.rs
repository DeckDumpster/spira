use crate::provider::CloneFailure;

pub const COMPONENT: &str = "round-vm";
pub const OPERATIONS: &[&str] = &[
    "release",
    "run",
    "status",
    "template",
    "refresh",
    "recipe-sha",
    "worker",
];

pub fn endpoint() -> Option<String> {
    spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
}

pub fn operation(args: &[String]) -> &'static str {
    match spira_otel::metrics::operation(args.first().map(String::as_str), OPERATIONS) {
        "other" => "unknown",
        known => known,
    }
}

pub fn metered(args: &[String], f: impl FnOnce() -> i32) -> i32 {
    let mut run = spira_otel::metrics::Run::begin(None, COMPONENT, operation(args));
    let code = f();
    run.set_endpoint(endpoint().as_deref());
    run.finish(code)
}

/// One placed pass: where it ran, on what instance type, how long it waited for capacity and booted.
pub fn push_placement(place: &str, instance_type: &str, wait_s: u64, boot_s: u64) {
    push_placement_to(endpoint().as_deref(), place, instance_type, wait_s, boot_s);
}

/// Clones provisioned, labelled by `outcome`.
pub const CLONES: &str = "spira_round_vm_clones";

/// When the holder of the host round slot was first seen by the pass waiting at the head of the
/// line (0 once that pass has it), and how long it may keep the slot before it pages.
pub fn push_slot_held(since: u64, bound: std::time::Duration) {
    use spira_otel::metrics::Point;
    spira_otel::metrics::MetricsSink::for_component(endpoint().as_deref(), "spira-round-vm").push(
        &[
            Point::Gauge {
                name: "spira_round_slot_held_since",
                value: since as f64,
            },
            Point::Gauge {
                name: "spira_round_slot_held_bound_seconds",
                value: bound.as_secs() as f64,
            },
        ],
        &[],
    );
}

/// One clone's outcome: up, or how it failed to come up.
pub fn push_clone(endpoint: Option<&str>, failure: Option<CloneFailure>) {
    let outcome = match failure {
        None => "up",
        Some(CloneFailure::NoNetwork) => "no-network",
        Some(CloneFailure::Other) => "failed",
    };
    spira_otel::metrics::MetricsSink::for_component(endpoint, "spira-round-vm").push(
        &[spira_otel::metrics::Point::Count {
            name: CLONES,
            value: 1,
        }],
        &[("outcome", outcome)],
    );
}

/// The pass's verdict, cause and phase durations: the series the rounds dashboard reads.
pub fn push_pass(rec: &tsd::pass::PassRecord) {
    push_pass_to(endpoint().as_deref(), rec);
}

fn push_pass_to(endpoint: Option<&str>, rec: &tsd::pass::PassRecord) {
    rec.push_metrics(&spira_otel::metrics::MetricsSink::for_component(
        endpoint,
        "spira-round-vm",
    ));
}

fn push_placement_to(
    endpoint: Option<&str>,
    place: &str,
    instance_type: &str,
    wait_s: u64,
    boot_s: u64,
) {
    use spira_otel::metrics::Point;
    spira_otel::metrics::MetricsSink::for_component(endpoint, "spira-round-vm").push(
        &[
            Point::Count {
                name: "spira_round_vm_placements",
                value: 1,
            },
            Point::Seconds {
                name: "spira_round_vm_capacity_wait_seconds",
                value: wait_s as f64,
            },
            Point::Seconds {
                name: "spira_round_vm_boot_seconds",
                value: boot_s as f64,
            },
        ],
        &[("place", place), ("instance_type", instance_type)],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tsdrcr5)]
    #[test]
    fn a_failed_verb_pushes_its_count_duration_and_error_outcome() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        let args = vec!["run".to_string()];
        let code =
            spira_otel::metrics::Run::begin(Some(&addr), COMPONENT, operation(&args)).finish(1);
        assert_eq!(code, 1);
        let body = h.join().unwrap();
        for want in [
            "spira_component_invocations",
            "spira_component_duration_seconds",
            "round-vm",
            "run",
            "error",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(to8r0kz)]
    #[test]
    fn a_placed_pass_pushes_its_place_instance_type_wait_and_boot() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        push_placement_to(Some(&addr), "host", "16vcpu", 30, 90);
        let body = h.join().unwrap();
        for want in [
            "spira_round_vm_placements",
            "spira_round_vm_capacity_wait_seconds",
            "spira_round_vm_boot_seconds",
            "16vcpu",
            "host",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(tnip7if)]
    #[test]
    fn a_judged_pass_pushes_its_verdict_cause_place_and_phases() {
        use tsd::pass::{Cause, PassRecord, Place};
        for (cause, verdict) in [(Cause::Green, "green"), (Cause::RedAttributed, "red")] {
            let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
            let rec = PassRecord {
                repo: "r".into(),
                batch: "b".into(),
                pass: "1".into(),
                members: vec![],
                instance_type: "16vcpu".into(),
                vcpus: Some(16),
                place: Place::Proxmox,
                capacity_wait_s: 1,
                boot_s: 2,
                build_s: 3,
                suites_s: 4,
                attribution_s: 5,
                cause,
                detail: String::new(),
                fences: Vec::new(),
                disk_peak_b: None,
                unit_build_secs: 0,
                unit_run_secs: 0,
                unit_tests: 0,
                unit_slowest: String::new(),
            };
            push_pass_to(Some(&addr), &rec);
            let body = h.join().unwrap();
            for want in [
                "spira_cert_pass_verdicts",
                "spira_cert_pass_causes",
                "spira_cert_pass_total_seconds",
                "spira_cert_pass_boot_seconds",
                "spira_cert_pass_attribution_seconds",
                "place",
                "proxmox",
                "16vcpu",
                verdict,
            ] {
                assert!(body.contains(want), "{want} missing from the push");
            }
        }
    }

    #[test_id(tvebkid)]
    #[test]
    fn an_unlisted_verb_is_labelled_unknown() {
        assert_eq!(operation(&["bogus".into()]), "unknown");
    }
}
