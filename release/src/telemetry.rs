use std::process::ExitCode;

pub const COMPONENT: &str = "release";
pub const OPERATIONS: &[&str] = &[
    "build",
    "verify",
    "activate",
    "rollback",
    "prune",
    "status",
    "import",
    "bind",
    "install-tarball",
    "stage",
    "smoke",
    "smoke-local",
    "session-hook",
    "intake",
    "config-stage",
];

pub fn endpoint() -> Option<String> {
    spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
}

pub fn operation(argv: &[String]) -> &'static str {
    match spira_otel::metrics::operation(spira_otel::metrics::verb(argv), OPERATIONS) {
        "other" => "unknown",
        known => known,
    }
}

pub fn metered(argv: &[String], f: impl FnOnce() -> ExitCode) -> ExitCode {
    let mut run = spira_otel::metrics::Run::begin(None, COMPONENT, operation(argv));
    let code = f();
    run.set_endpoint(endpoint().as_deref());
    run.finish_exit(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(td2okj1)]
    #[test]
    fn a_run_pushes_its_count_duration_and_outcome_for_its_operation() {
        let (addr, h) = spira_otel::metrics::fixture::fixture_sink();
        let argv = vec!["build".to_string()];
        spira_otel::metrics::Run::begin(Some(&addr), COMPONENT, operation(&argv)).end("error");
        let body = h.join().unwrap();
        for want in [
            "spira_component_invocations",
            "spira_component_duration_seconds",
            COMPONENT,
            "build",
            "error",
        ] {
            assert!(body.contains(want), "{want} missing from the push");
        }
    }

    #[test_id(tvnfl28)]
    #[test]
    fn an_unlisted_verb_is_labelled_unknown() {
        assert_eq!(operation(&["--x".into(), "nope".into()]), "unknown");
    }
}
