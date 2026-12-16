//! Which of the loop's work is running: a build, a test run, a gate judging a branch or a round.
//! The kernel marks each process that execs one of [`COMMS`] and unmarks it at exit; the argv of
//! each marked process says which kind of work it is, if any.

/// The command names whose processes the kernel marks. A name only nominates: [`kind`] decides.
pub const COMMS: &[&str] = &[
    "cargo",
    "cargo-nextest",
    "cargo-clippy",
    "rustc",
    "clippy-driver",
    "cc1",
    "cc1plus",
    "clang",
    "clang++",
    "tsc",
    "esbuild",
    "next",
    "vite",
    "webpack",
    "collect2",
    "ld",
    "ld.bfd",
    "ld.gold",
    "ld.lld",
    "lld",
    "mold",
    "go",
    "pytest",
    "py.test",
    ".pytest-wrapped",
    "python",
    "python3",
    "python3.10",
    "python3.11",
    "python3.12",
    "python3.13",
    "python3.14",
    "node",
    "npm",
    "pnpm",
    "yarn",
    "jest",
    "vitest",
    "mocha",
    "docker",
    "docker-buildx",
    "docker-compose",
    "podman",
    "buildah",
    "gate",
    "batcher",
    "round-vm",
    "queue",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Build,
    Test,
    Gate,
    Round,
}

pub const KINDS: [(Kind, &str); 4] = [
    (Kind::Build, "build"),
    (Kind::Test, "test"),
    (Kind::Gate, "gate"),
    (Kind::Round, "round"),
];

/// The marked processes, as the kernel and `/proc` answer for them.
pub trait Procs {
    /// The marked pids; `None` when marking is not in force, which is not the same as none.
    fn marked(&mut self) -> Option<Vec<u32>>;
    /// One process's argv; `None` or empty when it has ended.
    fn argv(&mut self, pid: u32) -> Option<Vec<String>>;
    fn unmark(&mut self, pid: u32);
}

/// The argv `/proc` holds for one pid.
pub fn read_argv(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("{}/{pid}/cmdline", system_paths::PROC)).ok()?;
    Some(
        raw.split(|&b| b == 0)
            .filter(|w| !w.is_empty())
            .map(|w| String::from_utf8_lossy(w).into_owned())
            .collect(),
    )
}

/// How many processes of each kind of [`KINDS`] are running. A marked process found ended (its
/// exit went unseen) is unmarked.
pub fn running(procs: &mut dyn Procs) -> Option<[u64; 4]> {
    let mut counts = [0; 4];
    for pid in procs.marked()? {
        match procs.argv(pid).filter(|a| !a.is_empty()) {
            Some(argv) => {
                if let Some(found) = kind(&argv) {
                    if let Some(i) = KINDS.iter().position(|(k, _)| *k == found) {
                        counts[i] += 1;
                    }
                }
            }
            None => procs.unmark(pid),
        }
    }
    Some(counts)
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The first word that is no flag, skipping the value of each flag in `valued`.
fn subcommand<'a, 'w>(
    mut args: &'w [&'a str],
    valued: &[&str],
) -> Option<(&'a str, &'w [&'a str])> {
    while let Some((&a, rest)) = args.split_first() {
        if valued.contains(&a) {
            args = rest.get(1..).unwrap_or_default();
        } else if a.starts_with('-') || a.starts_with('+') {
            args = rest;
        } else {
            return Some((a, rest));
        }
    }
    None
}

/// The script or module an interpreter was given, and its arguments; `None` for inline code.
fn script<'a, 'w>(mut args: &'w [&'a str]) -> Option<(&'a str, &'w [&'a str])> {
    while let Some((&a, rest)) = args.split_first() {
        match a {
            "-c" | "-e" => return None,
            "--test" => return Some(("node-test", rest)),
            "-m" => return rest.split_first().map(|(&m, r)| (m, r)),
            "-W" | "-X" | "-o" => args = rest.get(1..).unwrap_or_default(),
            _ if a.starts_with('-') => args = rest,
            _ => return Some((base(a), rest)),
        }
    }
    None
}

fn program<'a, 'w>(argv: &'w [&'a str]) -> Option<(&'a str, &'w [&'a str])> {
    let (&first, rest) = argv.split_first()?;
    let name = base(first);
    let interpreted =
        name.starts_with("python") || matches!(name, "sh" | "bash" | "dash" | "node" | "nodejs");
    let (name, args) = if interpreted {
        script(rest)?
    } else {
        (name, rest)
    };
    let name = name.strip_prefix('.').unwrap_or(name);
    let name = ["-wrapped", ".mjs", ".js", "-cli"]
        .iter()
        .fold(name, |n, s| n.strip_suffix(s).unwrap_or(n));
    Some((name, args))
}

/// A tool told to stay up after its work: open with nothing to compile or test. `-w` is jest's
/// worker count, so it is read per tool.
fn stays_open(name: &str, args: &[&str]) -> bool {
    let watch = args.iter().any(|a| {
        a.starts_with("--watch") || a.starts_with("--serve") || a.starts_with("--service")
    });
    let short = matches!(
        name,
        "tsc" | "esbuild" | "next" | "vite" | "vitest" | "webpack"
    ) && args.contains(&"-w");
    let verb = name == "vitest" && matches!(args.first(), Some(&("watch" | "dev")));
    watch || short || verb
}

/// Whether a compose command builds and then ends: `up --build` attached serves its containers
/// for as long as it is open.
fn compose_build(args: &[&str]) -> bool {
    const VALUED: [&str; 5] = ["-f", "--file", "-p", "--project-name", "--profile"];
    let Some((word, rest)) = subcommand(args, &VALUED) else {
        return false;
    };
    let detached = rest
        .iter()
        .any(|a| matches!(*a, "-d" | "--detach" | "--wait"));
    let returns = word == "create" || (detached && matches!(word, "up" | "run"));
    matches!(word, "build" | "bake") || (returns && rest.contains(&"--build"))
}

fn image_build(args: &[&str]) -> bool {
    const VALUED: [&str; 6] = ["-H", "--host", "--context", "--config", "-l", "--log-level"];
    match subcommand(args, &VALUED) {
        Some(("build", _)) => true,
        Some(("compose", rest)) => compose_build(rest),
        Some(("buildx" | "image" | "builder", rest)) => {
            matches!(subcommand(rest, &["-f", "--file", "--builder"]), Some((w, r))
                if w == "build" || w == "bake" || (w == "buildx" && image_build(r)))
        }
        _ => false,
    }
}

fn gate(args: &[&str]) -> Option<Kind> {
    let mut args = args;
    loop {
        match args.split_first() {
            Some((&"--home", rest)) => args = rest.get(1..).unwrap_or_default(),
            Some((&"--release-bins", rest)) => args = rest,
            _ => break,
        }
    }
    match *args.first()? {
        "prebuild" | "spawn-tally" | "check-crates" | "lint-run" | "fence-run" | "fences"
        | "testenv-image" => Some(Kind::Build),
        "alert-drill" => Some(Kind::Test),
        // A branch names a ref with a `/`; any other word is a verb that judges nothing.
        other => (!other.starts_with('-') && other.contains('/')).then_some(Kind::Gate),
    }
}

/// The work `argv` is doing, if it is any.
pub fn kind(argv: &[String]) -> Option<Kind> {
    // A process that rewrote its title (`npm test`) has one word holding all of them.
    let words: Vec<&str> = match argv {
        [one] => one.split_whitespace().collect(),
        many => many.iter().map(String::as_str).collect(),
    };
    let (name, args) = program(&words)?;
    let sub = |valued: &[&str]| subcommand(args, valued).map(|(w, _)| w);
    if stays_open(name, args) {
        return None;
    }
    match name {
        "rustc" | "clippy-driver" | "cargo-clippy" | "cc1" | "cc1plus" | "collect2" | "ld"
        | "ld.bfd" | "ld.gold" | "ld.lld" | "lld" | "mold" | "clang" | "clang++" | "esbuild" => {
            Some(Kind::Build)
        }
        "tsc" => Some(Kind::Build),
        // A development server stands open with nothing to compile.
        "next" | "vite" | "webpack" => (sub(&[])? == "build").then_some(Kind::Build),
        "cargo-nextest" | "pytest" | "py.test" | "unittest" | "jest" | "vitest" | "mocha"
        | "node-test" => Some(Kind::Test),
        "cargo" => match sub(&["--config", "-C", "-Z", "--color", "--manifest-path"])? {
            "build" | "b" | "check" | "c" | "clippy" | "doc" | "rustc" | "install" => {
                Some(Kind::Build)
            }
            "test" | "t" | "nextest" | "bench" => Some(Kind::Test),
            _ => None,
        },
        "go" => match sub(&["-C"])? {
            "build" | "vet" | "install" => Some(Kind::Build),
            "test" => Some(Kind::Test),
            _ => None,
        },
        "npm" | "pnpm" | "yarn" => {
            let (word, rest) = subcommand(args, &["--prefix", "-C", "--dir"])?;
            let word = match word {
                "run" => subcommand(rest, &[])?.0,
                other => other,
            };
            match word {
                "t" => Some(Kind::Test),
                w if w.starts_with("test") => Some(Kind::Test),
                w if w.starts_with("build") => Some(Kind::Build),
                _ => None,
            }
        }
        "docker" | "podman" | "docker-buildx" => image_build(args).then_some(Kind::Build),
        // The plugin is run as `docker-compose compose <command>`, the standalone without it.
        "docker-compose" => {
            let args = args.strip_prefix(&["compose"]).unwrap_or(args);
            compose_build(args).then_some(Kind::Build)
        }
        "buildah" => {
            matches!(sub(&["--root", "--runroot"])?, "bud" | "build").then_some(Kind::Build)
        }
        "gate" => gate(args),
        "batcher" => matches!(
            sub(&[])?,
            "cut" | "attribute" | "path-attribute" | "rounds" | "rounds-local" | "rounds-forge"
        )
        .then_some(Kind::Round),
        "round-vm" => (sub(&[])? == "run").then_some(Kind::Round),
        "queue" => {
            let (word, rest) = subcommand(args, &[])?;
            (word == "round"
                && matches!(
                    subcommand(rest, &[])?.0,
                    "certify" | "land" | "stage" | "stage-test"
                ))
            .then_some(Kind::Round)
        }
        _ => None,
    }
}
