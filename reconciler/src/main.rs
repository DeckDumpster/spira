// reconciler --pass: one structural pass, run from a shell. The pass itself is `reconciler::run_pass`;
// spira-runtime hosts the same pass as a handler, and this binary stays as its parity oracle.
// reconciler goodput-pass: one pass of the goodput loop (see goodput_pass.rs).
// reconciler arm-check <kind> [--disarm]: the shadow list that arms one kind (see arm_check.rs).

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
mod arm_check;
mod goodput_pass;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let sink = spira_otel::metrics::MetricsSink::for_component(spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok().as_deref(), "spira-reconciler");
    let verb = match args.get(1).map(String::as_str) {
        Some("--pass") => "pass",
        Some(v @ (arm_check::VERB | goodput_pass::VERB)) => v,
        _ => {
            eprintln!("usage: reconciler --pass | reconciler {} | reconciler {} <kind> [--disarm]", goodput_pass::VERB, arm_check::VERB);
            return ExitCode::from(2);
        }
    };
    let metered = spira_otel::metrics::Run::on(sink.clone(), "reconciler", verb);
    let result = match verb {
        arm_check::VERB => arm_check::main(&args[2..]),
        goodput_pass::VERB => goodput_pass::main(&sink),
        _ => reconciler::run_pass(),
    };
    metered.finish(i32::from(result.is_err()));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("reconciler: {}", e);
            ExitCode::FAILURE
        }
    }
}
