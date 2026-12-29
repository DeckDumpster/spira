use std::process::ExitCode;

pub const COMPONENT: &str = "install";
pub const OPERATIONS: &[&str] = &["install", "units-install", "unit-ensure"];

pub fn endpoint() -> Option<String> {
    spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
}

/// Where one run's metrics go.
pub enum Endpoint {
    Process,
    /// The endpoint of a config the run derived itself; never falls back to the process config.
    Derived(Option<String>),
}

impl Endpoint {
    fn resolve(self, process: impl FnOnce() -> Option<String>) -> Option<String> {
        match self {
            Endpoint::Process => process(),
            Endpoint::Derived(e) => e,
        }
    }
}

/// [`metered`] for a run that names its endpoint when it ends.
pub fn meter_to(operation: &str, f: impl FnOnce() -> (ExitCode, Endpoint)) -> ExitCode {
    meter_with(endpoint, operation, f)
}

fn meter_with(
    process: impl FnOnce() -> Option<String>,
    operation: &str,
    f: impl FnOnce() -> (ExitCode, Endpoint),
) -> ExitCode {
    let operation = known(operation);
    let mut run = spira_otel::metrics::Run::begin(None, COMPONENT, operation);
    let (code, to) = f();
    run.set_endpoint(to.resolve(process).as_deref());
    run.finish_exit(code)
}

/// `operation` is one of [`OPERATIONS`]: the binary that ran.
pub fn metered(operation: &str, f: impl FnOnce() -> ExitCode) -> ExitCode {
    meter_with(endpoint, operation, || (f(), Endpoint::Process))
}

fn known(operation: &str) -> &'static str {
    match spira_otel::metrics::operation(Some(operation), OPERATIONS) {
        "other" => "unknown",
        known => known,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tuljuny)]
    #[test]
    fn a_failed_install_pushes_its_count_duration_and_error_outcome() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        spira_otel::metrics::Run::begin(Some(&addr), COMPONENT, "units-install").end("error");
        let body = h.join().unwrap();
        for want in [
            "spira_component_invocations",
            "spira_component_duration_seconds",
            "install",
            "units-install",
            "error",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(tden4h2)]
    #[test]
    fn a_derived_endpoint_is_the_only_one_a_run_pushes_to() {
        use std::time::Duration;
        let sink =
            |ms| spira_otel::metrics::fixture::fixture_sink_within(Duration::from_millis(ms));
        let ran = |to| move || (ExitCode::SUCCESS, to);

        let (addr, derived) = sink(2000);
        let _ = meter_with(|| None, "install", ran(Endpoint::Derived(Some(addr))));
        assert!(derived
            .join()
            .unwrap()
            .is_some_and(|b| b.contains("spira_component_invocations")));

        let (addr, process) = sink(50);
        let _ = meter_with(|| Some(addr), "install", ran(Endpoint::Derived(None)));
        assert_eq!(
            process.join().unwrap(),
            None,
            "a derived run fell back to the process config"
        );
    }

    #[test_id(tqktz6p)]
    #[test]
    fn a_process_run_pushes_to_the_process_endpoint() {
        let (addr, sink) =
            spira_otel::metrics::fixture::fixture_sink_within(std::time::Duration::from_secs(2));
        let _ = meter_with(
            || Some(addr),
            "install",
            || (ExitCode::SUCCESS, Endpoint::Process),
        );
        assert!(sink
            .join()
            .unwrap()
            .is_some_and(|b| b.contains("spira_component_invocations")));
    }

    #[test_id(t8ajy35)]
    #[test]
    fn a_run_through_the_wrapper_keeps_its_exit_code() {
        assert!(
            format!("{:?}", metered("nope", || ExitCode::from(2)))
                == format!("{:?}", ExitCode::from(2))
        );
    }
}
