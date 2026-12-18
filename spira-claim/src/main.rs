//! spira-claim — bead attempt accounting, the CHECK 4 poison decision, and claim
//! selection. The verbs live in the library ([`spira_claim::cli`]); this is the process.

fn main() {
    spira_otel::metrics::process::begin_with("spira-claim", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let _run = spira_store::askers::under_handed();
    spira_otel::metrics::process::operation(args.first().map_or("none", String::as_str));
    let o = spira_claim::cli::dispatch(&args, &mut std::io::stdin());
    print!("{}", o.out);
    if !o.err.is_empty() {
        eprintln!("{}", o.err.trim_end());
    }
    let code = o.code;
    if spira_claim::cli::discards_run_metric(&args, code) {
        spira_otel::metrics::process::discard();
    }
    spira_otel::metrics::process::finish(code);
    std::process::exit(code)
}
