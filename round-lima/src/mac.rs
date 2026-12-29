//! The Mac's side: the VM is up before anything is asked of it, and a verb's words, files and
//! commits are carried to `round-lima guest` in it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use round_vm::executor::UNREACHABLE;
use round_vm::procs::FileLock;
use round_vm::run::shell_quote;

use crate::args::Args;
use crate::guest;

const VM: &str = "spira-round";
const DEFINITION: &str = include_str!("../vm.yaml");
/// What `ssh` itself exits with when it reached nothing; no pass ends with it.
const NO_CONNECTION: i32 = 255;
/// Where the round image's recipe records which recipe made it.
const RECIPE_RECORD: &str = "spira-round-recipe-sha";
const SETUP_FIRST: &str = "run `round-lima setup --tree <a checkout of Spira>`";

enum Vm {
    Up,
    Stopped,
    Absent,
}

pub fn verb(verb: &str, words: &[String]) -> Result<i32, String> {
    let args = Args::parse(words)?;
    if verb == "setup" {
        return setup(
            Path::new(args.need("tree")?),
            args.get("rev").unwrap_or("HEAD"),
        );
    }
    let round = args.name("round")?;
    if let Err(why) = bring_up() {
        eprintln!("round-lima: {why}");
        return Ok(UNREACHABLE);
    }
    match verb {
        "prepare" => prepare(
            round,
            args.name("name")?,
            Path::new(args.need("tree")?),
            args.need("commit")?,
        ),
        "fetch" => fetch(round, args.need("path")?, Path::new(args.need("into")?)),
        "fixtures" => fixtures(round, Path::new(args.need("dir")?)),
        "image" => guest(&["image", "--round", round, "--tag", args.need("tag")?]),
        "attr" => guest(&["attr", "--round", round, "--name", args.name("name")?]),
        "driver" | "clear" | "run" | "start" | "status" | "ack" | "stop" | "release" => {
            guest(&[verb, "--round", round])
        }
        other => Err(format!("unknown verb {other:?}\n{}", crate::USAGE)),
    }
}

fn lima_home() -> Result<PathBuf, String> {
    match std::env::var_os("LIMA_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => Ok(dir.into()),
        None => std::env::var_os("HOME")
            .map(|h| Path::new(&h).join(".lima"))
            .ok_or_else(|| "neither LIMA_HOME nor HOME is set".into()),
    }
}

fn output(cmd: &mut Command) -> Result<Output, String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    cmd.output().map_err(|e| format!("{program}: {e}"))
}

fn succeed(cmd: &mut Command, what: &str) -> Result<(), String> {
    match cmd.status() {
        Ok(st) if st.success() => Ok(()),
        Ok(st) => Err(format!("{what} failed ({st})")),
        Err(e) => Err(format!("{what}: {e}")),
    }
}

fn state_of(listing: &str) -> Vm {
    let found = listing
        .lines()
        .filter_map(|l| l.split_once(' '))
        .find(|(name, _)| *name == VM);
    match found {
        None => Vm::Absent,
        Some((_, "Running")) => Vm::Up,
        Some(_) => Vm::Stopped,
    }
}

fn state() -> Result<Vm, String> {
    let o = output(Command::new("limactl").args(["list", "--format", "{{.Name}} {{.Status}}"]))?;
    if !o.status.success() {
        return Err(format!(
            "limactl list: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(state_of(&String::from_utf8_lossy(&o.stdout)))
}

/// Two verbs may ask at once; the second waits for the first's start and finds the VM up.
fn bring_up() -> Result<(), String> {
    if matches!(state()?, Vm::Up) {
        return Ok(());
    }
    let _lock = FileLock::exclusive(&lima_home()?.join(format!("{VM}.start.lock")))?;
    match state()? {
        Vm::Up => Ok(()),
        Vm::Absent => Err(format!("this Mac has no VM named {VM}; {SETUP_FIRST}")),
        Vm::Stopped => succeed(
            Command::new("limactl")
                .args(["start", "--tty=false", VM])
                .stdout(Stdio::null()),
            "starting the VM",
        ),
    }
}

fn ssh_config() -> Result<PathBuf, String> {
    Ok(lima_home()?.join(VM).join("ssh.config"))
}

fn address() -> String {
    format!("lima-{VM}")
}

/// The words as root's command line in the VM; `ssh` hands the far shell one string.
fn as_root(words: &[&str]) -> String {
    let quoted: Vec<String> = words.iter().map(|w| shell_quote(w)).collect();
    format!("sudo -H {}", quoted.join(" "))
}

fn root(words: &[&str]) -> Result<Command, String> {
    let mut c = Command::new("ssh");
    c.arg("-F")
        .arg(ssh_config()?)
        .args(["-T", "-o", "BatchMode=yes", &address()])
        .arg(as_root(words));
    Ok(c)
}

fn guest_command(words: &[&str]) -> Result<Command, String> {
    let program = guest::installed("round-lima");
    let program = program.to_string_lossy();
    root(&[&[&*program, "guest"], words].concat())
}

fn reached(rc: Option<i32>) -> i32 {
    match rc {
        Some(NO_CONNECTION) | None => UNREACHABLE,
        Some(rc) => rc,
    }
}

fn guest(words: &[&str]) -> Result<i32, String> {
    let st = guest_command(words)?
        .status()
        .map_err(|e| format!("ssh: {e}"))?;
    Ok(reached(st.code()))
}

fn in_vm(rel: &str) -> String {
    let dir = Path::new(system_paths::ROOT_HOME).join(guest::DIR);
    dir.join(rel).display().to_string()
}

fn push(tree: &Path, refs: &[String]) -> Result<Output, String> {
    let ssh = format!("ssh -F {}", shell_quote(&ssh_config()?.to_string_lossy()));
    output(
        Command::new("git")
            .env("GIT_SSH_COMMAND", ssh)
            .arg("-C")
            .arg(tree)
            // outside-door: into this run's own VM.
            .args(["push", "-q", "--force", "--no-verify"])
            .arg("--receive-pack=sudo -H git-receive-pack")
            .arg(format!("{}:{}", address(), in_vm("store.git")))
            .args(refs),
    )
}

fn prepare(round: &str, name: &str, tree: &Path, commit: &str) -> Result<i32, String> {
    let refs = [
        format!("{commit}:{}", guest::pushed(round, name)),
        format!("refs/tags/*:{}/*", guest::pushed_tags(round, name)),
    ];
    let pushed = push(tree, &refs)?;
    if !pushed.status.success() {
        eprint!("{}", String::from_utf8_lossy(&pushed.stderr));
        // git reports a lost connection and a bad commit alike, so the VM itself is asked.
        let there = root(&["true"])?
            .stdin(Stdio::null())
            .status()
            .map_err(|e| format!("ssh: {e}"))?;
        return Ok(if there.success() { 1 } else { UNREACHABLE });
    }
    guest(&["checkout", "--round", round, "--name", name])
}

fn fetch(round: &str, rel: &str, into: &Path) -> Result<i32, String> {
    let mut far = guest_command(&["fetch", "--round", round, "--path", rel])?
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("ssh: {e}"))?;
    let stream = far.stdout.take().ok_or("ssh gave no output to read")?;
    let near = Command::new("tar")
        .args(["-x", "-C"])
        .arg(into)
        .stdin(stream)
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("tar: {e}"))?;
    let rc = reached(far.wait().map_err(|e| format!("ssh: {e}"))?.code());
    if rc == 0 && !near.status.success() {
        eprint!("{}", String::from_utf8_lossy(&near.stderr));
        return Ok(1);
    }
    Ok(rc)
}

/// A Mac's tar adds its own `._` files and headers unless told not to.
fn pack(dir: &Path) -> Result<std::process::Child, String> {
    Command::new("tar")
        .env("COPYFILE_DISABLE", "1")
        .args(["-c", "-C"])
        .arg(dir)
        .arg(".")
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("tar: {e}"))
}

fn fixtures(round: &str, dir: &Path) -> Result<i32, String> {
    let mut packed = pack(dir)?;
    let stream = packed.stdout.take().ok_or("tar gave no output to read")?;
    let st = guest_command(&["fixtures", "--round", round])?
        .stdin(stream)
        .status()
        .map_err(|e| format!("ssh: {e}"))?;
    let whole = packed.wait().is_ok_and(|s| s.success());
    match reached(st.code()) {
        0 if !whole => Err(format!("tar could not read {}", dir.display())),
        rc => Ok(rc),
    }
}

/// Makes the VM what `rev` of `tree` needs: the VM itself, the round image's recipe when it is not
/// the one that made it, and the driver of that release.
fn setup(tree: &Path, rev: &str) -> Result<i32, String> {
    let said = output(Command::new("git").arg("-C").arg(tree).args([
        "rev-parse",
        "--verify",
        &format!("{rev}^{{commit}}"),
    ]))?;
    if !said.status.success() {
        return Err(format!("{rev} names no commit in {}", tree.display()));
    }
    let commit = String::from_utf8_lossy(&said.stdout).trim().to_string();
    if matches!(state()?, Vm::Absent) {
        create()?;
    }
    bring_up()?;
    let scratch = round_vm::procs::scratch_dir("round-lima-setup");
    let done = (|| {
        unpack(tree, &commit, &scratch)?;
        machine_settings()?;
        recipe(&scratch)?;
        driver(tree, &commit, &scratch)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    done.map(|()| 0)
}

fn create() -> Result<(), String> {
    use std::io::Write;
    let mut child = Command::new("limactl")
        .args(["create", "--tty=false", "--name", VM, "-"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("limactl: {e}"))?;
    let given = child
        .stdin
        .take()
        .map(|mut s| s.write_all(DEFINITION.as_bytes()));
    let made = child.wait().is_ok_and(|s| s.success());
    if made && matches!(given, Some(Ok(()))) {
        Ok(())
    } else {
        Err("limactl did not make the VM".into())
    }
}

/// `commit` of `tree` as plain files, for the recipe's own hash and for the VM.
fn unpack(tree: &Path, commit: &str, into: &Path) -> Result<(), String> {
    let mut archive = Command::new("git")
        .arg("-C")
        .arg(tree)
        .args(["archive", commit])
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("git: {e}"))?;
    let stream = archive.stdout.take().ok_or("git gave no output to read")?;
    succeed(
        Command::new("tar")
            .args(["-x", "-C"])
            .arg(into)
            .stdin(stream),
        "unpacking the tree",
    )?;
    match archive.wait() {
        Ok(s) if s.success() => Ok(()),
        _ => Err(format!("git archive {commit} failed")),
    }
}

fn recipe(files: &Path) -> Result<(), String> {
    use round_vm::recipe::{sha_of_tree, tree_channel, tree_components};
    let wanted = sha_of_tree(files)?;
    let record = Path::new(system_paths::ETC).join(RECIPE_RECORD);
    let have = output(root(&["cat", &record.to_string_lossy()])?.stdin(Stdio::null()))?;
    if reached(have.status.code()) == UNREACHABLE {
        return Err(format!(
            "the VM does not answer: {}",
            String::from_utf8_lossy(&have.stderr).trim()
        ));
    }
    if have.status.success() && String::from_utf8_lossy(&have.stdout).trim() == wanted {
        eprintln!("round-lima: the VM already holds recipe {wanted}");
        return Ok(());
    }
    eprintln!("round-lima: running the round image's recipe {wanted} in the VM");
    let dir = in_vm("recipe-tree");
    succeed(
        &mut root(&["mkdir", "-p", &dir])?,
        "making the recipe's directory",
    )?;
    let mut packed = pack(files)?;
    let stream = packed.stdout.take().ok_or("tar gave no output to read")?;
    succeed(
        root(&["tar", "-x", "--no-same-owner", "-C", &dir])?.stdin(stream),
        "sending the tree",
    )?;
    let _ = packed.wait();
    let command = round_vm::template::setup_command(
        &dir,
        "",
        &tree_channel(files).unwrap_or_default(),
        &cargo_home(),
        &wanted,
        &tree_components(files).join(" "),
    );
    succeed(
        root(&["bash", "-c", &command])?.stdin(Stdio::null()),
        "the round image's recipe",
    )
}

fn cargo_home() -> String {
    let home = Path::new(system_paths::ROOT_HOME).join(".cargo");
    home.display().to_string()
}

/// The programs a pass is run by, built in the VM from the same commit as the controller's.
fn driver(tree: &Path, commit: &str, files: &Path) -> Result<(), String> {
    let (store, src) = (in_vm("store.git"), in_vm("src"));
    let quiet = |words: &[&str], what: &str| succeed(root(words)?.stdin(Stdio::null()), what);
    quiet(
        &["git", "init", "-q", "--bare", &store],
        "making the VM's store",
    )?;
    let pushed = push(tree, &[format!("{commit}:refs/driver/src")])?;
    if !pushed.status.success() {
        return Err(format!(
            "sending {commit}: {}",
            String::from_utf8_lossy(&pushed.stderr).trim()
        ));
    }
    quiet(&["git", "init", "-q", &src], "making the driver's checkout")?;
    quiet(
        &["git", "-C", &src, "fetch", "-q", &store, "refs/driver/src"],
        "reading the driver's source",
    )?;
    quiet(
        &[
            "git",
            "-C",
            &src,
            "checkout",
            "-q",
            "--force",
            "--detach",
            "FETCH_HEAD",
        ],
        "checking the driver's source out",
    )?;
    let path = format!(
        "PATH={}/bin:{}/spira-env/bin:{}",
        cargo_home(),
        system_paths::ROOT_HOME,
        system_paths::LOGIN_PATH
    );
    let mut words = vec![
        "env",
        "-C",
        &src,
        &path,
        "cargo",
        "build",
        "-q",
        "--release",
    ];
    for package in ["round-vm", "round-lima", "spira-config"] {
        words.extend(["-p", package]);
    }
    eprintln!("round-lima: building the driver of {commit}");
    quiet(&words, "building the driver")?;
    for program in ["round-vm", "round-lima", "spira-config"] {
        let built = format!("{src}/target/release/{program}");
        let to = guest::installed(program).to_string_lossy().into_owned();
        // `install` replaces the file, so a pass that is running keeps the program it started with.
        quiet(
            &["install", "-D", "-m", "755", &built, &to],
            "installing the driver",
        )?;
    }
    let own = files.join("vm.toml");
    std::fs::write(&own, vm_config()).map_err(|e| format!("{}: {e}", own.display()))?;
    write(&own, "vm.toml")?;
    images(&src)?;
    answers()
}

/// A round's checks start the metrics programs from the images their tree names, and pull nothing.
fn images(src: &str) -> Result<(), String> {
    let script = format!(
        "for i in $(sed -n 's/^[A-Z]*_IMAGE=//p' {src}/spira/metrics/stack.env); do \
         podman image exists $i || podman pull -q $i || exit; done"
    );
    succeed(
        root(&["sh", "-c", &script])?.stdin(Stdio::null()),
        "fetching the metrics images",
    )
}

/// Ubuntu keeps an unprivileged `bwrap` from mounting, and a pass on an executor, unlike one on a
/// machine of the pool, never lifts that itself. Docker, which the recipe installs, drops every
/// other container's forwarded traffic when it is the one that turns forwarding on.
const KERNEL: [&str; 2] = [
    "kernel.apparmor_restrict_unprivileged_userns=0",
    "net.ipv4.ip_forward=1",
];

/// The VM calls its disk a spinning one, whatever the Mac's is, and a check builds on none.
const DISK: &str = r#"KERNEL=="vd*", SUBSYSTEM=="block", ATTR{queue/rotational}="0""#;

fn machine_settings() -> Result<(), String> {
    let etc = Path::new(system_paths::ETC);
    let file = etc.join("sysctl.d/60-spira-round.conf");
    let rule = etc.join("udev/rules.d/60-spira-round.rules");
    let (file, rule) = (file.display(), rule.display());
    let home = system_paths::ROOT_HOME;
    // The tests' Docker runs as a user of its own and mounts folders of the pass, which are under it.
    let script = format!(
        "chmod 0711 {home} && printf '%s\\n' {} > {file} && sysctl -q -p {file} && printf '%s\\n' '{DISK}' > {rule} && \
         udevadm control --reload && udevadm trigger --settle --subsystem-match=block",
        KERNEL.join(" ")
    );
    succeed(
        root(&["sh", "-c", &script])?.stdin(Stdio::null()),
        "setting the VM up",
    )
}

fn write(from: &Path, name: &str) -> Result<(), String> {
    let file = std::fs::File::open(from).map_err(|e| format!("{}: {e}", from.display()))?;
    let to = in_vm(name);
    let script = format!("cat > {to}.part && mv {to}.part {to}");
    succeed(
        root(&["sh", "-c", &script])?.stdin(file),
        &format!("writing {to}"),
    )
}

/// The worker answers for an image only once its configuration and its container store both do.
fn answers() -> Result<(), String> {
    let asked = output(
        guest_command(&["image", "--round", "setup", "--tag", "none"])?.stdin(Stdio::null()),
    )?;
    if asked.status.success() {
        return Ok(());
    }
    Err(format!(
        "the VM's worker does not answer: {}",
        String::from_utf8_lossy(&asked.stderr).trim()
    ))
}

/// The keys the worker reads that must name this VM, over the tree's complete fixture document.
fn vm_config() -> String {
    let socket = Path::new(system_paths::VAR_LIB).join("spira-docker/sock/spira-test-docker.sock");
    format!(
        "[spira]\nrun = {:?}\nreleases = {:?}\npath = {:?}\ncontainer_backend = \"podman\"\n\
         test_docker_socket = {:?}\nround_vm_host_addr = \"127.0.0.1\"\nround_vm_resume_url = \"\"\n\
         round_vm_resume_credentials = \"\"\n",
        in_vm("run"),
        in_vm("releases"),
        format!("{}/bin", cargo_home()),
        socket.display().to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tnzwotm)]
    #[test]
    fn a_vm_is_found_by_its_whole_name() {
        assert!(matches!(state_of(""), Vm::Absent));
        assert!(matches!(state_of("spira-round-2 Running\n"), Vm::Absent));
        assert!(matches!(
            state_of("other Running\nspira-round Stopped\n"),
            Vm::Stopped
        ));
        assert!(matches!(state_of("spira-round Running\n"), Vm::Up));
    }

    #[test_id(t8gx8ks)]
    #[test]
    fn a_word_reaches_the_far_shell_as_one_word() {
        assert_eq!(as_root(&["a b", "c'd"]), r"sudo -H 'a b' 'c'\''d'");
    }

    #[test_id(tru17xd)]
    #[test]
    fn only_a_lost_connection_is_unreachable() {
        assert_eq!(reached(Some(255)), UNREACHABLE);
        assert_eq!(reached(None), UNREACHABLE);
        for rc in [0, 1, 2, 3, 66] {
            assert_eq!(reached(Some(rc)), rc);
        }
    }

    #[test_id(tt1whsh)]
    #[test]
    fn the_vm_shares_no_directory_and_no_port_with_the_mac() {
        assert!(DEFINITION.contains("\nmounts: []\n"));
        assert!(
            DEFINITION.contains("guestPortRange: [1, 65535]")
                && DEFINITION.contains("ignore: true")
        );
    }
}
