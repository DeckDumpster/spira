use spira_sim::rundir;
use std::path::PathBuf;

const USAGE: &str = "usage: sim run <scenario|name> [--seed N] [--keep]";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let op = args
        .first()
        .map(String::as_str)
        .unwrap_or("usage")
        .to_string();
    spira_otel::metrics::process::begin(
        spira_config::process::metrics_endpoint().as_deref(),
        "spira-sim",
        &op,
    );
    let code = match run(&args) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("sim: {e}");
            if e.starts_with("usage") {
                2
            } else {
                1
            }
        }
    };
    spira_otel::metrics::process::finish_and_exit(code);
}

fn run(args: &[String]) -> Result<(), String> {
    match args.split_first() {
        Some((op, rest)) if op == "run" => run_main(rest, &|k| std::env::var(k).ok()),
        _ => Err(USAGE.to_string()),
    }
}

fn run_main(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> Result<(), String> {
    let (pos, set) = flags(args, &["--seed"], &["--keep"])?;
    let [scenario] = pos.as_slice() else {
        return Err(USAGE.to_string());
    };
    let path = if rundir::is_bare_name(scenario) {
        rundir::scenario_path(&spira_config::resolve::locate_home_for_process()?, scenario)
    } else {
        PathBuf::from(scenario)
    };
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if spira_sim::callworld::is_calls(&text) {
        return calls_main(&text);
    }
    if spira_sim::loopworld::is_loop(&text) {
        return loop_main(&text, &set, env);
    }
    Err(format!(
        "usage: {}: a scenario names its driver, driver = \"{}\" or driver = \"{}\"\n{USAGE}",
        path.display(),
        spira_sim::loopworld::DRIVER,
        spira_sim::callworld::DRIVER
    ))
}

fn flags(
    args: &[String],
    known: &[&str],
    bare: &[&str],
) -> Result<(Vec<String>, std::collections::BTreeMap<String, String>), String> {
    let (mut pos, mut set) = (Vec::new(), std::collections::BTreeMap::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if bare.contains(&a.as_str()) {
            set.insert(a.clone(), String::new());
        } else if known.contains(&a.as_str()) {
            set.insert(
                a.clone(),
                it.next()
                    .ok_or(format!("usage: {a} needs a value"))?
                    .clone(),
            );
        } else if a.starts_with("--") {
            return Err(format!("usage: unknown flag {a}"));
        } else {
            pos.push(a.clone());
        }
    }
    Ok((pos, set))
}

fn seed_of(set: &std::collections::BTreeMap<String, String>) -> Result<Option<u64>, String> {
    set.get("--seed")
        .map(|s| {
            s.parse()
                .map_err(|_| format!("usage: --seed {s:?} is not a number"))
        })
        .transpose()
}

/// `sim run` of a call world (`driver = "calls"`): the call pass played over the home's own runes,
/// in-process, printing each pass's calls and the `SP_BOUND` the cockpit snapshot then carries.
fn calls_main(text: &str) -> Result<(), String> {
    use spira_sim::callworld;
    let script = callworld::parse(text)?;
    let home = spira_config::resolve::locate_home_for_process()?;
    let out = callworld::run(&home, &script)?;
    for o in &out {
        println!("{}: calls {:?} SP_BOUND='{}'", o.name, o.calls, o.sp_bound);
    }
    match callworld::missed(&script, &out) {
        None => {
            println!("sim: ok");
            Ok(())
        }
        Some(why) => Err(why),
    }
}

/// `sim run` of a loop world (`driver = "loop"`): the service's registrations in-process on
/// doubles (ruling D6). Its run directory, `$TMPDIR/sim-run-<pid>-<seed>`, holds the scenario
/// and the `exec.log` of its effects; `--keep` keeps it.
fn loop_main(
    text: &str,
    set: &std::collections::BTreeMap<String, String>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<(), String> {
    use spira_sim::loopworld;
    let script = loopworld::parse(text)?;
    let seed = match seed_of(set)? {
        Some(s) => s,
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos() as u64,
    };
    rundir::refuse_production(env)?;
    println!("sim seed: {seed}");
    let dir = std::env::temp_dir().join(format!("sim-run-{}-{seed}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::write(dir.join(rundir::MARKER), "").map_err(|e| e.to_string())?;
    std::fs::write(dir.join("scenario.toml"), text).map_err(|e| e.to_string())?;
    let run = loopworld::run(seed, script.clone())?;
    let mut log = run.exec_log.join("\n");
    log.push('\n');
    std::fs::write(dir.join(rundir::EXEC_LOG), log).map_err(|e| e.to_string())?;
    for topic in &run.unpublished {
        eprintln!("sim: not published by the world: {topic}");
    }
    let missed = run.missed(&script);
    if missed.is_none() && !set.contains_key("--keep") {
        rundir::down(&dir)?;
    } else {
        eprintln!("sim: run directory kept at {}", dir.display());
    }
    eprintln!(
        "sim: profile loop wall={}ms effects={}",
        run.wall.as_millis(),
        run.exec_log.len()
    );
    match missed {
        None => {
            println!("sim: ok seed {seed}");
            Ok(())
        }
        Some(why) => Err(format!("seed {seed}: {why}")),
    }
}
