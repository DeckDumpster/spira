//! Command dispatch and the real wiring: config from the environment and the operator config file, the
//! Proxmox provider, mail alarms, ssh/rsync, git.

use spira_config::bounded::Counted as _;
use std::time::{Duration, Instant};

use crate::alarm::MailAlarm;
use crate::config::{Config, PveEnv};
use crate::pool::{Attempt, Deps, Pool};
use crate::procs::block_termination_signals;
use crate::provider::Timing;
use crate::pve::{HttpTransport, Pve};
use crate::run::{parse_run_args, refuse, run, salvage_results, GitHost, RunEnv, SshRemote};
use crate::schema::ProcId;

pub const USAGE: &str = "usage: round-vm release <handle>|run <tree-dir> [--suites <csv>] [--maxpar <n>] [--toolchain <ver>] [--results-dir <dir>] [--attr-spool <dir> [--no-corpus]] [--on-red <command>]|status [--json]|template [--adopt <vmid>]|refresh <tree-dir> [--ref <rev>] [--toolchain <ver>]|recipe-sha [--tree <dir>]|driver|worker (batch|attr|image)|reap-checks|image-check --repo <name> --tree <dir> --rev <sha> [--build]|end-pass --repo <name> --pass <id> [--executor <path>] [--ack]";

/// The signal handler's whole salvage. It must stay under `queue/src/real.rs`'s `timeout -k 5`,
/// leaving the rest of those 5 s for `alive`, `hold` and `release_owned_by`.
pub(crate) const SALVAGE_WITHIN: Duration = Duration::from_secs(3);

fn secs_env(key: &str, default: u64) -> Duration {
    Duration::from_secs(
        std::env::var(key)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(default),
    )
}

/// One attempt's worth of provider, built from config and pve.env read NOW (G7).
pub fn real_attempt() -> Result<Attempt, String> {
    let cfg = Config::load()?;
    let pubkey = std::fs::read_to_string(&cfg.host_pubkey).map_err(|_| {
        format!(
            "round-vm: SPIRA_ROUND_VM_HOST_PUBKEY not readable: {}",
            cfg.host_pubkey.display()
        )
    })?;
    let env = PveEnv::load(&cfg.pve_env_path, &|k| std::env::var(k).ok())?;
    let transport = HttpTransport::new(&env)?;
    let local = Pve {
        t: transport,
        env,
        task_timeout: secs_env("PVE_TASK_TIMEOUT", 300),
        exec_timeout: secs_env("PVE_EXEC_TIMEOUT", 30),
        poll: Duration::from_secs(1),
        mem_mib: cfg.mem_mib,
        vcpus: cfg.vcpus,
    };
    Ok(Attempt {
        provider: Box::new(local),
        iface: cfg.net_iface.clone(),
        ssh_user: cfg.ssh_user.clone(),
        pubkey,
        timing: Timing {
            boot_tries: cfg.boot_tries,
            poll: cfg.boot_poll,
            gone_tries: 30,
        },
        metrics: crate::telemetry::endpoint(),
    })
}

fn status_after_reap(
    factory: &dyn Fn() -> Result<Attempt, String>,
    pool: &Pool,
    rest: &[String],
) -> Result<String, String> {
    if let Ok(attempt) = factory() {
        pool.reap_dead_holders(&attempt);
    }
    if rest.is_empty() {
        pool.status()
    } else {
        pool.status_json().map(|j| format!("{j}\n"))
    }
}

pub fn pool_for(cfg: &Config) -> Pool {
    Pool {
        state_dir: cfg.state_dir.clone(),
        retry_interval: cfg.retry_interval,
        max_retries: cfg.max_retries,
        wait_poll: cfg.wait_poll,
        acquire_deadline: cfg.acquire_deadline,
    }
}

/// What a panic inside round-vm exits with: its own harness fault (DESIGN.md §2.2), never
/// Rust's 101, which no caller has a row for (sp-dp872).
pub const PANIC_EXIT: i32 = 2;

/// Runs `f`, turning a panic into [`PANIC_EXIT`] with the panic's text on stderr (the default
/// hook has already printed its location).
pub fn no_panic(f: impl FnOnce() -> i32) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(code) => code,
        Err(p) => {
            let what = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            refuse(format_args!(
                "internal fault (panic): {what} — exit {PANIC_EXIT}, no verdict"
            ));
            PANIC_EXIT
        }
    }
}

/// `round-vm preflight-plan (--force | --tree DIR --base REF --head REF)`: prints `key=value` lines
/// (`plan`, `npaths`, `touched`, `inputs`, `apt_line`, `apt_same`) for spira/round-image-preflight.sh.
fn preflight_plan_verb(args: &[String]) -> i32 {
    use crate::recipe::{apt_lines, preflight_plan, tree_paths, PreflightPlan};
    let (mut tree, mut base, mut head, mut force) = (None, None, None, false);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--force" => force = true,
            "--tree" => tree = it.next(),
            "--base" => base = it.next(),
            "--head" => head = it.next(),
            other => {
                eprintln!("round-vm preflight-plan: unknown argument: {other}");
                return 2;
            }
        }
    }
    let npaths = tree_paths().len();
    let inputs = tree_paths().join(" ");
    if force {
        println!("plan=full\nnpaths={npaths}\ntouched=\ninputs={inputs}\napt_line=\napt_same=0");
        return 0;
    }
    let (Some(tree), Some(base), Some(head)) = (tree, base, head) else {
        eprintln!("round-vm preflight-plan: usage: preflight-plan (--force | --tree DIR --base REF --head REF)");
        return 2;
    };
    let git = |extra: &[&str], paths: &[&str]| -> Option<String> {
        // batch-job: a local diff of the gate's own tree, run once per preflight
        let out = std::process::Command::new("git")
            .args(["-C", tree, "diff"])
            .args(extra)
            .arg(format!("{base}...{head}"))
            .args(paths)
            .counted()
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let (Some(names), Some(diff)) = (
        git(&["--name-only"], &[]),
        git(&["-U0"], &["--", "round-vm/ami-setup.sh"]),
    ) else {
        eprintln!("round-image-preflight: cannot diff {base}...{head}");
        return 2;
    };
    let diff: String = diff
        .lines()
        .filter(|l| !l.starts_with("--- ") && !l.starts_with("+++ "))
        .map(|l| format!("{l}\n"))
        .collect();
    // batch-job: one merge-base lookup in the gate's own tree
    let from = std::process::Command::new("git")
        .args(["-C", tree, "merge-base", base, head])
        .counted()
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
    let show = |rev: &str, path: &str| -> Option<String> {
        // batch-job: reads one recipe input at a rev of the gate's own tree
        let out = std::process::Command::new("git")
            .args(["-C", tree, "show", &format!("{rev}:{path}")])
            .counted()
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let touched =
        spira_config::recipe::drop_same_image(names.lines().collect::<Vec<&str>>(), |p| {
            (from.as_deref().and_then(|f| show(f, p)), show(head, p))
        });
    let head_setup =
        std::fs::read_to_string(std::path::Path::new(tree).join("round-vm/ami-setup.sh"))
            .unwrap_or_default();
    let hit: Vec<&str> = touched
        .iter()
        .copied()
        .filter(|p| tree_paths().contains(p))
        .collect();
    let single = |setup: &str| match apt_lines(setup).as_slice() {
        [line] => line.to_string(),
        _ => String::new(),
    };
    let (plan, apt_line, apt_same) = match preflight_plan(&touched, &diff, &head_setup) {
        PreflightPlan::Skip => ("skip", String::new(), false),
        PreflightPlan::PackageList { apt_line } => ("package-list", apt_line, false),
        PreflightPlan::FullSetup => {
            let base_setup = from
                .as_deref()
                .and_then(|f| show(f, "round-vm/ami-setup.sh"));
            (
                "full",
                single(&head_setup),
                base_setup.is_some_and(|b| apt_lines(&b) == apt_lines(&head_setup)),
            )
        }
    };
    println!(
        "plan={plan}\nnpaths={npaths}\ntouched={}\ninputs={inputs}\napt_line={apt_line}\napt_same={}",
        hit.join(" "),
        u8::from(apt_same)
    );
    0
}

fn fixture_check_verb(args: &[String]) -> i32 {
    let flag = |name: &str| {
        args.windows(2)
            .find(|w| w[0] == name)
            .map(|w| w[1].as_str())
    };
    let (Some(name), Some(path), Some(sha)) = (flag("--name"), flag("--path"), flag("--sha256"))
    else {
        eprintln!("usage: round-vm fixture-check --name NAME --path PATH --sha256 DIGEST");
        return 64;
    };
    match crate::policy_run::check_fixture(name, path, sha) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{e}");
            3
        }
    }
}

/// `round-vm reap-checks`: removes the check, foreign entry and fixture containers recorded under
/// `$HOME`; a round executor's `stop` runs it once it has ended the pass's processes.
fn reap_checks_verb() -> i32 {
    let checks = match crate::procs::command("bash")
        .arg("-c")
        .arg(crate::policy_run::reap_script())
        .counted()
        .status()
    {
        Ok(st) => st.code().unwrap_or(1),
        Err(e) => {
            eprintln!("round-vm reap-checks: bash: {e}");
            2
        }
    };
    let Some(home) = std::env::var_os("HOME") else {
        return checks;
    };
    reap_recorded(
        std::path::Path::new(&home),
        checks,
        &crate::host::Client::of,
    )
}

/// `reap-checks` after the check records: `checks` is their exit.
fn reap_recorded(
    home: &std::path::Path,
    checks: i32,
    client: &dyn Fn(&spira_config::container_backend::Backend) -> crate::host::Client,
) -> i32 {
    let mut left = crate::host::reap_entry_containers(home, client);
    left.extend(
        crate::fixtures::reap(home, |_| true, client)
            .iter()
            .map(crate::fixtures::Left::line),
    );
    for line in &left {
        eprintln!("{line}");
    }
    if checks == 0 && !left.is_empty() {
        1
    } else {
        checks
    }
}

pub fn main_with(args: Vec<String>) -> i32 {
    if args.as_slice() == ["driver"] {
        print!("{}", crate::executor::driver_report());
        return 0;
    }
    if args.first().map(String::as_str) == Some("fixture-check") {
        return fixture_check_verb(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("worker") {
        return crate::worker::verb(&args[1..]);
    }
    if let [verb, root, repo, from, work] = args.as_slice() {
        if verb == "take-programs" {
            let path = std::path::Path::new;
            return match gate::handoff::take(path(root), repo, path(from), path(work)) {
                Ok(line) => {
                    println!("round-vm: {line}");
                    0
                }
                Err(why) => {
                    eprintln!("round-vm: {why}");
                    1
                }
            };
        }
    }
    if args.as_slice() == ["reap-checks"] {
        return reap_checks_verb();
    }
    if args.as_slice() == ["recipe-sha"] {
        println!("{}", crate::recipe::sha());
        return 0;
    }
    if let [verb, flag, dir] = args.as_slice() {
        if verb == "recipe-sha" && flag == "--tree" {
            return match crate::recipe::sha_of_tree(std::path::Path::new(dir)) {
                Ok(sha) => {
                    println!("{sha}");
                    0
                }
                Err(e) => {
                    eprintln!("round-vm recipe-sha: {e}");
                    2
                }
            };
        }
    }
    if args.first().map(String::as_str) == Some("image-check") {
        return image_check_verb(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("end-pass") {
        return end_pass_verb(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("preflight-plan") {
        return preflight_plan_verb(&args[1..]);
    }
    let Some((verb, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return 1;
    };
    let rest = rest.to_vec();
    match verb.as_str() {
        "release" | "run" | "status" | "template" | "refresh" => {}
        other => {
            eprintln!("round-vm: unknown verb: {other}");
            eprintln!("{USAGE}");
            return 2;
        }
    }
    if verb == "status" && !matches!(rest.as_slice(), [] | [_])
        || verb == "status" && rest.first().is_some_and(|a| a != "--json")
    {
        eprintln!("round-vm status: usage: round-vm status [--json]");
        return 2;
    }
    if verb == "release" && rest.is_empty() {
        eprintln!("round-vm release: usage: round-vm release <handle>");
        return 2;
    }
    let run_args = if verb == "run" {
        match parse_run_args(&rest) {
            Ok(a) => Some(a),
            Err(e) => return refuse(format_args!("{e}")),
        }
    } else {
        None
    };
    let run_args = match run_args {
        Some(mut a) => {
            match a
                .round_repo
                .as_deref()
                .map(spira_config::round_executor::read)
                .transpose()
            {
                Ok(executor) => a.executor = executor.flatten(),
                Err(e) => return refuse(format_args!("{e}")),
            }
            Some(a)
        }
        None => None,
    };
    let template_args = if verb == "template" || verb == "refresh" {
        match crate::template::parse_template_args(&rest) {
            Ok(a) => Some(a),
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    } else {
        None
    };
    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) if verb == "run" => return refuse(format_args!("{e}")),
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    // `run` and the template verbs refuse for themselves, once they know a VM is wanted.
    if let Some(why) = cfg
        .vm_blank
        .as_ref()
        .filter(|_| matches!(verb.as_str(), "release" | "status"))
    {
        eprintln!("{why}");
        return 1;
    }
    if let Err(e) = std::fs::create_dir_all(&cfg.state_dir) {
        let why = format!("{}: {e}", cfg.state_dir.display());
        if verb == "run" {
            return refuse(format_args!("{why}"));
        }
        eprintln!("round-vm: {why}");
        return 1;
    }
    let pool = pool_for(&cfg);
    let alarm = MailAlarm {
        mail: "mail".into(),
        mailbox: cfg.mailbox.clone(),
        retry_secs: cfg.retry_interval.as_secs(),
    };
    let factory = real_attempt;
    let deps = Deps {
        factory: &factory,
        alarm: &alarm,
    };

    match verb.as_str() {
        "release" => match pool.release(&rest[0], ProcId::current(), &factory) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "status" => match status_after_reap(&factory, &pool, &rest) {
            Ok(s) => {
                print!("{s}");
                0
            }
            Err(e) => {
                eprintln!("{e}");
                1
            }
        },
        "template" | "refresh" => {
            let Some(a) = template_args.as_ref() else {
                return 2;
            };
            let refresh = verb == "refresh";
            no_panic(|| template(&cfg, a, refresh, &pool))
        }
        "run" => {
            let me = ProcId::current();
            let sig_pool = pool_for(&cfg);
            let sig_remote = std::sync::Arc::new(SshRemote {
                user: cfg.ssh_user.clone(),
                port: cfg.ssh_port,
                key: cfg.host_key.clone(),
            });
            let sig_results = run_args
                .as_ref()
                .and_then(|a| a.results_dir.clone())
                .unwrap_or_else(|| cfg.run_dir.join("batch-results"));
            let killable = crate::progress::Killable::new(crate::progress::say_on(
                cfg.run_dir.clone(),
                || spira_pub::Publisher::new("round-vm"),
            ));
            let say = killable.say();
            let sig_batch = run_args
                .as_ref()
                .and_then(|a| crate::run::topic_batch(a))
                .map(str::to_string);
            let sig_scratch = cfg.state_dir.join(format!(".salvage.{}", me.pid));
            let sig_executor = run_args.as_ref().and_then(|a| {
                let program = a.executor.clone()?;
                Some(match a.pass_id.as_deref() {
                    Some(pass) => crate::executor::Executor::for_pass(program, pass),
                    None => crate::executor::Executor::new(program),
                })
            });
            let sig_hosts = [
                crate::host::round_home(&cfg.run_dir),
                crate::host::foreign_home(&cfg.run_dir),
            ]
            .map(|home| crate::host::LocalRemote { home });
            block_termination_signals(move |sig| {
                let deadline = Instant::now() + SALVAGE_WITHIN;
                sig_hosts.iter().for_each(|h| {
                    h.end_signalled_pass(me.pid, &sig_results, &sig_scratch, deadline)
                });
                for vm in sig_pool.leased_to(me) {
                    let left = deadline.saturating_duration_since(Instant::now());
                    match salvage_results(sig_remote.clone(), &vm.addr, &sig_results, &sig_scratch, left) {
                        Some(n) => eprintln!("round-vm run: signal {sig}: salvaged {n} suite result(s) from {} before release", vm.handle),
                        None if real_attempt().ok().is_some_and(|a| matches!(a.provider.alive(&vm.handle), Ok(false))) => {
                            eprintln!("round-vm run: signal {sig}: {} is not running; nothing to re-pull, releasing it", vm.handle);
                        }
                        None => {
                            eprintln!("round-vm run: signal {sig}: results pull from {} failed; holding it (release it with `round-vm release {}`)", vm.handle, vm.handle);
                            let _ = sig_pool.hold(&vm.handle);
                        }
                    }
                }
                if let Some(ex) = sig_executor.as_ref().filter(|ex| !ex.recoverable) {
                    ex.stop();
                    let left = deadline.saturating_duration_since(Instant::now());
                    let remote = std::sync::Arc::new(crate::executor::ExecutorRemote(ex.clone()));
                    match salvage_results(remote, "", &sig_results, &sig_scratch, left) {
                        Some(n) => eprintln!("round-vm run: signal {sig}: salvaged {n} suite result(s) from executor {}", ex.label()),
                        None => eprintln!("round-vm run: signal {sig}: results pull from executor {} failed", ex.label()),
                    }
                    for line in crate::policy_run::unremoved_lines(&sig_results) {
                        eprintln!("{line}");
                    }
                }
                if let Some(batch) = &sig_batch {
                    killable.kill(batch);
                }
                eprintln!("round-vm run: signal {sig}: releasing this run's VM");
                sig_pool.release_owned_by(me, &real_attempt);
                std::process::exit(128 + sig);
            });
            let host = GitHost {
                build_testenv: true,
                state_dir: cfg.state_dir.clone(),
                mirror_port: cfg.mirror_port,
                listen: cfg.host_addr.clone().unwrap_or_default(),
            };
            let remote = SshRemote {
                user: cfg.ssh_user.clone(),
                port: cfg.ssh_port,
                key: cfg.host_key.clone(),
            };
            let Some(a) = run_args.as_ref() else {
                return refuse(format_args!("run was given no arguments"));
            };
            let host_plan =
                match crate::host::HostPlan::from_config(&cfg.run_dir, &crate::config::declared) {
                    Ok(p) => p,
                    Err(e) => return refuse(format_args!("{e}")),
                };
            let env = RunEnv {
                cfg: &cfg,
                pool: &pool,
                deps: &deps,
                host: &host,
                remote: &remote,
                record: &crate::run::QueueRecorder,
                say: Some(&say),
                host_plan: host_plan.as_ref(),
            };
            let code = no_panic(|| run(&env, a));
            if code == PANIC_EXIT {
                // G2: a panic mid-run must not leave this run's VM leased to a dying process.
                pool.release_owned_by(me, &real_attempt);
            }
            code
        }
        _ => unreachable!(),
    }
}

/// `round-vm template` (DESIGN.md §2.2b): preflight, then build; prints `<vmid> <image>`.
///
/// `refresh` is the unattended form: it does nothing when the template already holds the tree's
/// image, and after a build records the template, repoints `pve.env` at it and destroys any
/// provision in flight, so no person types a VMID.
fn template(cfg: &Config, a: &crate::template::TemplateArgs, refresh: bool, pool: &Pool) -> i32 {
    use crate::run::Host;
    use crate::template::Record;
    let host = GitHost {
        build_testenv: true,
        state_dir: cfg.state_dir.clone(),
        mirror_port: cfg.mirror_port,
        listen: cfg.host_addr.clone().unwrap_or_default(),
    };
    if !host.is_checkout(&a.tree_dir) {
        eprintln!(
            "round-vm template: not a git checkout: {}",
            a.tree_dir.display()
        );
        return 2;
    }
    if std::fs::File::open(&cfg.host_key).is_err() {
        if refresh {
            eprintln!("round-vm refresh: SPIRA_ROUND_VM_HOST_KEY not readable ({}) — this box runs no round VMs; nothing to refresh", cfg.host_key.display());
            return 0;
        }
        eprintln!(
            "round-vm template: SPIRA_ROUND_VM_HOST_KEY not readable: {}",
            cfg.host_key.display()
        );
        return 2;
    }
    if let Some(why) = &cfg.vm_blank {
        eprintln!("{why}");
        return 1;
    }
    if cfg.cache_home.is_none() {
        eprintln!(
            "round-vm template: SPIRA_ROUND_VM_CACHE_HOME not set (and no round_vm_cache_home \
             in the operator config file) — refusing to build a template whose own CARGO_HOME a round later \
             has to guess (law-a-binary-resolves-the-config-it-reads). Set it once; every round \
             cloned from this template will then agree with it."
        );
        return 2;
    }
    if let Some(vmid) = &a.adopt {
        return adopt_template(cfg, a, vmid, &host, pool);
    }
    let commit = match &a.rev {
        Some(r) => crate::run::git(&[
            "-C",
            &a.tree_dir.to_string_lossy(),
            "rev-parse",
            &format!("{r}^{{commit}}"),
        ]),
        None => host.head(&a.tree_dir).map(|h| h.0),
    };
    let commit = match commit {
        Ok(c) => c,
        Err(e) => {
            eprintln!("round-vm template: {e}");
            return 2;
        }
    };
    if refresh {
        let tag = match host.image_tag(&a.tree_dir, &commit) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("round-vm refresh: cannot compute the image tag of {commit}: {e}");
                return 2;
            }
        };
        let named = PveEnv::load(&cfg.pve_env_path, &|k| std::env::var(k).ok())
            .map(|p| p.template_vmid)
            .ok();
        if let (Some(r), Some(n)) = (Record::read(&cfg.state_dir), named) {
            let sha = crate::recipe::sha_of_tree(&a.tree_dir);
            if r.vmid == n && r.holds(&tag) && sha.as_ref().is_ok_and(|s| r.built_from(s)) {
                eprintln!(
                    "round-vm refresh: template {n} already holds {} — nothing to do",
                    r.image
                );
                return 0;
            }
        }
        eprintln!("round-vm refresh: the template does not hold localhost/spira-testenv:{tag} built from this tree's recipe — rebuilding it");
    }
    let me = ProcId::current();
    if refresh {
        match pool.begin_refresh(me) {
            Ok(Ok(())) => {}
            Ok(Err(why)) => {
                eprintln!("round-vm refresh: skipped — {why}; the next run retries");
                return 0;
            }
            Err(e) => {
                eprintln!("round-vm refresh: cannot claim the pool: {e}");
                return 1;
            }
        }
    }
    let code = build_template(cfg, a, refresh, pool, &commit);
    if refresh {
        pool.end_refresh(me);
    }
    code
}

/// `round-vm template --adopt <vmid> <tree-dir>`: the image tag is the tree's; `recipe_sha`
/// stays absent because nothing on a stopped template proves what it was built from.
fn adopt_template(
    cfg: &Config,
    a: &crate::template::TemplateArgs,
    vmid: &str,
    host: &GitHost,
    pool: &Pool,
) -> i32 {
    use crate::run::Host;
    let commit = match &a.rev {
        Some(r) => crate::run::git(&[
            "-C",
            &a.tree_dir.to_string_lossy(),
            "rev-parse",
            &format!("{r}^{{commit}}"),
        ]),
        None => host.head(&a.tree_dir).map(|h| h.0),
    };
    let tag = match commit.and_then(|c| host.image_tag(&a.tree_dir, &c)) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("round-vm template --adopt: cannot compute the image tag: {e}");
            return 2;
        }
    };
    let attempt = match real_attempt() {
        Ok(at) => at,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let image = format!("localhost/spira-testenv:{tag}");
    match crate::template::adopt(
        attempt.provider.as_ref(),
        &cfg.state_dir,
        &cfg.pve_env_path,
        vmid,
        &image,
        None,
    )
    .and_then(|_| pool.recycle(&real_attempt))
    {
        Ok(n) => {
            println!("{vmid} {image}");
            eprintln!("round-vm template: adopted template {vmid} holding {image}; {} repointed, {n} provision(s) in flight recycled", cfg.pve_env_path.display());
            0
        }
        Err(e) => {
            eprintln!("round-vm template --adopt: {e}");
            1
        }
    }
}

fn build_template(
    cfg: &Config,
    a: &crate::template::TemplateArgs,
    refresh: bool,
    pool: &Pool,
    commit: &str,
) -> i32 {
    use crate::template::{repoint, Record};
    let attempt = match real_attempt() {
        Ok(at) => at,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let spec = crate::provider::ProvisionSpec {
        iface: &attempt.iface,
        ssh_user: &attempt.ssh_user,
        pubkey: &attempt.pubkey,
        timing: attempt.timing,
    };
    let guest = SshRemote {
        user: cfg.ssh_user.clone(),
        port: cfg.ssh_port,
        key: cfg.host_key.clone(),
    };
    let recipe_sha = match crate::recipe::sha_of_tree(&a.tree_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("round-vm template: {e}");
            return 2;
        }
    };
    match crate::template::build(
        attempt.provider.as_ref(),
        &guest,
        &spec,
        cfg.ssh_tries,
        &a.tree_dir,
        commit,
        None, // the hypervisor assigns the id (/cluster/nextid)
        cfg.host_addr.as_deref().unwrap_or(""),
        a.toolchain
            .clone()
            .or_else(|| crate::recipe::tree_channel(&a.tree_dir))
            .as_deref()
            .unwrap_or(""),
        cfg.cache_home.as_deref().unwrap_or(""),
        &recipe_sha,
    ) {
        Ok(b) => {
            println!("{} {}", b.vmid, b.image);
            let done = Record {
                vmid: b.vmid.clone(),
                image: b.image.clone(),
                recipe_sha: Some(recipe_sha.clone()),
            }
            .write(&cfg.state_dir)
            .and_then(|()| repoint(&cfg.pve_env_path, &b.vmid))
            .and_then(|()| pool.recycle(&real_attempt));
            match done {
                Ok(n) => {
                    eprintln!("round-vm {}: template {} holds {}; {} repointed, {n} provision(s) in flight recycled", if refresh { "refresh" } else { "template" }, b.vmid, b.image, cfg.pve_env_path.display());
                    0
                }
                Err(e) => {
                    eprintln!(
                        "round-vm {}: template {} built but not put in force: {e}",
                        if refresh { "refresh" } else { "template" },
                        b.vmid
                    );
                    1
                }
            }
        }
        Err(e) => {
            eprintln!(
                "round-vm {}: template build failed (exit 1): {e}",
                if refresh { "refresh" } else { "template" }
            );
            1
        }
    }
}

const END_PASS_USAGE: &str =
    "round-vm end-pass: usage: round-vm end-pass --repo NAME --pass ID [--executor PATH] [--ack]";

/// `round-vm end-pass --repo NAME --pass ID [--executor PATH] [--ack]`: the executor the pass was
/// sent to (`--executor`, else the repository's registered one) stops the pass and releases what
/// it kept for it; with `--ack` the pass is over and only what it kept is released. An executor
/// that cannot be reached is asked when it next answers. With neither there is nothing to end.
fn end_pass_verb(args: &[String]) -> i32 {
    let (mut repo, mut pass, mut executor, mut ack) = (None, None, None, false);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        match (flag.as_str(), it.as_slice()) {
            ("--ack", _) => ack = true,
            ("--repo", [_, ..]) if repo.is_none() => repo = it.next(),
            ("--pass", [_, ..]) if pass.is_none() => pass = it.next(),
            ("--executor", [_, ..]) if executor.is_none() => executor = it.next(),
            _ => {
                eprintln!("{END_PASS_USAGE}");
                return 2;
            }
        }
    }
    let (Some(repo), Some(pass)) = (repo, pass) else {
        eprintln!("{END_PASS_USAGE}");
        return 2;
    };
    let program = match executor {
        Some(named) => std::path::PathBuf::from(named),
        None => match spira_config::round_executor::read(repo) {
            Ok(Some(p)) => p,
            Ok(None) => return 0,
            Err(e) => {
                eprintln!("round-vm end-pass: {e}");
                return 2;
            }
        },
    };
    let cfg = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    crate::executor::settle_owed(&cfg.state_dir, &program);
    let ended = crate::executor::end_pass(&cfg.state_dir, &program, pass, !ack);
    settle_replaced(&cfg.state_dir, &program);
    match ended {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("round-vm end-pass: {e}");
            2
        }
    }
}

/// A replaced executor is registered nowhere, so no run of any repository would ask it again.
/// Called after the pass is ended, so one that hangs cannot prevent that.
fn settle_replaced(state_dir: &std::path::Path, asked: &std::path::Path) {
    let registered = match spira_config::round_executor::registered() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("round-vm end-pass: releases owed by replaced executors wait: {e}");
            return;
        }
    };
    for owing in crate::executor::owed_programs(state_dir) {
        if owing != asked && !registered.contains(&owing) {
            crate::executor::settle_owed(state_dir, &owing);
        }
    }
}

const IMAGE_CHECK_USAGE: &str =
    "round-vm image-check: usage: round-vm image-check --repo NAME --tree DIR --rev SHA [--build]";

/// Whether `rev` reads and holds no testenv Containerfile: no testenv image is built from it.
fn carries_no_harness(tree: &std::path::Path, rev: &str) -> bool {
    let holds = |object: String| {
        crate::procs::command("git")
            .arg("-C")
            .arg(tree)
            .args(["cat-file", "-e", &object])
            .stderr(std::process::Stdio::null())
            .counted()
            .status()
            .is_ok_and(|s| s.success())
    };
    holds(format!("{rev}^{{tree}}"))
        && !holds(format!("{rev}:{}", spira_config::recipe::CONTAINERFILE))
}

/// `round-vm image-check --repo NAME --tree DIR --rev SHA [--build]`: `present` or `absent <tag>` on
/// stdout, exit 0; the repository's round executor answers when it names one, and its absence
/// is `absent <tag> executor=<adapter>`. Exit 2 when the tag cannot be computed, the executor
/// cannot be reached or its setting is refused.
fn image_check_verb(args: &[String]) -> i32 {
    let (mut repo, mut tree, mut rev) = (None, None, None);
    let mut build = false;
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let slot = match flag.as_str() {
            "--build" => {
                build = true;
                continue;
            }
            "--repo" => &mut repo,
            "--tree" => &mut tree,
            "--rev" => &mut rev,
            _ => {
                eprintln!("{IMAGE_CHECK_USAGE}");
                return 2;
            }
        };
        match it.next() {
            Some(v) if slot.is_none() => *slot = Some(v),
            _ => {
                eprintln!("{IMAGE_CHECK_USAGE}");
                return 2;
            }
        }
    }
    let (Some(repo), Some(tree), Some(rev)) = (repo, tree, rev) else {
        eprintln!("{IMAGE_CHECK_USAGE}");
        return 2;
    };
    let executor = match spira_config::round_executor::read(repo) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("round-vm image-check: {e}");
            return 2;
        }
    };
    let host = GitHost {
        build_testenv: build,
        state_dir: std::env::temp_dir(),
        mirror_port: 0,
        listen: String::new(),
    };
    let tree = std::path::Path::new(tree);
    if carries_no_harness(tree, rev) {
        println!("present");
        return 0;
    }
    let checked = match executor {
        None => crate::run::image_check(&host, tree, rev),
        Some(program) => crate::run::executor_image_check(
            &host,
            &crate::executor::Executor::new(program),
            tree,
            rev,
        ),
    };
    match checked {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err(e) => {
            eprintln!("round-vm image-check: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tb03dyo)]
    #[test]
    fn reap_checks_exits_non_zero_while_a_fixture_it_cannot_remove_stays_on_record() {
        use spira_config::container_backend::Backend;
        use spira_config::pass_fixtures as records;
        let home = testkit::TempDir::new("reap-checks-fixture");
        let record = records::create(home.path(), "spira-batch-aa", 7, &Backend::Podman).unwrap();
        records::set_id(&record, "abc123").unwrap();
        let silent: crate::host::Runner =
            std::sync::Arc::new(|_: &[String]| Ok(crate::host::reply(1, "", "cannot say")));
        let client = |backend: &Backend| crate::host::Client::scripted(backend, silent.clone());
        assert_eq!(reap_recorded(home.path(), 0, &client), 1);
        assert!(record.exists());
    }

    #[test_id(tdrh7f9)]
    #[test]
    fn the_removed_image_and_cloud_probe_verbs_are_unknown_and_exit_2_with_the_usage() {
        for verb in ["ami-check", "ec2-probe", "ami-for", "ami-prune"] {
            assert!(!USAGE.contains(verb), "{verb} is still in the usage");
            assert!(
                !crate::telemetry::OPERATIONS.contains(&verb),
                "{verb} is still an operation"
            );
            assert_eq!(main_with(vec![verb.into()]), 2, "{verb}");
        }
    }

    #[test_id(tnwchdx)]
    #[test]
    fn no_pressure_sampler_verb_is_served() {
        assert!(!USAGE.contains("psi-sample"));
        assert_eq!(main_with(vec!["psi-sample".into()]), 2);
    }
}
