//! `release smoke-local <tree>`: what the cut's acceptance runs, from a working tree. The
//! tarball and the release files are made on the host; a testenv container builds the
//! executors from those files and runs the tarball's own `release smoke` with the current one.
//! A clean green run records the `smoke` local pass.

use super::{Cmd, Host, CONTAINER_BACKEND, USAGE};
use std::fs;
use std::path::{Path, PathBuf};
use system_paths::guest::{USER_DATA, WORKSPACE};

const CONTAINER: &str = "spira-smoke-local";
const HOSTDB_PORT: &str = "3307";
const BARE_PATH: &str = system_paths::SYSTEM_PATH;
/// The target `make release-bins` builds, whose directory `build-tarball.sh` packs.
const RELEASE_TARGET: &str = "x86_64-unknown-linux-gnu";

pub struct LocalArgs {
    pub tree: PathBuf,
    pub home_repo: String,
    pub work: PathBuf,
}

fn rust_channel(tree: &Path) -> Option<String> {
    let text = fs::read_to_string(tree.join("rust-toolchain.toml")).ok()?;
    text.lines().find_map(|l| {
        let v = l
            .trim()
            .strip_prefix("channel")?
            .trim_start()
            .strip_prefix('=')?
            .trim()
            .trim_matches('"');
        v.starts_with(|c: char| c.is_ascii_digit())
            .then(|| v.to_string())
    })
}

fn s(p: &Path) -> String {
    p.display().to_string()
}

fn testenv(args: &[&str]) -> Cmd {
    Cmd::new("testenv")
        .arg("container")
        .args(args.iter().copied())
}

fn exec_as(user: &str, script: &str, args: &[&str]) -> Cmd {
    testenv(&["exec", "--name", CONTAINER, "--user", user])
        .args(["bash", "-c", script, "_"])
        .args(args.iter().copied())
}

fn fail(msg: &str) -> u8 {
    eprintln!("smoke-local: {msg}");
    2
}

/// The inner run's exit code, 2 when the build or the container could not do its part. The
/// container is always brought down; `record` is called with the tree's HEAD only on a green run
/// of a clean tree.
pub fn run_local(h: &dyn Host, a: &LocalArgs, record: &dyn Fn(&str) -> Result<(), String>) -> u8 {
    let rc = build_and_run(h, a);
    h.run(&testenv(&["down", "--name", CONTAINER, "--volumes"]));
    if rc == 0 {
        let dirty = h.run(&Cmd::new("git").args([
            "-C",
            &s(&a.tree),
            "status",
            "--porcelain",
            "--untracked-files=no",
        ]));
        let head = h.run(&Cmd::new("git").args(["-C", &s(&a.tree), "rev-parse", "HEAD"]));
        if dirty.rc != 0 || head.rc != 0 {
            eprintln!("smoke-local: the pass was not recorded: cannot read the tree's git state");
        } else if !dirty.out.trim().is_empty() {
            eprintln!("smoke-local: the tree has uncommitted changes; the pass is not recorded");
        } else if let Err(e) = record(head.out.trim()) {
            eprintln!("smoke-local: the run passed but the pass could not be recorded: {e}");
        }
    }
    rc
}

fn build_and_run(h: &dyn Host, a: &LocalArgs) -> u8 {
    let tree = s(&a.tree);
    let Some(channel) = rust_channel(&a.tree) else {
        return fail(&format!(
            "{tree}/rust-toolchain.toml names no numeric channel"
        ));
    };
    let mut make = Cmd::new("make").args(["-C", &tree, "release-bins"]);
    let mut toolchain: Vec<(String, String)> = Vec::new();
    if h.on_path("rustup") {
        let inst = h.run(&Cmd::new("rustup").args([
            "toolchain",
            "install",
            &channel,
            "--profile",
            "minimal",
        ]));
        let got = h.run(
            &Cmd::new("rustc")
                .arg("--version")
                .env("RUSTUP_TOOLCHAIN", &channel),
        );
        if inst.rc != 0 || got.out.split_whitespace().nth(1) != Some(channel.as_str()) {
            return fail(&format!(
                "could not select Rust {channel}:\n{}{}",
                inst.text, got.text
            ));
        }
        toolchain.push(("RUSTUP_TOOLCHAIN".into(), channel.clone()));
        make = make.envs(&toolchain);
    }
    if h.show(&make) != 0 {
        return fail("workspace build failed");
    }
    let wd = s(&a.work);
    let files = format!("{wd}/release-files");
    let built = h.run(&Cmd::new("bash").args([
        &format!("{tree}/spira/build-tarball.sh"),
        "build",
        "--workspace",
        &tree,
        "--target",
        RELEASE_TARGET,
        "--output",
        &files,
        "--repo-name",
        &a.home_repo,
    ]));
    let tarball = built.out.lines().last().unwrap_or("").trim().to_string();
    if built.rc != 0 || tarball.is_empty() {
        return fail(&format!("build-tarball.sh failed:\n{}", built.text));
    }
    let stem = Path::new(&tarball)
        .file_name()
        .map(|n| n.to_string_lossy().trim_end_matches(".tar.gz").to_string())
        .unwrap_or_default();

    let sha = h.run(&Cmd::new("git").args(["-C", &tree, "rev-parse", "HEAD"]));
    if sha.rc != 0 {
        return fail(&format!("cannot read the tree's HEAD:\n{}", sha.text));
    }
    let release_files = format!("{tree}/spira/release-files.sh");
    let made = h.show(
        &Cmd::new("bash")
            .args([&release_files, "make", "--workspace", &tree])
            .args(["--tarball", &tarball, "--version", &stem])
            .args(["--commit", sha.out.trim(), "--out", &files])
            .envs(&toolchain),
    );
    if made != 0 {
        return fail("the release files could not be made");
    }
    let tags = h.run(&Cmd::new("git").args(["-C", &tree, "tag", "--list"]));
    let prev = h.run(
        &Cmd::new("bash")
            .args([&format!("{tree}/spira/release-order.sh"), "latest"])
            .stdin(tags.out.clone()),
    );
    if tags.rc != 0 || prev.rc != 0 {
        return fail(&format!(
            "cannot name the previous release:\n{}{}",
            tags.text, prev.text
        ));
    }

    let tarball_name = format!("{stem}.tar.gz");
    let ex = format!("{wd}/extract");
    let _ = fs::create_dir_all(&ex);
    let members = [
        format!("{stem}/bin/release"),
        format!("{stem}/spira/claude-plugins/managed-settings.json"),
        format!("{stem}/spira/acceptance-claude-stub.sh"),
    ];
    let untar = h.run(
        &Cmd::new("tar")
            .args(["-xzf", &tarball, "-C", &ex])
            .args(members.iter().cloned()),
    );
    if untar.rc != 0 {
        return fail(&format!(
            "could not take {} out of the tarball:\n{}",
            members.join(", "),
            untar.text
        ));
    }

    h.run(&testenv(&["down", "--name", CONTAINER, "--volumes"]));
    if h.show(&testenv(&[
        "up",
        "--name",
        CONTAINER,
        "--checkout",
        &tree,
        "--state-volume",
        "--nested-containers",
    ])) != 0
    {
        return fail("container did not come up");
    }
    let stage = system_paths::TMP;
    let cp = |from: &str, to: &str| {
        h.run(&Cmd::new("podman").args(["cp", from, &format!("{CONTAINER}:{stage}/{to}")]))
    };
    let copied = [
        cp(&format!("{ex}/{}", members[1]), "managed-settings.json"),
        cp(&format!("{ex}/{}", members[2]), "claude-stub.sh"),
        cp(&tarball, &tarball_name),
        cp(&format!("{ex}/{}", members[0]), "release"),
        cp(&files, "release-files"),
    ];
    if let Some(bad) = copied.iter().find(|o| o.rc != 0) {
        return fail(&format!("could not copy into the container:\n{}", bad.text));
    }
    let root = h.run(&exec_as(
        "root",
        "set -e; install -D -m 0644 \"$1/managed-settings.json\" /etc/claude-code/managed-settings.json; install -m 0755 \"$1/claude-stub.sh\" /usr/local/bin/claude; chmod 0755 \"$1/release\"; chmod -R a+rX \"$1/release-files\"; chown spirauser:spirauser \"$2\"",
        &[stage, USER_DATA],
    ));
    if root.rc != 0 {
        return fail(&format!(
            "could not give the container a claude client and its managed settings:\n{}",
            root.text
        ));
    }
    let reach = h.run(&testenv(&["exec", "--name", CONTAINER]).args([
        "bash",
        "-c",
        "timeout 3 bash -c 'exec 3<>/dev/tcp/127.0.0.1/$1' 2>/dev/null; [ \"$?\" -ne 0 ]",
        "_",
        HOSTDB_PORT,
    ]));
    if reach.rc != 0 {
        return fail(&format!("the container can connect to 127.0.0.1:{HOSTDB_PORT} — the host database is reachable; refusing to run"));
    }
    let provided = h.run(&exec_as(
        "spirauser",
        PROBE_SCRIPT,
        &[BARE_PATH, CONTAINER_BACKEND],
    ));
    if provided.rc != 0 {
        return fail(provided.text.trim_end());
    }
    let executors = format!("{USER_DATA}/executor-build");
    let built = h.show(&exec_as(
        "spirauser",
        EXECUTOR_SCRIPT,
        &[
            WORKSPACE,
            &format!("{stage}/release-files"),
            &executors,
            prev.out.trim(),
        ],
    ));
    if built != 0 {
        return fail("an executor did not build and pass against the release files");
    }
    u8::try_from(h.show(&exec_as(
        "spirauser",
        RUN_SCRIPT,
        &[
            &format!("{stage}/{tarball_name}"),
            BARE_PATH,
            &format!("{stage}/release"),
            &format!("{executors}/linux-executor"),
        ],
    )))
    .unwrap_or(1)
}

/// What the inner smoke cannot do without, asked on the PATH it is given: `$1` is that PATH,
/// `$2` the declared container client, whose `info` fails where it cannot make a user namespace.
const PROBE_SCRIPT: &str = r#"set -uo pipefail
for probe in "nix --version" "$2 info"; do
    out="$(env -i HOME="$HOME" XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-}" PATH="$1" $probe 2>&1)" && continue
    printf 'the container cannot provide %s: `%s` failed: %s\n' "${probe%% *}" "$probe" "$out" >&2
    exit 1
done
"#;

/// `$1` the checkout, `$2` the release files, `$3` a work directory, `$4` the previous release's
/// tag. The checkout is owned by another uid than the one that reads it.
const EXECUTOR_SCRIPT: &str = r#"set -uo pipefail
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=safe.directory GIT_CONFIG_VALUE_0='*'
cd "$1" || exit 1
bash spira/release-files.sh verify --dir "$2" || exit 1
out="$(bash spira/release-files.sh executor --from examples/linux-executor --files "$2" --work "$3/independent")" || exit 1
printf '%s\n' "$out"
bash spira/release-files.sh prev-executor --prev "$4" --tree . --files "$2" --work "$3/previous" || exit 1
cp "$(printf '%s\n' "$out" | sed -n 's/^executor: //p')" "$3/linux-executor"
"#;

pub(super) const RUN_SCRIPT: &str = r#"set -uo pipefail
cd "$HOME"
exec env -i HOME="$HOME" USER="${USER:-spirauser}" LANG="${LANG:-C.UTF-8}" PATH="$2" \
    XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-}" DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-}" \
    "$3" smoke --tarball "$1" --executor "$4"
"#;

/// `release smoke-local <tree>`.
pub fn local_main(argv: &[String]) -> u8 {
    let [tree] = argv else {
        eprintln!("release smoke-local: needs exactly one <tree>\n{USAGE}");
        return 2;
    };
    let tree = match fs::canonicalize(tree) {
        Ok(t) if t.join("spira/build-tarball.sh").is_file() => t,
        _ => {
            eprintln!("release smoke-local: {tree} does not look like a spira checkout (no spira/build-tarball.sh)");
            return 2;
        }
    };
    let home_repo = match spira_config::process::cfg("SPIRA_HOME_REPO") {
        Ok(r) if !r.trim().is_empty() => r.trim().to_string(),
        _ => return fail("SPIRA_HOME_REPO does not resolve"),
    };
    let run_dir = match spira_config::process::cfg("SPIRA_RUN") {
        Ok(r) if !r.trim().is_empty() => PathBuf::from(r.trim()),
        _ => return fail("SPIRA_RUN does not resolve"),
    };
    let work = std::env::temp_dir().join(format!(
        "release-smoke-local-{}-{}",
        std::process::id(),
        crate::fsutil::now_secs()
    ));
    if let Err(e) = fs::create_dir_all(&work) {
        return fail(&format!("cannot make {}: {e}", work.display()));
    }
    let record = |sha: &str| {
        let now = crate::fsutil::now_secs().to_string();
        spira_config::local_pass::record(
            &run_dir,
            spira_config::local_pass::Kind::Smoke,
            sha,
            &format!("release smoke-local {}", tree.display()),
            &now,
        )
    };
    let code = run_local(
        &super::RealHost,
        &LocalArgs {
            tree: tree.clone(),
            home_repo,
            work: work.clone(),
        },
        &record,
    );
    let _ = fs::remove_dir_all(&work);
    code
}
