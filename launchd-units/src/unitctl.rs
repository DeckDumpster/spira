//! `systemctl --user` for a Mac: the verbs and the wording the harness's programs use, over the
//! units launchd runs. What it is not taught it refuses.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    std::process::ExitCode::from(mac::main(std::env::args().skip(1).collect()))
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("unitctl: this host's units are systemd's");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
mod mac {
    use launchd_units::{Cmd, End, Fault, How, Installed, Kind, Phase, Record, Restart, State};

    /// `is-active` and `status` of what is not running.
    const NOT_ACTIVE: u8 = 3;
    const NO_SUCH_UNIT: u8 = 4;

    #[derive(Default)]
    struct Asked {
        words: Vec<String>,
        properties: Vec<String>,
        states: Vec<String>,
        types: Vec<String>,
        signal: Option<String>,
        value: bool,
        all: bool,
        now: bool,
        quiet: bool,
        no_block: bool,
        no_legend: bool,
        unix_time: bool,
    }

    fn parse(args: Vec<String>) -> Result<Asked, String> {
        let mut a = Asked::default();
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            if !arg.starts_with('-') {
                a.words.push(arg);
                continue;
            }
            let (flag, given) = match arg.split_once('=') {
                Some((f, v)) => (f.to_string(), Some(v.to_string())),
                None => (arg, None),
            };
            let mut value = || {
                let v = given.clone().or_else(|| args.next());
                v.ok_or_else(|| format!("{flag} needs a value"))
            };
            let many = |v: String| v.split(',').map(String::from).collect::<Vec<_>>();
            match flag.as_str() {
                "-p" | "--property" => a.properties.extend(many(value()?)),
                "--state" => a.states.extend(many(value()?)),
                "-t" | "--type" => a.types.extend(many(value()?)),
                "-s" | "--signal" => a.signal = Some(value()?),
                "--timestamp" => a.unix_time = value()? == "unix",
                "--value" => a.value = true,
                "-a" | "--all" => a.all = true,
                "--now" => a.now = true,
                "-q" | "--quiet" => a.quiet = true,
                "--no-block" => a.no_block = true,
                "--no-legend" => a.no_legend = true,
                "--failed" => a.states.push("failed".into()),
                "--user" | "--no-pager" | "--plain" | "--full" | "-l" => {}
                _ => return Err(format!("unrecognized option '{flag}'")),
            }
        }
        Ok(a)
    }

    pub fn main(args: Vec<String>) -> u8 {
        let done = parse(args).and_then(|mut a| {
            if a.words.is_empty() {
                a.words.push("list-units".into());
            }
            let verb = a.words.remove(0);
            let units = Installed::shared().map_err(|e| e.to_string())?;
            run(&units, &verb, &a)
        });
        done.unwrap_or_else(|e| {
            eprintln!("{e}");
            1
        })
    }

    fn said(e: Fault) -> String {
        e.to_string()
    }

    /// Runs `each` on every unit named; one that fails does not spare the rest.
    fn every(names: &[String], each: impl Fn(&str) -> Result<(), Fault>) -> Result<u8, String> {
        if names.is_empty() {
            return Err("Too few arguments.".into());
        }
        let mut code = 0;
        for n in names {
            if let Err(e) = each(n) {
                eprintln!("{e}");
                code = 1;
            }
        }
        Ok(code)
    }

    fn run(units: &Installed, verb: &str, a: &Asked) -> Result<u8, String> {
        let names = named(units, &a.words)?;
        match verb {
            // A unit's file is read at each start, so there is nothing to read again.
            "daemon-reload" => Ok(0),
            "start-enabled" => units.start_enabled().map(|()| 0).map_err(said),
            "start" if a.no_block => every(&names, |n| match units.store.live(n)? {
                Some(_) => Ok(()),
                None => units.begin(n),
            }),
            "start" => every(&names, |n| units.start(n)),
            // Nothing by that pattern is nothing to stop.
            "stop" if names.is_empty() && !a.words.is_empty() => Ok(0),
            "stop" => every(&names, |n| {
                if units.read(n)?.is_none() && units.store.live(n)?.is_none() {
                    return Err(Fault::Refused(format!("Unit {n} not loaded.")));
                }
                units.stop(n)
            }),
            "restart" => every(&names, |n| units.restart(n)),
            "try-restart" => every(&names, |n| match units.store.live(n)? {
                Some(_) => units.restart(n),
                None => Ok(()),
            }),
            "enable" => every(&names, |n| {
                units.enable(n)?;
                if a.now {
                    units.start(n)?;
                }
                Ok(())
            }),
            "disable" => every(&names, |n| {
                units.disable(n)?;
                if a.now {
                    units.stop(n)?;
                }
                Ok(())
            }),
            "kill" => {
                let sig = a.signal.as_deref().unwrap_or("SIGTERM");
                let sig = number(sig).ok_or_else(|| format!("no signal {sig}"))?;
                every(&names, |n| units.kill(n, sig))
            }
            "reset-failed" => {
                let all = units.names().map_err(said)?;
                for n in if a.words.is_empty() { all } else { names } {
                    if units.store.live(&n).map_err(said)?.is_none() {
                        units.store.forget_last(&n);
                    }
                }
                Ok(0)
            }
            "is-active" => {
                let mut code = NOT_ACTIVE;
                for n in &names {
                    let state = units.state(n).map_err(said)?;
                    if state == State::Active {
                        code = 0;
                    }
                    say(a, word(state));
                }
                Ok(code)
            }
            "is-failed" => {
                let mut code = 1;
                for n in &names {
                    let state = units.state(n).map_err(said)?;
                    if state == State::Failed {
                        code = 0;
                    }
                    say(a, word(state));
                }
                Ok(code)
            }
            "is-enabled" => {
                let mut code = 0;
                for n in &names {
                    match units.file_state(n).map_err(said)? {
                        Some(s) => {
                            say(a, s);
                            if matches!(s, "disabled" | "masked") {
                                code = 1;
                            }
                        }
                        None => {
                            eprintln!("Failed to get unit file state for {n}: No such file");
                            code = NO_SUCH_UNIT;
                        }
                    }
                }
                Ok(code)
            }
            "show" => {
                for (i, n) in names.iter().enumerate() {
                    if i > 0 {
                        println!();
                    }
                    show(units, n, a)?;
                }
                Ok(0)
            }
            "cat" => {
                for n in &names {
                    let Some(u) = units.read(n).map_err(said)? else {
                        return Err(format!("No files found for {n}."));
                    };
                    for f in &u.files {
                        println!("# {}", f.display());
                        let text = std::fs::read_to_string(f);
                        print!("{}", text.map_err(|e| format!("{}: {e}", f.display()))?);
                    }
                }
                Ok(0)
            }
            "status" => status(units, &names, a),
            "list-units" => list_units(units, a),
            "list-timers" => list_timers(units, a),
            "list-unit-files" => list_files(units, a),
            other => Err(format!("Unknown command verb '{other}'.")),
        }
    }

    fn say(a: &Asked, s: &str) {
        if !a.quiet {
            println!("{s}");
        }
    }

    fn number(name: &str) -> Option<i32> {
        if let Ok(n) = name.parse() {
            return Some(n);
        }
        Some(match name.trim_start_matches("SIG") {
            "HUP" => libc::SIGHUP,
            "INT" => libc::SIGINT,
            "QUIT" => libc::SIGQUIT,
            "ABRT" => libc::SIGABRT,
            "KILL" => libc::SIGKILL,
            "TERM" => libc::SIGTERM,
            "USR1" => libc::SIGUSR1,
            "USR2" => libc::SIGUSR2,
            "CONT" => libc::SIGCONT,
            "STOP" => libc::SIGSTOP,
            _ => return None,
        })
    }

    /// `x` is `x.service`; a pattern is every unit there is that it matches.
    fn named(units: &Installed, words: &[String]) -> Result<Vec<String>, String> {
        let mut out = Vec::new();
        for w in words {
            if w.contains(['*', '?', '[']) {
                let all = units.names().map_err(said)?;
                out.extend(all.into_iter().filter(|n| matches(w, n)));
            } else {
                out.push(whole(w));
            }
        }
        Ok(out)
    }

    fn whole(w: &str) -> String {
        const KINDS: [&str; 5] = [".service", ".timer", ".target", ".scope", ".socket"];
        match KINDS.iter().any(|k| w.ends_with(k)) {
            true => w.into(),
            false => format!("{w}.service"),
        }
    }

    fn matches(pattern: &str, name: &str) -> bool {
        let c = |s: &str| std::ffi::CString::new(s).unwrap_or_default();
        let (pattern, name) = (c(pattern), c(name));
        // SAFETY: two NUL-ended strings that outlive the call.
        unsafe { libc::fnmatch(pattern.as_ptr(), name.as_ptr(), 0) == 0 }
    }

    fn word(s: State) -> &'static str {
        match s {
            State::Activating => "activating",
            State::Active => "active",
            State::Deactivating => "deactivating",
            State::Inactive => "inactive",
            State::Failed => "failed",
        }
    }

    fn sub(units: &Installed, name: &str, live: Option<&Record>) -> Result<&'static str, String> {
        let timer = name.ends_with(".timer");
        Ok(match live.map(|r| r.phase) {
            Some(Phase::Up) if timer => "waiting",
            Some(Phase::Up) => "running",
            Some(Phase::Starting) => "start",
            Some(Phase::Stopping) => "stop-sigterm",
            Some(Phase::Waiting) => "auto-restart",
            None => match units.state(name).map_err(said)? {
                State::Failed => "failed",
                _ => "dead",
            },
        })
    }

    fn result(last: Option<&End>) -> &'static str {
        match last {
            None => "success",
            Some(e) if e.given_up => "start-limit-hit",
            Some(e) => match e.how {
                How::Code(0) => "success",
                How::Signal(libc::SIGTERM | libc::SIGINT | libc::SIGHUP | libc::SIGPIPE) => {
                    "success"
                }
                How::Code(_) => "exit-code",
                How::Signal(_) => "signal",
                How::TimedOut(_) => "timeout",
                How::Unknown => "resources",
            },
        }
    }

    /// A moment as systemd words it, or `@seconds`; empty for never.
    fn moment(ms: Option<u64>, a: &Asked) -> String {
        let Some(ms) = ms else {
            return String::new();
        };
        let at = (ms / 1000) as libc::time_t;
        if a.unix_time {
            return format!("@{at}");
        }
        let mut buf = [0u8; 64];
        // SAFETY: plain data, valid zeroed; each pointer is to this frame's own, with its size.
        let n = unsafe {
            let mut t: libc::tm = std::mem::zeroed();
            if libc::localtime_r(&at, &mut t).is_null() {
                return String::new();
            }
            let how = c"%a %Y-%m-%d %H:%M:%S %Z".as_ptr();
            libc::strftime(buf.as_mut_ptr().cast(), buf.len(), how, &t)
        };
        String::from_utf8_lossy(&buf[..n]).into_owned()
    }

    fn span(ms: Option<u64>) -> String {
        let Some(mut left) = ms else {
            return "infinity".into();
        };
        let mut out = Vec::new();
        for (each, unit) in [
            (604_800_000, "w"),
            (86_400_000, "d"),
            (3_600_000, "h"),
            (60_000, "min"),
            (1_000, "s"),
            (1, "ms"),
        ] {
            if left >= each {
                out.push(format!("{}{unit}", left / each));
                left %= each;
            }
        }
        match out.is_empty() {
            true => "0".into(),
            false => out.join(" "),
        }
    }

    fn command(c: &Cmd) -> String {
        format!(
            "{{ path={} ; argv[]={} ; ignore_errors={} }}",
            c.argv.first().map_or("", String::as_str),
            c.argv.join(" "),
            yes(c.may_fail),
        )
    }

    fn yes(b: bool) -> &'static str {
        if b {
            "yes"
        } else {
            "no"
        }
    }

    fn properties(
        units: &Installed,
        name: &str,
        a: &Asked,
    ) -> Result<Vec<(&'static str, String)>, String> {
        let live = units.store.live(name).map_err(said)?;
        let last = units.store.last(name).map_err(said)?;
        let file = units.read(name).map_err(said)?;
        let state = units.state(name).map_err(said)?;
        let loaded = match &file {
            Some(f) if f.masked() => "masked",
            None if live.is_none() => "not-found",
            _ => "loaded",
        };
        let up = live.as_ref().filter(|r| r.phase == Phase::Up);
        let main = live.as_ref().and_then(|r| r.main).map_or(0, |m| m.pid);
        let invocation = live.as_ref().map(|r| r.invocation.clone());
        let invocation = invocation.or(last.as_ref().map(|e| e.invocation.clone()));
        let (code, status) = match last.as_ref().map(|e| e.how) {
            Some(How::Code(c)) => (1, c),
            Some(How::Signal(s) | How::TimedOut(s)) => (2, s),
            _ => (0, 0),
        };
        let started = live.as_ref().map(|r| r.started_ms);
        let started = started.or(last.as_ref().map(|e| e.started_ms));
        let mut out = vec![
            ("Id", name.to_string()),
            ("Names", name.to_string()),
            ("LoadState", loaded.into()),
            ("ActiveState", word(state).into()),
            ("SubState", sub(units, name, live.as_ref())?.into()),
            ("Result", result(last.as_ref()).into()),
            ("MainPID", main.to_string()),
            ("InvocationID", invocation.unwrap_or_default()),
            (
                "NRestarts",
                live.as_ref().map_or(0, |r| r.restarts).to_string(),
            ),
            ("ExecMainCode", code.to_string()),
            ("ExecMainStatus", status.to_string()),
            ("ExecMainStartTimestamp", moment(started, a)),
            ("ActiveEnterTimestamp", moment(up.map(|r| r.since_ms), a)),
            (
                "InactiveEnterTimestamp",
                moment(last.as_ref().map(|e| e.at_ms), a),
            ),
            ("NeedDaemonReload", "no".into()),
            ("ControlGroup", String::new()),
        ];
        let Some(f) = file else {
            out.push(("Description", name.into()));
            return Ok(out);
        };
        let enabled = units.file_state(name).map_err(said)?.unwrap_or_default();
        out.push(("Description", f.description()));
        out.push(("FragmentPath", f.files[0].display().to_string()));
        let drops: Vec<String> = f.files[1..]
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        out.push(("DropInPaths", drops.join(" ")));
        out.push(("UnitFileState", enabled.into()));
        out.push(("RefuseManualStop", yes(f.refuses_stop()).into()));
        if f.masked() {
            return Ok(out);
        }
        let spec = f.spec().map_err(said)?;
        if let Some(t) = &spec.timer {
            let next = live.as_ref().and_then(|r| r.next_ms);
            out.push(("Unit", t.unit.clone()));
            out.push(("LastTriggerUSec", moment(units.last_elapse(name), a)));
            out.push(("NextElapseUSecRealtime", moment(next, a)));
            return Ok(out);
        }
        let main = Cmd {
            argv: spec.argv.clone(),
            may_fail: false,
        };
        let env: Vec<String> = spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let kind = match spec.kind {
            Kind::Simple => "simple",
            Kind::Notify => "notify",
            Kind::Oneshot => "oneshot",
        };
        let restart = match spec.restart {
            Restart::No => "no",
            Restart::OnFailure => "on-failure",
            Restart::Always => "always",
        };
        out.push(("Type", kind.into()));
        out.push(("Restart", restart.into()));
        out.push(("RestartUSec", span(Some(spec.restart_ms))));
        out.push(("TimeoutStartUSec", span(spec.start_ms)));
        out.push(("TimeoutStopUSec", span(Some(spec.stop_ms))));
        out.push(("WatchdogUSec", span(Some(spec.watchdog_ms.unwrap_or(0)))));
        out.push(("Environment", env.join(" ")));
        out.push(("ExecStart", command(&main)));
        Ok(out)
    }

    fn show(units: &Installed, name: &str, a: &Asked) -> Result<(), String> {
        let have = properties(units, name, a)?;
        let print = |k: &str, v: &str| match a.value {
            true => println!("{v}"),
            false => println!("{k}={v}"),
        };
        if a.properties.is_empty() {
            for (k, v) in &have {
                print(k, v);
            }
        }
        for p in &a.properties {
            if let Some((k, v)) = have.iter().find(|(k, _)| k == p) {
                print(k, v);
            }
        }
        Ok(())
    }

    fn status(units: &Installed, names: &[String], a: &Asked) -> Result<u8, String> {
        let mut code = 0;
        for n in names {
            let have = properties(units, n, a)?;
            let get = |k: &str| {
                let v = have.iter().find(|(p, _)| *p == k);
                v.map_or("", |(_, v)| v.as_str())
            };
            if get("LoadState") == "not-found" {
                eprintln!("Unit {n} could not be found.");
                code = NO_SUCH_UNIT;
                continue;
            }
            println!("{n} - {}", get("Description"));
            println!(
                "     Loaded: {} ({}; {})",
                get("LoadState"),
                get("FragmentPath"),
                get("UnitFileState")
            );
            println!(
                "     Active: {} ({}) since {}",
                get("ActiveState"),
                get("SubState"),
                get("ActiveEnterTimestamp")
            );
            println!("   Main PID: {}", get("MainPID"));
            if let Some(u) = units.read(n).map_err(said)? {
                let not = u.not_held();
                if !not.is_empty() {
                    println!("   Not held: {} (this host cannot)", not.join(", "));
                }
            }
            let (out, err) = units.store.tails(n, 2048);
            for stream in [out, err] {
                print!("{}", String::from_utf8_lossy(&stream));
            }
            if get("ActiveState") != "active" && code == 0 {
                code = NOT_ACTIVE;
            }
        }
        Ok(code)
    }

    fn wanted(a: &Asked, name: &str) -> bool {
        let kind = name.rsplit_once('.').map_or("", |(_, k)| k);
        (a.types.is_empty() || a.types.iter().any(|t| t == kind))
            && (a.words.is_empty() || a.words.iter().any(|w| matches(w, name) || whole(w) == name))
    }

    fn list_units(units: &Installed, a: &Asked) -> Result<u8, String> {
        for n in units.names().map_err(said)? {
            if !wanted(a, &n) {
                continue;
            }
            let state = units.state(&n).map_err(said)?;
            let live = units.store.live(&n).map_err(said)?;
            let sub = sub(units, &n, live.as_ref())?;
            let shown = match a.states.is_empty() {
                true => a.all || state != State::Inactive,
                false => a.states.iter().any(|s| s == word(state) || s == sub),
            };
            if !shown {
                continue;
            }
            let about = units.read(&n).map_err(said)?;
            let about = about.map_or_else(|| n.clone(), |u| u.description());
            println!("{n} loaded {} {sub} {about}", word(state));
        }
        Ok(0)
    }

    fn list_timers(units: &Installed, a: &Asked) -> Result<u8, String> {
        for n in units.names().map_err(said)? {
            let live = units.store.live(&n).map_err(said)?;
            if !n.ends_with(".timer") || !wanted(a, &n) || (live.is_none() && !a.all) {
                continue;
            }
            let Some(u) = units.read(&n).map_err(said)? else {
                continue;
            };
            let or = |s: String| if s.is_empty() { "-".to_string() } else { s };
            let next = or(moment(live.and_then(|r| r.next_ms), a));
            let last = or(moment(units.last_elapse(&n), a));
            println!("{next} {last} {n} {}", u.timer().map_err(said)?.unit);
        }
        Ok(0)
    }

    fn list_files(units: &Installed, a: &Asked) -> Result<u8, String> {
        for n in units.files() {
            if !wanted(a, &n) {
                continue;
            }
            let state = units.file_state(&n).map_err(said)?.unwrap_or("bad");
            if a.states.is_empty() || a.states.iter().any(|s| s == state) {
                println!("{n} {state} enabled");
            }
        }
        Ok(0)
    }
}
