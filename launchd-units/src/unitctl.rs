//! `systemctl --user` for a Mac: the verbs and the wording the harness's programs use, over the
//! units launchd runs. What it is not taught it refuses.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    let mut args = std::env::args();
    let name = args.next().unwrap_or_default();
    let args: Vec<String> = args.collect();
    // Released under each of these names, for the programs that call them.
    let name = name.rsplit('/').next().unwrap_or_default();
    // `spira/build-tarball.sh` asks the program it has just staged to add them.
    if let ("unitctl", [verb, release]) = (name, args.as_slice()) {
        if verb == "link-systemd-names" {
            return match launchd_units::make_systemd_links(release.as_ref()) {
                Ok(()) => std::process::ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("unitctl: {e}");
                    std::process::ExitCode::FAILURE
                }
            };
        }
    }
    let to = spira_config::process::metrics_endpoint();
    spira_otel::metrics::process::begin(to.as_deref(), "unitctl", name);
    let code = match name {
        "systemd-notify" => mac::notify(args),
        "systemd-run" => mac::transient(args),
        _ => mac::main(args),
    };
    spira_otel::metrics::process::finish(code.into());
    std::process::ExitCode::from(code)
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("unitctl: this host's units are systemd's");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "macos")]
mod mac {
    use launchd_units::{Cmd, End, Fault, How, Installed, Phase, Restart, State};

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

    /// `systemd-run --user`: a command as a unit of its own. A Mac has no scopes, so with
    /// `--scope` the command takes this process's place, in the unit that called.
    pub fn transient(args: Vec<String>) -> u8 {
        launch(args).unwrap_or_else(|e| {
            eprintln!("systemd-run: {e}");
            1
        })
    }

    fn launch(args: Vec<String>) -> Result<u8, String> {
        let (mut name, mut scope, mut quiet) = (None, false, false);
        let (mut settings, mut env) = (Vec::new(), Vec::new());
        let mut args = args.into_iter().peekable();
        while let Some(arg) = args.next_if(|a| a.starts_with('-')) {
            if arg == "--" {
                break;
            }
            let (flag, given) = match arg.split_once('=') {
                Some((f, v)) if f.starts_with("--") => (f.to_string(), Some(v.to_string())),
                _ => (arg, None),
            };
            let mut value = || {
                let v = given.clone().or_else(|| args.next());
                v.ok_or_else(|| format!("{flag} needs a value"))
            };
            match flag.as_str() {
                "--unit" | "-u" => name = Some(value()?),
                "--property" | "-p" => settings.push(value()?),
                "--setenv" | "-E" => {
                    let v = value()?;
                    env.push(match v.split_once('=') {
                        Some((k, v)) => (k.to_string(), v.to_string()),
                        None => (v.clone(), std::env::var(&v).unwrap_or_default()),
                    });
                }
                "--working-directory" => settings.push(format!("WorkingDirectory={}", value()?)),
                "--description" => drop(value()?),
                "--remain-after-exit" | "-r" => settings.push("RemainAfterExit=yes".into()),
                "--scope" => scope = true,
                "--quiet" | "-q" => quiet = true,
                // One that has ended is always let go.
                "--user" | "--collect" | "-G" => {}
                _ => return Err(format!("unrecognized option '{flag}'")),
            }
        }
        let argv: Vec<String> = args.collect();
        let Some((program, rest)) = argv.split_first() else {
            return Err("Command line to execute required.".into());
        };
        if let Some(bad) = settings
            .iter()
            .find(|s| s.contains('\n') || !s.contains('='))
        {
            return Err(format!("not a property: {bad:?}"));
        }
        if scope {
            use std::os::unix::process::CommandExt as _;
            let units = Installed::shared().map_err(said)?;
            let name = name.map(|n| match n.ends_with(".scope") {
                true => n,
                false => format!("{n}.scope"),
            });
            if let Some(n) = &name {
                units.store.enter_scope(n).map_err(said)?;
            }
            // batch-job: exec-replaced
            let mut c = std::process::Command::new(program);
            let why = c.args(rest).envs(env).exec();
            if let Some(n) = &name {
                units.store.leave_scope(n);
            }
            return Err(format!("{program}: {why}"));
        }
        let name = name.unwrap_or_else(|| format!("run-{}", std::process::id()));
        let name = match name.ends_with(".service") {
            true => name,
            false => format!("{name}.service"),
        };
        let units = Installed::shared().map_err(said)?;
        let not_held = units.run(&name, &settings, env, argv).map_err(said)?;
        if !quiet {
            eprintln!("Running as unit: {name}");
        }
        if !not_held.is_empty() {
            eprintln!("systemd-run: {name}: not held to {}", not_held.join(", "));
        }
        Ok(0)
    }

    /// Tells the unit's supervisor what `args` say; `--ready` is the one flag used.
    pub fn notify(args: Vec<String>) -> u8 {
        let mut lines = Vec::new();
        for a in args {
            match a.as_str() {
                "--ready" => lines.push("READY=1".to_string()),
                a if !a.starts_with('-') && a.contains('=') => lines.push(a.into()),
                a => {
                    eprintln!("systemd-notify: unrecognized option '{a}'");
                    return 1;
                }
            }
        }
        let Some(to) = std::env::var_os("NOTIFY_SOCKET") else {
            return 1;
        };
        let said = std::os::unix::net::UnixDatagram::unbound()
            .and_then(|s| s.send_to(lines.join("\n").as_bytes(), &to));
        match said {
            Ok(_) => 0,
            Err(e) => {
                eprintln!("systemd-notify: {}: {e}", to.to_string_lossy());
                1
            }
        }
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
            "daemon-reload" | "daemon-reexec" => Ok(0),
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
                    say(a, state.word());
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
                    say(a, state.word());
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
            ("ActiveState", state.word().into()),
            ("SubState", units.sub_state(name).map_err(said)?.into()),
            (
                "Result",
                last.as_ref().map_or("success", End::result).into(),
            ),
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
        let restart = match spec.restart {
            Restart::No => "no",
            Restart::OnFailure => "on-failure",
            Restart::Always => "always",
        };
        out.push(("Type", spec.kind.word().into()));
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
            let sub = units.sub_state(&n).map_err(said)?;
            let shown = match a.states.is_empty() {
                true => a.all || state != State::Inactive,
                false => a.states.iter().any(|s| s == state.word() || s == sub),
            };
            if !shown {
                continue;
            }
            let about = units.read(&n).map_err(said)?;
            let about = about.map_or_else(|| n.clone(), |u| u.description());
            println!("{n} loaded {} {sub} {about}", state.word());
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
