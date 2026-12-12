//! `duty <add|list|show|change|done|withdraw>`: see `duty -h`.

use spira_store::lc_call::LcClient;

fn main() {
    if spira_config::verbs::answered(duty::verbs()) {
        return;
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let client = LcClient::configured();
    let mut lc = |args: &[String]| -> Result<(i32, String), String> {
        let r = client
            .as_ref()
            .map_err(|e| e.clone())?
            .call(args)
            .map_err(|e| e.to_string())?;
        Ok((r.code, r.text()))
    };
    let code = duty::telemetry::run(
        &duty::telemetry::sink(),
        argv.first().map(String::as_str),
        || {
            let done = duty::run(&argv, &mut lc);
            if !done.out.is_empty() {
                println!("{}", done.out);
            }
            if !done.err.is_empty() {
                eprintln!("{}", done.err);
            }
            done.code
        },
    );
    std::process::exit(code);
}
