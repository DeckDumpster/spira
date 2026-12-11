use spira_submission::provision::{self, Plan, RealHost};
use spira_submission::{health, Config};

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    match cmd.as_str() {
        "check-config" => std::process::exit(spira_config::process::check_config_verb("spira-submission", &[])),
        "status" => {
            std::process::exit(spira_otel::metrics::Run::on(metrics(), "spira-submission", &cmd).finish(status()));
        }
        "health" => match Config::from_spira() {
            Ok(Some(cfg)) => match health(cfg.socket()) {
                Ok(b) => println!("ok: {b}"),
                Err(e) => {
                    eprintln!("spira-submission: {e}");
                    std::process::exit(1);
                }
            },
            Ok(None) => eprintln!("spira-submission: submission_addr or its certificate settings are empty — not configured"),
            Err(e) => {
                eprintln!("spira-submission: {e}");
                std::process::exit(2);
            }
        },
        other => {
            eprintln!("spira-submission: unknown subcommand {other:?} (health | status | check-config)");
            std::process::exit(2);
        }
    }
}

fn metrics() -> spira_otel::metrics::MetricsSink {
    spira_otel::metrics::MetricsSink::for_component(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "spira-submission",
    )
}

fn status() -> i32 {
    match Plan::from_spira(format!("{}/ufw.conf", system_paths::guest::ETC_UFW).into()) {
        Ok(plan) => match spira_config::process::cfg("SPIRA_TAILSCALE")
            .and_then(|v| spira_config::funnel::tailscale_on(&v))
        {
            Ok(tailscale) => {
                print!("{}", provision::status(&RealHost, &plan, tailscale));
                0
            }
            Err(e) => {
                eprintln!("spira-submission: {e}");
                2
            }
        },
        Err(e) => {
            eprintln!("spira-submission: {e}");
            2
        }
    }
}
