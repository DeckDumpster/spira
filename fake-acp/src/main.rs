//! `fake-acp <fake>`: one of the simulation's fakes, speaking the Agent Client Protocol on its
//! standard input and output in place of a tool.

use spira_sim::acp::{self, Stop};
use spira_sim::fakes;
use std::process::Command;

fn main() {
    let name = std::env::args().nth(1);
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "fake-acp",
        name.as_deref().unwrap_or("usage"),
    );
    let code = match name {
        Some(name) => run(&name),
        None => {
            eprintln!("usage: fake-acp <fake>");
            2
        }
    };
    spira_otel::metrics::process::finish_and_exit(code);
}

fn run(name: &str) -> i32 {
    let mut fake = match fakes::named(name) {
        Ok(fake) => fake,
        Err(e) => {
            eprintln!("fake-acp: {e}");
            return 2;
        }
    };
    let shell = |command: &str| {
        let mut bash = Command::new("bash");
        bash.args(["-c", command])
            .envs(spira_config::release_env::child_path_env_for_process().unwrap_or_default());
        match bash.output() {
            Ok(done) => (
                done.status.success(),
                format!(
                    "{}{}",
                    String::from_utf8_lossy(&done.stdout),
                    String::from_utf8_lossy(&done.stderr)
                ),
            ),
            Err(e) => (false, e.to_string()),
        }
    };
    let stdin = std::io::stdin();
    let ended = acp::serve(
        fake.as_mut(),
        &mut stdin.lock(),
        &mut std::io::stdout().lock(),
        &shell,
        &std::thread::sleep,
    );
    match ended {
        Ok(()) | Err(Stop::Closed) => 0,
        Err(Stop::Vanished) => 3,
        Err(Stop::Wire(e)) => {
            eprintln!("fake-acp: {e}");
            1
        }
    }
}
