//! bias — set, show and clear the operator's order of groups, over the lifecycle store's `bias`
//! verb. The setter is the session's own identity; there is no flag that names one.

use spira_store::lc_call::LcClient;
use spira_world::bias::{self, Cmd};

fn run(args: &[String]) -> Result<Vec<String>, (i32, String)> {
    let cmd = bias::parse(args).map_err(|e| (64, e))?;
    let client = LcClient::configured().map_err(|e| (1, e))?;
    let actor = bias::actor(|k| std::env::var(k).ok());
    match cmd {
        Cmd::Show => bias::show(&client),
        Cmd::Set(rules) => bias::set(&client, &rules, &actor).and_then(|()| bias::show(&client)),
        Cmd::Clear => bias::clear(&client, &actor).map(|()| vec!["no bias".into()]),
    }
    .map_err(|e| (1, e))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "spira-world",
        "bias",
    );
    let code = match run(&args) {
        Ok(lines) => {
            lines.iter().for_each(|l| println!("{l}"));
            0
        }
        Err((code, e)) => {
            eprintln!("bias: {e}");
            code
        }
    };
    spira_otel::metrics::process::finish_and_exit(code)
}
