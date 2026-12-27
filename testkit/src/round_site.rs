//! A round executor's site for tests: an adapter that delegates `run`, `start`, `attr` and `image`
//! to the stock `round-vm worker`, gives each `--round` name a pass home of its own and drops it on
//! `ack`, and the external tools a round runs there (`cargo`, `nix`, the container engine, `rustc`,
//! `sccache`, `bwrap`) as stand-ins on the pass's `PATH`. The round's own tools (`release`,
//! `spira-config`, `testenv`, `spira-lint`) are what the stand-in `cargo` leaves in `target/`.
//!
//! A tree's files tell the stand-ins what it does: `BREAKS` makes `cargo build` fail, `BREAKS-RERUN`
//! only in the clone of an attribution rerun, `RED` makes its tests and lint report red.

use std::path::{Path, PathBuf};

const ADAPTER: &str = r#"#!/bin/sh
EX=@EX@
RV=@RV@
verb=$1; shift
while [ $# -gt 0 ]; do
  case $1 in --*) eval "a_$(echo "${1#--}" | tr - _)=\$2"; shift 2 ;; *) shift ;; esac
done
echo "$verb $a_name $a_round" >> "$EX/calls"
[ -e "$EX/down-$verb" ] && { echo "no route to the executor" >&2; exit 69; }
export SPIRA_TOML="$EX/config.toml" SPIRA_HOME=@SPIRA_HOME@
export PATH="$EX/cargo/bin:@PATH@"
home="$EX/homes/$a_round"
case $verb in
driver) "$RV" driver ;;
image) "$RV" worker image --tag "$a_tag" ;;
prepare)
  rm -rf "$EX/trees/$a_name"; mkdir -p "$EX/trees"
  git clone -q "$a_tree" "$EX/trees/$a_name" && git -C "$EX/trees/$a_name" checkout -q --detach "$a_commit" || exit 1 ;;
clear) ;;
run)
  base=; [ -d "$EX/trees/base" ] && base="--base $EX/trees/base"
  mkdir -p "$EX/cargo"
  cat > "$EX/last-job.json"
  "$RV" worker batch --checkout "$EX/trees/round" $base --home "$home" --cargo-home "$EX/cargo" < "$EX/last-job.json"
  exit $? ;;
attr)
  "$RV" worker attr --checkout "$EX/trees/$a_name" --home "$home" 2>>"$EX/attr.err"
  exit $? ;;
fetch)
  src="$home/$a_path"
  [ -e "$src" ] || exit 66
  case $a_path in */) cp -r "$src". "$a_into/" ;; *) cp "$src" "$a_into/" ;; esac ;;
ack) rm -rf "$home" ;;
release) rm -rf "$EX/trees" ;;
esac
exit 0
"#;

const CARGO: &str = r#"#!/bin/bash
EX=@EX@
echo "$PWD ${CARGO_TARGET_DIR:-} $*" >> "$EX/cargo.log"
sub=$1; shift
tree=$(git rev-parse --show-toplevel 2>/dev/null || pwd)
case $sub in
metadata) echo '{}' ;;
build)
  [ ! -e "$tree/BREAKS" ] || { echo "error: could not compile: $tree carries BREAKS" >&2; exit 101; }
  case $tree in */attr/*) [ ! -e "$tree/BREAKS-RERUN" ] || { echo "error: could not compile: $tree carries BREAKS-RERUN" >&2; exit 101; } ;; esac
  profile=debug
  case " $* " in *" --profile release "*|*" --release "*) profile=release ;; *" --profile unittest "*) profile=unittest ;; esac
  out=${CARGO_TARGET_DIR:-$tree/target}/$profile
  mkdir -p "$out"
  for b in release spira-config testenv spira-lint; do cp "$EX/stubs/$b" "$out/$b"; done ;;
nextest|test)
  case " $* " in *" --no-run "*) echo "  Executable unittests src/lib.rs (target/unittest/deps/unit-0123456789abcdef)"; exit 0 ;; esac
  echo "tests $(git -C "$tree" rev-parse HEAD) tests" >> "$EX/tested.log"
  [ ! -e "$tree/RED" ] || { echo "test x ... FAILED"; exit 100; } ;;
esac
exit 0
"#;

const TESTENV: &str = r#"#!/bin/bash
EX=@EX@
case $1 in
container)
  case $2 in tag) cat "$EX/tag" ;; probe) echo up ;; esac
  case " $* " in *" bwrap "*) [ ! -e "$EX/fail-bwrap" ] || { echo "bwrap: No permissions to create new namespace" >&2; exit 1; } ;; esac
  exit 0 ;;
test-bins) exit 0 ;;
esac
kind=""; suites=""; args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  case ${args[i]} in
    --artifacts) kind=artifacts ;;
    --profile) kind=${args[i+1]} ;;
    --suites) suites=${args[i+1]} ;;
  esac
done
last=${args[${#args[@]}-1]}
if [ -d "$last" ]; then tree=$last; else tree=$PWD; fi
echo "$suites $(git -C "$tree" rev-parse HEAD) ${kind:-round}" >> "$EX/tested.log"
mkdir -p "$SPIRA_BATCH_RESULTS"
echo "tree=$(git -C "$tree" rev-parse 'HEAD^{tree}')" > "$SPIRA_BATCH_RESULTS/batch.meta"
if [ -e "$tree/RED" ]; then
  echo "red 1 0 - - - 1" > "$SPIRA_BATCH_RESULTS/${suites%%,*}.result"; exit 1
fi
echo "ok 1 0 - - - 0" > "$SPIRA_BATCH_RESULTS/${suites%%,*}.result"
exit 0
"#;

const SPIRA_LINT: &str = r#"#!/bin/bash
EX=@EX@
for a; do [ "$prev" = --root ] && root=$a; prev=$a; done
echo "lint $(git -C "$root" rev-parse HEAD) lint" >> "$EX/tested.log"
[ ! -e "$root/RED" ] || { echo "spira-lint: the tree is red" >&2; exit 1; }
exit 0
"#;

const SPIRA_CONFIG: &str = r#"#!/bin/bash
case $1 in
get)
  key=${2#spira.}; found=""
  IFS=: read -ra layers <<< "${SPIRA_TOML:-}"
  for f in "${layers[@]}"; do
    line=$(grep -E "^$key = " "$f" 2>/dev/null | tail -n1) || true
    [ -z "$line" ] || found=${line#"$key = "}
  done
  [ -n "$found" ] || exit 1
  found=${found%% #*}
  case $found in \"*\") found=${found#\"}; found=${found%\"} ;; esac
  echo "$found" ;;
esac
exit 0
"#;

const RELEASE: &str = r#"#!/bin/bash
case $1 in
config-stage) echo "${SPIRA_TOML:-}" ;;
build)
  sha=$2; shift 2
  while [ $# -gt 0 ]; do case $1 in --releases) releases=$2; shift 2 ;; *) shift ;; esac; done
  mkdir -p "$releases/$sha/bin" "$releases/$sha/spira"
  cp "$(dirname "$0")"/* "$releases/$sha/bin/"
  echo "$sha" ;;
esac
exit 0
"#;

const NIX: &str = r#"#!/bin/bash
EX=@EX@
[ ! -e "$EX/fail-nix" ] || { echo "nix: the build of the spira-env fails here" >&2; exit 1; }
while [ $# -gt 0 ]; do case $1 in -o) link=$2; shift 2 ;; *) shift ;; esac; done
mkdir -p "$link-store/bin" && ln -sfn "$link-store" "$link"
printf '#!/bin/sh\necho dolt version stand-in\n' > "$link-store/bin/dolt" && chmod +x "$link-store/bin/dolt"
# Before the machine's own rustup, which some have and which would ask the network for a toolchain.
printf '#!/bin/sh\nprintf "%%s\\n" clippy rustfmt\n' > "$link-store/bin/rustup" && chmod +x "$link-store/bin/rustup"
exit 0
"#;

const ENGINE: &str = r#"#!/bin/bash
EX=@EX@
name=@NAME@
echo "$name $*" >> "$EX/engine.log"
[ "$1" != -H ] || shift 2
case $1 in
info)
  case $name in docker) echo "daemon-id [name=rootless]" ;; *) echo "engine-host" ;; esac ;;
image)
  tag=${@: -1}
  [ -e "$EX/images/${tag##*:}" ] || { echo "Error: no such image: $tag" >&2; exit 1; }
  echo "sha256:image" ;;
esac
exit 0
"#;

/// A site on disk under `root`: an executor registered for a repository, with its own config.
pub struct Site {
    root: PathBuf,
}

impl Site {
    /// Writes the adapter, the executor's own `config.toml` (a complete fixture of `spira_home`
    /// with `host` laid over it) and the tools. `round_vm` is the built `round-vm`.
    pub fn new(root: &Path, round_vm: &Path, spira_home: &Path, host: &[(&str, &str)]) -> Site {
        let site = Site {
            root: root.to_path_buf(),
        };
        let at = |rel: &str| root.join(rel);
        for d in ["cargo/bin", "stubs", "images", "homes"] {
            std::fs::create_dir_all(at(d)).unwrap();
        }
        let ex = format!("{:?}", root.display().to_string());
        let fill = |body: &str| body.replace("@EX@", &ex);
        crate::write_exe(
            at("adapter"),
            &fill(ADAPTER)
                .replace("@RV@", &format!("{:?}", round_vm.display().to_string()))
                .replace("@PATH@", &crate::script_path())
                .replace(
                    "@SPIRA_HOME@",
                    &format!("{:?}", spira_home.display().to_string()),
                ),
        );
        for (name, body) in [
            ("cargo/bin/cargo", CARGO),
            ("stubs/testenv", TESTENV),
            ("stubs/spira-lint", SPIRA_LINT),
        ] {
            crate::write_exe(at(name), &fill(body));
        }
        for (name, body) in [
            ("stubs/spira-config", SPIRA_CONFIG),
            ("stubs/release", RELEASE),
        ] {
            crate::write_exe(at(name), body);
        }
        crate::write_exe(at("cargo/bin/nix"), &fill(NIX));
        for name in ["docker", "podman"] {
            crate::write_exe(
                at(&format!("cargo/bin/{name}")),
                &fill(ENGINE).replace("@NAME@", name),
            );
        }
        crate::write_exe(
            at("cargo/bin/rustc"),
            "#!/bin/sh\ncase $1 in -vV) printf 'rustc 1.0.0\\nrelease: 1.0.0\\ncommit-hash: abc\\nhost: x86_64-unknown-linux-gnu\\n' ;; *) echo \"rustc ${RUSTUP_TOOLCHAIN:-1.0.0} (stand-in)\" ;; esac\n",
        );
        for name in ["sccache", "bwrap"] {
            crate::write_exe(at(&format!("cargo/bin/{name}")), "#!/bin/sh\nexit 0\n");
        }
        crate::config_fixture::fixture(&spira_home.join("."), root, host);
        site
    }

    /// Writes into the git tree `tree` what a round reads of the tree's own: the flake the
    /// spira-env is built from, the config fixture the round's config layers over, and the sandbox
    /// runner that wraps a test run. `repo` is the harness tree they are copied from.
    pub fn seed_tree(tree: &Path, repo: &Path) {
        for rel in ["flake.nix", "flake.lock", "spira/testlib/complete.toml"] {
            let to = tree.join(rel);
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(repo.join(rel), &to).unwrap_or_else(|e| panic!("{rel}: {e}"));
        }
        std::fs::create_dir_all(tree.join("tools/test-sandbox")).unwrap();
        crate::write_exe(
            tree.join("tools/test-sandbox/runner"),
            "#!/bin/sh\n[ \"$1\" = --around ] || exit 97\nshift\nexec \"$@\"\n",
        );
    }

    pub fn adapter(&self) -> PathBuf {
        self.root.join("adapter")
    }

    /// Makes the executor hold the image of `tag`, which its `testenv container tag` answers.
    pub fn hold_image(&self, tag: &str) {
        std::fs::write(self.root.join("images").join(tag), "").unwrap();
        std::fs::write(self.root.join("tag"), tag).unwrap();
    }

    /// What the adapter was asked, one `<verb> <name> <round>` a line.
    pub fn calls(&self) -> Vec<String> {
        self.read("calls").lines().map(str::to_string).collect()
    }

    /// Every tree the stand-in `testenv` ran: `<suites> <commit> <build>`.
    pub fn tested(&self) -> Vec<String> {
        self.read("tested.log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Each call the stand-in container clients got: `<client> <arguments>`.
    pub fn engine_calls(&self) -> Vec<String> {
        self.read("engine.log")
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The stand-in `cargo`'s calls: `<cwd> <CARGO_TARGET_DIR> <arguments>`.
    pub fn cargo_calls(&self) -> Vec<String> {
        self.read("cargo.log").lines().map(str::to_string).collect()
    }

    /// What the worker said on the executor's side of an attribution rerun.
    pub fn attr_err(&self) -> String {
        self.read("attr.err")
    }

    /// The pass homes that exist now.
    pub fn homes(&self) -> Vec<PathBuf> {
        let mut homes: Vec<PathBuf> = std::fs::read_dir(self.root.join("homes"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect();
        homes.sort();
        homes
    }

    /// Drops every pass home, as `ack` does for each pass the executor held.
    pub fn ack_all(&self) {
        for home in self.homes() {
            std::fs::remove_dir_all(home).unwrap();
        }
    }

    /// Forgets what the adapter, `testenv`, `cargo` and the container clients were asked so far.
    pub fn forget_calls(&self) {
        for log in ["calls", "tested.log", "cargo.log", "engine.log", "attr.err"] {
            let _ = std::fs::remove_file(self.root.join(log));
        }
    }

    /// Makes a verb answer "unreachable".
    pub fn take_down(&self, verb: &str) {
        std::fs::write(self.root.join(format!("down-{verb}")), "").unwrap();
    }

    /// Makes the stand-in `nix` fail, so no pass home can be set up.
    pub fn break_nix(&self) {
        std::fs::write(self.root.join("fail-nix"), "").unwrap();
    }

    /// Makes the sandbox probe inside the test container fail, after the launcher was written.
    pub fn break_sandbox(&self) {
        std::fs::write(self.root.join("fail-bwrap"), "").unwrap();
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap_or_default()
    }
}
