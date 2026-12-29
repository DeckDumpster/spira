//! A Mac's round executor. The verbs are the ones `round-vm/README.md` gives an adapter; `guest`
//! is this same program inside the VM.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;

mod args;
mod guest;
mod mac;
mod telemetry;

const USAGE: &str = "usage: round-lima setup --tree DIR [--rev REV]
       round-lima driver|image|prepare|clear|run|attr|fetch|fixtures|start|status|ack|stop|release --round NAME [flags]";

fn main() {
    let mut words = std::env::args().skip(1);
    let verb = words.next().unwrap_or_default();
    let rest: Vec<String> = words.collect();
    let done = match verb.as_str() {
        "guest" => guest::verb(&rest),
        "" => Err(USAGE.to_string()),
        _ => telemetry::run(&telemetry::sink(), &verb, || mac::verb(&verb, &rest)),
    };
    std::process::exit(done.unwrap_or_else(|e| {
        eprintln!("round-lima: {e}");
        2
    }));
}
