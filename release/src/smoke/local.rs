//! `release smoke-local <tree>`: build the tree's tarball on the host, run the tarball's own
//! `release smoke` inside a testenv container, and record the `smoke` local pass on a clean
//! green run.

use super::{Cmd, Host, USAGE};
use std::fs;
use std::path::{Path, PathBuf};

const CONTAINER: &str = "spira-smoke-local";
const HOSTDB_PORT: &str = "3307";
const BARE_PATH: &str = system_paths::SYSTEM_PATH;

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
    let mut make = Cmd::new("make").args(["-C", &tree, "build"]);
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
        make = make.env("RUSTUP_TOOLCHAIN", &channel);
    }
    if h.show(&make) != 0 {
        return fail("workspace build failed");
    }
    let wd = s(&a.work);
    let built = h.run(&Cmd::new("bash").args([
        &format!("{tree}/spira/build-tarball.sh"),
        "build",
        "--workspace",
        &tree,
        "--output",
        &wd,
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
    ];
    if let Some(bad) = copied.iter().find(|o| o.rc != 0) {
        return fail(&format!("could not copy into the container:\n{}", bad.text));
    }
    let root = h.run(&exec_as(
        "root",
        "set -e; install -D -m 0644 \"$1/managed-settings.json\" /etc/claude-code/managed-settings.json; install -m 0755 \"$1/claude-stub.sh\" /usr/local/bin/claude; chmod 0755 \"$1/release\"; chown spirauser:spirauser \"$2\"",
        &[stage, system_paths::guest::USER_DATA],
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
    u8::try_from(h.show(&exec_as(
        "spirauser",
        RUN_SCRIPT,
        &[
            &format!("{stage}/{tarball_name}"),
            BARE_PATH,
            &format!("{stage}/release"),
        ],
    )))
    .unwrap_or(1)
}

const RUN_SCRIPT: &str = r#"set -uo pipefail
cd "$HOME"
mkdir -p "$HOME/al-stubs"
cat > "$HOME/al-stubs/tailscale" <<'STUB'
#!/bin/sh
case "$1 $2" in
"ip -4") echo 100.64.0.1 ;;
"status --json") echo '{"Self":{"DNSName":"smoke.tail0.ts.net."}}' ;;
"debug prefs") echo '{}' ;;
*) case "$1" in
   cert) echo "Access denied: cert access denied; use 'sudo tailscale set --operator=spirauser' to not require root" >&2; exit 1 ;;
   *) exit 1 ;;
   esac ;;
esac
STUB
chmod +x "$HOME/al-stubs/tailscale"
exec env -i HOME="$HOME" USER="${USER:-spirauser}" LANG="${LANG:-C.UTF-8}" PATH="$2:$HOME/al-stubs" \
    XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-}" DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-}" \
    "$3" smoke --tarball "$1"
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
