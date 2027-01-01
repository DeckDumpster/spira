//! `round-vm run` (DESIGN.md §2.2): mirror → acquire → batch on the VM → pull results,
//! telemetry and binaries → manifest → install by tree sha → release.

use spira_config::bounded::Counted as _;
use spira_config::testenv_network::Network;
use spira_config::testenv_security::FixtureSecurity;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::time::Instant;

use serde_json::Value;
use spira_config::container_backend::Backend;
use spira_config::round_reads;

use crate::config::{Config, PveEnv};
use crate::pool::{Deps, Pool};
use crate::procs::{command, command_within, FileLock};
use crate::schema::{AcquireMode, Manifest, ProcId, Vm};
use crate::spool::{linger, stream_into, Server, Spool};
use crate::template::Record;

/// The image word that runs the entry on the VM itself, with what the VM carries, not in a container.
pub const ON_HOST: &str = "-";

pub const RUN_USAGE: &str =
    "round-vm run: usage: round-vm run <tree-dir> [--suites <csv>] [--maxpar <n>] [--toolchain <ver>] [--results-dir <dir>] [--attr-spool <dir> [--no-corpus]] [--base <ref>] [--round-batch <id> [--round-repo <repo>]] [--progress-batch <id>] [--lint-batch <id>] [--on-red <command>] [--ci-entry <command> (--ci-image <image> [--ci-workdir <dir>] | --ci-on-host) | --policy-run <file>] [--deny-list <file>] [--only <step>] [--place host]\n  --only <step>: set the VM up, then run that one step whole (a suite file, or `integration-tests`) under the deny list; no lint, fences or other tests\n  --place host: run on this host only, never on a VM; wait for the host slot in the order asked";

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunArgs {
    pub tree_dir: PathBuf,
    pub suites: Option<String>,
    pub maxpar: Option<u32>,
    pub toolchain: Option<String>,
    pub results_dir: Option<PathBuf>,
    /// DESIGN.md §2.2a: stream results while the corpus runs, and serve attribution reruns.
    pub attr_spool: Option<PathBuf>,
    /// With `--attr-spool`: lease, place and push the tree, skip the corpus, and only serve the spool.
    pub no_corpus: bool,
    /// The landing ref the round is judged against: the VM runs `spira-lint --base` on it and
    /// attributes a hit to the member whose diff touches the file. Absent: no lint step.
    pub base: Option<String>,
    /// The spira-lc batch this pass belongs to: the suites boundary is recorded on it live.
    pub round_batch: Option<String>,
    /// A batch whose members the lint is also told, and whose pass this run does not record: the
    /// caller's own batch, or the unlanded one a staged round's tree is stacked on.
    pub lint_batch: Option<String>,
    /// The caller's own batch, whose `round/` topic a pass this run does not record says its
    /// progress on.
    pub progress_batch: Option<String>,
    pub round_repo: Option<String>,
    /// Words of a command run with each suite's name appended, the moment that suite goes red.
    pub on_red: Option<Vec<String>>,
    /// A foreign repository's own full CI entry point: the VM clones the tree and runs this
    /// command instead of the harness corpus, and its exit status is the round's one verdict.
    pub ci_entry: Option<String>,
    /// The image `ci_entry` runs in, and where the tree is mounted in it; required with `--ci-entry`.
    pub ci_image: Option<String>,
    pub ci_workdir: Option<String>,
    /// `--policy-run <file>`: the registered round checks and their fixtures, which the VM runs
    /// in place of a CI entry point (it is run as one, on the VM itself).
    pub policy_run: Option<spira_config::check_policy::RoundRun>,
    /// The tree's fences (`gate fences`, `name<TAB>command` lines), listed on the host before the
    /// VM is taken; never a command-line option.
    pub fences: Option<String>,
    /// The text of `--deny-list <file>`, already parsed once so a bad file is refused before any VM is taken.
    pub deny_list: Option<String>,
    /// `--place host`: never run on a VM; wait for the host slot.
    pub pin_host: bool,
    /// `--only <step>`: after set-up, run this one step whole and nothing else.
    pub only: Option<String>,
    /// The repository's `round_executor`, resolved by the caller: every round operation goes
    /// to this adapter, and nothing runs on this host's slot or the pool.
    pub executor: Option<PathBuf>,
    /// `--pass-id`: the identifier the round's record names this pass by. On an executor the
    /// pass runs under it and a later process finds it there.
    pub pass_id: Option<String>,
}

impl RunArgs {
    /// Whether a green pass of this run is the round's release: the harness's own full pass.
    pub fn produces_release(&self) -> bool {
        self.ci_entry.is_none()
            && self.policy_run.is_none()
            && self.only.is_none()
            && !self.no_corpus
    }
}

/// Parses `run`'s arguments; `--opt value` and `--opt=value` both work.
pub fn parse_run_args(args: &[String]) -> Result<RunArgs, String> {
    let mut it = args.iter();
    let tree = it
        .next()
        .filter(|a| !a.starts_with("--"))
        .ok_or(RUN_USAGE)?;
    let mut r = RunArgs {
        tree_dir: PathBuf::from(tree),
        ..Default::default()
    };
    while let Some(a) = it.next() {
        let (key, inline) = match a.split_once('=') {
            Some((k, v)) if k.starts_with("--") => (k, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        let mut val = || {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("round-vm run: {key} needs a value"))
        };
        match key {
            "--suites" => r.suites = Some(val()?).filter(|v| !v.is_empty()),
            "--maxpar" => {
                let v = val()?;
                r.maxpar = Some(
                    v.parse()
                        .map_err(|_| format!("round-vm run: --maxpar not a number: {v:?}"))?,
                );
            }
            "--toolchain" => r.toolchain = Some(val()?).filter(|v| !v.is_empty()),
            "--results-dir" => r.results_dir = Some(PathBuf::from(val()?)),
            "--attr-spool" => r.attr_spool = Some(PathBuf::from(val()?)),
            "--no-corpus" => r.no_corpus = true,
            "--base" => r.base = Some(val()?).filter(|v| !v.is_empty()),
            "--round-batch" => r.round_batch = Some(val()?).filter(|v| !v.is_empty()),
            "--pass-id" => {
                let v = val()?;
                if v.is_empty()
                    || !v
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
                {
                    return Err(format!(
                        "round-vm run: --pass-id takes letters, digits, '.', '_' and '-', not {v:?}"
                    ));
                }
                r.pass_id = Some(v);
            }
            "--lint-batch" => r.lint_batch = Some(val()?).filter(|v| !v.is_empty()),
            "--progress-batch" => r.progress_batch = Some(val()?).filter(|v| !v.is_empty()),
            "--round-repo" => r.round_repo = Some(val()?).filter(|v| !v.is_empty()),
            "--on-red" => {
                r.on_red = Some(val()?.split_whitespace().map(String::from).collect())
                    .filter(|v: &Vec<String>| !v.is_empty())
            }
            "--deny-list" => {
                let f = val()?;
                let text = fs::read_to_string(&f)
                    .map_err(|e| format!("round-vm run: --deny-list {f}: {e}"))?;
                spira_config::unit_tier::DenyList::parse(&text)
                    .map_err(|e| format!("round-vm run: --deny-list {f}: {e}"))?;
                r.deny_list = Some(text);
            }
            "--only" => {
                let v = val()?;
                if v.trim().is_empty() || v.contains(char::is_whitespace) {
                    return Err(format!(
                        "round-vm run: --only takes one step name, not {v:?}"
                    ));
                }
                if v == ATTR_SETUP {
                    return Err(format!(
                        "round-vm run: --only {v} is the word of an attribution set-up, not a step"
                    ));
                }
                r.only = Some(v);
            }
            "--ci-entry" => r.ci_entry = Some(val()?).filter(|v| !v.trim().is_empty()),
            "--ci-image" => r.ci_image = Some(val()?).filter(|v| !v.trim().is_empty()),
            "--ci-on-host" => r.ci_image = Some(ON_HOST.to_string()),
            "--ci-workdir" => r.ci_workdir = Some(val()?).filter(|v| !v.trim().is_empty()),
            "--policy-run" => r.policy_run = Some(crate::policy_run::read(&val()?)?),
            "--place" => match val()?.as_str() {
                "host" => r.pin_host = true,
                other => return Err(format!("round-vm run: --place takes `host`, not {other:?}")),
            },
            other => return Err(format!("round-vm run: unknown option: {other}")),
        }
    }
    if let Some(run) = &r.policy_run {
        if r.ci_entry.is_some() || r.ci_image.is_some() || r.only.is_some() || r.suites.is_some() {
            return Err("round-vm run: --policy-run runs the registered round checks; it takes no --ci-entry, --ci-image, --only or --suites".into());
        }
        r.ci_entry = Some(crate::policy_run::entry(run));
        r.ci_image = Some(ON_HOST.to_string());
    }
    if r.ci_entry.is_some() && r.ci_image.is_none() {
        return Err("round-vm run: --ci-entry needs --ci-image: a round runs the repository's CI entry point in its declared image".into());
    }
    if r.only.is_some() && (r.ci_entry.is_some() || r.attr_spool.is_some() || r.suites.is_some()) {
        return Err("round-vm run: --only runs one step of the harness round; it takes no --ci-entry, --attr-spool or --suites".into());
    }
    if r.no_corpus && r.attr_spool.is_none() {
        return Err("round-vm run: --no-corpus is valid only with --attr-spool".into());
    }
    Ok(r)
}

/// The host side: the tree's identity and the mirror the VM clones from.
pub trait Host: Sync {
    fn is_checkout(&self, tree: &Path) -> bool;
    /// (commit sha, tree sha) of `tree`'s HEAD.
    fn head(&self, tree: &Path) -> Result<(String, String), String>;
    /// Publishes `tree`'s HEAD in the mirror as `round_ref` (one ref per run, never a shared
    /// HEAD) and makes sure the daemon serving it is up.
    fn prepare_mirror(&self, tree: &Path, round_ref: &str) -> Result<(), String>;
    /// Deletes `round_ref` from the mirror once its run is over.
    fn drop_round_ref(&self, round_ref: &str);
    /// The testenv image tag `commit` of `tree` needs, computed without a checkout.
    fn image_tag(&self, tree: &Path, commit: &str) -> Result<String, String>;
    /// Whether the container store of the declared backend holds `localhost/spira-testenv:<tag>`.
    fn image_present(&self, tag: &str) -> Result<bool, String>;
    /// `Err` naming the backend and endpoint when the declared backend does not answer.
    fn backend_fit(&self) -> Result<(), String>;
    /// Fetches `branch` of `tree`'s repository into the mirror as `refs/heads/<as_ref>`; the
    /// tree sha it points at.
    fn mirror_ref(&self, tree: &Path, branch: &str, as_ref: &str) -> Result<String, String>;
    /// The fences `tree`'s own gate definition runs (`gate fences`), their bins read from the
    /// VM's build: `name<TAB>command` lines.
    fn fences(&self, tree: &Path) -> Result<String, String>;
}

pub struct BatchJob {
    pub host_addr: String,
    pub mirror_port: u16,
    pub suites: Option<String>,
    pub maxpar: u32,
    pub toolchain: Option<String>,
    /// The components the tree's `rust-toolchain.toml` declares; the VM's toolchain carries each.
    pub components: Vec<String>,
    /// sp-xjnzl: this operator's own `CARGO_HOME` (read from the caller's own environment,
    /// never hardcoded — a literal path names one operator's box, which this crate ships to
    /// everyone who clones it). Empty: the VM's image records its own.
    pub cache_home: Option<String>,
    pub testenv_registry: Option<String>,
    /// `s3://<bucket>/<prefix>`, or `dir:<absolute path>` on the host, that the VM records each passed suite to (`SPIRA_TESTENV_RESUME`); a
    /// dead VM loses nothing, and the next pass for the tree reads the same prefix.
    pub resume_url: Option<String>,
    /// The executor pass that records this round's suites (`ROUND_RESUME_PASS`). Set, only a
    /// record naming a pass applies; a record names no pass otherwise.
    pub resume_pass: Option<String>,
    /// Seconds of setup (script start to the suites launching) beyond which the run reports SETUP-SLOW.
    pub setup_alarm_secs: u64,
    /// The cap clock: first suite to the corpus's end. Past it the VM kills the corpus and exits 124.
    pub cap_secs: u64,
    /// `key = value` lines for the VM's `round-config.toml`: the operator's testenv limits.
    pub testenv_limits: String,
    /// The task limit the foreign entry's container runs under: host testenv's `SPIRA_TESTENV_PIDS_LIMIT`.
    pub pids_limit: u64,
    /// The controller's fixture network profile; the pass's testenv never takes it from the tree.
    pub testenv_network: Network,
    pub testenv_security: FixtureSecurity,
    /// The controller's `spira.tailscale`; the pass never takes it from the tree.
    pub tailscale: bool,
    /// Seconds the VM waits for the unit-test job once the cap clock has stopped.
    pub post_guard_secs: u64,
    /// Seconds the script waits for the container backend's first answer (`$30`).
    pub ctr_fit_secs: u64,
    /// Mirror ref `base` holds the landing ref; set: the round lints before its suites.
    pub lint: bool,
    /// The head's image tag as the host computed it; set, the preflight refuses an absent image
    /// before any build. Empty: the tag is only known once the round's own testenv is built.
    pub image_tag: Option<String>,
    /// Where ssh's own diagnostics for this pass's connections are written.
    pub ssh_log: PathBuf,
    /// The mirror ref holding this run's tree, and the commit it must resolve to.
    pub round_ref: String,
    pub round_sha: String,
    /// Set: the VM runs [`FOREIGN_SCRIPT`] with this command rather than the harness round.
    pub ci_entry: Option<String>,
    pub ci_image: Option<String>,
    pub ci_workdir: Option<String>,
    /// The tree's fences, `name<TAB>command` lines, run after the lint when `lint` is set.
    pub fences: String,
    /// `test-registry deny-list` text; empty composes no filter anywhere.
    pub deny_list: String,
    /// The one step the VM runs after set-up; empty runs the whole round.
    pub only: String,
    /// The round's batch id, which marks the VM's testenv run as the round's; empty outside one.
    pub round_batch: String,
    /// The batch's members, each of whose rows the lint excuses; empty reds a lint.
    pub members: Vec<String>,
    /// Every member carries the `upgrade` label, so a lock-only refresh is deliberate.
    pub upgrade_members: Vec<String>,
    /// The shared compile cache's URL as `ci_entry` reaches it; empty hands it none.
    pub sccache_endpoint: String,
    /// The same, as a container that `ci_entry` starts itself reaches it.
    pub check_sccache_endpoint: String,
    /// The container backend the pass starts its containers on: the declared one on this host,
    /// always Podman in a round VM.
    pub container: Backend,
    /// Set by the host when the VM showed no sign of the round: `run_batch` stops the batch's ssh.
    pub cancel: Cancel,
}

/// A flag the host raises to stop a running batch; a waiter can block until it is raised.
#[derive(Default)]
pub struct Cancel {
    raised: Mutex<bool>,
    change: std::sync::Condvar,
}

impl Cancel {
    pub fn raise(&self) {
        *self.raised.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.change.notify_all();
    }

    pub fn is_raised(&self) -> bool {
        *self.raised.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    fn wait(&self) {
        let _raised = self
            .change
            .wait_while(self.raised.lock().unwrap_or_else(|e| e.into_inner()), |r| {
                !*r
            });
    }
}

/// Why a pull failed: a folder the VM never made is settled, anything else may pass on a retry.
#[derive(Debug, PartialEq)]
pub enum PullError {
    Missing(String),
    Failed(String),
}

impl std::fmt::Display for PullError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PullError::Missing(m) | PullError::Failed(m) => f.write_str(m),
        }
    }
}

impl From<String> for PullError {
    fn from(m: String) -> Self {
        PullError::Failed(m)
    }
}

impl From<&str> for PullError {
    fn from(m: &str) -> Self {
        PullError::Failed(m.to_string())
    }
}

/// The VM side, reached only by address.
pub trait Remote: Sync {
    fn reachable(&self, addr: &str) -> bool;
    /// Runs the batch on the VM; the remote testenv runner's exit code (255: ssh itself).
    fn run_batch(&self, addr: &str, job: &BatchJob) -> Result<i32, String>;
    /// Whether the round script has begun on the VM: its log exists and is not empty.
    fn round_started(&self, addr: &str) -> bool;
    /// The tail of the VM's cloud-init output and kernel log, for a VM that never began the round.
    fn boot_log_tail(&self, addr: &str) -> Result<String, String>;
    /// Copies the remote directory `remote_path` into `local`.
    fn pull(&self, addr: &str, remote_path: &str, local: &Path) -> Result<(), PullError>;
    /// [`Self::pull`] whose transfer is ended after `within`, where the implementation can end it.
    fn pull_within(
        &self,
        addr: &str,
        remote_path: &str,
        local: &Path,
        _within: Duration,
    ) -> Result<(), PullError> {
        self.pull(addr, remote_path, local)
    }
    /// Puts the staged fixtures (one entry per fixture name) where the round checks read them.
    fn deliver_fixtures(&self, addr: &str, staged: &Path) -> Result<(), String> {
        self.push(addr, staged, crate::policy_run::REMOTE_FIXTURES)
    }
    /// Whether the pass already exists on the remote, so nothing is sent to it again.
    fn pass_held(&self) -> Result<bool, String> {
        Ok(false)
    }
    /// Copies the local directory `local` into the remote `remote_path`.
    fn push(&self, addr: &str, local: &Path, remote_path: &str) -> Result<(), String>;
    /// After the batch's ssh dropped: reconnects until the runner's exit code is recorded on the
    /// VM and returns it, or `None` when `within` passes first. `Err`: the VM cannot be reached again.
    fn await_exit(
        &self,
        addr: &str,
        within: Duration,
        ssh_log: &Path,
    ) -> Result<Option<i32>, String>;
    /// Runs one attribution rerun (DESIGN.md §2.2a); its testenv exit code (255: ssh).
    fn run_attr(&self, addr: &str, job: &crate::spool::AttrJob) -> Result<i32, String>;
    /// Drops results an earlier round left where this one's are pulled from; a fresh VM has none.
    fn clear_results(&self, addr: &str) -> Result<(), String>;
}

/// The probe for the round script's log: [`REMOTE_SCRIPT`] writes it at `~/round-script.log`.
fn round_started_command() -> String {
    format!("test -s \"$HOME/{}\"", crate::vm_fault::SCRIPT_LOG_FILE)
}

/// What the host reads of a VM that never began the round. cloud-init's output log and the kernel log, not
/// the user-data: that carries secrets.
const BOOT_LOG_COMMAND: &str = "tail -n 200 /var/log/cloud-init-output.log 2>&1; echo '--- kernel log'; (sudo -n dmesg || dmesg) 2>&1 | tail -n 100";

/// Single-quotes `s` for a POSIX shell, so an empty argument survives ssh's re-joining of
/// the remote command line (the bash lost an empty --suites and shifted every later one).
pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Appends `<phase> <epoch s> <cpu usec> <written bytes>` to the results' [`PHASE_TIMES`]; both VM scripts splice it.
macro_rules! phase_stamp_fn {
    () => {
        r#"phase_stamp() {
    local cg="" line word cpu=- wbytes=- sum=0 seen=""
    { while read -r line; do case $line in 0::*) cg=/sys/fs/cgroup${line#0::};; esac; done < /proc/self/cgroup; } 2>/dev/null || true
    if [ -n "$cg" ] && [ -r "$cg/cpu.stat" ]; then
        { while read -r line word; do [ "$line" != usage_usec ] || cpu=$word; done < "$cg/cpu.stat"; } 2>/dev/null || true
    fi
    if [ -n "$cg" ] && [ -r "$cg/io.stat" ]; then
        { while read -r line; do for word in $line; do case $word in wbytes=*) (( sum += ${word#wbytes=} )) || true; seen=1;; esac; done; done < "$cg/io.stat"; } 2>/dev/null || true
        [ -z "$seen" ] || wbytes=$sum
    fi
    printf '%s %s %s %s\n' "$1" "$EPOCHSECONDS" "$cpu" "$wbytes" >> "$HOME/round-work/.runtime/spira/batch-results/round-phases" 2>/dev/null || true
}
"#
    };
}

/// What every VM script copies and logs with. A copier that exits or fails would hand its producer a
/// broken pipe and change the producer's status, so `round_copy` reads to EOF and exits 0 whatever
/// its outputs do. `log_line` ignores SIGPIPE: a gone stderr copier must not end the script.
macro_rules! round_copy_fn {
    () => {
        r#"round_copy() (
    trap '' PIPE
    while IFS= read -r line || [ -n "$line" ]; do
        printf '%s\n' "$line" 2>/dev/null || true
        for file; do { printf '%s\n' "$line" >> "$file"; } 2>/dev/null || true; done
    done
    return 0
)
log_line() {
    printf '%s\n' "$2" >> "$1"
    trap '' PIPE
    printf '%s\n' "$2" >&2 || true
    trap - PIPE
}
"#
    };
}
pub(crate) use round_copy_fn;

/// `stage_bins`: copies the round tree's release executables into `~/round-bins/` beside the
/// manifest ([`crate::bins`]) of what was built. It lists the build, not the copies, so a
/// copy that fails leaves a listed file missing.
macro_rules! stage_bins_fn {
    () => {
        r#"stage_bins() {
    local dir="$HOME/round-bins" tree f sum sep=""
    rm -rf "$dir" && mkdir -p "$dir" || return 1
    tree=$(git -C "$HOME/round-work" rev-parse 'HEAD^{tree}') || return 1
    {
        printf '{"schema":1,"tree":"%s","executables":[' "$tree"
        while IFS= read -r -d '' f; do
            sum=$(sha256sum < "$f") || return 1
            printf '%s{"name":"%s","sha256":"%s"}' "$sep" "${f##*/}" "${sum%% *}"
            sep=,
            cp "$f" "$dir/" || echo "round-vm: could not stage $f" >&2
        done < <(find target/release -maxdepth 1 -type f -executable -print0 | sort -z)
        printf ']}\n'
    } > "$dir/.manifest" && mv -f "$dir/.manifest" "$dir/round-bins.json"
}
"#
    };
}
pub(crate) use stage_bins_fn;

#[cfg(test)]
pub(crate) const ROUND_COPY_FN: &str = round_copy_fn!();

/// The round's own cache server: on a port no other pass on this host holds, never the default
/// one every builder compiles through, and started under a short TMPDIR because its startup
/// socket lies there and a pass home can be longer than a socket path may be.
macro_rules! sccache_server_fn {
    () => {
        r#"sccache_tmp="" sccache_lock_fd=""
port_listening() { (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; }
claim_sccache_port() {
    local p
    for p in $(seq 4300 4499); do
        { exec {sccache_lock_fd}>"/tmp/spira-sccache-port-$p"; } 2>/dev/null || continue
        if flock -n "$sccache_lock_fd" && ! port_listening "$p"; then export SCCACHE_SERVER_PORT="$p"; return 0; fi
        exec {sccache_lock_fd}>&-
    done
    return 1
}
sccache_server() { ( unset SCCACHE_MULTILEVEL_CHAIN; TMPDIR="$sccache_tmp" "$RUSTC_WRAPPER" "$@" ); }
start_sccache() {
    export SCCACHE_STARTUP_TIMEOUT="${SCCACHE_STARTUP_TIMEOUT:-120}"
    for attempt in 1 2; do
        if sccache_server --start-server >&2; then
            echo "round-vm: sccache server started (attempt $attempt)" >&2
            return 0
        fi
        echo "round-vm: sccache server start failed (attempt $attempt)" >&2
        sccache_server --stop-server >/dev/null 2>&1 || true
    done
    return 1
}
sccache_begin() {
    sccache_tmp="$(mktemp -d /tmp/spira-sccache.XXXXXX)" && claim_sccache_port && start_sccache
}
sccache_end() {
    [ -z "$sccache_tmp" ] || { [ -z "${RUSTC_WRAPPER:-}" ] || sccache_server --stop-server >/dev/null 2>&1 || true; rm -rf "$sccache_tmp"; }
}
"#
    };
}

/// What the round runs to start and stop its cache server.
pub const SCCACHE_SERVER_FNS: &str = sccache_server_fn!();

/// The system's folders on a round's `PATH`. A Mac's own lack `timeout`, `flock` and `setsid`, so
/// there the pinned folder the script was started with, the one holding `setsid`, comes first.
macro_rules! system_path {
    () => {
        r#"system_path="/usr/local/bin:/usr/local/sbin:/usr/sbin:/usr/bin:/sbin:/bin"
if [ "$(uname)" = Darwin ] && setsid_at="$(command -v setsid)"; then system_path="${setsid_at%/*}:$system_path"; fi
"#
    };
}

/// The container client a pass starts its containers with, on the backend the host sent (`$27`, `$28`):
/// a round VM's is always Podman. An unusable backend is a fault with no verdict, never an absent image.
macro_rules! container_client_fn {
    () => {
        r#"ctr_argv=() ctr_daemon=""
ctr_init() {
    case "$ctr_backend" in
        podman) ctr_argv=(podman) ;;
        docker)
            mkdir -p "$HOME/docker-config" || return 1
            ctr_argv=(env -u DOCKER_HOST -u DOCKER_CONTEXT -u DOCKER_TLS_VERIFY -u DOCKER_CERT_PATH -u DOCKER_API_VERSION "DOCKER_CONFIG=$HOME/docker-config" docker -H "$ctr_endpoint") ;;
        *) echo "round-vm: CONTAINER-BACKEND: container backend '$ctr_backend' is not podman or docker" >&2; return 1 ;;
    esac
    export SPIRA_CONTAINER_BACKEND="$ctr_backend" SPIRA_DOCKER_HOST="$ctr_endpoint"
}
ctr() { "${ctr_argv[@]}" "$@"; }
ctr_where() { if [ "$ctr_backend" = docker ]; then echo "docker at $ctr_endpoint"; else echo "$ctr_backend"; fi; }
ctr_probe() {
    local rc
    out="$(timeout "$ctr_fit_secs" "${ctr_argv[@]}" info --format "$1" 2>&1)" && return 0
    rc=$?
    if [ "$rc" = 124 ]; then
        out="the probe was cut at its ${ctr_fit_secs}s deadline"
    else
        out="refused: ${out##*$'\n'}"
    fi
    echo "round-vm: CONTAINER-BACKEND: container backend $(ctr_where): the daemon does not answer ($out)" >&2
    return 1
}
ctr_fit() {
    local out
    ctr_init || return 1
    if [ "$ctr_backend" = docker ]; then
        ctr_probe '{{.ID}} {{.SecurityOptions}}' || return 1
        case "$out" in
            *name=rootless*) ;;
            *) echo "round-vm: CONTAINER-BACKEND: container backend $(ctr_where): the daemon is not rootless" >&2; return 1 ;;
        esac
        ctr_daemon="${out%% *}"
    else
        ctr_probe '{{.Host.Hostname}}' || return 1
        ctr_daemon="$out"
    fi
}
ctr_image_id() { ctr image inspect --format '{{.Id}}' "$1" 2>/dev/null; }
ctr_record() {
    printf 'backend=%s endpoint=%s daemon=%s image=%s\n' "$ctr_backend" "$ctr_endpoint" "$ctr_daemon" "$1" > "$HOME/round-work/.runtime/spira/batch-results/round-container-backend"
}
ctr_remove_cid() {
    local cid
    cid="$(cat "$1" 2>/dev/null)" || return 0
    [ -n "$cid" ] || return 0
    if [ "$ctr_backend" = podman ]; then
        timeout 30 podman rm --force --ignore --time 0 "$cid"
    else
        timeout 30 "${ctr_argv[@]}" rm --force --volumes "$cid"
    fi
}
"#
    };
}

/// The VM side of a round for a registered repository that is not the harness: clone the round's
/// tree and run the repository's own CI entry point (`${14}`) in its declared image (`${21}`). Its exit status is the one verdict,
/// written as `ci.result`, so the round covers what CI covers by construction. An entry that runs past the
/// cap (`$9`) is cut and recorded as a fault kind instead: it has no verdict. A non-empty `$6`
/// is the repository's warm cache on this host ([`spira_config::foreign_cache`]). `ci.out` opens with
/// the container's own `pids.max`, as observed, not as asked for.
pub const FOREIGN_SCRIPT: &str = concat!(
    r#"set -euo pipefail
host_addr="$1" port="$2" cache_home="$6" round_ref="${12}" round_sha="${13}" entry="${14}" deny_list="${19:-}" image="${21}" workdir="${22:-/work}" pids_limit="${24:-}" on_host="-" ctr_backend="${27}" ctr_endpoint="${28:-}" ctr_fit_secs="${30}" sccache_endpoint="${36:-}" check_sccache_endpoint="${37:-}"
[ -n "$pids_limit" ] || { echo "round-vm: the host sent no pids limit" >&2; exit 2; }
export pids_limit
"#,
    system_path!(),
    r#"export PATH="$system_path"
rm -rf ~/round-bins ~/round-work ~/round-clone ~/round-setup.log ~/round-shims ~/round-deny-list
"#,
    round_copy_fn!(),
    container_client_fn!(),
    r#"exec 2> >(round_copy ~/round-setup.log >&2)
exec 1>&2
# An entry record an earlier pass left is retried on its own daemon, and stays if that fails.
entry_reap() (
"#,
    crate::policy_run::records_client!(),
    r#"set -a
for cid_file in "$HOME"/"#,
    crate::entry_record!(),
    r#"*.cid; do
    [ -e "$cid_file" ] || continue
    rec="${cid_file%.cid}"
    if [ -s "$cid_file" ] && [ ! -e "$rec" ]; then
        printf 'round-vm: the CI entry: container %s could not be removed: %s records no daemon; remove the container by hand, then delete %s\n' "$(cat "$cid_file")" "$rec" "$cid_file" >&2
    else
        ctr_reap "$rec" "" 'the CI entry' || true
    fi
done
# A podman daemon deletes the id's file with the container, which leaves the daemon file alone.
for rec in "$HOME"/"#,
    crate::entry_record!(),
    r#"*; do
    case "$rec" in *.cid) continue ;; esac
    [ -e "$rec.cid" ] || rm -f "$rec"
done
)
entry_reap
res="$HOME/round-work/.runtime/spira/batch-results"
mkdir -p "$res"
ctr_init || exit 2
"#,
    phase_stamp_fn!(),
    r#"round_phase=start
phase() { round_phase="$1"; echo "round-vm: PHASE $1" >&2; printf 'phase=%s rc=-\n' "$1" > "$res/round-phase"; phase_stamp "$1"; }
trap 'rc=$?; mkdir -p "$res"; printf "phase=%s rc=%s\n" "$round_phase" "$rc" > "$res/round-phase"; if [ "$rc" -ne 0 ] && [ ! -s "$res/ci.out" ]; then sleep 1; { cat ~/round-setup.log; echo "round-vm: round script exited $rc before ci_entry left output"; } > "$res/ci.out"; fi' EXIT
phase clone
# Cloned aside: ~/round-work already holds the phase stamps, and git clones only into an empty directory.
git clone --quiet --no-checkout "git://${host_addr}:${port}/mirror.git" ~/round-clone
mv ~/round-clone/.git ~/round-work/.git
rmdir ~/round-clone
git -C ~/round-work fetch --quiet origin "$round_ref"
git -C ~/round-work checkout --quiet --force --detach FETCH_HEAD
got="$(git -C ~/round-work rev-parse HEAD)"
if [ "$got" != "$round_sha" ]; then
    echo "round-vm: checked out $got from $round_ref, expected the round's commit $round_sha" >&2
    exit 2
fi
cd ~/round-work
phase pull
if [ "$image" != "$on_host" ]; then
    ctr_fit || exit 2
    if ! ctr pull --quiet "$image" >&2; then
        echo "round-vm: $ctr_backend pull $image failed" >&2
        exit 3
    fi
    image_id="$(ctr_image_id "$image")" || { echo "round-vm: $ctr_backend holds no $image after its pull" >&2; exit 3; }
    image="$image_id"
    ctr_record "$image_id"
fi
printf 'tree=%s\n' "$(git rev-parse 'HEAD^{tree}')" > "$res/batch.meta"
cache=()
if [ -n "$cache_home" ]; then
    cache=(-v "$cache_home/target:"#,
    system_paths::foreign_cache_target!(),
    r#"" -v "$cache_home/cargo:"#,
    system_paths::foreign_cache_cargo!(),
    r#""
        -e CARGO_TARGET_DIR="#,
    system_paths::foreign_cache_target!(),
    r#" -e CARGO_HOME="#,
    system_paths::foreign_cache_cargo!(),
    r#" -e CARGO_INCREMENTAL=0)
fi
deny=()
if [ -n "$deny_list" ]; then
    printf '%s' "$deny_list" > ~/round-deny-list
    deny=(-v "$HOME/round-deny-list:"#,
    system_paths::foreign_deny_list!(),
    r#":z" -e SPIRA_TEST_DENY_LIST="#,
    system_paths::foreign_deny_list!(),
    r#")
fi
phase entry
t0=$(date +%s)
rc=0
: > "$res/ci.out"
shared=()
[ -z "$sccache_endpoint" ] || shared=(-e "SHARED_SCCACHE_ENDPOINT=$sccache_endpoint")
if [ "$image" != "$on_host" ]; then
rec=$(mktemp "$HOME/"#,
    crate::entry_record!(),
    r#"-XXXXXX")
printf 'SPIRA_CONTAINER_BACKEND=%q\nSPIRA_DOCKER_HOST=%q\n' "$ctr_backend" "$ctr_endpoint" > "$rec"
timeout -k 5 "$9" "${ctr_argv[@]}" run --cidfile "$rec.cid" --rm -v "$HOME/round-work:$workdir:Z" -w "$workdir" --pids-limit "$pids_limit" "${cache[@]}" "${deny[@]}" "${shared[@]}" "$image" bash -c ': > .runtime/spira/batch-results/ci.started; printf "round-vm: container pids.max %s\n" "$(cat /sys/fs/cgroup/pids.max 2>&1)"; exec bash -c "$1"' round-vm "$entry" 2>&1 | round_copy "$res/ci.out" || rc=${PIPESTATUS[0]}
else
    ( cd ~/round-work || exit
    [ -z "$sccache_endpoint" ] || export SHARED_SCCACHE_ENDPOINT="$sccache_endpoint"
    [ -z "$check_sccache_endpoint" ] || export ROUND_CHECK_SCCACHE_ENDPOINT="$check_sccache_endpoint"
    timeout -k 5 "$9" bash -c ': > "$2/ci.started"; exec bash -c "$1"' round-vm "$entry" "$res" ) 2>&1 | round_copy "$res/ci.out" || rc=${PIPESTATUS[0]}
fi
spent=$(( $(date +%s) - t0 ))
# The elapsed time tells the cap's cut from an entry killed early with the same status.
if { [ "$rc" -eq 124 ] || [ "$rc" -eq 137 ]; } && [ "$spent" -ge "$9" ]; then
    # A killed client leaves its container running, which on the host outlives the round.
    ctr_remove_cid "${rec:+$rec.cid}" >/dev/null 2>&1 || true
    echo "round-vm: OVER-CAP: guard=ci-entry-cap phase=entry elapsed=${spent}s cap=${9}s — the CI entry ran past the cap" >&2
    echo "over-cap guard=ci-entry-cap phase=entry elapsed=${spent}s cap=${9}s — the CI entry ran past the cap" > "$res/round-fault-kind"
    exit 124
fi
if [ "$rc" -eq 125 ]; then
    echo "round-vm: $ctr_backend run $image failed before the entry ran" >&2
    exit 3
fi
if [ "$rc" -eq 0 ]; then status=ok; else status=red; fi
log_line "$res/ci.out" "round-vm: ci_entry exited $rc"
printf '%s %s %s - - - %s\n' "$status" 1 "$(( $(date +%s) - t0 ))" "$rc" > "$res/ci.result"
[ "$rc" -eq 0 ]
"#
);

/// The round's cargo environment, spliced into the round's phases and the attribution probes
/// alike so a probe cannot lack a tool the phase it re-runs has.
macro_rules! unit_env_words {
    () => {
        concat!(r#"env -i RUST_TEST_THREADS="#, spira_config::run_test_threads_literal!(), r#" CARGO_BUILD_JOBS="$(nproc)" HOME="$HOME" PATH="$HOME/spira-env/bin:$CARGO_HOME/bin:$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin" \
        CARGO_HOME="$CARGO_HOME" RUSTC_WRAPPER="${RUSTC_WRAPPER:-}" SCCACHE_IGNORE_SERVER_IO_ERROR=1 SCCACHE_SERVER_PORT="${SCCACHE_SERVER_PORT:-}" \
        SCCACHE_WEBDAV_ENDPOINT="${SCCACHE_WEBDAV_ENDPOINT:-}" SCCACHE_WEBDAV_KEY_PREFIX="${SCCACHE_WEBDAV_KEY_PREFIX:-}" \
        "#, spira_config::base_dirs_words!("$PWD", "${CARGO_TARGET_DIR:-$PWD/target}"), r#" \
        ${SPIRA_TEST_DOCKER_HOST:+SPIRA_TEST_DOCKER_HOST="$SPIRA_TEST_DOCKER_HOST"} \
        ${SPIRA_TEST_DOCKER_BIN:+SPIRA_TEST_DOCKER_BIN="$SPIRA_TEST_DOCKER_BIN"} \
        ${ROUND_TEST_DOCKER_LOCKED:+ROUND_TEST_DOCKER_LOCKED="$ROUND_TEST_DOCKER_LOCKED"} \
        ${CARGO_TARGET_DIR:+CARGO_TARGET_DIR="$CARGO_TARGET_DIR"} \
        GIT_AUTHOR_NAME=round GIT_AUTHOR_EMAIL=round@spira GIT_COMMITTER_NAME=round GIT_COMMITTER_EMAIL=round@spira \
        "#)
    };
}

/// `unit_env` builds; `test_env` runs the tests, entering the test sandbox once for the whole run.
macro_rules! unit_env_fn {
    () => {
        concat!(
            "unit_env() {\n    ",
            $crate::run::unit_env_words!(),
            "cargo \"$@\"\n}\ntest_env() {\n    ",
            $crate::run::unit_env_words!(),
            "tools/test-sandbox/runner --around cargo \"$@\"\n}\n"
        )
    };
}
pub(crate) use unit_env_fn;
pub(crate) use unit_env_words;

/// The listed tests, run by testenv where they can run containers; spliced into the round and
/// the attribution probes.
macro_rules! container_fn {
    () => {
        concat!(
            r#"# The names of the tests marked as needing nested containers that the nextest logs "$@" report skipped.
# Fails, naming it, when one name is marked at two paths.
listed_names() {
    cat "$@" 2>/dev/null | awk -v mod=""#,
            spira_config::nested_containers_module!(),
            r#"" '/^ *SKIP +\[/ { n = split($NF, p, "::"); if (n >= 3 && p[n-1] == mod) { nm = p[n-2]; if ((nm in at) && at[nm] != $NF) dup[nm] = 1; at[nm] = $NF } }
        END { for (nm in dup) { print "round-vm: marked as needing nested containers in two places: " nm > "/dev/stderr"; bad = 1 }
              for (nm in at) print nm | "sort"; close("sort"); exit bad }'
}
# Runs the tests named ($1, comma-separated) there, by the testenv $2 at the revision [repo] that
# follows, and prints what it ran. 1: one failed. 3: they were not judged.
container_run() {
    local names="$1" tenv="$2" rc=0 res="$HOME/round-container-results"
    shift 2
    rm -rf "$res"
    # No cached verdict: a rerun of this tree runs them again.
    SPIRA_ROUND_BATCH_ID="${round_batch:-}" SPIRA_BATCH_RESULTS="$res" SPIRA_VERDICTS="$res/verdicts" TESTENV_SUITES_AT_ONCE=1 CARGO_BUILD_JOBS="$(nproc)" "$tenv" --runner container --suites unit-tests --nested-containers "$names" --tests "$names" "$@" || rc=$?
    cat "$res"/*/unit-tests.sh.out 2>/dev/null
    case "$rc" in 0 | 1) return "$rc" ;; *) return 3 ;; esac
}
"#
        )
    };
}
pub(crate) use container_fn;

/// `test_docker_ready` returns 3 (not judged) when a tree declaring the need has no rootless
/// daemon. `daemon_tests` runs the declaring tests, and only their process is handed it; it
/// returns 75 (not judged) when another client keeps the daemon past the wait.
macro_rules! test_docker_fn {
    () => {
        concat!(
            spira_config::test_daemon_lock_fns!(),
            "test_daemon_unready() {\n    local res=\"$HOME/round-work/.runtime/spira/batch-results\"\n    mkdir -p \"$res\" && printf '%s\\n' \"$1\" > \"$res/",
            round_codes::test_daemon_unready_file!(),
            "\"\n}\n",
            "test_docker_ready() {\n    daemon_host= daemon_bin=\n    rm -f \"$HOME/round-daemon-refusal\"\n    grep -qs '^docker-rootless' round-vm/Cargo.toml || return 0\n    daemon_host=\"${ROUND_TEST_DOCKER_HOST:-",
            system_paths::round_docker_host!(),
            r#"}"
    daemon_bin="${ROUND_TEST_DOCKER_BIN:-}"
    local out client="${daemon_bin:+$daemon_bin/}docker"
    test_daemon_lock "$daemon_host" "a round's daemon probe ${round_batch:-}" "#,
            spira_config::test_daemon_wait_secs!(),
            r#" || { test_daemon_unready "$test_daemon_refusal"; return 3; }
    out="$(timeout 5 "$client" -H "$daemon_host" info --format '{{.SecurityOptions}}' 2>&1)" || true
    case "$out" in
        *name=rootless*)
            out="$(
                busybox="$(command -v busybox)" && work="$(mktemp -d)" || { echo "cannot probe the cpu quota: no busybox on PATH or no scratch directory"; exit 1; }
                name="spira-cpu-probe-$$"
                cleanup() { timeout 20 "$client" -H "$daemon_host" rm -f "$name" >/dev/null 2>&1; timeout 20 "$client" -H "$daemon_host" rmi -f "$name" >/dev/null 2>&1; rm -rf "$work"; }
                trap cleanup EXIT
                trap 'exit 1' TERM INT HUP
                mkdir -p "$work/rootfs/bin" && cp "$busybox" "$work/rootfs/bin/busybox" && ln -s busybox "$work/rootfs/bin/cat" \
                    && tar -C "$work/rootfs" -cf "$work/rootfs.tar" . || { echo "cannot probe the cpu quota: cannot build the probe image"; exit 1; }
                got="$(timeout 20 "$client" -H "$daemon_host" import "$work/rootfs.tar" "$name" 2>&1)" \
                    || { echo "cannot probe the cpu quota: the daemon refused the probe image (${got##*$'\n'})"; exit 1; }
                got="$(timeout 20 "$client" -H "$daemon_host" run --rm --name "$name" --network none --cpus 0.5 "$name" /bin/cat /sys/fs/cgroup/cpu.max 2>&1)"
                rc=$?
                [ "$rc" -eq 0 ] && [ "$got" = "50000 100000" ] && exit 0
                case "$got" in
                    *cpu.max*|*"50000 100000"*|*cgroup*) echo "the cpu controller is not delegated to this daemon's user: a --cpus 0.5 container got rc=$rc (${got##*$'\n'}), not 50000 100000. Delegate cpu in the user manager (user@.service Delegate=), restart the daemon, then re-run" ;;
                    *) echo "cannot probe the cpu quota: a --cpus 0.5 container got rc=$rc (${got##*$'\n'}), not 50000 100000; if the daemon cannot give a container the cpu controller, delegate cpu in the user manager (user@.service Delegate=), restart the daemon, then re-run" ;;
                esac
                exit 1
            )" && { test_daemon_unlock; return 0; } ;;
        *) out="${out##*$'\n'}"; out="${out:-no answer within 5s}" ;;
    esac
    test_daemon_unlock
    out="need docker-rootless: docker at $daemon_host: $out"
    test_daemon_unready "$out"
    echo "round-vm: FAULT: $out" >&2
    return 3
}
# One removal command for each thing the daemon holds, containers sorting before their images.
daemon_holds() {
    local client="${daemon_bin:+$daemon_bin/}docker" c i v
    c="$(timeout 60 "$client" -H "$daemon_host" ps --all --quiet --no-trunc)" &&
        i="$(timeout 60 "$client" -H "$daemon_host" images --quiet --no-trunc)" &&
        v="$(timeout 60 "$client" -H "$daemon_host" volume ls --quiet)" || return
    { [ -z "$c" ] || printf 'rm --force --volumes %s\n' $c
      [ -z "$i" ] || printf 'rmi --force %s\n' $i
      [ -z "$v" ] || printf 'volume rm --force %s\n' $v; } | LC_ALL=C sort -u
}
# Removes what appeared since $1 was listed, under the daemon's lock: what others made stays.
daemon_clear() {
    local client="${daemon_bin:+$daemon_bin/}docker" now removal
    now="$(daemon_holds)" || { echo "round-vm: $daemon_host did not list what it holds; nothing removed" >&2; return 0; }
    LC_ALL=C comm -13 <(printf '%s\n' "$1") <(printf '%s\n' "$now") | while read -r removal; do
        [ -z "$removal" ] || timeout 60 "$client" -H "$daemon_host" $removal >&2 || true
    done
}
daemon_tests() {
    [ -n "$daemon_host" ] || return 0
    local rc=0 held listed=1
    test_daemon_lock "$daemon_host" "a round's daemon tests ${round_batch:-}" "#,
            spira_config::test_daemon_wait_secs!(),
            r#" || { rc=$?; echo "$test_daemon_refusal" > "$HOME/round-daemon-refusal"; return "$rc"; }
    held="$(daemon_holds)" || listed=0
    SPIRA_TEST_DOCKER_HOST="$daemon_host" SPIRA_TEST_DOCKER_BIN="$daemon_bin" test_env "#,
            spira_config::unit_tier_integration!(
                "\"$HOME/round-nextest.toml\"",
                "dev",
                "$daemon_scope",
                "test(~rootless_docker::)"
            ),
            r#" --features round-vm/docker-rootless --no-tests=fail "$@" 9<&- || rc=$?
    [ "$listed" -eq 0 ] || daemon_clear "$held"
    test_daemon_unlock
    return "$rc"
}
# Called where a daemon never got ends the pass unjudged.
test_daemon_record_held() {
    [ ! -s "$HOME/round-daemon-refusal" ] || test_daemon_unready "$(cat "$HOME/round-daemon-refusal")"
}
# A daemon never got (75) is no verdict, so it replaces no red.
daemon_rc() {
    if [ "$2" -eq 75 ] && [ "$1" -ne 0 ]; then echo "$1"; else echo "$2"; fi
}
"#
        )
    };
}
pub(crate) use test_docker_fn;

#[cfg(test)]
pub(crate) const UNIT_ENV_FN: &str = unit_env_fn!();

/// The line that puts a pass's testenv runs on record: each fixture container they start is
/// written under this home ([`spira_config::pass_fixtures`]) for `reap-checks` and a stop to find.
macro_rules! pass_home_export {
    () => {
        "export ROUND_PASS_HOME=\"$HOME\"\n"
    };
}
pub const PASS_HOME_EXPORT: &str = pass_home_export!();

/// The same for an attribution rerun, under [`spira_config::pass_fixtures::RERUN_HOME`].
macro_rules! rerun_home_export {
    () => {
        "export ROUND_PASS_HOME=\"$HOME/round-reruns\"\n"
    };
}
pub(crate) use rerun_home_export;

macro_rules! attr_setup_word {
    () => {
        "attribution-setup"
    };
}

/// The `only` word of a run that sets a pass home up for attribution reruns and judges nothing.
pub const ATTR_SETUP: &str = attr_setup_word!();

/// The VM side of a round. The VM is a LAUNCHER (design runtime-is-a-release, sp-dvfea): it
/// builds the round's tree, stages that build as a release (`release build --bin-dir`, the
/// same layout production and GitHub CI run, sp-6cbna) and sets `SPIRA_RELEASE` and `PATH`
/// outright — the release's `bin/` and `spira/`, then cargo and the system directories —
/// for everything after, so conf.sh finds `spira-config` and every harness script runs this
/// round's tools by name. [`LAUNCHER_ENV`] records the two for the attribution jobs.
/// Then it runs the round's own `testenv` (release profile — its binaries ship; its in-place
/// build is incremental on the one just made) and stages `target/release`'s executables
/// into `~/round-bins/` so the host pulls the binaries and not cargo's target directory.
macro_rules! round_script {
    ($vm_only:literal) => {
        concat!(
    r#"set -Eeuo pipefail
unset SPIRA_HOME
"#,
    system_path!(),
    pass_home_export!(),
    r#"host_addr="$1" port="$2" suites="$3" maxpar="$4" toolchain="$5" cache_home="$6" registry="$7" setup_alarm="$8" cap="$9" post_guard="${10}" lint="${11}" round_ref="${12}" round_sha="${13}"
export TESTENV_SUITES_AT_ONCE="$maxpar"
testenv_limits="${15:-}" resume_url="${16:-}" fences="${17:-}" want_tag="${18:-}"
deny_list="${19:-}" deny_filter_line="${20:-}" only="${23:-}" round_batch="${25:-}" members="${26:-}" ctr_backend="${27}" ctr_endpoint="${28:-}" components="${29:-}" ctr_fit_secs="${30}" testenv_network="${31:-}" tailscale="${32:-}" testenv_fixture_security="${33:-}" resume_pass="${34:-}" upgrade_members="${35:-}"
probe_fixture=""
setup_only=""
[ "$only" != ""#, attr_setup_word!(), r#"" ] || setup_only=1
if [ -n "$setup_only" ] && [ -e ~/round-launcher.env ]; then
    echo "round-vm: this home was set up by its own pass: used as it stands" >&2
    exit 0
fi
rm -rf ~/round-bins ~/round-launcher.env ~/round-launcher.env.pending ~/round-unbuilt ~/round-setup.log ~/round-script.log ~/round-work/.runtime/spira/batch-results/round-phases
mkdir -p ~/round-work/.runtime/spira/batch-results
: > ~/round-runner.out
"#,
    round_copy_fn!(),
    container_client_fn!(),
    stage_bins_fn!(),
    r#"ctr_init || exit 2
exec > >(round_copy ~/round-script.log)
script_out_copy=${!:-}
exec 2> >(round_copy ~/round-script.log ~/round-setup.log >&2)
script_err_copy=${!:-}
# Every exit leaves its phase and the script's log in the results, where the host names a pass
# that ended with no verdict from them (round-phase: the first phase that failed, else the last).
round_phase=start fault_phase="" fault_rc="" err_rc="" err_line="" err_cmd="" dead_copiers=""
round_marker() {
    local rc="$1" at="" out="$HOME/round-work/.runtime/spira/batch-results"
    [ -z "$err_line" ] || [ "$err_rc" != "$rc" ] || [ -n "$fault_phase" ] || at=" line=$err_line cmd=$err_cmd"
    { mkdir -p "$out" && printf 'phase=%s rc=%s%s%s\n' "${fault_phase:-$round_phase}" "${fault_rc:-$rc}" "${dead_copiers:+ copier=dead:$dead_copiers}" "$at" > "$out/round-phase"; } 2>/dev/null || true
}
round_err() {
    err_rc=$1 err_line=$2 err_cmd=${3//$'\n'/ }
    err_cmd=${err_cmd:0:200}
    [ "$BASHPID" = "$$" ] || return 0
    round_marker "$err_rc"
}
trap 'round_err $? $LINENO "$BASH_COMMAND"' ERR
"#,
    phase_stamp_fn!(),
    sccache_server_fn!(),
    r#"phase() { round_phase="$1"; echo "round-vm: PHASE $1" >&2; phase_stamp "$1"; }
phase_failed() {
    [ -n "$fault_phase" ] || { fault_phase="$1"; fault_rc="$2"; }
    echo "round-vm: PHASE-FAILED phase=$1 rc=$2" >&2
}
drop_probe_fixture() {
    [ -n "${probe_fixture:-}" ] || return 0
    testenv container down --name "$probe_fixture" --volumes --no-grace --force-foreign >&2 || echo "round-vm: the sandbox probe's fixture $probe_fixture was not removed" >&2
    probe_fixture=""
}
# A round tree that does not build leaves the toolchain-only launcher; `round-unbuilt` makes reruns needing its binaries answer rc=2.
setup_unbuilt() {
    printf 'phase=%s\n' "$1" > ~/round-unbuilt || return 1
    printf '%s' "$deny_list" > ~/round-deny-list || return 1
    printf 'export PATH=%q\nexport CARGO_HOME=%q\nexport RUSTC_WRAPPER=%q\nexport SCCACHE_SERVER_PORT=%q\nexport SCCACHE_WEBDAV_ENDPOINT=%q\nexport SCCACHE_WEBDAV_KEY_PREFIX=%q\nexport SPIRA_TEST_DENY_LIST=%q\nexport SPIRA_ROUND_MEMBERS=%q\n' "$HOME/spira-env/bin:${CARGO_HOME:-}/bin:$HOME/.cargo/bin:$system_path" "${CARGO_HOME:-}" "${RUSTC_WRAPPER:-}" "${SCCACHE_SERVER_PORT:-}" "${SCCACHE_WEBDAV_ENDPOINT:-}" "${SCCACHE_WEBDAV_KEY_PREFIX:-}" "$HOME/round-deny-list" "$members" > "$HOME/round-launcher.env"
}
round_exit() {
    local rc=$? dir="$HOME/round-work/.runtime/spira/batch-results" i
    trap - EXIT
    if [ "$rc" -eq 4 ] && [ -n "$setup_only" ] && setup_unbuilt "$round_phase"; then
        echo "round-vm: SETUP: the round's own tree did not build here (phase $round_phase); reruns of other trees are still served" >&2
        rc=0
    fi
    phase_stamp end
    drop_probe_fixture
    # A copier lives until its input closes, so one already gone died before the script ended.
    [ -z "$script_out_copy" ] || kill -0 "$script_out_copy" 2>/dev/null || dead_copiers=stdout
    [ -z "$script_err_copy" ] || kill -0 "$script_err_copy" 2>/dev/null || dead_copiers="${dead_copiers:+$dead_copiers,}stderr"
    exec >&- 2>&-
    for i in {1..20}; do
        { [ -n "$script_out_copy" ] && kill -0 "$script_out_copy" 2>/dev/null; } || { [ -n "$script_err_copy" ] && kill -0 "$script_err_copy" 2>/dev/null; } || break
        sleep 0.1
    done
    { mkdir -p "$dir" && cp -f ~/round-script.log "$dir/round-script.log"; } 2>/dev/null || true
    round_marker "$rc"
    # The round's own cache server ends with the round: nothing of a pass outlives it.
    sccache_end
    exit "$rc"
}
trap round_exit EXIT
phase preflight
[ -n "$testenv_limits" ] || { echo "round-vm: the host sent no testenv limits; a round never takes them from the tree's test fixture" >&2; exit 2; }
case "$testenv_network" in default|offline) ;; *) echo "round-vm: the host sent no testenv network profile ('$testenv_network'); a round never takes it from the tree" >&2; exit 2 ;; esac
case "$testenv_fixture_security" in '["'*'"]') ;; *) echo "round-vm: the host sent no testenv fixture security profile ('$testenv_fixture_security'); a round never takes it from the tree" >&2; exit 2 ;; esac
case "$tailscale" in true|false) ;; *) echo "round-vm: the host sent no tailscale setting ('$tailscale'); a round never takes it from the tree" >&2; exit 2 ;; esac
t_start=$(date +%s)
export PATH="${cache_home:-$HOME/.cargo}/bin:$system_path"
if ! command -v cargo >/dev/null 2>&1; then
    echo "round-vm: cargo not found on PATH ($PATH) — the template is missing a Rust toolchain" >&2
    exit 127
fi
if [ -n "$want_tag" ]; then ctr_fit || exit 2; fi
if [ -n "$want_tag" ] && ! ctr_image_id "localhost/spira-testenv:$want_tag" >/dev/null; then
    echo "round-vm: IMAGE-ABSENT: localhost/spira-testenv:$want_tag is not in this round's container store — refusing before any build (law-unexpected-image-builds-are-killed-then-fixed); put it in the store the round uses (the template for a VM, the operator's own for a host round)" >&2
    exit 3
fi
phase checkout
mirror="git://${host_addr}:${port}/mirror.git"
checkout_round() {
    git -C ~/round-work fetch --quiet origin "$round_ref" \
        && git -C ~/round-work checkout --quiet --force -B round FETCH_HEAD
}
if [ -d ~/round-work/.git ] \
    && git -C ~/round-work remote set-url origin "$mirror" \
    && git -C ~/round-work fetch --quiet --prune origin \
    && checkout_round \
    && git -C ~/round-work clean --quiet -fdx -e /target; then
    :
else
    rm -rf ~/round-work
    git clone --quiet --no-checkout "$mirror" ~/round-work
    checkout_round
fi
got="$(git -C ~/round-work rev-parse HEAD)"
if [ "$got" != "$round_sha" ]; then
    echo "round-vm: checked out $got from $round_ref, expected the round's commit $round_sha" >&2
    exit 2
fi
cd ~/round-work
export TMPDIR="$HOME/round-scratch/tmp"
mkdir -p "$TMPDIR" || { echo "round-vm: cannot make $TMPDIR, the round's temporary directory" >&2; exit 2; }
disk_out="$HOME/round-work/.runtime/spira/batch-results/disk-usage"
mkdir -p "$(dirname "$disk_out")"
# Filesystem counters answer "how full" instantly, so the shared trees (the container store, /nix,
# /tmp) are read with df and never walked, nor is any build or cache directory. A reading that
# cannot be taken is `unread`, never a zero.
fs_line() {
    local phase="$1" label="$2" path="$3" used=unread
    if [ -z "$path" ]; then
        path="(no path named)"
    elif used="$(df -B1 --output=used "$path" 2>/dev/null | tail -n1 | tr -d ' ')"; then :; fi
    case "$used" in ''|*[!0-9]*) used=unread ;; esac
    log_line "$disk_out" "round-vm: DISK $phase $label $used $path"
}
disk_report() {
    local phase="$1" graph total
    if [ "$ctr_backend" = docker ]; then graph_format='{{.DockerRootDir}}'; else graph_format='{{.Store.GraphRoot}}'; fi
    graph="$(ctr info --format "$graph_format" 2>/dev/null || true)"
    fs_line "$phase" fs-home "$HOME"
    fs_line "$phase" fs-tmpdir "${TMPDIR:-/tmp}"
    fs_line "$phase" fs-shared-tmp /tmp
    fs_line "$phase" fs-podman-graphroot "$graph"
    fs_line "$phase" fs-nix /nix
    total="$(fs_used)"
    case "$total" in ''|*[!0-9]*) total=unread ;; esac
    log_line "$disk_out" "round-vm: DISK $phase total $total -"
}
# The phase reports see only their instants; per-suite scratch rises and is cleaned between them.
# The sampler records readings between them; the host takes the peak.
fs_used() { df -B1 --output=used "$HOME" 2>/dev/null | tail -n1 | tr -d ' '; }
disk_sampler() {
    local now
    while kill -0 "$$" 2>/dev/null; do
        now="$(fs_used)"
        case "$now" in ''|*[!0-9]*) now=unread ;; esac
        echo "round-vm: DISK sample total $now -" >> "$disk_out"
        sleep 5
    done
}
disk_report_last() {
    [ -z "${disk_sampler_pid:-}" ] || { kill "$disk_sampler_pid" 2>/dev/null; wait "$disk_sampler_pid" 2>/dev/null || true; }
    disk_report "$1"
}
# Suites read only the executables directly under target/release; its intermediates are its bulk.
prune_release_intermediates() {
    local d="$HOME/round-work/target/release"
    rm -rf "$d/deps" "$d/build" "$d/.fingerprint" "$d/incremental" "$d/examples"
}
# A host round runs one at a time and never reads an earlier head's release again.
prune_other_releases() {
    local keep="$1" d
    for d in "$HOME/round-releases"/*/; do
        d="${d%/}"
        [ -d "$d" ] && [ "$(basename "$d")" != "$keep" ] || continue
        echo "round-vm: removing superseded release $d" >&2
        { chmod -R u+w "$d" && rm -rf "$d"; } || echo "round-vm: could not remove superseded release $d" >&2
    done
}
disk_report start
disk_sampler & disk_sampler_pid=$!
phase spira-env
nix_bin=/nix/var/nix/profiles/default/bin
env_flake="$HOME/spira-env-flake"
if ! { rm -rf "$env_flake" && mkdir -p "$env_flake" && cp ~/round-work/flake.nix ~/round-work/flake.lock "$env_flake/"; }; then
    echo "round-vm: cannot stage flake.nix and flake.lock from the round's checkout into $env_flake" >&2
    exit 3
fi
flake_ref="path:$env_flake#spira-env"
build_env() { PATH="$PATH:$nix_bin" nix --extra-experimental-features 'nix-command flakes' build "$flake_ref" -o "$HOME/spira-env" >&2; }
if ! build_env; then
    echo "round-vm: spira-env build failed for flake ref $flake_ref (git checkout: $(git -C ~/round-work rev-parse --short HEAD 2>&1); staged: $(ls "$env_flake" 2>&1 | tr '\n' ' ')) — dropping nix's fetcher cache and retrying once" >&2
    rm -f ~/.cache/nix/fetcher-cache-v*.sqlite*
    if ! build_env; then
        echo "round-vm: cannot build spira-env from the round's flake.lock (flake ref $flake_ref)" >&2
        exit 3
    fi
fi
env_path="$(readlink -f "$HOME/spira-env")"
export PATH="$HOME/spira-env/bin:$HOME/.cargo/bin:$system_path"
echo "round-vm: spira-env $env_path ($(dolt version | head -n1))" >&2
# sp-xjnzl-2: warm conf.sh's own generated fragment (conf.d.keys.generated.sh —
# gitignored, never present after a fresh clone) ONCE,
# sequentially, before the suite batch starts. Every suite's own container sources
# conf.sh (directly, or through a tool like watchd that shells into it), and conf.sh
# regenerates it itself when it is stale or missing (conf-gen.sh) — on the HOST's
# long-lived checkout that is already warm almost always, so the regeneration path is
# barely exercised; on a FRESH VM clone every single one of 400+ suites hits "missing"
# on its first conf.sh sourcing, all at once, at --maxpar. Warming it here, before any
# suite runs, means every one of them finds it already fresh and never regenerates at
# all — this is what test-install-migrate.sh's intermittent "the watcher manifest is
# malformed" (watchd's own conf.sh sourcing failing) traced back to.
bash spira/conf-gen.sh >&2 || true
phase toolchain
if [ -n "$toolchain" ]; then export RUSTUP_TOOLCHAIN="$toolchain"; fi
# sp-xjnzl: ONE compilation cache shared with the host itself, not a VM-local one — the
# box's own address, which this VM already reaches for the mirror, is reused for the cache
# store too (sccache-dav/DESIGN.md). CARGO_HOME is overridden to $6, this binary's OWN
# resolved config (SPIRA_ROUND_VM_CACHE_HOME, or the operator's config file — Config::load's
# own doc comment names where) — never
# the caller's ambient CARGO_HOME, and never empty: run()'s own preflight already refused
# before this script was ever sent (sp-xjnzl-2, law-a-binary-resolves-the-config-it-reads).
# sccache hashes a dependency's registry source path into its cache key, so a hit across
# machines needs that path byte-identical, not merely consistent (spira-config/DESIGN-
# build-cache.md §2.5; re-verified against sccache 0.18.0's own generate_hash_key for this
# bead). An empty cache_home (a foreign round on a VM) is read from the image's own record, never
# defaulted. A read or write this box's store refuses degrades to a
# cache miss, never a build failure (sccache's own RemoteStorage tolerates both) — so an
# unreachable store costs speed, not a round.
if [ -z "$cache_home" ]; then
    # `|| true`: under pipefail a missing record fails the substitution, and set -e then
    # exits here silently, before the refusal below can name the cause.
    cache_home=$(sed -n 's/^CARGO_HOME=//p' /etc/spira-round-ami.env 2>/dev/null | head -n1 || true)
    if [ -z "$cache_home" ]; then
        echo "round-vm: no cache home given and this image records none (/etc/spira-round-ami.env); rebuild the round image" >&2
        exit 5
    fi
fi
export CARGO_HOME="$cache_home"
mkdir -p "$CARGO_HOME/bin"
# The image links $CARGO_HOME/bin straight to ITS toolchain (template.sh runs only at image
# build), so RUSTUP_TOOLCHAIN alone changes nothing: a round whose tree pins another release
# installs it here and relinks, or a toolchain upgrade can never certify.
have="$("$CARGO_HOME/bin/rustc" --version 2>/dev/null | cut -d' ' -f2)"
# The image's toolchain must carry every component the tree declares; one it lacks is installed here.
host="$("$CARGO_HOME/bin/rustc" -vV 2>/dev/null | sed -n 's/^host: //p')"
lacks=""
if command -v rustup >/dev/null 2>&1; then
    if installed="$(RUSTUP_HOME="$CARGO_HOME/rustup" rustup component list --installed --toolchain "$toolchain" 2>/dev/null)"; then
        for c in $components; do
            printf '%s\n' "$installed" | grep -qxF -e "$c" -e "$c-$host" || lacks="$lacks $c"
        done
    else
        lacks=" $components"
    fi
fi
if [ -n "$toolchain" ] && { [ "$have" != "$toolchain" ] || [ -n "$lacks" ]; }; then
    echo "round-vm: round toolchain $toolchain (installed at round time; the image has ${have:-none})" >&2
    export RUSTUP_HOME="$CARGO_HOME/rustup"
    component_args=()
    for c in $components; do component_args+=(--component "$c"); done
    rustup toolchain install "$toolchain" --profile minimal "${component_args[@]}" --no-self-update >&2
    for b in "$RUSTUP_HOME"/toolchains/"$toolchain"-*/bin/*; do ln -sf "$b" "$CARGO_HOME/bin/${b##*/}"; done
fi
# sp-bt6ep3: a tree's test-binary sandbox (tools/test-sandbox/runner) runs every test binary under
# bwrap and refuses without it; an image built before the recipe carried bubblewrap has none,
# so the round installs it here, as it does a toolchain the image lacks.
command -v bwrap >/dev/null || { echo "round-vm: installing bubblewrap (the image has none)" >&2; DEBIAN_FRONTEND=noninteractive apt-get update -qq >&2 && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq bubblewrap >&2; }
"#,
    $vm_only,
    r#"export PATH="$CARGO_HOME/bin:$HOME/spira-env/bin:$HOME/.cargo/bin:$system_path"
rustc_id="$(rustc -vV | sed -n 's/^\(release\|commit-hash\): //p' | tr '\n' ' ')"
echo "round-vm: round rustc $rustc_id" >&2
if [ -d ~/round-work/target ] && [ "$(cat ~/round-work/target/.rustc-id 2>/dev/null)" != "$rustc_id" ]; then
    echo "round-vm: warm target was built by another rustc; clearing it" >&2
    find ~/round-work/target -mindepth 1 -maxdepth 1 -exec rm -rf {} +
fi
mkdir -p ~/round-work/target
printf '%s' "$rustc_id" > ~/round-work/target/.rustc-id
export RUSTC_WRAPPER="$HOME/spira-env/bin/sccache"
if [ ! -x "$RUSTC_WRAPPER" ]; then
    echo "round-vm: sccache is missing from the round's spira-env: $RUSTC_WRAPPER" >&2
    exit 5
fi
export SCCACHE_IGNORE_SERVER_IO_ERROR=1
export SCCACHE_WEBDAV_ENDPOINT="http://${host_addr}:9431"
export SCCACHE_WEBDAV_KEY_PREFIX="/"
export SCCACHE_ERROR_LOG="$HOME/sccache-error.log"
export "#,
    spira_config::base_dirs_words!("$HOME/round-work", "$HOME/round-work/target"),
    r#"
sccache_mode="with sccache"
if ! sccache_begin; then
    echo "round-vm: sccache server would not start; building WITHOUT sccache (cold, slower)" >&2
    export RUSTC_WRAPPER=""
    sccache_mode="without sccache (fallback after two failed server starts)"
fi
# What the host hashes each crate's inputs from for its test.result records; unread costs only the hash.
rdir="$HOME/round-work/.runtime/spira/batch-results"
mkdir -p "$rdir"
cargo metadata --format-version 1 --no-deps --offline > "$rdir/workspace-metadata.json" || { rm -f "$rdir/workspace-metadata.json"; echo "round-vm: workspace metadata unread: this round's test.result records carry no input hash" >&2; }
{ git -C ~/round-work ls-tree -r -d HEAD && git -C ~/round-work ls-tree HEAD; } > "$rdir/workspace-trees" || { rm -f "$rdir/workspace-trees"; echo "round-vm: workspace trees unread: this round's test.result records carry no input hash" >&2; }
phase build
# The gates' selective clean: its record is what lets a gate take this build. A failed one leaves none.
if [ -f spira/target-clean.sh ] && ! bash spira/target-clean.sh "$HOME/round-work" >&2; then
    rm -f target/.unit-tests-built-manifest
    echo "round-vm: the selective clean failed: this round's build is not handed on" >&2
fi
t0=$(date +%s)
if ! cargo build -j "$(nproc)" -q --profile release --workspace --config profile.release.incremental=false; then
    echo "round-vm: the round's workspace build failed, built $sccache_mode" >&2
    tail -40 "$SCCACHE_ERROR_LOG" >&2 2>/dev/null || true
    exit 4
fi
echo "round-vm: built the round in $(( $(date +%s) - t0 ))s" >&2
# THE UNIT-TEST BINARIES COMPILE HERE, in the build phase and outside the suite clock; the unit
# run below is the same command, which then compiles nothing. A scrubbed environment: the
# launcher's SPIRA_RELEASE/SPIRA_REPO/PATH leak into tests that resolve configuration.
"#,
    unit_env_fn!(),
    r#"unit_cargo() {
    unit_env "#,
    spira_config::unit_tier_build!("dev", "--workspace"),
    r#" "$@"
}
# The wrapper nextest runs around every test is a workspace binary, built into the profile the tests run in.
unit_wrapper() {
    unit_env "#,
    spira_config::unit_tier_wrapper_build!("dev"),
    r#"
}
# `test --no-run` builds a package's binaries only for its own test targets; other crates' tests launch them too.
unit_bins() {
    unit_env build --profile dev --features integration --config profile.dev.incremental=false --workspace --bins "$@"
}
# Cargo rewrites a lost dep-info only on a relink, and testkit cannot judge a binary's age without it.
drop_unit_binaries_without_dep_info() {
    local f n=0 t="$HOME/round-work/target/debug"
    for f in "$t"/deps/* "$t"/build/*/*/out/*; do
        [[ -f $f && -x $f && ! -e $f.d ]] || continue
        case "$f" in
            "$t"/deps/*) [[ ${f##*/} =~ -[0-9a-f]{16}$ ]] || continue ;;
            # Cargo from 1.100: build/<package>/<hash>/out; a build script's run has no dep-* file.
            *) [[ ${f##*/} != *.* ]] && compgen -G "${f%/out/*}/fingerprint/dep-*" > /dev/null || continue ;;
        esac
        rm -f "$f" && n=$((n + 1))
    done
    [ "$n" -eq 0 ] || echo "round-vm: removed ${n} unit-build binaries without dep-info; cargo relinks them" >&2
}
# Cargo lists every test program it built or found built; one older than the build's mark was reused.
report_test_programs() {
    local f linked=0 reused=0
    while IFS= read -r f; do
        if [ "$f" -ot "$2" ]; then reused=$((reused + 1)); else linked=$((linked + 1)); fi
    done < <(sed -n 's/^ *Executable .*(\(.*\))$/\1/p' "$1")
    echo "round-vm: TEST-PROGRAMS linked=$linked reused=$reused"
}
# Cargo never deletes a superseded artifact, so the profile grows by a generation a round. Keep the files
# the build just reported, anything hard-linked to one (a binary is named by its uplifted link,
# which carries no hash) and the siblings (.d, .rmeta) of every hash so kept; a failed or empty
# report deletes nothing.
prune_superseded_unit() {
    local t="$HOME/round-work/target/debug" rep="$HOME/round-unit-artifacts.json"
    local d="$t/deps" u file held
    local -A keep_hash=() keep_ino=()
    local f ino size path base n=0 bytes=0 named=0
    if ! { unit_cargo --message-format=json && unit_bins --message-format=json; } > "$rep" 2>/dev/null; then
        rm -f "$rep"
        echo "round-vm: unit prune skipped: the artifact listing failed" >&2
        return 0
    fi
    while IFS= read -r f; do
        [ -e "$f" ] || continue
        named=$((named + 1))
        keep_ino[$(stat -c %i "$f")]=1
        base="${f##*/}"
        if [[ $base =~ -([0-9a-f]{16})(\.|$) ]]; then keep_hash[${BASH_REMATCH[1]}]=1; fi
    done < <(grep -o '"\(filenames\|executable\)":\(\[[^]]*\]\|"[^"]*"\)' "$rep" | grep -o '"/[^"]*"' | tr -d '"')
    rm -f "$rep"
    if [ "$named" -eq 0 ]; then
        echo "round-vm: unit prune skipped: the build named no files" >&2
        return 0
    fi
    while read -r ino path; do
        [ -n "${keep_ino[$ino]:-}" ] || continue
        if [[ ${path##*/} =~ -([0-9a-f]{16})(\.|$) ]]; then keep_hash[${BASH_REMATCH[1]}]=1; fi
    done < <(find "$d" -maxdepth 1 -type f -printf '%i %p\n' 2>/dev/null)
    while read -r ino size path; do
        base="${path##*/}"
        [[ $base =~ -([0-9a-f]{16})(\.|$) ]] || continue
        [ -z "${keep_hash[${BASH_REMATCH[1]}]:-}" ] && [ -z "${keep_ino[$ino]:-}" ] || continue
        rm -f "$path" && { n=$((n + 1)); bytes=$((bytes + size)); }
    done < <(find "$d" -maxdepth 1 -type f -printf '%i %s %p\n' 2>/dev/null)
    # A new-layout unit goes whole. Build scripts and their runs stay, as they do outside deps.
    for u in "$t"/build/*/*; do
        compgen -G "$u/fingerprint/dep-*" > /dev/null && ! compgen -G "$u/fingerprint/dep-build-script-*" > /dev/null || continue
        [ -z "${keep_hash[${u##*/}]:-}" ] || continue
        held=""
        for file in "$u"/out/*; do
            [ -e "$file" ] && [ -n "${keep_ino[$(stat -c %i "$file")]:-}" ] && held=1
        done
        [ -z "$held" ] || continue
        file="$(find "$u/out" -type f -printf '%s\n' 2>/dev/null | awk '{ n++; b += $1 } END { print n + 0, b + 0 }')"
        rm -rf "$u" && { n=$((n + ${file% *})); bytes=$((bytes + ${file#* })); }
    done
    echo "round-vm: unit prune removed ${n} superseded files, ${bytes} bytes" >&2
}
write_unit_nextest_config() {
    printf '"#,
    spira_config::unit_tier_config_printf!(),
    r#"' "$1" "$(( $2 * "#,
    spira_config::unit_tier_backstop_factor!(),
    r#" ))" > "$5"
    printf '%s' "${6:-}" >> "$5"
    printf '"#,
    spira_config::unit_tier_config_integration_printf!(),
    r#"' debug "$1" "$2" debug "$3" "$4" "$3" "$(( $4 * "#,
    spira_config::unit_tier_backstop_factor!(),
    r#" ))" >> "$5"
}
unit_nextest() {
    test_env "#,
    spira_config::unit_tier_unit!("\"$HOME/round-nextest.toml\"", "dev", "--workspace"),
    r#"
}
"#,
    test_docker_fn!(),
    r#"write_round_nextest_config() {
    local secs periods tsecs tperiods
    secs="$(target/release/spira-config get spira.unit_test_deadline_secs)" && periods="$(target/release/spira-config get spira.unit_test_deadline_periods)" || { echo "round-vm: cannot read the unit-test deadline (spira.unit_test_deadline_secs, spira.unit_test_deadline_periods) from the round's config" >&2; exit 2; }
    tsecs="$(target/release/spira-config get spira.integration_test_deadline_secs)" && tperiods="$(target/release/spira-config get spira.integration_test_deadline_periods)" || { echo "round-vm: cannot read the tests/ deadline (spira.integration_test_deadline_secs, spira.integration_test_deadline_periods) from the round's config" >&2; exit 2; }
    write_unit_nextest_config "$secs" "$periods" "$tsecs" "$tperiods" "$HOME/round-nextest.toml" "$deny_filter_line"
}
unit_build_secs=0
if [ -z "$setup_only" ]; then
phase unit-build
# A host round takes the gates' build first, so it links only what differs from it.
if [ -s ~/round-take ]; then
    mapfile -t take < ~/round-take
    "${take[@]}" >&2 || echo "round-vm: nothing taken from the gates: every test program that differs from this round's own directory is linked here" >&2
fi
unit_build_mark="$HOME/round-work/.runtime/spira/batch-results/unit-build"
mkdir -p "$(dirname "$unit_build_mark")"
echo building > "$unit_build_mark"
# A compile says nothing until it ends; its logs growing is what shows it is alive.
( while kill -0 $$ 2>/dev/null; do
    cat ~/round-unit-build.log ~/round-wrapper-build.log ~/round-bins-build.log 2>/dev/null | wc -c > "${unit_build_mark}-log-bytes"
    sleep 10
done ) >/dev/null 2>&1 &
unit_build_beat=$!
drop_unit_binaries_without_dep_info
t_ut=$(date +%s)
: > ~/round-unit-build.mark
if ! unit_cargo > ~/round-unit-build.log 2>&1; then
    echo "round-vm: the round's unit-test build failed:" >&2
    tail -60 ~/round-unit-build.log >&2
    exit 4
fi
if ! unit_wrapper > ~/round-wrapper-build.log 2>&1; then
    echo "round-vm: the round's test wrapper failed to build:" >&2
    tail -60 ~/round-wrapper-build.log >&2
    exit 4
fi
if ! unit_bins > ~/round-bins-build.log 2>&1; then
    echo "round-vm: the round's workspace binaries failed to build for the unit tests:" >&2
    tail -60 ~/round-bins-build.log >&2
    exit 4
fi
kill "${unit_build_beat:-}" 2>/dev/null || true
echo built > "$unit_build_mark"
unit_build_secs=$(( $(date +%s) - t_ut ))
unit_total=$(grep -c '^ *Executable ' ~/round-unit-build.log)
echo "round-vm: built ${unit_total} unit-test binaries in $(( $(date +%s) - t_ut ))s" >&2
report_test_programs ~/round-unit-build.log ~/round-unit-build.mark >&2
prune_superseded_unit
# A host round's clippy build is handed on too: cover every crate, not only the ones this round touched.
if [ -L target/spawn-tally ] && [ -d gate/spawn-tally ]; then
    target/release/gate spawn-tally --tree . --all >&2 || echo "round-vm: spawn-tally --all did not pass: a gate rechecks what it left" >&2
fi
[ ! -f spira/target-clean.sh ] || bash spira/target-clean.sh --stamp "$HOME/round-work" >&2
fi
# One line per unit-test binary as it finishes, from cargo's own "Running" and "test result:"
# lines on stdin: UNIT-TEST <binary> ok|FAILED (k/M). The totals are the --no-run listing's.
# A nextest log (the unit tier) streams instead each red test by name, with nextest's own k/total.
# $2 is rewritten at most once per clock second (a clock of $4 lines per second when given) and at the end.
unit_stream() {
    local hz; hz="$(getconf CLK_TCK 2>/dev/null)" || hz=100
    awk -v total="$1" -v prog="$2" -v name="${3:-unit}" -v tick_lines="${4:-0}" -v hz="$hz" '
        # Some awks seed srand() by the nanosecond, not the second.
        function clock(   t) { if (tick_lines > 0) return int((NR - 1) / tick_lines); srand(); t = srand(); while (t >= 1e11) t /= 1000; return int(t) }
        function publish(force,   t) {
            if (!dirty) return
            t = clock()
            if (!force && t == wrote_at) return
            printf "%d %d%s\n", k, total, reds > prog; close(prog)
            wrote_at = t; dirty = 0; writes++
        }
        BEGIN { wrote_at = -1 }
        /^ *[A-Z][A-Za-z0-9 +-]*\[/ && index($0, "[") > 14 && index($0, "[") % 4 == 2 { lines++; next }
        /^ *Summary \[/ { nx_done = 1 }
        # A later run of the log adds its reds; k and total stay the first run'"'"'s.
        nx_done && /^    Starting [0-9]+ tests? / { nx_done = 0; later = 1 }
        nx_done { next }
        { lines++ }
        /^ *Starting [0-9]+ tests? / { if (!later) { total = $2 + 0; dirty = 1; publish(1) } next }
        match($0, /^ *[A-Z][A-Z-]+ +(\+ LEAK +)?\[[ >]*[0-9.]+s\] +\( *[0-9]+\/[0-9]+\) +[^ ]+ +/) {
            n = substr($0, RLENGTH + 1); st = $1; split(substr($0, 1, RLENGTH), c, /[()\/]/); if (!later) { k = c[2] + 0; total = c[3] + 0 }
            if (st != "PASS" && st != "LEAK" && st != "FLAKY" && st != "SKIP" && !(later && index(reds " ", " " n " "))) { reds = reds " " n; printf "round-vm: UNIT-TEST %s %s (%d/%d)\n", n, st, c[2], c[3] > "/dev/stderr"; fflush("/dev/stderr") }
            dirty = 1; publish(0); next }
        /^ *Running / { bin = $0; if (match(bin, /\(.*\)/)) { bin = substr(bin, RSTART + 1, RLENGTH - 2); sub(/.*\//, "", bin); sub(/-[0-9a-f]+$/, "", bin) } else { sub(/^ *Running /, "", bin) } cur = bin; next }
        /^ *Doc-tests / { cur = "doc-tests " $2; next }
        /^test result: / { k++; st = ($3 == "ok.") ? "ok" : "FAILED"; if (st == "FAILED") reds = reds " " cur
            printf "round-vm: UNIT-TEST %s %s (%d/%d)\n", cur, st, k, total > "/dev/stderr"; fflush("/dev/stderr")
            dirty = 1; publish(0) }
        END {
            publish(1)
            getline stat < "/proc/self/stat"; sub(/^.*\) /, "", stat); split(stat, f, " ")
            printf "round-vm: PROGRESS-COST %s lines=%d writes=%d user_ms=%d sys_ms=%d\n", name, lines, writes, f[12] * 1000 / hz, f[13] * 1000 / hz > "/dev/stderr"
        }'
}
# The test binary a cargo log last started, by file name; empty before the first.
last_binary() {
    awk '/^ *Running / { if (match($0, /\(.*\)/)) b = substr($0, RSTART + 1, RLENGTH - 2); else b = $0 } END { sub(/.*\//, "", b); print b }' "$1"
}
# Bounds a test phase's job: past <secs> it is killed and named hung (<label>: HUNG guard=<guard>).
test_phase_bound() {
    local pid="$1" secs="$2" log="$3" hung="$4" label="$5" guard="$6" end running
    end=$(( $(date +%s) + secs ))
    while kill -0 "$pid" 2>/dev/null; do
        # A wait for another client of the test daemon has its own deadline and is not this phase's time.
        [ -z "${test_daemon_waiting:-}" ] || [ ! -e "$test_daemon_waiting" ] || end=$(( $(date +%s) + secs ))
        [ "$(date +%s)" -lt "$end" ] || break
        sleep 2
    done
    kill -0 "$pid" 2>/dev/null || return 0
    running="$(last_binary "$log")"
    log_line "$hung" "round-vm: $label: HUNG guard=$guard elapsed=${secs}s; binary=${running:-none-started}; killed"
    pkill -TERM -P "$pid" 2>/dev/null; kill "$pid" 2>/dev/null
    return 0
}
# In each nextest reader, a "[" at column 18, 22, … is a log some test quoted (nextest's own is at 14).
# A log may hold several runs: each is read from its "Starting" line (4 spaces; a quoted one has more)
# to its summary, which repeats the reds.
# "<STATUS> <test>" per red test of a nextest log, once each: two runs can hold the same test.
nextest_reds() {
    awk '/^ *[A-Z][A-Za-z0-9 +-]*\[/ && index($0, "[") > 14 && index($0, "[") % 4 == 2 { next }
         /^    Starting [0-9]+ tests? / { summed = 0 } /^ *Summary \[/ { summed = 1 } summed { next }
         match($0, /^ *(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|EXEC-FAIL) +(\+ LEAK +)?\[[ >]*[0-9.]+s\] +\( *[0-9]+\/[0-9]+\) +[^ ]+ +/) { n = split(substr($0, 1, RLENGTH), head, " "); t = substr($0, RLENGTH + 1); if (!seen[head[n], t]++) print $1, t, head[n] }' "$1"
}
# "<STATUS> <binary> <test>" per red test of a nextest log, a timed-out test's stall-capture lines under its own.
nextest_red_lines() {
    awk '/^ *[A-Z][A-Za-z0-9 +-]*\[/ && index($0, "[") > 14 && index($0, "[") % 4 == 2 { next }
         /^    Starting [0-9]+ tests? / { summed = 0; cap = 0 } /^ *Summary \[/ { summed = 1 } summed { next }
         match($0, /^ *(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|EXEC-FAIL) +(\+ LEAK +)?\[[ >]*[0-9.]+s\] +\( *[0-9]+\/[0-9]+\) +[^ ]+ +/) { n = split(substr($0, 1, RLENGTH), head, " "); t = substr($0, RLENGTH + 1); cap = 0; if (!seen[head[n], t]++) { print $1, head[n], t; cap = ($1 == "TIMEOUT") } next }
         /^ *[A-Z][A-Z-]+ +(\+ LEAK +)?\[[ >]*[0-9.]+s\]/ { cap = 0 }
         cap && /^ *stall-capture:/ { sub(/^ */, ""); print "    " $0 }' "$1"
}
# Each red test's block of a nextest log: its status line and the output nextest printed under it.
nextest_fail_blocks() {
    awk '/^ *[A-Z][A-Za-z0-9 +-]*\[/ && index($0, "[") > 14 && index($0, "[") % 4 == 2 { if (keep) print; next }
         /^    Starting [0-9]+ tests? / { summed = 0; keep = 0 } /^ *Summary \[/ || /^-+$/ { summed = 1 } summed { next }
         /^ *(TRY [0-9]+ )?[A-Z][A-Z-]+ +(\+ LEAK +)?\[[ >]*[0-9.]+s\]/ { keep = ($0 ~ /^ *(TRY [0-9]+ )?(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|EXEC-FAIL) +(\+ LEAK +)?\[/) }
         keep' "$1"
}
# One line per failed test of a plain `cargo test` log: `FAIL dir:<directory> <test>` when cargo printed a
# path that names the test's directory, else (a path relative to its package) `FAIL test:<target> <test>`,
# the target read off the `(<exe>-<hash>)` of the `Running` line. A test libtest reported running over its
# slow threshold, and that never printed FAILED in its block, is `TIMEOUT <word> <test>`.
cargo_test_reds() {
    awk 'function flush(  i) { for (i = 1; i <= np; i++) if (!(pend[i] in bad)) print "TIMEOUT " word, pend[i]; np = 0; delete bad }
         /^ *Running / { flush(); word = ""; d = ""; t = ""
           if (match($0, /\(.*\)/)) { t = substr($0, RSTART + 1, RLENGTH - 2); sub(/.*\//, "", t); n = length(t); if (substr(t, n - 16, 1) == "-" && substr(t, n - 15) ~ /^[0-9a-f]+$/) t = substr(t, 1, n - 17) }
           if (match($0, /[^ ]*\/?tests\//)) { d = substr($0, RSTART, RLENGTH); sub(/\/?tests\/$/, "", d); if (d == "") d = "." } }
         d != "" { word = (d == "." && t != "") ? "test:" t : "dir:" d }
         d != "" && /^test .* \.\.\. FAILED/ { print "FAIL " word, $2; bad[$2] = 1 }
         d != "" && /^test .* has been running for over [0-9]+ seconds$/ { if (!((word, $2) in seen)) { seen[word, $2] = 1; pend[++np] = $2 } }
         END { flush() }' "$1"
}
# "<test>\t<over secs>\t<passed|failed|unfinished>" per test the watcher flagged (a tabbed line of <hung>; a guard line has no tab).
long_running() {
    [ -s "$1" ] || return 0
    awk 'FNR == NR { if (index($0, "\t") && !(substr($0, 1, index($0, "\t") - 1) in seen)) { t = substr($0, 1, index($0, "\t") - 1); seen[t] = 1; order[++n] = t } next }
         /^test .* has been running for over [0-9]+ seconds$/ { s = substr($0, 6); v = s; sub(/ has been running for over .*$/, "", s); sub(/^.* over /, "", v); sub(/ seconds$/, "", v); over[s] = v + 0; next }
         /^test .* \.\.\. (ok|FAILED)/ { s = substr($0, 6); e = (s ~ / \.\.\. ok/) ? "passed" : "failed"; sub(/ \.\.\. (ok|FAILED).*$/, "", s); end[s] = e }
         END { for (i = 1; i <= n; i++) { t = order[i]; printf "%s\t%d\t%s\n", t, over[t], (t in end) ? end[t] : "unfinished" } }' "$1" "$2"
}
long_running_end() { if [ "$1" = unfinished ]; then echo "did not finish"; else echo "then $1"; fi; }
# A red with no failing test, classified by what happened: "<KIND> binary=<name> [detail]" with
# KIND SIGNAL (a test binary killed), TIMEOUT (the guard killed the phase) or BUILD (cargo could not
# compile); empty when a test failed on its own.
test_phase_class() {
    local log="$1" hung="$2" b d t o e
    IFS=$'\t' read -r t o e < <(long_running "$hung" "$log")
    if [ -n "${t:-}" ]; then echo "TIMEOUT test=$t ran over $o s, $(long_running_end "$e")"; return; fi
    if [ -s "$hung" ]; then echo "TIMEOUT binary=$(last_binary "$log" | sed -E 's/-[0-9a-f]{16}$//')"; return; fi
    d="$(nextest_reds "$log" | awk '$1 == "TIMEOUT" { print $2; exit }')"
    if [ -n "$d" ]; then echo "TIMEOUT test=$d"; return; fi
    d="$(grep -m1 -E "process didn't exit successfully: .*\(signal: [0-9]+" "$log")" || d=""
    if [ -n "$d" ]; then
        b="$(printf '%s' "$d" | sed -E 's/.*`([^`]*)`.*/\1/; s|.*/||; s/-[0-9a-f]{16}$//')"
        echo "SIGNAL binary=$b $(printf '%s' "$d" | sed -E 's/.*\((signal: [^)]*)\).*/\1/')"
        return
    fi
    d="$(grep -m1 -E '^error: could not compile `' "$log")" || d=""
    [ -z "$d" ] || echo "BUILD binary=$(printf '%s' "$d" | sed -E 's/^error: could not compile `([^`]*)`.*/\1/')"
}
json_str() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' | tr -d '\000-\037'; }
# A red test phase's evidence: <out> (its cause, the failures and the log's tail) and <json>, the
# verdict as a record the host judges the pass from, never an exit code:
# {"stage","verdict":"red","ran_before_suites","cause","secs","last_binary","long_running":[{test,over_secs,end}],"failed":[test names]}.
test_phase_red() {
    local stage="$1" log="$2" rc="$3" secs="$4" hung="$5" out="$6" json="$7" before="$8" cause last n first=1 class t o e
    if [ "$rc" -gt 128 ]; then cause="killed by signal $(( rc - 128 ))"; else cause="exit status $rc"; fi
    [ ! -s "$hung" ] || cause="$cause, hung past its guard"
    last="$(last_binary "$log")"
    class="$(test_phase_class "$log" "$hung")"
    {
        [ -z "$class" ] || echo "${stage^^}-RED: $class"
        echo "${stage^^}-CAUSE: $cause after ${secs}s; last binary=${last:-none-started}; failures=$(( $(grep -c -E '^test .* FAILED|^test result: FAILED' "$log") + $(nextest_reds "$log" | wc -l) ))"
        nextest_reds "$log" | awk '{ print "test " $2 " ... FAILED" }'
        nextest_red_lines "$log"
        cargo_test_reds "$log"
        long_running "$hung" "$log" | while IFS=$'\t' read -r t o e; do echo "FAIL $t ran over $o s, $(long_running_end "$e")"; done
        grep -E -A8 '^(test .* FAILED|---- |error(\[|:))|panicked at|^test result: FAILED|^failures:' "$log" | head -400
        echo "--- last output of the log ---"
        tail -100 "$log"
        [ ! -s "$hung" ] || { echo "round-vm: ${stage^^}: HUNG (test<TAB>binary):"; cat "$hung"; }
    } > "$out"
    nextest_fail_blocks "$log" | head -4000 > "${out%.out}-failures.out"
    [ -s "${out%.out}-failures.out" ] || rm -f "${out%.out}-failures.out"
    {
        printf '{"stage":"%s","verdict":"red","ran_before_suites":%s,"cause":"%s","secs":%s,"last_binary":"%s","long_running":[' \
            "$stage" "$before" "$(json_str "$cause")" "$secs" "$(json_str "$last")"
        while IFS=$'\t' read -r t o e; do
            [ -n "$t" ] || continue
            [ -n "$first" ] || printf ','
            first=""
            printf '{"test":"%s","over_secs":%s,"end":"%s"}' "$(json_str "$t")" "$o" "$e"
        done < <(long_running "$hung" "$log")
        printf '],"failed":['
        first=1
        while IFS= read -r n; do
            [ -n "$n" ] || continue
            [ -n "$first" ] || printf ','
            first=""
            printf '"%s"' "$(json_str "$n")"
        done < <({ grep -oE '^test [^ ]+ \.\.\. FAILED' "$log" | awk '{print $2}'; nextest_reds "$log" | awk '{print $2}'; long_running "$hung" "$log" | cut -f1; } | sort -u | head -200)
        printf ']}\n'
    } > "$json"
}
phase release
# The round's one source of config: the round base's complete fixture, with this VM's own paths
# declared over it. Not the merged tree's: a key the round adds must reach config only through
# the head's delta, as it reaches production. Nothing here is searched for or defaulted: a
# tree's binaries build every child PATH from the declared release and `path`, never from this
# script's own PATH, so the VM's dolt and cargo (outside the release) are declared here.
mkdir -p "$HOME/round-work/.runtime/spira" "$HOME/round-scratch"
git -C "$HOME/round-work" show origin/base:spira/testlib/complete.toml > "$HOME/round-base-complete.toml" || { echo "round-vm: cannot read spira/testlib/complete.toml from the round's base" >&2; exit 2; }
cat > "$HOME/round-config.toml" <<ROUNDCFG
[spira]
run = "$HOME/round-work/.runtime/spira"   # where REMOTE_RESULTS pulls batch-results from
releases = "$HOME/round-releases"
path = "$HOME/spira-env/bin:$CARGO_HOME/bin:$HOME/.cargo/bin"
testenv_scratch_root = "$HOME/round-scratch"
preflight_cache_root = "$HOME/round-preflight"
home_repo = "spira"
batch_maxpar = $maxpar
testenv_network = "$testenv_network"
testenv_fixture_security = $testenv_fixture_security
container_backend = "$ctr_backend"
docker_host = "$ctr_endpoint"
tailscale = $tailscale
$testenv_limits

# home_repo names the repo; this section says where it is on the VM and what its base is
# (origin/base, the mirror ref the lint already compares against). Without it testenv cannot
# resolve the base and every pass faults reason=base-ref.
[repo.spira]
path = "$HOME/round-work"
base = "origin/base"
ROUNDCFG
export SPIRA_TOML="$HOME/round-base-complete.toml:$HOME/round-config.toml"
SPIRA_TOML="$(target/release/release config-stage "$HOME/round-work")" || { echo "round-vm: CONFIG-DELTA: RED — the head's config delta does not apply on the merged tree" >&2; exit 4; }
# A layer can name a file in round-work, which an attribution rerun checks out over; the legs read a copy.
frozen="$HOME/round-config.d"; rm -rf "$frozen"; mkdir -p "$frozen"
# The controller owns how this round runs: a delta that changes one of these lands, but not here.
for owned in "container_backend=$ctr_backend" "docker_host=$ctr_endpoint" "testenv_network=$testenv_network" "testenv_fixture_security=$testenv_fixture_security" "tailscale=$tailscale"; do
    key="${owned%%=*}" want="${owned#*=}"
    staged="$(SPIRA_HOME="$HOME/round-work/spira" SPIRA_TOML="$SPIRA_TOML" target/release/spira-config get "spira.$key")" || staged="(unreadable)"
    [ "$staged" = "$want" ] || echo "round-vm: ROUND-OWNED: the head's config delta makes $key '$staged'; this round runs on '$want'" >&2
done
cat > "$HOME/round-owned.toml" <<ROUNDOWNED
[spira]
container_backend = "$ctr_backend"
docker_host = "$ctr_endpoint"
testenv_network = "$testenv_network"
testenv_fixture_security = $testenv_fixture_security
tailscale = $tailscale
ROUNDOWNED
SPIRA_TOML="$SPIRA_TOML:$HOME/round-owned.toml"
IFS=: read -ra layer_files <<< "$SPIRA_TOML"; frozen_spec=""
for i in "${!layer_files[@]}"; do cp "${layer_files[$i]}" "$frozen/layer$i.toml"; frozen_spec="${frozen_spec:+$frozen_spec:}$frozen/layer$i.toml"; done
SPIRA_TOML="$frozen_spec"
export SPIRA_TOML
release_red() {
    echo "round-vm: RELEASE-VERIFY: RED at $1 — the head's release cannot be built and verified, so it could not land:" >&2
    awk 'NF && (/is not declared/ || n++ < 20)' ~/round-release.err >&2
    exit 4
}
release_host_conflict() {
    [ "$2" = 83 ] || return 0
    echo "round-vm: RELEASE-HOST-CONFLICT at $1 — executables this worker has and a clean worker of its executor lacks refuse the head's release; the host's, not the head's, so the round is not judged:" >&2
    awk 'NF && n++ < 20' ~/round-release.err >&2
    exit 83
}
image_entries=/etc/spira-round-image-entries
SPIRA_HOME="$HOME/round-work/spira" SPIRA_TOML="$SPIRA_TOML" target/release/spira-config validate > /dev/null 2> ~/round-release.err || release_red "config"
rel_sha="$(SPIRA_HOME="$HOME/round-work/spira" target/release/release build "$(git rev-parse HEAD)" --repo "$HOME/round-work" --bin-dir "$HOME/round-work/target/release" --clean-image-entries "$image_entries" --releases "$HOME/round-releases" 2> ~/round-release.err)" || { release_host_conflict build $?; release_red "build"; }
SPIRA_HOME="$HOME/round-work/spira" target/release/release verify "$rel_sha" --no-pre-activate --clean-image-entries "$image_entries" --releases "$HOME/round-releases" > /dev/null 2> ~/round-release.err || { release_host_conflict verify $?; release_red "verify"; }
prune_release_intermediates
prune_other_releases "$rel_sha"
export SPIRA_RELEASE="$HOME/round-releases/$rel_sha"
export SPIRA_HOME="$SPIRA_RELEASE/spira"
export SPIRA_REPO="$HOME/round-work"
export PATH="$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:$HOME/spira-env/bin:$CARGO_HOME/bin:$HOME/.cargo/bin:$system_path"
got="$(command -v spira-config || true)"
if [ "$got" != "$SPIRA_RELEASE/bin/spira-config" ]; then
    echo "round-vm: spira-config resolves to ${got:-nothing}, not the staged release $SPIRA_RELEASE" >&2
    exit 2
fi
check_round_owned() {
    local owned key want frozen_value
    for owned in "container_backend=$ctr_backend" "docker_host=$ctr_endpoint" "testenv_network=$testenv_network" "testenv_fixture_security=$testenv_fixture_security" "tailscale=$tailscale"; do
        key="${owned%%=*}" want="${owned#*=}"
        frozen_value="$(spira-config get "spira.$key")" || { echo "round-vm: ROUND-CONFIG: cannot read $key from the round's frozen config; the controller sent '$want'" >&2; exit 2; }
        [ "$frozen_value" = "$want" ] || { echo "round-vm: ROUND-CONFIG: $key is '$frozen_value' in the round's frozen config and '$want' from the controller" >&2; exit 2; }
    done
    spira-config container-backend > /dev/null || { echo "round-vm: ROUND-CONFIG: container_backend '$ctr_backend' and docker_host '$ctr_endpoint', frozen and from the controller, are refused" >&2; exit 2; }
}
check_round_owned
# The attribution reruns (spool.rs REMOTE_ATTR_SCRIPT) source this and run the batch, which
# refuses without the round's config: SPIRA_TOML rides with the release (sp-anhnd6).
printf 'export SPIRA_RELEASE=%q\nexport SPIRA_HOME=%q\nexport SPIRA_REPO=%q\nexport SPIRA_TOML=%q\nexport PATH=%q\nexport CARGO_HOME=%q\nexport RUSTC_WRAPPER=%q\nexport SCCACHE_SERVER_PORT=%q\nexport SCCACHE_WEBDAV_ENDPOINT=%q\nexport SCCACHE_WEBDAV_KEY_PREFIX=%q\n' "$SPIRA_RELEASE" "$SPIRA_HOME" "$SPIRA_REPO" "$SPIRA_TOML" "$PATH" "${CARGO_HOME:-}" "${RUSTC_WRAPPER:-}" "${SCCACHE_SERVER_PORT:-}" "${SCCACHE_WEBDAV_ENDPOINT:-}" "${SCCACHE_WEBDAV_KEY_PREFIX:-}" > ~/round-launcher.env
printf '%s' "$deny_list" > ~/round-deny-list
export SPIRA_TEST_DENY_LIST="$HOME/round-deny-list"
printf 'export SPIRA_TEST_DENY_LIST=%q\nexport SPIRA_ROUND_MEMBERS=%q\n' "$SPIRA_TEST_DENY_LIST" "$members" >> ~/round-launcher.env
[ -z "$setup_only" ] || mv ~/round-launcher.env ~/round-launcher.env.pending
echo "round-vm: launcher: SPIRA_RELEASE=$SPIRA_RELEASE" >&2
image_absent_red() {
    local res="$HOME/round-work/.runtime/spira/batch-results"
    echo "$1" >&2
    mkdir -p "$res"
    printf '%s\n' "$1" > "$res/fence-round-image.out"
    echo "red $(date +%s) 0 - - - 1" > "$res/fence-round-image.result"
    exit 1
}
phase image
ctr_fit || exit 2
tag="$(testenv container tag)" || tag=""
# A ROUND NEVER COLD-BUILDS ITS IMAGE (law-unexpected-image-builds-are-killed-then-fixed,
# sp-lktok). An absent image means this VM predates the template, or the template predates
# the tree: refuse at once, naming it, rather than compile toolchains for twenty minutes in
# the critical path. Exit 3 (cannot tell): no verdict was reached.
if [ -z "$tag" ]; then
    image_absent_red "round-vm: IMAGE-ABSENT: testenv could not compute the image tag for this tree — refusing to run (a round never builds its image)"
elif image_id="$(ctr_image_id "localhost/spira-testenv:$tag")"; then
    echo "round-vm: template image: localhost/spira-testenv:$tag present" >&2
    ctr_record "$image_id"
else
    image_absent_red "round-vm: IMAGE-ABSENT: localhost/spira-testenv:$tag is not on this VM — refusing to cold-build it (law-unexpected-image-builds-are-killed-then-fixed); refresh the template with round-vm template"
fi
# The test sandbox (tools/test-sandbox/runner) runs bwrap inside a fixture. Proved here, before
# any suite, in a fixture `testenv container up` starts from the round's own config, so the
# network and security profile are the ones every suite's fixture gets.
probe_red() { echo "round-vm: $1: $2" >&2; exit 3; }
probe_fixture="spira-probe-$$-$t_start"
probe_up="$(ROUND_PASS_RECORD_UP=1 testenv container up --no-build --name "$probe_fixture" --checkout "$HOME/round-work" 2>&1)" ||
    probe_red BWRAP-PROBE-START-FAILED "the fixture did not start from localhost/spira-testenv:$tag: $probe_up"
# `up` does not wait for the whole user session, so ask until it is there or the wait is spent.
probe_session_up() {
    local ask
    for ask in $(seq 30); do
        probe_session="$(testenv container probe --name "$probe_fixture" 2>&1)" && return 0
        sleep 1
    done
    return 1
}
probe_session_up ||
    probe_red BWRAP-PROBE-SESSION-FAILED "spirauser's user session did not come up in the fixture: $probe_up $probe_session $(testenv container exec --name "$probe_fixture" --user spirauser systemctl --user is-system-running 2>&1 || true)"
if bwrap_probe="$(testenv container exec --name "$probe_fixture" --user spirauser bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc true 2>&1)"; then
    echo "round-vm: BWRAP-PROBE: ok — bwrap made its namespaces and /proc inside localhost/spira-testenv:$tag as spirauser" >&2
else
    probe_red BWRAP-PROBE-FAILED "bwrap cannot sandbox a test inside localhost/spira-testenv:$tag: $bwrap_probe"
fi
drop_probe_fixture
setup_secs=$(( $(date +%s) - t_start - unit_build_secs ))
if [ -n "$setup_only" ]; then
    write_round_nextest_config
    mv ~/round-launcher.env.pending ~/round-launcher.env
    echo "round-vm: SETUP: this home is ready for attribution reruns; no check of the round ran" >&2
    exit 0
fi
if [ -n "$registry" ]; then export SPIRA_TESTENV_REGISTRY="$registry"; fi
disk_report build
# Each passed suite is recorded to the resume prefix as it passes, so a VM that dies loses none.
# A prefix the VM cannot write is named here, once, with the cause: a round that records nothing
# otherwise looks the same as one that recorded everything until its re-run skips nothing.
if [ -z "$resume_url" ]; then
    echo "round-vm: RESUME-OFF: no resume prefix is configured (round_vm_resume_url); a re-run of this tree runs every suite" >&2
elif [ "${resume_url#dir:}" != "$resume_url" ]; then
    export SPIRA_TESTENV_RESUME="$resume_url" ROUND_RESUME_PASS="$resume_pass"
    echo "round-vm: RESUME: recording passed suites to ${resume_url#dir:}" >&2
else
    if [ -d "$HOME/round-resume-aws" ]; then
        export AWS_SHARED_CREDENTIALS_FILE="$HOME/round-resume-aws/credentials"
        [ ! -f "$HOME/round-resume-aws/config" ] || export AWS_CONFIG_FILE="$HOME/round-resume-aws/config"
    fi
    resume_probe() {
        local obj="${resume_url%/}/.probe" cp="aws s3 cp --only-show-errors --cli-connect-timeout 5 --cli-read-timeout 15"
        printf probe | $cp - "$obj" || return 1
        [ "$($cp "$obj" -)" = probe ] || { echo "the probe object was written but does not read back" >&2; return 1; }
    }
    if probe_err="$(resume_probe 2>&1)"; then
        export SPIRA_TESTENV_RESUME="$resume_url" ROUND_RESUME_PASS="$resume_pass"
        echo "round-vm: RESUME: recording passed suites to $resume_url" >&2
    else
        echo "round-vm: RESUME-FAILED: the resume prefix $resume_url cannot be written from this VM, so a re-run of this tree skips nothing: ${probe_err//$'\n'/ }" >&2
    fi
fi
sig_out="$HOME/round-work/.runtime/spira/tsd/vm-signals.jsonl"
mkdir -p "$(dirname "$sig_out")"
cpu_now() { awk '/^cpu /{t=0; for(i=2;i<=9;i++) t+=$i; print t, $6, $9}' /proc/stat; }
(
    prev="$(cpu_now)"
    while sleep 10; do
        cur="$(cpu_now)"
        psi="$(awk '/^some/{sub("avg10=","",$2); print $2}' /proc/pressure/io 2>/dev/null)"
        infl="$(cat /sys/block/*/inflight 2>/dev/null | awk '{s+=$1+$2} END{print s+0}')"
        printf '%s %s %s %s\n' "$prev" "$cur" "${psi:-0}" "$infl" | awk -v ts="$(date -u +%Y-%m-%dT%H:%M:%SZ)" -v host="$(hostname)" \
            '{dt=$4-$1; if (dt<=0) next; printf "{\"ts\":\"%s\",\"host\":\"%s\",\"family\":\"vm-signals\",\"iowait_pct\":%.2f,\"steal_pct\":%.2f,\"io_psi_some_avg10\":%s,\"disk_inflight\":%d}\n", ts, host, 100*($5-$2)/dt, 100*($6-$3)/dt, $7, $8}' >> "$sig_out"
        prev="$cur"
    done
) &
sampler_pid=$!
set +e
# THE ROUND'S LINT: the full spira-lint on the merged tree against the landing ref, before the suites.
# A hit is a red round; its typed findings record goes to the host, which attributes it. Recorded as a suite result after the suites, so a certifier reading results sees it.
phase lint
lint_rc=0
lint_secs=0
if [ -n "$lint" ]; then
    t_lint=$(date +%s)
    gated=()
    for member in $members; do gated+=(--gate-bead "$member"); done
    for member in $upgrade_members; do gated+=(--upgrade-member "$member"); done
    rm -f ~/round-lint.findings.jsonl
    if [ "${#gated[@]}" -eq 0 ]; then
        : > ~/round-lint.out
        echo "round-vm: LINT: refused: the round's members cannot be read (no batch named, or a named batch's lifecycle record names none), and test-id-row-orphan is not judged without them; spira-lint was not run" > ~/round-lint.err
        lint_rc=2
    else
        "$HOME/round-work/target/release/spira-lint" --root "$HOME/round-work" --base origin/base --deny-list "$HOME/round-deny-list" "${gated[@]}" --findings ~/round-lint.findings.jsonl > ~/round-lint.out 2> ~/round-lint.err
        lint_rc=$?
    fi
    lint_secs=$(( $(date +%s) - t_lint ))
    if [ "$lint_rc" -ne 0 ]; then
        cat ~/round-lint.out ~/round-lint.err > ~/round-lint.report
        phase_failed lint "$lint_rc"
        echo "round-vm: LINT: RED (spira-lint rc=$lint_rc)" >&2
        head -60 ~/round-lint.report >&2
    fi
    echo "round-vm: LINT: ${lint_secs}s of the 900s cap (rc=$lint_rc)" >&2
fi
# THE TREE'S FENCES, on the merged tree: the host's `gate fences` list (name<TAB>command per line),
# each run in the tree root against the mirrored landing ref, one after another and all before the
# unit tier starts, and without the round's sccache: a fence that compiles (build-fence) must not
# load the server the unit tests' own cargo builds connect to. Each one's seconds go to the
# fence-times file; a red one is recorded as fence-<name>.result and makes the round red; one that exits 75 could not judge: it is a fault phase and exit 3, never a red. A
# green one writes no .result: the top directory of the results holds .result files only when
# the pass ended before the suites.
fence_fail=""
fence_unjudged=""
fence_res="$HOME/round-work/.runtime/spira/batch-results"
# A fence's verdict lines go ahead of its head, which its containers' logs can fill.
fence_excerpt() {
    grep -E '^alert-drill: (red|could not run)|^fence:|could not run|fired, its post was lost' "$1" | head -n 40
    head -40 "$1"
}
fence_run() {
    local name="$1" cmd="$2" t0 frc
    t0=$(date +%s)
    ( cd "$HOME/round-work" && env -u RUSTC_WRAPPER CARGO_BUILD_JOBS="$(nproc)" SPIRA_GATE_BASE=origin/base SPIRA_GATE_BRANCH=HEAD STEP_INPUTS_FILE="$fence_res/step-inputs.jsonl" bash -c "$cmd" ) < /dev/null > ~/round-fence-"$name".out 2>&1
    frc=$?
    mkdir -p "$fence_res"
    echo "$name $(( $(date +%s) - t0 )) $frc" >> "$fence_res/fence-times"
    kept_log=$(sed -n 's/^round-image-preflight: kept log: //p' ~/round-fence-"$name".out | tail -n 1)
    if [ -n "$kept_log" ] && [ -f "$kept_log" ]; then
        cp "$kept_log" "$fence_res/preflight-kept.log"
        grep '^round-image-preflight: stage seconds: ' ~/round-fence-"$name".out | tail -n 1 > "$fence_res/preflight-stage-times"
    fi
    if [ "$frc" -eq 75 ]; then
        echo "round-vm: FENCE $name: NO VERDICT (rc=75)" >&2
        fence_excerpt ~/round-fence-"$name".out >&2
        fence_unjudged="$fence_unjudged $name"
        fault_phase="fence-$name" fault_rc=75
        cp ~/round-fence-"$name".out "$fence_res/fence-$name.out"
    elif [ "$frc" -ne 0 ]; then
        echo "round-vm: FENCE $name: RED (rc=$frc)" >&2
        fence_excerpt ~/round-fence-"$name".out >&2
        fence_fail="$fence_fail $name"
        phase_failed "fence-$name" "$frc"
        cp ~/round-fence-"$name".out "$fence_res/fence-$name.out"
        echo "red $(date +%s) $(( $(date +%s) - t0 )) - - - $frc" > "$fence_res/fence-$name.result"
    elif grep 'fired, its post was lost' ~/round-fence-"$name".out >&2; then
        cp ~/round-fence-"$name".out "$fence_res/fence-$name.out"
    fi
}
phase fences
if [ -n "$lint" ]; then
    while IFS=$'\t' read -r fname fcmd; do
        [ -n "$fname" ] || continue
        fence_run "$fname" "$fcmd"
    done <<< "$fences"
fi
if [ -n "$fence_unjudged" ]; then
    echo "round-vm: FENCE NO VERDICT:$fence_unjudged: the round is not judged" >&2
    kill "$sampler_pid" 2>/dev/null
    exit 3
fi
# LINT AND FENCES ARE LOW-PASS FILTERS: a red one ends the pass HERE, before any unit test or
# suite runs, so no validation work is spent on a tree they already refuse (per Ryan 2026-10-29).
if [ -n "$lint" ] && { [ "${lint_rc:-0}" -ne 0 ] || [ -n "$fence_fail" ]; }; then
    early="$HOME/round-work/.runtime/spira/batch-results"
    mkdir -p "$early"
    if [ "${lint_rc:-0}" -ne 0 ]; then
        cp ~/round-lint.report "$early/spira-lint.out" 2>/dev/null || cp ~/round-lint.out "$early/spira-lint.out"
        cp ~/round-lint.findings.jsonl "$early/spira-lint.findings.jsonl" 2>/dev/null
        echo "red 1 ${lint_secs:-0} - - - $lint_rc" > "$early/spira-lint.result"
    fi
    echo "$(date +%s) verdict RED lint-or-fence" >> "$early/run.events"
    echo "round-vm: LINT/FENCE RED before the suites: no unit test or suite was run" >&2
    kill "$sampler_pid" 2>/dev/null
    exit 1
fi
write_integration_timings() {
    { echo "unit_build_secs 0"; echo "unit_secs $1"; echo "load1 $2"; grep -E '"#,
    spira_config::unit_tier_timing_lines!(),
    r#"' ~/round-integration-tests.log; } > "$rdir/integration-timings" || true
}
# THE WORKSPACE'S OWN TESTS, once per round (per Ryan 2026-10-05: no suite invokes cargo), in the
# standard two phases (sp-cddf76). UNIT FIRST: the tests inside src/ run to the end
# BEFORE any suite. They are the cheapest red the round can find, so a red there ends the pass:
# unit.json records it and no suite is run. THEN THE INTEGRATION TESTS (every crate's tests/) run beside the suites, and a red there makes the round red: integration.json.
# No suite has run when either record is written, so both go at the top of the results, where
# the host pulls them by name (TEST_PHASE_FILES).
"#,
    container_fn!(),
    r#"# Runs the listed tests under the phase bound; $1 is 0 while nothing else is red. Returns 1 when one
# failed; ends the pass when they were not judged and nothing is red.
container_step() {
    local names t0 pid crc
    ct_secs=0
    names="$(listed_names ~/round-unit-tests.log ~/round-integration-tests.log | paste -sd, -)" && [ -n "$names" ] || {
        echo "round-vm: the round found no test marked as needing nested containers, or marked one twice" >&2
        crc=3
    }
    if [ -z "${crc:-}" ]; then
        t0=$(date +%s)
        container_run "$names" testenv round >> ~/round-integration-tests.log 2>&1 &
        pid=$!
        test_phase_bound "$pid" "$cap" ~/round-integration-tests.log "$integ_hung" CONTAINER-TESTS container-tests-cap
        wait "$pid"; crc=$?
        ct_secs=$(( $(date +%s) - t0 ))
        echo "round-vm: CONTAINER-TESTS took ${ct_secs}s (rc=$crc)" >&2
    fi
    case "$crc" in
    0) return 0 ;;
    3)
        echo "round-vm: FAULT: the tests needing a container backend were not judged: $names" >&2
        [ "$1" -eq 0 ] || return 0
        phase_failed integration-tests 3
        tail -n 40 ~/round-integration-tests.log >&2
        kill "$sampler_pid" 2>/dev/null
        exit 3 ;;
    *) return 1 ;;
    esac
}
if [ -n "$only" ]; then
    phase "only-$only"
    rdir="$HOME/round-work/.runtime/spira/batch-results"
    mkdir -p "$rdir"
    only_t0=$(date +%s)
    case "$only" in
    integration-tests)
        integ_hung="$HOME/round-integration-hung"
        : > "$integ_hung"
        rc=0
        write_round_nextest_config
        test_docker_ready || { kill "$sampler_pid" 2>/dev/null; exit 3; }
        test_env "#,
    spira_config::unit_tier_integration!("\"$HOME/round-nextest.toml\"", "dev", "--workspace"),
    r#" > ~/round-integration-tests.log 2>&1 || rc=$?
        daemon_scope=--workspace daemon_tests >> ~/round-integration-tests.log 2>&1 || rc=$(daemon_rc "$rc" $?)
        [ "$rc" -ne 75 ] || { phase_failed integration-tests 75; test_daemon_record_held; kill "$sampler_pid" 2>/dev/null; exit 3; }
        container_step $(( rc != 0 )) || { [ "$rc" -ne 0 ] || rc=1; }
        write_integration_timings "$(( $(date +%s) - only_t0 ))" "$(cut -d' ' -f1 /proc/loadavg)"
        if [ "$rc" -ne 0 ]; then
            phase_failed integration-tests "$rc"
            test_phase_red integration-tests ~/round-integration-tests.log "$rc" "$(( $(date +%s) - only_t0 ))" "$integ_hung" "$rdir/integration-tests.out" "$rdir/integration.json" false
        fi
        ;;
    *)
        : > ~/round-runner.out
        SPIRA_ROUND_BATCH_ID="${round_batch:-}" testenv --artifacts "$HOME/round-work/target/release" --mode parallel --suites "$only" round 2>&1 | round_copy ~/round-runner.out >&2
        rc=${PIPESTATUS[0]}
        [ "$rc" -eq 0 ] || phase_failed "$only" "$rc"
        ;;
    esac
    echo "round-vm: ONLY $only: rc=$rc, $(( $(date +%s) - only_t0 ))s" >&2
    kill "$sampler_pid" 2>/dev/null
    stage_bins || echo "round-vm: staging the binaries failed" >&2
    exit "$rc"
fi
phase unit-tests
rdir="$HOME/round-work/.runtime/spira/batch-results"
write_unit_timings() {
    { echo "unit_build_secs $unit_build_secs"; echo "unit_secs $unit_secs"; echo "load1 $(cut -d' ' -f1 /proc/loadavg)"; grep -E '"#,
    spira_config::unit_tier_timing_lines!(),
    r#"' ~/round-unit-tests.log; } > "$rdir/unit-timings" || true
}
# One line per `test:` row of the deny list ($1) saying whether nextest ($2) reported a test ending `::<id>` skipped.
unit_registry_skips() {
    [ -r "$1" ] && [ -r "$2" ] || return 0
    awk -F'\t' 'NR == FNR { if ($2 ~ /^test:/) { row[++n] = substr($2, 6); state[n] = $1 } next }
        /^ *SKIP +\[/ { for (i = 1; i <= n; i++) { suffix = "::" row[i]; if (length($NF) > length(suffix) && substr($NF, length($NF) - length(suffix) + 1) == suffix) seen[row[i]] = 1 } }
        END { for (i = 1; i <= n; i++) if (row[i] in seen) printf "round-vm: %s: SKIPPED (registry %s) test:%s\n", tier, state[i], row[i] > "/dev/stderr"
              else printf "round-vm: %s: registry row test:%s matched no test in the run\n", tier, row[i] > "/dev/stderr" }' tier="${3:-UNIT-TESTS}" "$1" "$2"
}
unit_progress="$rdir/unit-progress"
integ_progress="$rdir/integration-progress"
mkdir -p "$rdir"
unit_lib_total=$(grep -c '^ *Executable unittests ' ~/round-unit-build.log)
integ_total=$(( unit_total - unit_lib_total ))
rm -f "$unit_progress"
echo "0 $integ_total" > "$integ_progress"
: > ~/round-unit-tests.log
unit_hung="$HOME/round-unit-hung"
: > "$unit_hung"
unit_t0=$(date +%s)
write_round_nextest_config
unit_nextest > ~/round-unit-tests.log 2>&1 &
unit_pid=$!
tail -n +1 -f --pid="$unit_pid" ~/round-unit-tests.log | unit_stream "$unit_lib_total" "$unit_progress" unit &
stream_pid=$!
test_phase_bound "$unit_pid" "$cap" ~/round-unit-tests.log "$unit_hung" UNIT-TESTS unit-cap
wait "$unit_pid"; unit_rc=$?
unit_secs=$(( $(date +%s) - unit_t0 ))
wait "$stream_pid"
[ ! -s "$unit_hung" ] || [ "$unit_rc" -ne 0 ] || unit_rc=1
echo "round-vm: UNIT-TESTS took ${unit_secs}s (${unit_lib_total} test binaries)" >&2
write_unit_timings
unit_registry_skips ~/round-deny-list ~/round-unit-tests.log
if [ "$unit_rc" -eq 0 ]; then
    echo "round-vm: UNIT-TESTS: PASS ($(awk '/^ *Summary \[/ { print $4 }' ~/round-unit-tests.log) tests, $(awk '/^ *Summary \[/ { for (i = 1; i < NF; i++) if ($(i+1) ~ /^skipped/) print $i }' ~/round-unit-tests.log | grep . || echo 0) skipped)" >&2
else
    phase_failed unit-tests "$unit_rc"
    echo "round-vm: UNIT-TESTS: FAIL (unit run rc=$unit_rc):" >&2
    grep -E -A3 '^(test .* FAILED|---- |error(\[|:))|panicked at|^ *(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|EXEC-FAIL) +(\+ LEAK +)?\[' ~/round-unit-tests.log | head -120 >&2
    test_phase_red unit-tests ~/round-unit-tests.log "$unit_rc" "$unit_secs" "$unit_hung" "$rdir/unit-tests.out" "$rdir/unit.json" true
    echo "round-vm: UNIT-TESTS RED before the suites: no suite was run" >&2
    disk_report_last unit-red
    kill "$sampler_pid" 2>/dev/null
    exit 1
fi
test_daemon_waiting="$HOME/round-daemon-waiting"
rm -f "$test_daemon_waiting"
test_docker_ready || { kill "$sampler_pid" 2>/dev/null; exit 3; }
integ_cargo() {
    local rc=0
    test_env "#,
    spira_config::unit_tier_integration!("\"$HOME/round-nextest.toml\"", "dev", "--workspace"),
    r#" || rc=$?
    daemon_scope=--workspace daemon_tests || rc=$(daemon_rc "$rc" $?)
    return "$rc"
}
: > ~/round-integration-tests.log
integ_hung="$HOME/round-integration-hung"
: > "$integ_hung"
integ_t0=$(date +%s)
integ_end="$HOME/round-integration-end"
integ_load="$HOME/round-integration-load1"
rm -f "$integ_end" "$integ_load"
# The job stamps its own end: it is collected only after the suites, so the wait says nothing of its length.
( integ_cargo; r=$?; date +%s > "$integ_end"; cut -d' ' -f1 /proc/loadavg > "$integ_load"; exit "$r" ) > ~/round-integration-tests.log 2>&1 &
integ_pid=$!
tail -n +1 -f --pid="$integ_pid" ~/round-integration-tests.log | unit_stream "$integ_total" "$integ_progress" integration &
integ_stream_pid=$!
# THE CAP CLOCK runs from testenv's first suite to the corpus's end: container setup, post-processing,
# the unit tier before it and the pulls are outside it, each under its own guard. testenv's "running N
# suite(s)" line is the start mark.
suites_cap_guard() {
    local mark="$1" cap="$2" fired="$3" pid alive; shift 3
    until [ -e "$mark" ]; do
        alive=""
        for pid in "$@"; do kill -0 "$pid" 2>/dev/null && alive=1; done
        [ -n "$alive" ] || return 0
        sleep 1
    done
    sleep "$cap"
    for pid in "$@"; do
        if kill -0 "$pid" 2>/dev/null; then
            echo "$(( $(date +%s) - $(stat -c %Y "$mark") ))" > "$fired"
            kill -TERM "$pid" 2>/dev/null
        fi
    done
    sleep 5
    for pid in "$@"; do kill -KILL "$pid" 2>/dev/null; done
}
suites_mark_stream() {
    local line
    while IFS= read -r line || [ -n "$line" ]; do
        printf '%s\n' "$line"
        case "$line" in *"batch: running "*" suite(s)"*) [ -e "$suites_mark" ] || : > "$suites_mark" ;; esac
    done
}
suites_mark="$HOME/round-suites-mark"
runner_out="$HOME/round-runner.out"
: > "$runner_out"
cap_fired="$HOME/round-cap-fired"
rm -f "$suites_mark" "$cap_fired"
phase suites
t_suites=$(date +%s)
echo "round-vm: SUITES-CLOCK: start (cap ${cap}s from the first suite)" >&2
over_cap=""
# The suites run on the build above (--artifacts: testenv never runs cargo a second time).
if [ -z "$suites" ]; then
    echo "round-vm: SUITES: none selected — no suite batch" >&2
    mkdir -p "$rdir"
    printf 'tree=%s\n' "$(git -C "$HOME/round-work" rev-parse 'HEAD^{tree}')" > "$rdir/batch.meta"
    printf 'ok 1 0 - - - 0\n' > "$rdir/unit-tests.result"
    true &
else
    SPIRA_ROUND_BATCH_ID="${round_batch:-}" testenv --mode parallel --artifacts "$HOME/round-work/target/release" --suites "$suites" round > >(suites_mark_stream | round_copy "$runner_out") 2> >(suites_mark_stream | round_copy "$runner_out" >&2) &
fi
testenv_pid=$!
suites_cap_guard "$suites_mark" "$cap" "$cap_fired" "$testenv_pid" &
guard_pid=$!
wait "$testenv_pid"
rc=$?
[ "$rc" -eq 0 ] || phase_failed suites "$rc"
phase integration-tests
pkill -P "$guard_pid" 2>/dev/null; kill "$guard_pid" 2>/dev/null; wait "$guard_pid" 2>/dev/null
[ -e "$cap_fired" ] && over_cap=1
case "$rc" in 124|137) over_cap=1 ;; esac
batch_results="$HOME/round-work/.runtime/spira/batch-results"
ff="$(find "$batch_results" -name fixture-fault.out 2>/dev/null | head -1)"
if [ -n "$ff" ] && [ "$ff" != "$batch_results/fixture-fault.out" ]; then cp -f "$ff" "$batch_results/fixture-fault.out"; fi
if [ -e "$suites_mark" ]; then suites_clock=$(( $(date +%s) - $(stat -c %Y "$suites_mark") )); else suites_clock=$(( $(date +%s) - t_suites )); fi
echo "round-vm: SUITES-CLOCK: ${suites_clock}s of the ${cap}s cap" >&2
if [ -n "$over_cap" ]; then
    echo "round-vm: OVER-CAP: guard=suites-cap elapsed=${suites_clock}s cap=${cap}s — the suites ran past the cap" >&2
    echo "over-cap guard=suites-cap elapsed=${suites_clock}s cap=${cap}s — the suites ran past the cap" > "$batch_results/round-fault-kind"
fi
if kill -0 "$integ_pid" 2>/dev/null; then echo "round-vm: INTEGRATION-TESTS: waiting (suites done, integration tests still running)" >&2; fi
test_phase_bound "$integ_pid" "$post_guard" ~/round-integration-tests.log "$integ_hung" INTEGRATION-TESTS integration-post
wait "$integ_pid"; integ_rc=$?
if [ "$integ_rc" -eq 75 ] && [ "$rc" -eq 0 ]; then
    phase_failed integration-tests 75
    test_daemon_record_held
    tail -n 5 ~/round-integration-tests.log >&2
    kill "$sampler_pid" 2>/dev/null
    exit 3
fi
integ_secs=$(( $(cat "$integ_end" 2>/dev/null || date +%s) - integ_t0 ))
wait "$integ_stream_pid"
[ ! -s "$integ_hung" ] || [ "$integ_rc" -ne 0 ] || integ_rc=1
echo "round-vm: INTEGRATION-TESTS took ${integ_secs}s (tests/, ${integ_total} test binaries, beside the suites)" >&2
write_integration_timings "$integ_secs" "$(cat "$integ_load")"
unit_registry_skips ~/round-deny-list ~/round-integration-tests.log INTEGRATION-TESTS
container_step $(( rc != 0 || integ_rc != 0 )) || { [ "$integ_rc" -ne 0 ] && [ "$integ_rc" -ne 75 ] || integ_rc=1; }
integ_secs=$(( integ_secs + ct_secs ))
if [ "$integ_rc" -eq 0 ]; then
    echo "round-vm: INTEGRATION-TESTS: PASS ($(awk '/^ *Summary \[/ { print $4 }' ~/round-integration-tests.log | paste -sd+) tests)" >&2
elif [ "$integ_rc" -eq 75 ]; then
    echo "round-vm: INTEGRATION-TESTS: the daemon tests did not run, the daemon stayed held; the suites' red stands" >&2
else
    phase_failed integration-tests "$integ_rc"
    echo "round-vm: INTEGRATION-TESTS: FAIL (integration run rc=$integ_rc):" >&2
    grep -E -A3 '^(test .* FAILED|---- |error(\[|:))|panicked at|^ *(FAIL|TIMEOUT|SIG[A-Z]+|LEAK-FAIL|EXEC-FAIL) +(\+ LEAK +)?\[' ~/round-integration-tests.log | head -120 >&2
    test_phase_red integration-tests ~/round-integration-tests.log "$integ_rc" "$integ_secs" "$integ_hung" "$rdir/integration-tests.out" "$rdir/integration.json" false
    [ "$rc" -eq 0 ] && rc=1
fi
phase post
disk_report_last suites
suites_secs=$suites_clock
kill "$sampler_pid" 2>/dev/null; wait "$sampler_pid" 2>/dev/null
echo "round-vm: setup ${setup_secs}s, suites ${suites_secs}s" >&2
if [ "$setup_secs" -gt "$setup_alarm" ]; then
    echo "round-vm: SETUP-SLOW: setup took ${setup_secs}s, over the ${setup_alarm}s limit — something is being built or fetched that the template should hold" >&2
fi
if find "$HOME/round-work/.runtime/spira/batch-results" -name run.events -exec grep -l ' verdict FAULT' {} + >/dev/null 2>&1; then
    { systemctl list-units --all --no-pager; systemctl --user list-units --all --no-pager; systemctl --failed --no-pager; } > ~/round-fault-units.txt 2>&1 || true
fi
stage_bins || echo "round-vm: staging the binaries failed" >&2
if [ -n "$over_cap" ]; then exit 124; fi
exit "$rc"
"#
        )
    };
}

/// The harness round on an existing host: it writes no host-wide setting.
pub const REMOTE_SCRIPT: &str = round_script!("");

/// The harness round on a round VM, which is the round's alone to reconfigure.
pub const VM_SCRIPT: &str = round_script!(
    r#"# Ubuntu's restrict_unprivileged_userns strips mount from the userns bwrap makes as spirauser
# inside rootful podman's container.
sysctl -w kernel.apparmor_restrict_unprivileged_userns=0 >&2 || { echo "round-vm: cannot lift kernel.apparmor_restrict_unprivileged_userns; bwrap cannot sandbox a test in the container" >&2; exit 5; }
"#
);

/// What REMOTE_SCRIPT leaves on the VM for the attribution jobs: the launcher's
/// `SPIRA_RELEASE` and `PATH`, as `export` lines.
pub const LAUNCHER_ENV: &str = "round-launcher.env";

/// Where REMOTE_SCRIPT stages the round's executables, relative to the VM user's home.
pub const REMOTE_BINS: &str = "round-bins/";

/// The VM script's own stderr, kept so a round that never produced binaries can say why.
pub const FIXTURE_FAULT_FILE: &str = "fixture-fault.out";

pub const REMOTE_SETUP_LOG: &str = "round-setup.log";

/// The unit states the VM script snapshots when the batch ends in a FAULT.
pub const REMOTE_FAULT_UNITS: &str = "round-fault-units.txt";

/// What a faulted batch leaves in the results directory: the VM's setup log and unit states.
pub const BATCH_FAULT_FILE: &str = "batch-fault.log";

const SETUP_LOG_TAIL: usize = 60;

/// The last lines of `log`, or `None` when it is empty.
pub fn log_tail(log: &str, n: usize) -> Option<String> {
    let lines: Vec<&str> = log.lines().collect();
    if lines.is_empty() {
        return None;
    }
    Some(lines[lines.len().saturating_sub(n)..].join("\n"))
}

/// Prints the VM's setup log tail: a failure carries its own explanation.
fn show_setup_log(remote: &dyn Remote, cfg: &Config, addr: &str, scratch: &Path) {
    let _ = fs::remove_dir_all(scratch);
    if pull_retry(remote, cfg, addr, REMOTE_SETUP_LOG, scratch) {
        let text = fs::read_to_string(scratch.join(REMOTE_SETUP_LOG)).unwrap_or_default();
        match log_tail(&text, SETUP_LOG_TAIL) {
            Some(t) => eprintln!("round-vm run: no round-bins came back; the VM's setup log, last {SETUP_LOG_TAIL} lines:\n{t}"),
            None => eprintln!("round-vm run: no round-bins came back and the VM's setup log is empty"),
        }
    } else {
        eprintln!(
            "round-vm run: no round-bins came back and the VM's setup log could not be pulled"
        );
    }
    let _ = fs::remove_dir_all(scratch);
}

/// Writes the VM's whole setup log (where testenv logs the failing install step's command and
/// stderr) and its unit-state snapshot to `results_dir`/[`BATCH_FAULT_FILE`]; returns the path.
fn keep_fault_evidence(
    remote: &dyn Remote,
    cfg: &Config,
    addr: &str,
    scratch: &Path,
    results_dir: &Path,
) -> Option<PathBuf> {
    let mut body = String::new();
    for (name, title) in [
        (REMOTE_SETUP_LOG, "the VM's setup log"),
        (REMOTE_FAULT_UNITS, "unit states at the fault"),
    ] {
        let _ = fs::remove_dir_all(scratch);
        let got = pull_retry(remote, cfg, addr, name, scratch)
            .then(|| fs::read_to_string(scratch.join(name)).ok())
            .flatten();
        body.push_str(&format!(
            "==== {title} ({name}) ====\n{}\n",
            got.as_deref().unwrap_or("(could not be pulled)")
        ));
    }
    let _ = fs::remove_dir_all(scratch);
    let path = results_dir.join(BATCH_FAULT_FILE);
    fs::create_dir_all(results_dir)
        .and_then(|_| fs::write(&path, body))
        .map(|_| path)
        .ok()
}

/// A host round runs on this box's own disk, so the configured `cargo_home` replaces the
/// template's path (`SPIRA_ROUND_VM_CACHE_HOME`) there; a Proxmox VM keeps the template's. With
/// neither set, a host round uses `.cargo` under `user_home`, never under its own `HOME`.
pub(crate) fn job_cache_home(
    host: bool,
    configured: Option<&str>,
    cargo_home: Option<&str>,
    user_home: Option<&str>,
) -> Option<String> {
    if !host {
        return configured.map(str::to_string);
    }
    cargo_home
        .or(configured)
        .map(str::to_string)
        .or_else(|| user_home.map(|h| format!("{h}/.cargo")))
}

/// The ssh session's side of a batch: it stages the script on the VM, starts it detached in its
/// own session, then follows its output and exits with its code. The script's exit code lands
/// in [`REMOTE_EXIT_FILE`] whichever way it ends, so a dropped session loses nothing.
pub const REMOTE_LAUNCHER: &str = r#"script="$HOME/round-script.sh"
out="$HOME/round-batch.out" err="$HOME/round-batch.err" exit_file="$HOME/round-exit"
rm -f "$exit_file" "$exit_file.tmp"
cat > "$script"
: > "$out"; : > "$err"
setsid nohup bash -c 'rc=0; bash "$@" </dev/null >"$HOME/round-batch.out" 2>"$HOME/round-batch.err" || rc=$?; printf "rc=%s\n" "$rc" > "$HOME/round-exit.tmp"; mv -f "$HOME/round-exit.tmp" "$HOME/round-exit"' runner "$script" "$@" </dev/null >/dev/null 2>&1 &
runner_pid=$!
tail -n +1 -F "$out" 2>/dev/null &
tail_out=$!
tail -n +1 -F "$err" >&2 2>/dev/null &
tail_err=$!
while [ ! -e "$exit_file" ]; do
    if ! kill -0 "$runner_pid" 2>/dev/null && [ ! -e "$exit_file" ]; then
        sleep 1
        [ -e "$exit_file" ] || { echo "round-vm: the runner died without recording an exit code" >&2; kill "$tail_out" "$tail_err" 2>/dev/null; exit 137; }
    fi
    sleep 1
done
sleep 1
kill "$tail_out" "$tail_err" 2>/dev/null
rc="$(sed -n 's/^rc=//p' "$exit_file")"
exit "${rc:-1}"
"#;

/// The runner's exit code on the VM, `rc=N`, relative to the VM user's home.
pub const REMOTE_EXIT_FILE: &str = "round-exit";

/// Where ssh's diagnostics for the batch's connections are kept, in the results dir.
pub const SSH_LOG_FILE: &str = "ssh-batch.log";

/// The VM script's positional parameters, in order: [`REMOTE_SCRIPT`] and [`FOREIGN_SCRIPT`] read them by position.
pub(crate) fn remote_args(job: &BatchJob) -> Vec<String> {
    let mut args = vec![
        job.host_addr.clone(),
        job.mirror_port.to_string(),
        job.suites.clone().unwrap_or_default(),
        job.maxpar.to_string(),
        job.toolchain.clone().unwrap_or_default(),
        job.cache_home.clone().unwrap_or_default(),
        job.testenv_registry.clone().unwrap_or_default(),
        job.setup_alarm_secs.to_string(),
        job.cap_secs.to_string(),
        job.post_guard_secs.to_string(),
        if job.lint { "1" } else { "" }.to_string(),
    ];
    args.push(job.round_ref.clone());
    args.push(job.round_sha.clone());
    args.push(job.ci_entry.clone().unwrap_or_default());
    args.push(job.testenv_limits.clone());
    args.push(job.resume_url.clone().unwrap_or_default());
    args.push(job.fences.clone());
    args.push(job.image_tag.clone().unwrap_or_default());
    let deny = spira_config::unit_tier::DenyList::parse(&job.deny_list).expect(
        "a deny list is validated when the run is parsed; a bad one must never become an empty one",
    );
    args.push(job.deny_list.clone());
    args.push(deny.config_filter_line());
    args.push(job.ci_image.clone().unwrap_or_default());
    args.push(job.ci_workdir.clone().unwrap_or_default());
    args.push(job.only.clone());
    args.push(job.pids_limit.to_string());
    args.push(job.round_batch.clone());
    args.push(job.members.join(" "));
    args.push(job.container.name().to_string());
    args.push(match &job.container {
        Backend::Podman => String::new(),
        Backend::Docker { endpoint } => endpoint.clone(),
    });
    args.push(job.components.join(" "));
    args.push(job.ctr_fit_secs.to_string());
    args.push(job.testenv_network.name().to_string());
    args.push(job.tailscale.to_string());
    args.push(serde_json::Value::from(job.testenv_security.words()).to_string());
    args.push(job.resume_pass.clone().unwrap_or_default());
    args.push(job.upgrade_members.join(" "));
    args.push(job.sccache_endpoint.clone());
    args.push(job.check_sccache_endpoint.clone());
    args
}

/// [`BatchJob::sccache_endpoint`] and [`BatchJob::check_sccache_endpoint`], by where the entry
/// runs: one address each, with no fallback from one to the other.
fn sccache_endpoints(addr: &str, on_this_host: bool, outside_container: bool) -> (String, String) {
    use spira_config::build::{container_endpoint, lan_endpoint};
    let check = if on_this_host {
        container_endpoint(addr)
    } else {
        lan_endpoint(addr)
    };
    let entry = if outside_container {
        lan_endpoint(addr)
    } else {
        check.clone()
    };
    (entry.unwrap_or_default(), check.unwrap_or_default())
}

/// The backend a pass on `handle` starts its containers on: the declared one on this host, Podman in a VM.
fn pass_container(host_plan: Option<&crate::host::HostPlan>, handle: &str) -> Backend {
    match host_plan {
        Some(plan) if handle == crate::host::HOST_HANDLE => plan.container.clone(),
        _ => Backend::Podman,
    }
}

pub fn remote_command(job: &BatchJob) -> String {
    let quoted: Vec<String> = remote_args(job).iter().map(|a| shell_quote(a)).collect();
    format!(
        "bash -c {} launcher {}",
        shell_quote(REMOTE_LAUNCHER),
        quoted.join(" ")
    )
}

/// The last diagnostic line ssh wrote to `log`: why a connection ended with exit 255.
pub fn ssh_cause(log: &Path) -> String {
    fs::read_to_string(log)
        .ok()
        .and_then(|t| {
            t.lines()
                .rev()
                .map(str::trim)
                .find(|l| !l.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "ssh wrote no diagnostic".to_string())
}

/// How often [`SshRemote::await_exit`] looks, and how long it tolerates an unreachable VM.
const AWAIT_POLL: Duration = Duration::from_secs(5);
const AWAIT_UNREACHABLE: Duration = Duration::from_secs(120);

pub struct SshRemote {
    pub user: String,
    pub port: u16,
    pub key: PathBuf,
}

impl SshRemote {
    pub(crate) fn ssh_opts(&self) -> Vec<String> {
        [
            "-i",
            &self.key.to_string_lossy(),
            "-p",
            &self.port.to_string(),
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=10",
            "-o",
            "LogLevel=ERROR",
            "-o",
            "ServerAliveInterval=10",
            "-o",
            "ServerAliveCountMax=3",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    }
}

impl SshRemote {
    /// [`Self::ssh_opts`] with ssh's own diagnostics (a keepalive timeout is INFO) sent to `log`.
    fn ssh_logged_opts(&self, log: &Path) -> Vec<String> {
        let mut o = self.ssh_opts();
        for v in o.iter_mut() {
            if v == "LogLevel=ERROR" {
                *v = "LogLevel=INFO".to_string();
            }
        }
        o.extend(["-E".to_string(), log.to_string_lossy().into_owned()]);
        o
    }
}

impl SshRemote {
    fn pull_command(
        &self,
        addr: &str,
        remote_path: &str,
        local: &Path,
        within: Option<Duration>,
    ) -> std::process::Command {
        let mut cmd = command_within("rsync", within);
        cmd.arg("-a")
            .arg("-e")
            .arg(format!("ssh {}", self.ssh_opts().join(" ")))
            .arg(format!("{}@{addr}:{remote_path}", self.user))
            .arg(format!("{}/", local.display()))
            .stdin(Stdio::null());
        cmd
    }

    fn pull_with(
        &self,
        addr: &str,
        remote_path: &str,
        local: &Path,
        within: Option<Duration>,
    ) -> Result<(), PullError> {
        fs::create_dir_all(local).map_err(|e| format!("{}: {e}", local.display()))?;
        let st = self
            .pull_command(addr, remote_path, local, within)
            .counted()
            .output()
            .map_err(|e| format!("rsync: {e}"))?;
        if st.status.success() {
            Ok(())
        } else {
            Err(classify_pull_failure(
                remote_path,
                st.status.code().unwrap_or(-1),
                &st.stderr,
            ))
        }
    }
}

fn rsync_said(stderr: &[u8]) -> String {
    let t = String::from_utf8_lossy(stderr);
    let t = t.trim();
    if t.is_empty() {
        "no output".to_string()
    } else {
        t.lines().collect::<Vec<_>>().join(" | ")
    }
}

impl SshRemote {
    fn script(job: &BatchJob) -> &'static str {
        if job.ci_entry.is_some() {
            FOREIGN_SCRIPT
        } else {
            VM_SCRIPT
        }
    }
}

impl Remote for SshRemote {
    fn clear_results(&self, _addr: &str) -> Result<(), String> {
        Ok(())
    }
    fn reachable(&self, addr: &str) -> bool {
        command("ssh")
            .args(self.ssh_opts())
            .arg(format!("{}@{addr}", self.user))
            .arg("true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn run_batch(&self, addr: &str, job: &BatchJob) -> Result<i32, String> {
        let _ = fs::create_dir_all(job.ssh_log.parent().unwrap_or(Path::new(".")));
        let _ = fs::remove_file(&job.ssh_log);
        let mut child = command("ssh")
            .args(self.ssh_logged_opts(&job.ssh_log))
            .arg(format!("{}@{addr}", self.user))
            .arg(remote_command(job))
            .stdin(Stdio::piped())
            .counted()
            .spawn()
            .map_err(|e| format!("ssh: {e}"))?;
        crate::procs::feed_script(&mut child, Self::script(job).as_bytes())
            .map_err(|e| format!("ssh stdin: {e}"))?;
        loop {
            if let Some(st) = child.try_wait().map_err(|e| format!("ssh: {e}"))? {
                return Ok(st.code().unwrap_or(255));
            }
            if job.cancel.is_raised() {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(255);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn round_started(&self, addr: &str) -> bool {
        command("ssh")
            .args(self.ssh_opts())
            .arg(format!("{}@{addr}", self.user))
            .arg(round_started_command())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .counted()
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    }

    fn boot_log_tail(&self, addr: &str) -> Result<String, String> {
        let out = command("ssh")
            .args(self.ssh_opts())
            .arg(format!("{}@{addr}", self.user))
            .arg(BOOT_LOG_COMMAND)
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("ssh: {e}"))?;
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    fn await_exit(
        &self,
        addr: &str,
        within: Duration,
        ssh_log: &Path,
    ) -> Result<Option<i32>, String> {
        let deadline = Instant::now() + within;
        let mut unreachable_since: Option<Instant> = None;
        loop {
            let out = command("ssh")
                .args(self.ssh_logged_opts(ssh_log))
                .arg(format!("{}@{addr}", self.user))
                .arg(format!("if [ -e \"$HOME/{REMOTE_EXIT_FILE}\" ]; then cat \"$HOME/{REMOTE_EXIT_FILE}\"; else exit 3; fi"))
                .stdin(Stdio::null())
                .counted().output()
                .map_err(|e| format!("ssh: {e}"))?;
            match out.status.code() {
                Some(0) => {
                    let text = String::from_utf8_lossy(&out.stdout);
                    return match text
                        .trim()
                        .strip_prefix("rc=")
                        .and_then(|n| n.parse::<i32>().ok())
                    {
                        Some(rc) => Ok(Some(rc)),
                        None => Err(format!(
                            "{REMOTE_EXIT_FILE} holds {:?}, not rc=N",
                            text.trim()
                        )),
                    };
                }
                Some(3) => unreachable_since = None,
                _ => {
                    let since = *unreachable_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= AWAIT_UNREACHABLE {
                        return Err(format!(
                            "ssh to {addr} cannot be restored: {}",
                            ssh_cause(ssh_log)
                        ));
                    }
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(AWAIT_POLL.min(deadline.saturating_duration_since(Instant::now())));
        }
    }

    fn run_attr(&self, addr: &str, job: &crate::spool::AttrJob) -> Result<i32, String> {
        let child = command("ssh")
            .args(self.ssh_opts())
            .arg(format!("{}@{addr}", self.user))
            .arg(crate::spool::attr_command(job))
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .counted()
            .spawn()
            .map_err(|e| format!("ssh: {e}"))?;
        feed_and_wait(child, crate::spool::REMOTE_ATTR_SCRIPT.as_bytes())
    }

    fn push(&self, addr: &str, local: &Path, remote_path: &str) -> Result<(), String> {
        let st = command("rsync")
            .arg("-a")
            .arg("-e")
            .arg(format!("ssh {}", self.ssh_opts().join(" ")))
            .arg(format!("{}/", local.display()))
            .arg(format!("{}@{addr}:{remote_path}", self.user))
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("rsync: {e}"))?;
        if st.status.success() {
            Ok(())
        } else {
            Err(format!(
                "rsync to {remote_path} exited {}: {}",
                st.status.code().unwrap_or(-1),
                rsync_said(&st.stderr)
            ))
        }
    }

    fn pull(&self, addr: &str, remote_path: &str, local: &Path) -> Result<(), PullError> {
        self.pull_with(addr, remote_path, local, None)
    }

    fn pull_within(
        &self,
        addr: &str,
        remote_path: &str,
        local: &Path,
        within: Duration,
    ) -> Result<(), PullError> {
        self.pull_with(addr, remote_path, local, Some(within))
    }
}

fn feed_and_wait(mut child: std::process::Child, script: &[u8]) -> Result<i32, String> {
    crate::procs::feed_script(&mut child, script).map_err(|e| format!("ssh stdin: {e}"))?;
    let st = child.wait().map_err(|e| format!("ssh: {e}"))?;
    Ok(st.code().unwrap_or(255))
}

fn classify_pull_failure(remote_path: &str, code: i32, stderr: &[u8]) -> PullError {
    let said = rsync_said(stderr);
    let msg = format!("rsync {remote_path} exited {code}: {said}");
    if code == 23
        && said.contains("change_dir")
        && said.contains("failed: No such file or directory")
    {
        PullError::Missing(msg)
    } else {
        PullError::Failed(msg)
    }
}

pub struct GitHost {
    pub state_dir: PathBuf,
    pub mirror_port: u16,
    /// The LAN address the VMs reach; the daemon binds only there.
    pub listen: String,
    /// Whether naming an image may compile the commit's `testenv`: a caller under a short
    /// deadline may not.
    pub build_testenv: bool,
}

pub(crate) fn git(args: &[&str]) -> Result<String, String> {
    let out = command("git")
        .args(args)
        .stdin(Stdio::null())
        .counted()
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// The bare repository a pass's scripts clone from.
pub(crate) struct BareMirror(pub PathBuf);

impl BareMirror {
    pub fn init(&self) -> Result<(), String> {
        if !self.0.is_dir() {
            git(&["init", "--quiet", "--bare", &self.0.to_string_lossy()])?;
        }
        Ok(())
    }

    /// Points the mirror's `to` at `from` in the checkout `tree`.
    pub fn fetch(&self, tree: &Path, from: &str, to: &str) -> Result<(), String> {
        self.git(&[
            "fetch",
            "--quiet",
            &tree.to_string_lossy(),
            &format!("+{from}:{to}"),
        ])
        .map(drop)
    }

    pub fn drop_ref(&self, name: &str) -> Result<(), String> {
        self.git(&["update-ref", "-d", name]).map(drop)
    }

    pub fn git(&self, args: &[&str]) -> Result<String, String> {
        let dir = self.0.to_string_lossy();
        let mut all = vec!["--git-dir", &dir];
        all.extend_from_slice(args);
        git(&all)
    }
}

/// The addresses on each line of `ip -br addr`, prefix lengths stripped.
fn host_addresses(ip_br_addr: &str) -> Vec<String> {
    ip_br_addr
        .lines()
        .flat_map(|l| l.split_whitespace().skip(2))
        .map(|a| a.split('/').next().unwrap_or(a).to_string())
        .collect()
}

fn pid_alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks existence.
    pid > 0 && unsafe { libc::kill(pid, 0) } == 0
}

/// The transient user service that owns the shared mirror daemon; no round's scope holds it.
pub const MIRROR_UNIT: &str = "round-vm-mirror";

fn which_on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(program))
        .find(|p| p.is_file())
}

pub fn mirror_start_argv(
    git: &Path,
    listen: &str,
    port: u16,
    state_dir: &Path,
    pidfile: &Path,
) -> Vec<String> {
    [
        "systemd-run".to_string(),
        "--user".into(),
        format!("--unit={MIRROR_UNIT}"),
        "--collect".into(),
        "--quiet".into(),
        "-p".into(),
        "StandardOutput=null".into(),
        "-p".into(),
        "StandardError=null".into(),
        "--".into(),
        git.display().to_string(),
        "daemon".into(),
        "--reuseaddr".into(),
        format!("--listen={listen}"),
        format!("--port={port}"),
        format!("--base-path={}", state_dir.display()),
        "--export-all".into(),
        format!("--pid-file={}", pidfile.display()),
    ]
    .into()
}

#[derive(Debug, PartialEq, Eq)]
pub enum MirrorAction {
    Reuse,
    Replace,
    Start,
}

fn cgroup_unit(cgroup: &str) -> Option<&str> {
    cgroup
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .and_then(|p| p.rsplit('/').next())
}

pub fn mirror_action(
    alive: bool,
    bound_to: Option<&str>,
    listen: &str,
    cgroup: &str,
) -> MirrorAction {
    if !alive {
        return MirrorAction::Start;
    }
    let own_unit = cgroup_unit(cgroup) == Some(format!("{MIRROR_UNIT}.service").as_str());
    if bound_to == Some(listen) && own_unit {
        MirrorAction::Reuse
    } else {
        MirrorAction::Replace
    }
}

pub fn start_lost_race(stderr: &str) -> bool {
    stderr.contains("already exists") || stderr.contains("already loaded")
}

/// Stops the mirror daemon `prepare_mirror` left running for `state_dir`, and waits for it
/// to be gone. Nothing running is success.
pub fn stop_mirror(state_dir: &Path) -> Result<(), String> {
    let pidfile = state_dir.join("git-daemon.pid");
    let Some(pid) = fs::read_to_string(&pidfile)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
    else {
        return Ok(());
    };
    if pid_alive(pid) {
        // SAFETY: plain SIGTERM to the pid the daemon wrote for this state dir.
        unsafe { libc::kill(pid, libc::SIGTERM) };
        for _ in 0..50 {
            if !pid_alive(pid) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if pid_alive(pid) {
            return Err(format!("git daemon {pid} did not exit after SIGTERM"));
        }
    }
    let _ = fs::remove_file(&pidfile);
    Ok(())
}

impl Host for GitHost {
    fn is_checkout(&self, tree: &Path) -> bool {
        git(&["-C", &tree.to_string_lossy(), "rev-parse", "--git-dir"]).is_ok()
    }

    fn head(&self, tree: &Path) -> Result<(String, String), String> {
        let t = tree.to_string_lossy();
        Ok((
            git(&["-C", &t, "rev-parse", "HEAD"])?,
            git(&["-C", &t, "rev-parse", "HEAD^{tree}"])?,
        ))
    }

    fn image_tag(&self, tree: &Path, commit: &str) -> Result<String, String> {
        let show = |p: &str| {
            let o = command("git")
                .args([
                    "-C",
                    &tree.to_string_lossy(),
                    "show",
                    &format!("{commit}:{p}"),
                ])
                .counted()
                .output()
                .ok()
                .filter(|o| o.status.success())?;
            String::from_utf8(o.stdout).ok()
        };
        let testenv =
            match crate::recipe::changed_tag_function(&crate::recipe::TAG_FUNCTION, &show) {
                None => None,
                Some(path) => Some(
                    spira_config::process::cfg("SPIRA_RUN")
                        .map_err(|e| format!("SPIRA_RUN: {e}"))
                        .and_then(|run| {
                            let cache = Path::new(&run).join("tag-testenv");
                            crate::naming::testenv_of(tree, commit, &cache, &show, self.build_testenv)
                        })
                        .map_err(|e| {
                            format!("cannot tell: {commit} names its image in {path} differently from this host's testenv: {e}")
                        })?,
                ),
            };
        let scratch = self.state_dir.join(format!(".tag.{}", std::process::id()));
        let _ = fs::remove_dir_all(&scratch);
        fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
        let r = (|| {
            // Another naming may read other files: then the whole tree is its harness.
            let inputs: &[&str] = if testenv.is_some() {
                &[]
            } else {
                &spira_config::recipe::TAG_INPUTS
            };
            crate::naming::extract(tree, commit, &scratch, inputs)?;
            let o = command(testenv.as_deref().unwrap_or(Path::new("testenv")))
                .args(["container", "tag"])
                .env("SPIRA_TESTENV_HARNESS", &scratch)
                .counted()
                .output()
                .map_err(|e| format!("testenv container tag: {e}"))?;
            let tag = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if o.status.success() && !tag.is_empty() {
                Ok(tag)
            } else {
                Err(format!(
                    "`SPIRA_TESTENV_HARNESS={} testenv container tag` exited {}: {}",
                    scratch.display(),
                    o.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&o.stderr).trim()
                ))
            }
        })();
        let _ = fs::remove_dir_all(&scratch);
        r
    }

    fn image_present(&self, tag: &str) -> Result<bool, String> {
        crate::host::image_present(tag)
    }

    fn backend_fit(&self) -> Result<(), String> {
        crate::host::backend_fit()
    }

    fn fences(&self, tree: &Path) -> Result<String, String> {
        let o = command("gate")
            .arg("fences")
            .arg("--tree")
            .arg(tree)
            .args(["--bin-dir", "target/release"])
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("gate fences: {e}"))?;
        if !o.status.success() {
            return Err(format!(
                "gate fences exited {}: {}",
                o.status.code().unwrap_or(-1),
                String::from_utf8_lossy(&o.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    }

    fn prepare_mirror(&self, tree: &Path, round_ref: &str) -> Result<(), String> {
        if self.listen.is_empty() {
            return Err(
                "no listen address for the mirror daemon (SPIRA_ROUND_VM_HOST_ADDR)".into(),
            );
        }
        let out = command("ip")
            .args(["-br", "addr"])
            .stdin(Stdio::null())
            .counted()
            .output()
            .map_err(|e| format!("ip -br addr: {e}"))?;
        let addrs = host_addresses(&String::from_utf8_lossy(&out.stdout));
        let listen = self.listen.as_str();
        if !out.status.success() || !addrs.iter().any(|a| a == listen) {
            return Err(format!(
                "{listen} is not an address of this host (ip -br addr: {}); a pinned round_vm_host_addr no longer names this host — \
                 set it to auto, which resolves the address each round",
                addrs.join(" ")
            ));
        }
        fs::create_dir_all(&self.state_dir).map_err(|e| e.to_string())?;
        let mirror = BareMirror(self.state_dir.join("mirror.git"));
        mirror.init()?;
        mirror.fetch(tree, "HEAD", round_ref)?;

        let pidfile = self.state_dir.join("git-daemon.pid");
        let pid = fs::read_to_string(&pidfile)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok());
        let running = |p: &Path| {
            fs::read_to_string(p)
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .map(pid_alive)
                .unwrap_or(false)
        };
        let addrfile = self.state_dir.join("git-daemon.addr");
        let bound_to = fs::read_to_string(&addrfile)
            .ok()
            .map(|s| s.trim().to_string());
        let cgroup = pid
            .map(|p| {
                fs::read_to_string(format!("{}/{p}/cgroup", system_paths::PROC)).unwrap_or_default()
            })
            .unwrap_or_default();
        let replaced = match mirror_action(running(&pidfile), bound_to.as_deref(), listen, &cgroup)
        {
            MirrorAction::Reuse => return Ok(()),
            MirrorAction::Replace => {
                stop_mirror(&self.state_dir)?;
                let _ = fs::remove_file(&addrfile);
                true
            }
            MirrorAction::Start => {
                let unchanged = fs::read_to_string(&pidfile)
                    .ok()
                    .and_then(|s| s.trim().parse::<i32>().ok())
                    == pid;
                if unchanged {
                    let _ = fs::remove_file(&pidfile);
                    let _ = fs::remove_file(&addrfile);
                }
                false
            }
        };
        let git_path = which_on_path("git").ok_or("git: not found on PATH")?;
        let argv = mirror_start_argv(
            &git_path,
            listen,
            self.mirror_port,
            &self.state_dir,
            &pidfile,
        );
        let mut last = String::new();
        for _ in 0..20 {
            let o = command(&argv[0])
                .args(&argv[1..])
                .stdin(Stdio::null())
                .counted()
                .output()
                .map_err(|e| format!("systemd-run: {e}"))?;
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if o.status.success() {
                break;
            }
            if !start_lost_race(&stderr) {
                return Err(format!(
                    "systemd-run exited {}: {stderr}",
                    o.status.code().unwrap_or(-1)
                ));
            }
            last = stderr;
            if !replaced {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        for _ in 0..20 {
            if running(&pidfile) {
                return fs::write(&addrfile, listen)
                    .map_err(|e| format!("{}: {e}", addrfile.display()));
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        Err(format!(
            "git daemon did not start on port {} (systemd-run: {last})",
            self.mirror_port
        ))
    }

    fn drop_round_ref(&self, round_ref: &str) {
        let _ = BareMirror(self.state_dir.join("mirror.git")).drop_ref(round_ref);
    }

    fn mirror_ref(&self, tree: &Path, branch: &str, as_ref: &str) -> Result<String, String> {
        let mirror = BareMirror(self.state_dir.join("mirror.git"));
        let to = format!("refs/heads/{as_ref}");
        mirror.fetch(tree, branch, &to)?;
        mirror.git(&["rev-parse", &format!("{to}^{{tree}}")])
    }
}

/// The directory that holds the pulled `.result` files: `dir` itself, or the one
/// BATCH_KEY subdirectory the testenv runner nests them under.
pub fn results_leaf(dir: &Path) -> Option<PathBuf> {
    let has_result = |d: &Path| {
        fs::read_dir(d)
            .map(|rd| {
                rd.flatten()
                    .any(|e| e.path().extension().map(|x| x == "result").unwrap_or(false))
            })
            .unwrap_or(false)
    };
    if has_result(dir) {
        return Some(dir.to_path_buf());
    }
    let mut subs: Vec<PathBuf> = fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subs.sort();
    subs.into_iter().find(|p| has_result(p))
}

/// Sum of every suite's own wall time: the third field of each `<suite>.result`.
pub fn suite_wall_sum(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .filter(|e| e.path().extension().map(|x| x == "result").unwrap_or(false))
        .filter_map(|e| fs::read_to_string(e.path()).ok())
        .filter_map(|t| {
            t.split_whitespace()
                .nth(2)
                .and_then(|s| s.parse::<u64>().ok())
        })
        .sum()
}

/// testenv's `build_wall_s` from `runner.meta`, present only when it built.
pub fn build_wall(dir: &Path) -> Option<u64> {
    let t = fs::read_to_string(dir.join("runner.meta")).ok()?;
    t.lines()
        .find_map(|l| l.strip_prefix("build_wall_s="))
        .and_then(|v| v.trim().parse().ok())
}

/// The tree the VM's testenv run built and tested: `tree=` in the pulled `batch.meta`.
pub fn reported_tree(results: &Path) -> Option<String> {
    gate::testevents::batch_tree(&fs::read_to_string(results.join("batch.meta")).ok()?)
}

/// How the batch itself ended, from the last `verdict` line of `run.events` (in `dir` or one
/// subdirectory), with the last phase before it: `"FAULT install (died in phase up)"`.
pub fn batch_cause(dir: &Path) -> Option<String> {
    let text = result_dirs(dir)
        .iter()
        .find_map(|d| fs::read_to_string(d.join("run.events")).ok())?;
    let (mut phase, mut verdict) = (None, None);
    for f in text
        .lines()
        .filter_map(|l| l.split_once(' ').map(|(_, r)| r))
    {
        if let Some(p) = f.strip_prefix("phase ") {
            phase = Some(p.trim().to_string());
        } else if let Some(v) = f.strip_prefix("verdict ") {
            verdict = Some(v.trim().to_string());
        }
    }
    let verdict = verdict?;
    Some(match phase {
        Some(p) => format!("{verdict} (last phase {p})"),
        None => verdict,
    })
}

fn result_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![dir.to_path_buf()];
    if let Ok(rd) = fs::read_dir(dir) {
        let mut subs: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        subs.sort();
        dirs.extend(subs);
    }
    dirs
}

/// How many suites testenv recorded as `unreached` in `dir`.
pub fn unreached_count(dir: &Path) -> usize {
    result_dirs(dir)
        .iter()
        .filter_map(|d| fs::read_dir(d).ok())
        .flat_map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .filter(|p| p.extension().is_some_and(|x| x == "result"))
        .filter(|p| {
            fs::read_to_string(p).is_ok_and(|t| t.split_whitespace().next() == Some("unreached"))
        })
        .count()
}

fn suite_cap_s(dir: &Path) -> Option<String> {
    result_dirs(dir).iter().find_map(|d| {
        let t = fs::read_to_string(d.join("runner.meta")).ok()?;
        t.lines()
            .find_map(|l| l.strip_prefix("suite_cap_s=").map(|v| v.trim().to_string()))
    })
}

pub fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("{}: {e}", dst.display()))?;
    for e in fs::read_dir(src)
        .map_err(|e| format!("{}: {e}", src.display()))?
        .flatten()
    {
        let (from, to) = (e.path(), dst.join(e.file_name()));
        let ft = e.file_type().map_err(|e| e.to_string())?;
        if ft.is_dir() {
            copy_tree(&from, &to)?;
        } else if ft.is_symlink() {
            let target = fs::read_link(&from).map_err(|e| e.to_string())?;
            let _ = fs::remove_file(&to);
            std::os::unix::fs::symlink(target, &to)
                .map_err(|e| format!("{}: {e}", to.display()))?;
        } else {
            fs::copy(&from, &to).map_err(|e| format!("{}: {e}", to.display()))?;
        }
    }
    Ok(())
}

const LARGEST_ENTRIES: usize = 5;

pub(crate) fn tree_bytes(p: &Path, dev: u64) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let Ok(m) = p.symlink_metadata() else {
        return 0;
    };
    if m.dev() != dev {
        return 0;
    }
    if !m.is_dir() {
        return m.len();
    }
    fs::read_dir(p)
        .map(|rd| rd.flatten().map(|e| tree_bytes(&e.path(), dev)).sum())
        .unwrap_or(0)
}

/// The `n` largest entries directly under `dir`, on `dir`'s own filesystem, biggest first.
pub(crate) fn largest_entries(dir: &Path, n: usize) -> Vec<(PathBuf, u64)> {
    use std::os::unix::fs::MetadataExt;
    let Some(dev) = dir.metadata().ok().map(|m| m.dev()) else {
        return Vec::new();
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut all: Vec<(PathBuf, u64)> = rd
        .flatten()
        .map(|e| (e.path(), tree_bytes(&e.path(), dev)))
        .collect();
    all.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    all.truncate(n);
    all
}

/// When `failure` says a filesystem is full, the report naming the one holding `at` and its
/// largest entries, in the line shape the batcher reads ([`spira_config::host_disk::REPORT_MARK`]).
pub(crate) fn host_disk_report(failure: &str, at: &Path) -> Option<String> {
    if !spira_config::host_disk::is_full(failure) {
        return None;
    }
    let mounts = fs::read_to_string(format!("{}/mounts", system_paths::PROC)).unwrap_or_default();
    let mount =
        spira_config::host_disk::mount_of(&mounts, at).unwrap_or_else(|| at.display().to_string());
    let largest = largest_entries(Path::new(&mount), LARGEST_ENTRIES)
        .iter()
        .map(|(p, b)| format!("{} {} MiB", p.display(), b >> 20))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "{}{mount} is full ({}); largest: {largest}",
        spira_config::host_disk::REPORT_MARK,
        failure.trim()
    ))
}

/// A failed write during the install, carrying the full-filesystem report when that is why.
fn install_write_error(what: &Path, e: &std::io::Error) -> String {
    let base = format!("{}: {e}", what.display());
    match host_disk_report(&base, what) {
        Some(report) => format!("{base}\nround-vm run: {report}"),
        None => base,
    }
}

/// Why binaries of the reported tree may not be installed, if they may not.
fn check_reported_tree(
    expected: &str,
    reported: Option<&str>,
    batch: Option<&str>,
) -> Result<(), String> {
    match reported {
        None => {
            let how = batch.map_or(String::new(), |b| format!(": batch verdict {b}"));
            Err(format!("round-vm run: the VM reported no tested tree (batch did not complete{how}) — nothing installed"))
        }
        Some(r) if r != expected => Err(format!(
            "round-vm run: {} {r} does not match expected {expected} — nothing installed",
            spira_config::cut_hold::TREE_MISMATCH
        )),
        Some(_) => Ok(()),
    }
}

/// Installs the collected binaries of a green pass into `<target>` — the round worktree's own
/// `target/release`, where `queue land-local --worktree` reads them (G8). The tree testenv
/// reported (batch.meta `tree=`) and the manifest's must both be the tree the host sent, and the
/// directory must hold exactly what the manifest lists; anything else installs nothing.
pub fn install_bins(
    pulled: &Path,
    expected: &str,
    reported: Option<&str>,
    batch: Option<&str>,
    target: &Path,
) -> Result<(), String> {
    check_reported_tree(expected, reported, batch)?;
    let manifest = crate::bins::verify(pulled, expected)
        .map_err(|e| format!("round-vm run: {e} — nothing installed"))?;
    crate::bins::replace_executables(pulled, &manifest, target)
        .map_err(|(at, e)| install_write_error(&at, &e))
}

/// For a pass that is not accepted as the round's release (red, faulted, or a mode that
/// produces none): copies whatever executables came back, of the tested tree only.
fn overlay_bins(
    pulled: &Path,
    expected: &str,
    reported: Option<&str>,
    batch: Option<&str>,
    target: &Path,
) -> Result<(), String> {
    let exes = crate::bins::executables(pulled);
    if exes.is_empty() {
        return Ok(());
    }
    check_reported_tree(expected, reported, batch)?;
    fs::create_dir_all(target).map_err(|e| install_write_error(target, &e))?;
    for exe in exes {
        let to = target.join(exe.file_name().unwrap());
        let _ = fs::remove_file(&to);
        fs::copy(&exe, &to).map_err(|e| install_write_error(&to, &e))?;
    }
    Ok(())
}

/// Takes the VM's tsd rows to the host, each tagged with `ran_on`, `vcpus` and `maxpar`: a row of
/// a family held in the metrics store is pushed to `store`, any other is appended to
/// `<run>/tsd/<family>.jsonl` unless already present, under `<file>.lock`.
pub fn merge_tsd(
    src: &Path,
    run_dir: &Path,
    vm: &str,
    vcpus: u32,
    maxpar: u32,
    store: Option<&str>,
) -> Result<usize, String> {
    let Ok(rd) = fs::read_dir(src) else {
        return Ok(0);
    };
    let mut added = 0;
    let mut files: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "jsonl").unwrap_or(false))
        .collect();
    files.sort();
    let mut refused: Option<String> = None;
    for f in files {
        let family = f
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if tsd::store::moved(&family) {
            for line in fs::read_to_string(&f).unwrap_or_default().lines() {
                let Ok(Value::Object(mut row)) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                row.insert("ran_on".into(), Value::from(vm));
                row.insert("vcpus".into(), Value::from(vcpus));
                row.insert("maxpar".into(), Value::from(maxpar));
                match tsd::store::push_row(store, &family, &Value::Object(row).to_string()) {
                    Ok(()) => added += 1,
                    Err(e) => refused = Some(e),
                }
            }
            continue;
        }
        let dest = run_dir.join("tsd").join(f.file_name().unwrap());
        let mut lock_path = dest.clone().into_os_string();
        lock_path.push(".lock");
        let _lock = FileLock::exclusive(Path::new(&lock_path))?;
        let mut seen: HashSet<String> = fs::read_to_string(&dest)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        let mut out = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&dest)
            .map_err(|e| format!("{}: {e}", dest.display()))?;
        for line in fs::read_to_string(&f).unwrap_or_default().lines() {
            let Ok(Value::Object(mut row)) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            row.insert("ran_on".into(), Value::from(vm));
            row.insert("vcpus".into(), Value::from(vcpus));
            row.insert("maxpar".into(), Value::from(maxpar));
            let s = Value::Object(row).to_string();
            if seen.insert(s.clone()) {
                writeln!(out, "{s}").map_err(|e| format!("{}: {e}", dest.display()))?;
                added += 1;
            }
        }
    }
    match refused {
        Some(e) => Err(e),
        None => Ok(added),
    }
}

#[derive(Clone, Copy)]
pub struct RunEnv<'a> {
    pub cfg: &'a Config,
    pub pool: &'a Pool,
    pub deps: &'a Deps<'a>,
    pub host: &'a dyn Host,
    pub remote: &'a dyn Remote,
    pub record: &'a dyn Recorder,
    /// Where the pass's progress is published; none publishes nothing.
    pub say: Option<&'a crate::progress::Say>,
    /// Set: a harness round is first offered to this host (`SPIRA_ROUND_VM_HOST`).
    pub host_plan: Option<&'a crate::host::HostPlan>,
}

/// The batch whose `round/` topic the pass's progress is said on: the one it records on, or the
/// one its caller names.
pub fn topic_batch(args: &RunArgs) -> Option<&str> {
    args.round_batch
        .as_deref()
        .or(args.progress_batch.as_deref())
}

/// Writes a pass boundary onto the round's batch row.
pub trait Recorder: Sync {
    fn pass_started(&self, batch: &str, repo: Option<&str>) -> Result<(), String>;
    fn suites_started(&self, batch: &str, repo: Option<&str>) -> Result<(), String>;
    fn pass_incomplete(&self, batch: &str, repo: Option<&str>, reason: &str) -> Result<(), String>;
    /// One red step of the running pass, so its mender is filed (`queue round failed`).
    fn failed(&self, batch: &str, repo: Option<&str>, step: &str) -> Result<(), String>;
    /// A red pass, naming its red steps.
    fn pass_red(&self, batch: &str, repo: Option<&str>, red: &[String]) -> Result<(), String>;
    fn progress(&self, batch: &str, body: &str) -> Result<(), String>;

    /// The batch's current pass number and members, for the pass's record; `None` when the
    /// lifecycle machine cannot say.
    fn pass_context(&self, batch: &str) -> Option<(u64, Vec<String>)> {
        let out = command("timeout")
            .args([
                "-k",
                "5",
                "30",
                spira_store::lifecycle_row::lc_bin().ok()?.as_str(),
                "list",
                "--batches",
                "--batch",
                batch,
            ])
            .stdin(Stdio::null())
            .counted()
            .output()
            .ok()?;
        let rows: Value = serde_json::from_slice(&out.stdout).ok()?;
        let row = rows.as_array()?.first()?;
        let ids = |key: &str| -> Option<Vec<String>> {
            Some(
                row.get(key)?
                    .as_array()?
                    .iter()
                    .filter_map(|m| m.get("bead_id")?.as_str().map(str::to_string))
                    .collect(),
            )
        };
        let ejected = ids("ejected").unwrap_or_default();
        let members = ids("members")?
            .into_iter()
            .filter(|m| !ejected.contains(m))
            .collect();
        Some((row.get("pass")?.as_str()?.parse().ok()?, members))
    }

    /// True when the item carries the `upgrade` label; false when the lifecycle machine cannot say.
    fn is_upgrade_item(&self, id: &str) -> bool {
        let Ok(bin) = spira_store::lifecycle_row::lc_bin() else {
            return false;
        };
        command("timeout")
            .args([
                "-k",
                "5",
                "30",
                bin.as_str(),
                "content",
                "show",
                id,
                "--json",
            ])
            .stdin(Stdio::null())
            .counted()
            .output()
            .ok()
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
            .map(|v| match v {
                Value::Array(a) => a.into_iter().next().unwrap_or(Value::Null),
                v => v,
            })
            .and_then(|v| v.get("labels").cloned())
            .and_then(|l| l.as_array().cloned())
            .is_some_and(|l| l.iter().any(|x| x.as_str() == Some("upgrade")))
    }

    /// Appends the pass's one record under `<root>/tsd`.
    fn pass_record(&self, root: &Path, rec: &tsd::pass::PassRecord) -> Result<(), String> {
        rec.write(root, &tsd::default_host(), &tsd::now_iso())
    }
}

/// `queue round suites-started`: the lifecycle machine's own verb, so a refusal names the phase.
pub struct QueueRecorder;

impl Recorder for QueueRecorder {
    fn progress(&self, batch: &str, body: &str) -> Result<(), String> {
        use std::io::Write;
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "30",
            spira_store::lifecycle_row::lc_bin()?.as_str(),
            "batch-progress",
            batch,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
        let mut child = cmd
            .counted()
            .spawn()
            .map_err(|e| format!("cannot run spira-lc: {e}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(body.as_bytes());
        }
        let out = child
            .wait_with_output()
            .map_err(|e| format!("spira-lc batch-progress: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(progress_refusal(
            batch,
            out.status.code(),
            &out.stdout,
            &out.stderr,
        ))
    }

    fn pass_started(&self, batch: &str, repo: Option<&str>) -> Result<(), String> {
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "60",
            spira_config::release_env::tool("queue")?.as_str(),
            "round",
            "pass-start",
            "--resume",
            batch,
        ])
        .args(repo)
        .stdin(Stdio::null());
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "queue round pass-start refused for {batch} (rc={}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    fn pass_incomplete(&self, batch: &str, repo: Option<&str>, reason: &str) -> Result<(), String> {
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "60",
            spira_config::release_env::tool("queue")?.as_str(),
            "round",
            "pass-verdict",
            "--verdict",
            "incomplete",
            "--reason",
            reason,
            batch,
        ])
        .args(repo)
        .stdin(Stdio::null());
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "queue round pass-verdict incomplete refused for {batch} (rc={}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    fn failed(&self, batch: &str, repo: Option<&str>, step: &str) -> Result<(), String> {
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "60",
            spira_config::release_env::tool("queue")?.as_str(),
            "round",
            "failed",
            "--suite",
            step,
            batch,
        ])
        .args(repo)
        .stdin(Stdio::null());
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "queue round failed {step} refused for {batch} (rc={}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    fn pass_red(&self, batch: &str, repo: Option<&str>, red: &[String]) -> Result<(), String> {
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "60",
            spira_config::release_env::tool("queue")?.as_str(),
            "round",
            "pass-verdict",
            "--verdict",
            "red",
            "--red-suites",
            &red.join(","),
            batch,
        ])
        .args(repo)
        .stdin(Stdio::null());
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "queue round pass-verdict red refused for {batch} (rc={}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    fn suites_started(&self, batch: &str, repo: Option<&str>) -> Result<(), String> {
        let mut cmd = command("timeout");
        cmd.args([
            "-k",
            "5",
            "60",
            spira_config::release_env::tool("queue")?.as_str(),
            "round",
            "suites-started",
            batch,
        ])
        .args(repo)
        .stdin(Stdio::null());
        let out = cmd
            .counted()
            .output()
            .map_err(|e| format!("cannot run queue: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "queue round suites-started refused for {batch} (rc={}): {}",
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// spira-lc states a refusal's reason on stdout, so both streams are the reason.
fn progress_refusal(batch: &str, rc: Option<i32>, stdout: &[u8], stderr: &[u8]) -> String {
    let reason = [stdout, stderr]
        .map(|b| String::from_utf8_lossy(b).trim().to_string())
        .into_iter()
        .filter(|r| !r.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let reason = if reason.is_empty() {
        "(spira-lc said nothing)".to_string()
    } else {
        reason
    };
    format!(
        "spira-lc batch-progress refused for {batch} (rc={}): {reason}",
        rc.unwrap_or(-1)
    )
}

/// The pass's live counts onto its batch row; telemetry, so a refusal is logged and never fails the pass.
fn publish_progress(env: &RunEnv, args: &RunArgs, progress: &mut crate::progress::Progress) {
    let (Some(batch), Some(body)) = (args.round_batch.as_deref(), progress.take_publish()) else {
        return;
    };
    if let Err(e) = env.record.progress(batch, &body) {
        eprintln!("round-vm run: {e}");
    }
}

/// The suites boundary, the first time the pass is past its build. A refusal faults the pass (the
/// row cannot follow it), unless it is late or the pass is a ci_entry, whose certify writes it.
fn record_boundary(
    env: &RunEnv,
    args: &RunArgs,
    progress: &mut crate::progress::Progress,
    refused: &mut Option<String>,
) {
    let Some(batch) = args.round_batch.as_deref() else {
        return;
    };
    publish_progress(env, args, progress);
    if progress.take_suites_began() {
        if let Err(e) = env.record.suites_started(batch, args.round_repo.as_deref()) {
            eprintln!("round-vm run: {e}");
            if args.ci_entry.is_none() && !e.contains("LateBoundary") {
                refused.get_or_insert(e);
            }
        }
    }
}

/// A batch that finished between two polls is still recorded; a refused record turns a judged pass
/// (green or red) into a fault.
fn settle_boundary(
    env: &RunEnv,
    args: &RunArgs,
    progress: &mut crate::progress::Progress,
    results_dir: &Path,
    refused: &mut Option<String>,
    code: i32,
) -> i32 {
    progress.update(results_dir);
    record_boundary(env, args, progress, refused);
    match refused {
        Some(e) if code == 0 || code == 1 => refuse(format_args!(
            "the pass could not be recorded on its batch ({e}); it is not judged"
        )),
        _ => code,
    }
}

/// What the pass learned about the VM it ran on, for its record.
#[derive(Default)]
struct Facts {
    started: Option<u64>,
    wait_s: u64,
    handle: Option<String>,
    instance_type: Option<String>,
    marks: Option<crate::progress::Marks>,
    attribution_s: u64,
    /// The tree the host sent to be tested.
    tree: Option<String>,
}

/// Seconds per fence from this pass's pulled `fence-times` (`<name> <secs> <rc>` lines); a file
/// older than the pass is a previous pass's and is not counted.
fn fence_seconds(results: &Path, started: u64) -> Vec<(String, u64)> {
    let text = pass_file(results, FENCE_TIMES, started).unwrap_or_default();
    let mut out: Vec<(String, u64)> = text
        .lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.to_string(), f.next()?.parse().ok()?))
        })
        .collect();
    out.sort();
    out
}

/// A pulled file this pass wrote; one older than the pass is a previous pass's and is not read.
fn pass_file(results: &Path, name: &str, started: u64) -> Option<String> {
    let path = results.join(name);
    let fresh = fs::metadata(&path)
        .and_then(|m| m.modified())
        .is_ok_and(|t| t >= std::time::UNIX_EPOCH + Duration::from_secs(started));
    fresh.then(|| fs::read_to_string(&path).ok()).flatten()
}

/// The unit tier's seconds and nextest timings from this pass's pulled `unit-timings`, else empty.
fn unit_timings(results: &Path, started: u64) -> spira_config::unit_tier::UnitFile {
    pass_file(results, UNIT_TIMINGS, started)
        .and_then(|t| spira_config::unit_tier::parse(&t))
        .unwrap_or_default()
}

/// One request to the Collector.
const EVENT_DEADLINE: Duration = Duration::from_secs(2);
/// The most a finishing pass waits for its queued records.
const EVENT_FLUSH: Duration = Duration::from_secs(10);
/// Several times the whole workspace's tests: a pass's records are queued at once.
const EVENT_QUEUE: usize = 1 << 16;

fn crate_hashes(
    results: &Path,
    started: u64,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    let read = |name: &str| {
        pass_file(results, name, started).ok_or_else(|| format!("no {name} from this pass"))
    };
    let members: Vec<_> = gate::compose::parse_metadata(&read(WORKSPACE_METADATA)?)?
        .iter()
        .map(spira_config::input_hash::Member::from)
        .collect();
    Ok(spira_config::input_hash::input_hashes(
        &members,
        &read(WORKSPACE_TREES)?,
    ))
}

/// One `test.result` per unit and integration test this pass's timings files report, and per
/// shell-suite case of its `results.jsonl`; returns how many were queued. Best effort: it changes neither the pass's record nor its exit code.
/// `tree_sent` names the tree of a pass that ended before `batch.meta` was written.
fn emit_test_results(
    endpoint: &str,
    results: &Path,
    started: u64,
    tree_sent: Option<&str>,
    rec: &tsd::pass::PassRecord,
) -> usize {
    use spira_otel::testresult::{self, Tier};
    if endpoint.trim().is_empty() {
        return 0;
    }
    let reported = pass_file(results, "batch.meta", started).and_then(|_| reported_tree(results));
    let tree = reported.as_deref().or(tree_sent).unwrap_or_default();
    let hashes = crate_hashes(results, started).unwrap_or_else(|e| {
        eprintln!("round-vm run: test.result records carry no input hash: {e}");
        Default::default()
    });
    let runner = format!("{}:{}", rec.place.as_str(), rec.instance_type);
    let sink =
        spira_otel::logs::LogPush::new(endpoint, "spira-round-vm", EVENT_DEADLINE, EVENT_QUEUE);
    let of_round = |tier: Tier,
                    test_id: String,
                    name: String,
                    crate_name: String,
                    input_hash: String,
                    outcome,
                    duration_ms,
                    load1| testresult::Result {
        test_id,
        name,
        crate_name,
        tier,
        input_hash,
        outcome,
        duration_ms,
        runner: runner.clone(),
        load1,
        source: "round",
        gate: String::new(),
        bead: String::new(),
        repo: rec.repo.clone(),
        tree: tree.to_string(),
        round: rec.batch.clone(),
        members: rec.members.clone(),
    };
    let mut queued = 0;
    let mut send = |record: testresult::Result| {
        sink.emit(testresult::EVENT, &testresult::attrs(&record));
        queued += 1;
    };
    for (file, tier) in [
        (UNIT_TIMINGS, Tier::Unit),
        (INTEGRATION_TIMINGS, Tier::Integration),
    ] {
        let Some(text) = pass_file(results, file, started) else {
            eprintln!(
                "round-vm run: no {file} from this pass: no {} test.result records",
                tier.as_str()
            );
            continue;
        };
        let load1 = spira_config::unit_tier::parse(&text).and_then(|f| f.load1);
        for t in spira_config::unit_tier::results(&text) {
            let input_hash = hashes.get(t.crate_name()).cloned().unwrap_or_default();
            let (test_id, crate_name) = (t.test_id().to_string(), t.crate_name().to_string());
            send(of_round(
                tier,
                test_id,
                t.name,
                crate_name,
                input_hash,
                t.outcome,
                (t.secs * 1000.0).round() as u64,
                load1,
            ));
        }
    }
    // A suite reads the whole tree, so the tree is its input hash.
    match results_leaf(results).and_then(|leaf| pass_file(&leaf, SUITE_RESULTS, started)) {
        Some(jsonl) => {
            let load1 = pass_file(results, UNIT_TIMINGS, started)
                .and_then(|t| spira_config::unit_tier::parse(&t))
                .and_then(|f| f.load1);
            for c in testresult::suite_results(&jsonl) {
                send(of_round(
                    Tier::Suite,
                    c.test_id,
                    c.name,
                    String::new(),
                    tree.to_string(),
                    c.outcome,
                    c.duration_ms,
                    load1,
                ));
            }
        }
        None => eprintln!(
            "round-vm run: no {SUITE_RESULTS} from this pass: no {} test.result records",
            Tier::Suite.as_str()
        ),
    }
    let lost = sink.close(EVENT_FLUSH);
    if lost > 0 {
        eprintln!("round-vm run: {lost} test.result record(s) not sent to the Collector");
    }
    queued
}

fn with_unit_timings(
    rec: tsd::pass::PassRecord,
    unit: &spira_config::unit_tier::UnitFile,
) -> tsd::pass::PassRecord {
    tsd::pass::PassRecord {
        unit_build_secs: unit.build_secs,
        unit_run_secs: unit.run_secs,
        unit_tests: unit.timings.tests,
        unit_slowest: unit.timings.slowest_record(),
        ..rec
    }
}

/// The pass's peak disk use, from the `disk-usage` file the round left in its results this pass.
fn disk_peak(results: &Path, started: u64) -> Option<u64> {
    fn walk(dir: &Path, depth: u32, since: std::time::SystemTime, best: &mut Option<u64>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for e in entries.flatten() {
            let path = e.path();
            if path.is_dir() {
                if depth > 0 {
                    walk(&path, depth - 1, since, best);
                }
            } else if path.file_name().is_some_and(|n| n == DISK_USAGE)
                && fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .is_ok_and(|t| t >= since)
            {
                *best = (*best).max(tsd::pass::disk_peak_bytes(
                    &fs::read_to_string(&path).unwrap_or_default(),
                ));
            }
        }
    }
    let mut best = None;
    walk(
        results,
        3,
        std::time::UNIX_EPOCH + Duration::from_secs(started),
        &mut best,
    );
    best
}

/// What REMOTE_SCRIPT writes each phase's DISK lines to, in the pass's results.
pub const DISK_USAGE: &str = "disk-usage";

/// What REMOTE_SCRIPT records each fence's seconds in, at the top of the results.
pub const FENCE_TIMES: &str = "fence-times";
/// The round-image preflight's kept log and stage seconds, pulled on a pass and on a red.
pub const PREFLIGHT_KEPT_FILES: [&str; 2] = ["preflight-kept.log", "preflight-stage-times"];

/// What REMOTE_SCRIPT writes after the unit tier, green or red: its build and run seconds and nextest's per-test lines.
pub const UNIT_TIMINGS: &str = "unit-timings";

/// testenv's per-case record of its suites, in the results leaf.
const SUITE_RESULTS: &str = "results.jsonl";

/// [`UNIT_TIMINGS`] for the integration tier.
pub const INTEGRATION_TIMINGS: &str = "integration-timings";

/// What REMOTE_SCRIPT writes after its checkout, from which each crate's input hash is computed: `cargo metadata` and the head's tree ids.
pub const WORKSPACE_METADATA: &str = "workspace-metadata.json";
pub const WORKSPACE_TREES: &str = "workspace-trees";

/// What REMOTE_SCRIPT leaves at the top of the results when a test phase goes red (sp-cddf76):
/// each phase's verdict as a record and its failures' output — the unit phase's, before any
/// suite, and the integration phase's, beside them. They sit outside testenv's leaf, so the host
/// carries them over by name, as it does [`FENCE_TIMES`].
pub const TEST_PHASE_FILES: [&str; 6] = [
    "unit.json",
    "unit-tests.out",
    "unit-tests-failures.out",
    "integration.json",
    "integration-tests.out",
    "integration-tests-failures.out",
];

/// The two counts the VM script rewrites while tests run: nextest's unit tests, and the integration binaries.
pub const PROGRESS_FILES: [&str; 2] = [
    crate::progress::UNIT_FILE,
    crate::progress::INTEGRATION_FILE,
];

/// What the VM script leaves at the top of the results on every exit: its phase marker and its log.
pub const SCRIPT_FILES: [&str; 4] = [
    crate::vm_fault::PHASE_FILE,
    crate::vm_fault::SCRIPT_LOG_FILE,
    crate::vm_fault::FAULT_KIND_FILE,
    PHASE_TIMES,
];

/// What REMOTE_SCRIPT appends a line to as each phase starts: `<name> <epoch s> <cpu usec> <written bytes>`, `-` for a counter it could not read, closed by an `end` line.
pub const PHASE_TIMES: &str = "round-phases";

/// What a pass says about itself to the phases it ran.
pub struct RoundFacts<'a> {
    pub subject: &'a str,
    pub repo: Option<&'a str>,
    pub place: &'a str,
    pub result: &'a str,
    pub fault_phase: Option<&'a str>,
    pub unit_tests: Option<u64>,
    pub integration_tests: Option<u64>,
}

/// One op per phase of a `round-phases` text: its duration runs to the next line, its cost is the counters' difference.
pub fn phase_ops(text: &str, facts: &RoundFacts) -> Vec<spira_otel::ops::Op> {
    let rows: Vec<(&str, u64, Option<u64>, Option<u64>)> = text
        .lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (name, at) = (w.next()?, w.next()?.parse().ok()?);
            Some((name, at, w.next()?.parse().ok(), w.next()?.parse().ok()))
        })
        .collect();
    let phases = rows.iter().take_while(|r| r.0 != "end").count();
    let last = facts
        .fault_phase
        .and_then(|f| rows[..phases].iter().rposition(|r| r.0 == f))
        .unwrap_or(phases.saturating_sub(1));
    rows.windows(2)
        .take(phases)
        .enumerate()
        .map(|(i, w)| {
            let ((name, at, cpu, wb), (_, next, ncpu, nwb)) = (w[0], w[1]);
            let cost = match (cpu, ncpu, wb, nwb) {
                (Some(c), Some(nc), Some(b), Some(nb)) if nc >= c && nb >= b => {
                    Some(spira_otel::ops::Cost {
                        write_bytes: nb - b,
                        cpu_seconds: (nc - c) as f64 / 1e6,
                    })
                }
                _ => None,
            };
            spira_otel::ops::Op {
                operation: "round".into(),
                phase: Some(name.into()),
                subject: facts.subject.into(),
                repo: facts.repo.map(str::to_string),
                start: std::time::UNIX_EPOCH + Duration::from_secs(at),
                duration: Duration::from_secs(next.saturating_sub(at)),
                result: if i == last { facts.result } else { "ok" }.into(),
                cost,
                tests: match name {
                    "unit-tests" => facts.unit_tests,
                    "integration-tests" => facts.integration_tests,
                    _ => None,
                },
                place: Some(facts.place.into()),
            }
        })
        .collect()
}

/// Sends the pass's phase ops from its kept `round-phases`; a pass whose script never ran leaves none.
fn emit_phase_ops(endpoint: &str, results: &Path, args: &RunArgs, handle: Option<&str>, code: i32) {
    let Ok(text) = fs::read_to_string(results.join(PHASE_TIMES)) else {
        return;
    };
    let marker = fs::read_to_string(results.join(crate::vm_fault::PHASE_FILE)).unwrap_or_default();
    let fault_phase = marker
        .lines()
        .rev()
        .find_map(|l| l.split_whitespace().find_map(|w| w.strip_prefix("phase=")));
    let subject = run_label(args);
    let facts = RoundFacts {
        subject: &subject,
        repo: args.round_repo.as_deref(),
        place: if handle == Some(crate::host::HOST_HANDLE) {
            "host"
        } else {
            "vm"
        },
        result: crate::progress::verdict_for(code),
        fault_phase,
        unit_tests: crate::progress::tests_in(results, crate::progress::UNIT_FILE),
        integration_tests: crate::progress::tests_in(results, crate::progress::INTEGRATION_FILE),
    };
    for op in phase_ops(&text, &facts) {
        spira_otel::ops::emit(endpoint, "round-vm", &op);
    }
}

/// Carries the files the VM leaves outside testenv's leaf from `pulled` to `results_dir`, by name.
pub fn keep_top_files(pulled: &Path, results_dir: &Path) {
    let tops = [
        FIXTURE_FAULT_FILE,
        FENCE_TIMES,
        UNIT_TIMINGS,
        INTEGRATION_TIMINGS,
        WORKSPACE_METADATA,
        WORKSPACE_TREES,
        CI_STARTED_FILE,
        round_codes::TEST_DAEMON_UNREADY_FILE,
    ]
    .into_iter()
    .chain(PREFLIGHT_KEPT_FILES)
    .chain(PROGRESS_FILES)
    .chain(TEST_PHASE_FILES)
    .chain(SCRIPT_FILES);
    copy_present(pulled, results_dir, tops);
    let unremoved = crate::policy_run::unremoved_files(pulled);
    copy_present(pulled, results_dir, unremoved.iter().map(String::as_str));
}

fn copy_present<'a>(from: &Path, to: &Path, names: impl IntoIterator<Item = &'a str>) {
    for name in names {
        if from.join(name).is_file() {
            let _ = fs::create_dir_all(to);
            let _ = fs::copy(from.join(name), to.join(name));
        }
    }
}

/// A failed exit that left no testenv verdict, no result and no test-phase record has no verdict;
/// a failed workspace build (4) is a verdict whose cause certify reads from the output.
pub fn verdict_missing(pulled: &Path, remote_rc: i32) -> bool {
    !matches!(remote_rc, 0 | 4)
        && results_leaf(pulled).is_none()
        && batch_cause(pulled).is_none()
        && TEST_PHASE_FILES.iter().all(|f| !pulled.join(f).exists())
}

/// A pass with no verdict is named from the VM script's own evidence, said aloud and kept as
/// [`crate::vm_fault::ROUND_FAULT_FILE`] in `results_dir` for certify.
pub fn settle_missing_verdict(
    pulled: &Path,
    results_dir: &Path,
    remote_rc: i32,
) -> Option<crate::vm_fault::RoundFault> {
    if !verdict_missing(pulled, remote_rc) {
        return None;
    }
    let fault = crate::vm_fault::name(results_dir);
    eprintln!(
        "round-vm run: {} — the VM script's log, last {} lines:\n{}",
        fault.cause,
        crate::vm_fault::FAULT_TAIL,
        fault.tail
    );
    let path = results_dir.join(crate::vm_fault::ROUND_FAULT_FILE);
    if let Err(e) = fs::create_dir_all(results_dir).and_then(|_| fs::write(&path, fault.render())) {
        eprintln!("round-vm run: {}: {e}", path.display());
    }
    Some(fault)
}

/// `round-vm run`. Returns the process exit code (DESIGN.md §2.2). A pass that began is recorded
/// exactly once, whatever way it ended; a record that cannot be written ends the pass unjudged.
pub fn run(env: &RunEnv, args: &RunArgs) -> i32 {
    let facts = Mutex::new(Facts::default());
    let code = run_pass(env, args, &facts);
    let facts = facts.into_inner().unwrap_or_else(|e| e.into_inner());
    if args.ci_entry.is_none() {
        let results = args
            .results_dir
            .clone()
            .unwrap_or_else(|| env.cfg.run_dir.join("batch-results"));
        emit_phase_ops(
            &env.cfg.collector_endpoint,
            &results,
            args,
            facts.handle.as_deref(),
            code,
        );
    }
    let (Some(batch), Some(started)) = (args.round_batch.as_deref(), facts.started) else {
        return code;
    };
    let marks = facts.marks.clone().unwrap_or_default();
    let (boot_s, build_s, suites_s) = marks.phases(facts.wait_s, crate::progress::now_secs());
    let lost = marks.get().lost;
    let place = match facts.handle.as_deref() {
        Some(crate::host::HOST_HANDLE) => tsd::pass::Place::Host,
        Some(h) if h.starts_with(crate::executor::HANDLE_PREFIX) => tsd::pass::Place::Executor,
        _ => tsd::pass::Place::Proxmox,
    };
    let vcpus = match place {
        tsd::pass::Place::Executor => None,
        tsd::pass::Place::Host => facts
            .instance_type
            .as_deref()
            .and_then(|t| t.strip_suffix("vcpu"))
            .and_then(|n| n.parse().ok()),
        _ => Some(env.cfg.vcpus),
    };
    let instance_type = facts
        .instance_type
        .clone()
        .unwrap_or_else(|| format!("{}vcpu", env.cfg.vcpus));
    crate::telemetry::push_placement(place.as_str(), &instance_type, facts.wait_s, boot_s);
    let (pass, members) = match env.record.pass_context(batch) {
        Some((n, m)) => (n.to_string(), m),
        None => (format!("t{started}"), Vec::new()),
    };
    let results_root = args
        .results_dir
        .clone()
        .unwrap_or_else(|| env.cfg.run_dir.join("batch-results"));
    let disk_peak_b = disk_peak(&results_root, started);
    match disk_peak_b {
        Some(b) => eprintln!(
            "round-vm run: DISK peak {:.2} GiB this pass",
            b as f64 / (1u64 << 30) as f64
        ),
        None => eprintln!("round-vm run: DISK peak unread: the pass left no disk-usage lines"),
    }
    let unit = unit_timings(&results_root, started);
    let record = tsd::pass::PassRecord {
        repo: args.round_repo.clone().unwrap_or_else(|| "-".into()),
        batch: batch.to_string(),
        pass,
        members,
        instance_type,
        vcpus,
        place,
        capacity_wait_s: facts.wait_s,
        boot_s,
        build_s,
        suites_s,
        attribution_s: facts.attribution_s,
        cause: tsd::pass::Cause::from_exit(code, lost.is_some()),
        detail: lost.unwrap_or_default(),
        fences: fence_seconds(&results_root, started),
        disk_peak_b,
        unit_build_secs: 0,
        unit_run_secs: 0,
        unit_tests: 0,
        unit_slowest: String::new(),
    };
    let record = with_unit_timings(record, &unit);
    emit_test_results(
        &env.cfg.collector_endpoint,
        &results_root,
        started,
        facts.tree.as_deref(),
        &record,
    );
    match env.record.pass_record(&env.cfg.run_dir, &record) {
        Ok(()) => {
            crate::telemetry::push_pass(&record);
            code
        }
        Err(e) => {
            let why = format!("the pass's record could not be written ({e}); its verdict is lost");
            record_incomplete(env, args, &why);
            if code == 0 || code == 1 {
                refuse(format_args!("{why}"))
            } else {
                eprintln!("round-vm run: {why}");
                code
            }
        }
    }
}

struct RoundRef<'a> {
    host: &'a dyn Host,
    name: &'a str,
}

impl Drop for RoundRef<'_> {
    fn drop(&mut self) {
        self.host.drop_round_ref(self.name);
    }
}

fn run_pass(env: &RunEnv, args: &RunArgs, facts: &Mutex<Facts>) -> i32 {
    let Some(program) = args.executor.clone() else {
        return run_pass_in(env, args, facts, None);
    };
    if args.pin_host {
        return refuse(format_args!("--place host is refused: this repository names a round executor ({}) in repo.<name>.round_executor, and a pass for it never runs on this host",
            program.display()));
    }
    crate::executor::settle_owed(&env.cfg.state_dir, &program);
    let results = args
        .results_dir
        .clone()
        .unwrap_or_else(|| env.cfg.run_dir.join("batch-results"));
    let _ = fs::remove_file(results.join(crate::executor::UNAVAILABLE_FILE));
    let executor = match args.pass_id.as_deref() {
        Some(pass) => crate::executor::Executor::for_pass(program, pass),
        None => crate::executor::Executor::new(program),
    };
    let host = crate::executor::ExecutorHost {
        inner: env.host,
        executor: &executor,
    };
    let remote = crate::executor::ExecutorRemote(executor.clone());
    let env = RunEnv {
        host: &host,
        remote: &remote,
        host_plan: None,
        ..*env
    };
    let rc = run_pass_in(&env, args, facts, Some(&executor));
    if executor.was_unreachable() {
        let _ = fs::create_dir_all(&results).and_then(|()| {
            fs::write(
                results.join(crate::executor::UNAVAILABLE_FILE),
                &executor.round,
            )
        });
    }
    rc
}

fn run_pass_in(
    env: &RunEnv,
    args: &RunArgs,
    facts: &Mutex<Facts>,
    executor: Option<&crate::executor::Executor>,
) -> i32 {
    let cfg = env.cfg;
    if !env.host.is_checkout(&args.tree_dir) {
        return refuse(format_args!(
            "not a git checkout: {}",
            args.tree_dir.display()
        ));
    }
    let Some(host_addr) = cfg
        .host_addr
        .clone()
        .or_else(|| executor.map(|_| String::new()))
    else {
        return refuse(format_args!(
            "this host's address is unresolved (SPIRA_ROUND_VM_HOST_ADDR, auto by default)"
        ));
    };
    // With no host to offer it to, a round is bound for a VM before anything is prepared for it.
    if executor.is_none() && env.host_plan.is_none() && !args.pin_host {
        if let Err(why) = vm_settings(cfg) {
            return refuse(format_args!("{why}"));
        }
    }
    let (commit_sha, tree_sha) = match env.host.head(&args.tree_dir) {
        Ok(h) => h,
        Err(e) => {
            return refuse(format_args!("{e}"));
        }
    };
    let driver = match executor.map(|ex| ex.driver()).transpose() {
        Ok(d) => d,
        Err(e) => {
            return refuse(format_args!("{e}"));
        }
    };
    let held = match executor
        .filter(|ex| ex.recoverable)
        .map(|ex| ex.holds_pass())
    {
        Some(Err(e)) => {
            return refuse(format_args!("{e}"));
        }
        held => held == Some(Ok(true)),
    };
    if let Some(ex) = executor.filter(|_| args.ci_entry.is_none() && !held) {
        if let Some(code) = executor_image_refusal(env, ex, &args.tree_dir, &commit_sha) {
            return code;
        }
    }
    let image_missing =
        executor.is_none() && args.ci_entry.is_none() && image_missing(env, args, &commit_sha);
    let fenced;
    let args = if lints(args) {
        match env.host.fences(&args.tree_dir) {
            Ok(list) => {
                fenced = RunArgs {
                    fences: Some(list),
                    ..args.clone()
                };
                &fenced
            }
            Err(e) => {
                return refuse(format_args!("cannot list the tree's fences, so the round would judge nothing they guard: {e}"));
            }
        }
    } else {
        args
    };
    let round_ref = format!("refs/rounds/{}-{commit_sha}", std::process::id());
    let _round_ref = RoundRef {
        host: env.host,
        name: &round_ref,
    };
    if let Err(e) = env.host.prepare_mirror(&args.tree_dir, &round_ref) {
        return refuse(format_args!(
            "cannot prepare the mirror from {}: {e}",
            args.tree_dir.display()
        ));
    }
    if let Some(base) = &args.base {
        if let Err(e) = env.host.mirror_ref(&args.tree_dir, base, "base") {
            return refuse(format_args!("cannot mirror the base {base}: {e}"));
        }
    }
    let results_dir = args
        .results_dir
        .clone()
        .unwrap_or_else(|| cfg.run_dir.join("batch-results"));
    let total = args
        .suites
        .as_deref()
        .map_or(0, |l| l.split(',').filter(|x| !x.is_empty()).count());
    let budgets = crate::progress::Budgets {
        vm: cfg.vm_budget_secs,
        build: cfg.build_budget_secs,
    };
    let started = crate::progress::Progress::start(
        &results_dir,
        &commit_sha,
        &tree_sha,
        total,
        cfg.cap_secs,
        budgets,
    )
    .on_red(args.on_red.clone().filter(|_| args.ci_entry.is_none()))
    .recoverable(executor.is_some_and(|ex| ex.recoverable));
    let progress = Mutex::new(match (env.say.cloned(), topic_batch(args)) {
        (Some(say), Some(batch)) => {
            let batch = batch.to_string();
            started.saying(move |body| say(&batch, body))
        }
        _ => started,
    });
    if let Some(d) = &driver {
        if let Err(e) = fs::create_dir_all(&results_dir)
            .and_then(|_| fs::write(results_dir.join(RUNNER_DRIVER_FILE), d.to_report()))
        {
            eprintln!("round-vm run: warning: could not record {RUNNER_DRIVER_FILE}: {e}");
        }
    }
    if let Some(batch) = args.round_batch.as_deref() {
        if let Err(e) = env.record.pass_started(batch, args.round_repo.as_deref()) {
            return refuse(format_args!("{e}; the pass is not run unrecorded"));
        }
    }
    let leased_from = Instant::now();
    {
        let mut f = facts.lock().unwrap_or_else(|e| e.into_inner());
        f.started = Some(crate::progress::now_secs());
        f.tree = Some(tree_sha.clone());
        f.marks = Some(progress.lock().unwrap_or_else(|e| e.into_inner()).marks());
    }
    let round = Round {
        commit: &commit_sha,
        tree: &tree_sha,
    };
    if let Some(ex) = executor {
        let progress = progress.into_inner().unwrap_or_else(|e| e.into_inner());
        let code = on_executor(
            env,
            args,
            ex,
            &commit_sha,
            &tree_sha,
            &round_ref,
            progress,
            results_dir,
            facts,
        );
        built_elsewhere(env, args, &round, code, "a round executor");
        return code;
    }
    let placement = match place_on_host(env, args, &commit_sha, &progress, &results_dir) {
        HostPlacement::NotOffered(d) => match vm_settings(cfg) {
            Ok(()) => HostPlacement::NotOffered(d),
            Err(why) => HostPlacement::Refused { why },
        },
        placed => placed,
    };
    let (host_slot, decision) = match placement {
        HostPlacement::Host(slot, d) => (Some(slot), Some(d)),
        HostPlacement::NotOffered(d) => (None, d),
        HostPlacement::Refused { why } => {
            let history = pool_recent(&env.pool.state_file(), crate::progress::now_secs());
            let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
            p.placement(
                &results_dir,
                placement_record(None, None, &history, Some(&why), None),
            );
            let code = refuse(format_args!("{why}"));
            p.finish(&results_dir, code);
            return code;
        }
    };
    let leased_at = crate::progress::now_secs();
    let acquired = if host_slot.is_some() {
        Ok((
            Vm {
                handle: crate::host::HOST_HANDLE.to_string(),
                addr: HOST_ADDR.to_string(),
            },
            AcquireMode::Warm,
        ))
    } else {
        if let Some(d) = decision.as_ref().filter(|_| !image_missing) {
            eprintln!("round-vm run: not on the host: {}", d.why);
        }
        let leasing = AtomicBool::new(true);
        std::thread::scope(|sc| {
            sc.spawn(|| {
                let mut beat = 0u32;
                while leasing.load(Ordering::SeqCst) {
                    beat += 1;
                    if beat % 10 != 1 {
                        std::thread::sleep(Duration::from_millis(50));
                        continue;
                    }
                    let detail = pool_detail(&env.pool.state_file());
                    let mut p = progress.lock().unwrap_or_else(|e| e.into_inner());
                    match detail {
                        Some(d) => p.detail(&results_dir, d),
                        None => p.tick(&results_dir),
                    }
                    drop(p);
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
            let got = env.pool.acquire(env.deps, Some(ProcId::current()));
            leasing.store(false, Ordering::SeqCst);
            got
        })
    };
    let mut progress = progress.into_inner().unwrap_or_else(|e| e.into_inner());
    let (vm, mode) = match acquired {
        Ok(v) => v,
        Err(e) => {
            let code = refuse(format_args!("acquire failed: {e}"));
            let history = pool_recent(&env.pool.state_file(), leased_at);
            progress.placement(
                &results_dir,
                placement_record(
                    decision.as_ref().map(|d| d.why.as_str()),
                    None,
                    &history,
                    Some(&e),
                    None,
                ),
            );
            progress.finish(&results_dir, code);
            return code;
        }
    };
    let on_host = host_slot.is_some();
    if !on_host {
        env.pool.label(&vm.handle, &run_label(args));
    }
    let decided = match (&decision, image_missing && !on_host) {
        (_, true) => Decision {
            why: "the local template does not hold the round's image".into(),
            load: decision.as_ref().map(|d| d.load).unwrap_or_default(),
        },
        (Some(d), false) => d.clone(),
        (None, false) => {
            let why = if args.ci_entry.is_some() {
                "the host is off"
            } else {
                "the round was not offered to the host"
            };
            Decision {
                why: why.into(),
                load: Default::default(),
            }
        }
    };
    write_runner_place(&results_dir, place_of(&vm.handle), &decided);
    progress.placement(
        &results_dir,
        placement_record(
            decision
                .as_ref()
                .filter(|_| !on_host)
                .map(|d| d.why.as_str()),
            Some(place_of(&vm.handle)),
            &pool_history(&env.pool.state_file(), &vm.handle),
            None,
            Some(&decided),
        ),
    );
    progress.place(&results_dir, place_of(&vm.handle));
    let instance_type = on_host.then(|| format!("{}vcpu", host_vcpus()));
    {
        let mut f = facts.lock().unwrap_or_else(|e| e.into_inner());
        f.wait_s = leased_from.elapsed().as_secs();
        f.handle = Some(vm.handle.clone());
        f.instance_type = instance_type.clone();
    }
    match &instance_type {
        Some(t) => eprintln!(
            "round-vm run: {} {} {} type={t}",
            vm.handle,
            vm.addr,
            mode.as_str()
        ),
        None => eprintln!("round-vm run: {} {} {}", vm.handle, vm.addr, mode.as_str()),
    }
    let keep = AtomicBool::new(false);
    if let (Some(_slot), Some(plan)) = (&host_slot, env.host_plan) {
        let remote = if args.ci_entry.is_some() {
            &plan.foreign_remote
        } else {
            &plan.remote
        };
        let henv = RunEnv {
            remote: remote.as_ref(),
            ..*env
        };
        let _cache = match hold_foreign_cache(env, args, &mut progress, &results_dir) {
            Ok(held) => held,
            Err(why) => {
                refuse(format_args!("{why}"));
                record_incomplete(env, args, &why);
                progress.finish(&results_dir, 2);
                return 2;
            }
        };
        let foreign_guard = match foreign_cache_dir(env.cfg, args).filter(|_| _cache.is_some()) {
            Some(dir) => {
                let target = dir.join("target");
                let workdir = args
                    .ci_workdir
                    .as_deref()
                    .unwrap_or(system_paths::guest::WORK);
                match spira_config::foreign_cache::guard::clean_in_place(
                    &target,
                    &args.tree_dir,
                    workdir,
                ) {
                    Ok(pending) => pending.map(|p| (target, p)),
                    Err(why) => {
                        let why = format!("cannot guard the warm target: {why}");
                        refuse(format_args!("{why}"));
                        record_incomplete(env, args, &why);
                        progress.finish(&results_dir, 2);
                        return 2;
                    }
                }
            }
            None => None,
        };
        crate::host::reclaim(&plan.home);
        let work = plan.home.join("round-work");
        let keeps = plan
            .target_root
            .as_deref()
            .filter(|_| args.ci_entry.is_none() && work.join(".git").is_dir())
            .filter(|root| {
                let linked = gate::handoff::link(root, &work);
                if let Err(e) = &linked {
                    eprintln!("round-vm run: the round builds apart from the gates ({e})");
                }
                linked.is_ok()
            });
        write_take(&plan.home, keeps, args, &work);
        let code = on_vm(
            &henv,
            args,
            &vm,
            mode,
            &host_addr,
            &commit_sha,
            &tree_sha,
            &round_ref,
            progress,
            results_dir,
            &keep,
            facts,
        );
        if let Some((target, pending)) = foreign_guard.filter(|_| code == 0) {
            if let Err(why) = spira_config::foreign_cache::guard::finish_in_place(&target, &pending)
            {
                eprintln!("round-vm run: warm target record not written: {why}");
            }
        }
        crate::host::reclaim(&plan.home);
        // Under the host slot still: no other pass has touched the build.
        if let Some(root) = keeps.filter(|_| code == 0 && args.only.is_none()) {
            if let Err(why) = gate::handoff::keep(root, &work, &commit_sha, &tree_sha) {
                eprintln!("round-vm run: this round's build is not handed on: {why}");
            }
        }
        return code;
    }
    let code = on_vm(
        env,
        args,
        &vm,
        mode,
        &host_addr,
        &commit_sha,
        &tree_sha,
        &round_ref,
        progress,
        results_dir,
        &keep,
        facts,
    );
    built_elsewhere(env, args, &round, code, &format!("a VM ({})", decided.why));
    if keep.load(Ordering::SeqCst) {
        eprintln!("{}", held_vm_line(&vm.handle, &vm.addr));
        if let Err(e) = env.pool.hold(&vm.handle) {
            eprintln!("round-vm run: warning: could not hold {}: {e}", vm.handle);
        }
        return code;
    }
    if let Err(e) = env
        .pool
        .release(&vm.handle, ProcId::current(), env.deps.factory)
    {
        eprintln!(
            "round-vm run: warning: release of {} failed: {e}",
            vm.handle
        );
    }
    code
}

/// The refusal of a harness pass whose image the executor does not hold, or whose check the
/// executor could not answer; a tree whose tag cannot be computed is left to the round's own
/// preflight.
fn executor_image_refusal(
    env: &RunEnv,
    ex: &crate::executor::Executor,
    tree: &Path,
    commit: &str,
) -> Option<i32> {
    let tag = match env.host.image_tag(tree, commit) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("round-vm run: cannot compute the tree's image tag ({e}) — the executor will check it");
            return None;
        }
    };
    match ex.image(&tag) {
        Ok(true) => None,
        Ok(false) => {
            eprintln!("round-vm run: IMAGE-ABSENT: executor {} does not hold localhost/spira-testenv:{tag}, and a round never builds an image", ex.label());
            Some(3)
        }
        Err(e) => Some(refuse(format_args!("{e}"))),
    }
}

/// A pass on the repository's round executor: no host slot, no pool, no lease.
#[allow(clippy::too_many_arguments)]
fn on_executor(
    env: &RunEnv,
    args: &RunArgs,
    ex: &crate::executor::Executor,
    commit_sha: &str,
    tree_sha: &str,
    round_ref: &str,
    mut progress: crate::progress::Progress,
    results_dir: PathBuf,
    facts: &Mutex<Facts>,
) -> i32 {
    let vm = Vm {
        handle: ex.handle(),
        addr: ex.label(),
    };
    let why = format!("the repository names round executor {}", ex.label());
    let decided = Decision {
        why,
        load: Default::default(),
    };
    write_runner_place(&results_dir, place_of(&vm.handle), &decided);
    progress.placement(
        &results_dir,
        placement_record(None, Some(place_of(&vm.handle)), &[], None, Some(&decided)),
    );
    progress.place(&results_dir, place_of(&vm.handle));
    {
        let mut f = facts.lock().unwrap_or_else(|e| e.into_inner());
        f.wait_s = 0;
        f.handle = Some(vm.handle.clone());
        f.instance_type = Some(crate::executor::INSTANCE_TYPE.to_string());
    }
    eprintln!("round-vm run: {} {}", vm.handle, vm.addr);
    let keep = AtomicBool::new(false);
    on_vm(
        env,
        args,
        &vm,
        AcquireMode::Warm,
        "",
        commit_sha,
        tree_sha,
        round_ref,
        progress,
        results_dir,
        &keep,
        facts,
    )
}

/// The command [`REMOTE_SCRIPT`] runs at `~/round-take` before its test build, one word a line;
/// no file, nothing to take.
fn write_take(home: &Path, root: Option<&Path>, args: &RunArgs, work: &Path) {
    let file = home.join("round-take");
    let _ = fs::remove_file(&file);
    let (Some(root), Some(repo), Ok(me)) =
        (root, args.round_repo.as_deref(), std::env::current_exe())
    else {
        return;
    };
    let words = [
        me.as_path(),
        Path::new("take-programs"),
        root,
        Path::new(repo),
        &args.tree_dir,
        work,
    ];
    let text: String = words.iter().map(|w| format!("{}\n", w.display())).collect();
    if let Err(e) = fs::write(&file, text) {
        eprintln!(
            "round-vm run: the round takes nothing from the gates: {}: {e}",
            file.display()
        );
    }
}

/// The round is judged against a landing ref, so it runs the lint and the tree's fences.
fn lints(args: &RunArgs) -> bool {
    args.base.is_some() && args.ci_entry.is_none() && args.only.is_none()
}

/// The members of every batch this run lints for; none when it lints for no batch or the
/// lifecycle machine cannot name any one's, as a partial set would red a member's own rows.
fn lint_members(env: &RunEnv, args: &RunArgs) -> Vec<String> {
    if !lints(args) {
        return Vec::new();
    }
    [&args.round_batch, &args.lint_batch]
        .into_iter()
        .flatten()
        .map(|b| {
            env.record
                .pass_context(b)
                .map(|(_, members)| members)
                .filter(|m| !m.is_empty())
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
        .concat()
}

/// The lint's members that carry the `upgrade` label: the lint allows each one the lock bumps its own merge brought.
fn lint_upgrade_members(env: &RunEnv, args: &RunArgs) -> Vec<String> {
    let mut members = lint_members(env, args);
    members.retain(|m| env.record.is_upgrade_item(m));
    members
}

/// True when the head's image is one the template does not hold, so the VM must build it:
/// the recorded template names another tag, or (no usable record) the `--base` ref's tag
/// differs from the head's. Only this declaration lets the VM build an image; any other
/// absent image is still refused there.
fn image_missing(env: &RunEnv, args: &RunArgs, commit: &str) -> bool {
    let tree = &args.tree_dir;
    let tag = match env.host.image_tag(tree, commit) {
        Ok(t) => t,
        Err(e) => {
            eprintln!(
                "round-vm run: cannot compute the tree's image tag ({e}) — the VM will check it"
            );
            return false;
        }
    };
    if let Some(rec) = Record::read(&env.cfg.state_dir) {
        let names_it = PveEnv::load(&env.cfg.pve_env_path, &|k| std::env::var(k).ok())
            .map(|pe| pe.template_vmid == rec.vmid)
            .unwrap_or(true);
        if names_it {
            if let Ok(want) = crate::recipe::sha_of_tree(tree) {
                if !rec.built_from(&want) {
                    eprintln!("round-vm run: template {} was not built from this tree's recipe ({want}) — stale; run `round-vm refresh`", rec.vmid);
                }
            }
            if rec.holds(&tag) {
                return false;
            }
            eprintln!(
                "round-vm run: IMAGE-BUILD declared: template {} holds {}, this tree needs localhost/spira-testenv:{tag} — the VM builds it in setup",
                rec.vmid, rec.image
            );
            return true;
        }
        eprintln!(
            "round-vm run: STALE TEMPLATE RECORD: template.json describes template {} but pve.env names another, so what the template holds is unknown — placing the pass as image-missing; fix: `round-vm refresh <tree-dir>` (never hand-edit PVE_TEMPLATE_VMID)",
            rec.vmid
        );
        return true;
    }
    let Some(base) = &args.base else { return false };
    match env.host.image_tag(tree, base) {
        Ok(b) if b != tag => {
            eprintln!("round-vm run: IMAGE-BUILD declared: the head's image tag {tag} differs from {base}'s {b} — the VM builds it in setup");
            true
        }
        _ => false,
    }
}

/// What the pool is doing for the lease, from its own state: the VM being provisioned, else the
/// latest transition it recorded. `None` while the state file says nothing.
fn pool_detail(state_file: &Path) -> Option<String> {
    let s = crate::pool::read_state(state_file).ok()?;
    if let Some(pr) = &s.provisioning {
        return Some(match &pr.vmid {
            Some(id) => format!("provisioning VM {id}"),
            None => "provisioning a VM".to_string(),
        });
    }
    let e = s.events.last()?;
    Some(format!("VM {} {:?}: {}", e.vm, e.to, e.reason).to_lowercase())
}

/// What the pass's record keeps of its placement: the host's refusal, the pool's reasons for
/// this VM, and where it ended up or why no VM could be had.
fn placement_record(
    host_refusal: Option<&str>,
    placed: Option<&str>,
    history: &[String],
    refusal: Option<&str>,
    decided: Option<&Decision>,
) -> serde_json::Value {
    serde_json::json!({
        "host_refusal": host_refusal,
        "decided": decided.map(|d| serde_json::json!({"why": d.why, "io_full_avg300": d.load.io_full.map(|p| p.value), "cpu_some_avg300": d.load.cpu_some.map(|p| p.value)})),
        "placed": placed,
        "pool_history": history,
        "refusal": refusal,
    })
}

fn pool_recent(state_file: &Path, since: u64) -> Vec<String> {
    let Ok(s) = crate::pool::read_state(state_file) else {
        return Vec::new();
    };
    s.events
        .iter()
        .filter(|e| e.at >= since)
        .map(|e| format!("{}: {}", e.vm, e.reason))
        .collect()
}

fn pool_history(state_file: &Path, handle: &str) -> Vec<String> {
    let Ok(s) = crate::pool::read_state(state_file) else {
        return Vec::new();
    };
    s.events
        .iter()
        .filter(|e| e.vm == handle)
        .map(|e| e.reason.clone())
        .collect()
}

const HOST_ADDR: &str = "127.0.0.1";

fn place_of(handle: &str) -> &'static str {
    if handle == crate::host::HOST_HANDLE {
        "host"
    } else if handle.starts_with(crate::executor::HANDLE_PREFIX) {
        "executor"
    } else {
        "proxmox"
    }
}

fn host_vcpus() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

/// The placement decision line and the pressure readings it was made on, as observed.
#[derive(Clone)]
struct Decision {
    why: String,
    load: crate::pressure::HostLoad,
}

/// File beside `runner.meta` that names where the pass ran and the decision that put it there.
const RUNNER_PLACE_FILE: &str = "runner.place";
const RUNNER_DRIVER_FILE: &str = "runner.driver";

fn write_runner_place(results_dir: &Path, place: &str, d: &Decision) {
    let flat = |s: &str| s.replace('\n', " ");
    let reading = |p: Option<crate::pressure::Pressure>| {
        p.map(|p| format!("{:.1}", p.value)).unwrap_or_default()
    };
    let body = format!(
        "place={place}\nwhy={}\nio_full_avg300={}\ncpu_some_avg300={}\n",
        flat(&d.why),
        reading(d.load.io_full),
        reading(d.load.cpu_some)
    );
    if let Err(e) = fs::create_dir_all(results_dir)
        .and_then(|_| fs::write(results_dir.join(RUNNER_PLACE_FILE), body))
    {
        eprintln!("round-vm run: warning: could not record {RUNNER_PLACE_FILE}: {e}");
    }
}

/// The warm cache a foreign round builds in on this host: the gate's own, so it needs the
/// repository's name. `None` for a harness round.
fn foreign_cache_dir(cfg: &Config, args: &RunArgs) -> Option<PathBuf> {
    args.ci_entry.as_ref()?;
    let repo = args.round_repo.as_deref()?;
    Some(spira_config::foreign_cache::dir(
        &spira_config::foreign_cache::root(&cfg.run_dir),
        repo,
    ))
}

type CacheHold = (
    spira_config::foreign_cache::Exclusive,
    Option<spira_config::foreign_cache::Intent>,
);

/// The cache's exclusive lock for a host round's whole entry, which writes the target a gate
/// reads under the shared lock. Waited for within the run's wall, ahead of gates that arrive
/// during the wait.
fn hold_foreign_cache(
    env: &RunEnv,
    args: &RunArgs,
    progress: &mut crate::progress::Progress,
    results_dir: &Path,
) -> Result<Option<CacheHold>, String> {
    use spira_config::foreign_cache::{holder, prepare, Exclusive, Intent};
    let Some(dir) = foreign_cache_dir(env.cfg, args) else {
        return Ok(None);
    };
    prepare(&dir).map_err(|e| format!("the warm cache {} cannot be made: {e}", dir.display()))?;
    let who = format!("round-vm {}", run_label(args));
    let wall = Duration::from_secs(env.cfg.cap_secs);
    let waited = Instant::now();
    let mut told = false;
    let mut intent = None;
    loop {
        intent = intent.or_else(|| Intent::take(&dir, &who));
        if let Some(held) = Exclusive::try_take(&dir, &who) {
            return Ok(Some((held, intent)));
        }
        if waited.elapsed() >= wall {
            return Err(format!("the warm cache {} stayed locked for the run's {}s wall (last exclusive holder: {:?}; a gate holds it shared)", dir.display(), wall.as_secs(), holder(&dir)));
        }
        if !told {
            eprintln!("round-vm run: waiting for the warm cache {}", dir.display());
            progress.detail(results_dir, "waiting for the warm cache".into());
            told = true;
        } else {
            progress.tick(results_dir);
        }
        let every = env.pool.wait_poll.max(Duration::from_millis(5));
        match env.host_plan {
            Some(plan) => (plan.cache_pause)(every),
            None => std::thread::sleep(every),
        }
    }
}

enum HostPlacement {
    Host(crate::host::HostSlot, Decision),
    /// The round goes to a VM; the decision says why when the host itself turned it away.
    NotOffered(Option<Decision>),
    Refused {
        why: String,
    },
}

struct Round<'a> {
    commit: &'a str,
    tree: &'a str,
}

/// What a round needs before a VM is leased for it, and a host round does not.
fn vm_settings(cfg: &Config) -> Result<(), String> {
    if let Some(why) = &cfg.vm_blank {
        return Err(why.clone());
    }
    if fs::File::open(&cfg.host_key).is_err() {
        return Err(format!(
            "SPIRA_ROUND_VM_HOST_KEY not readable: {}",
            cfg.host_key.display()
        ));
    }
    if cfg.cache_home.is_none() {
        return Err(
            "SPIRA_ROUND_VM_CACHE_HOME is not set, by environment or in the \
             operator's own config file — cannot resolve the VM-side CARGO_HOME; the \
             template's own sccache lives wherever `round-vm template` was told to put it, \
             and this binary refuses to guess (law-a-binary-resolves-the-config-it-reads). \
             Set it to match."
                .into(),
        );
    }
    Ok(())
}

/// Tell the landing of a green harness round why no build of it is here to hand on.
fn built_elsewhere(env: &RunEnv, args: &RunArgs, round: &Round<'_>, code: i32, place: &str) {
    let root = env.host_plan.and_then(|p| p.target_root.as_deref());
    if let Some(root) = root.filter(|_| code == 0 && args.ci_entry.is_none()) {
        let why = format!("the round of {} ran on {place}", round.commit);
        gate::handoff::refuse(root, round.tree, &why);
    }
}

/// Offers a round to this host. A busy slot is waited for and pressure is only recorded; a
/// slot that cannot be had is a refusal, never a reason to run elsewhere.
fn place_on_host(
    env: &RunEnv,
    args: &RunArgs,
    commit: &str,
    progress: &Mutex<crate::progress::Progress>,
    results_dir: &Path,
) -> HostPlacement {
    let checked = host_lacks_image(env, args, commit);
    let nameless = (args.ci_entry.is_some() && args.round_repo.is_none())
        .then(|| "no --round-repo names the repository's warm cache".to_string());
    if args.pin_host {
        return match checked {
            Ok(absent) => pin_to_host(
                env,
                args.round_repo.as_deref(),
                absent,
                nameless,
                progress,
                results_dir,
            ),
            Err(why) => HostPlacement::Refused {
                why: format!("{why}; the run was pinned by --place host and never runs on a VM"),
            },
        };
    }
    let Some(plan) = env.host_plan else {
        return HostPlacement::NotOffered(None);
    };
    let absent = match checked {
        Ok(absent) => absent,
        Err(why) => {
            return HostPlacement::Refused {
                why: format!("{why}; no VM is leased"),
            }
        }
    };
    if let Some(why) = nameless {
        return HostPlacement::NotOffered(Some(Decision {
            why,
            load: Default::default(),
        }));
    }
    if absent.is_some() {
        return HostPlacement::NotOffered(None);
    }
    match wait_for_host_slot(env, args.round_repo.as_deref(), progress, results_dir) {
        Ok((slot, waited)) => {
            let why = match waited {
                Some(w) => format!(
                    "the host round slot was free after {}s of waiting",
                    w.as_secs()
                ),
                None => "the host round slot was free".to_string(),
            };
            eprintln!("round-vm run: {why}");
            HostPlacement::Host(
                slot,
                Decision {
                    why,
                    load: (plan.load)(),
                },
            )
        }
        Err(why) => HostPlacement::Refused {
            why: format!("{why}; no VM is leased"),
        },
    }
}

/// How often a wait repeats itself on stderr: the batcher's stall bound watches stderr, not the
/// round's progress, so this stays well under it.
const SLOT_SAY_EVERY: Duration = Duration::from_secs(30);

/// Walls a single holder may keep the slot, with a pass waiting, before the Grafana rule pages.
pub const SLOT_ALARM_BOUNDS: u32 = 3;

/// The host slot, waited for in the order rounds asked, with no end: the run's wall counts from
/// the moment the slot is taken. Every wall of waiting is said, and the pass at the head of the
/// line pushes how long the holder has kept it, which the `spira-round-slot-held` rule judges.
fn wait_for_host_slot(
    env: &RunEnv,
    repo: Option<&str>,
    progress: &Mutex<crate::progress::Progress>,
    results_dir: &Path,
) -> Result<(crate::host::HostSlot, Option<Duration>), String> {
    let started = Instant::now();
    let ticket = crate::host::SlotTicket::join(&env.cfg.state_dir)?;
    let marker = results_dir.join(crate::host::SLOT_WAIT_FILE);
    let _ = fs::create_dir_all(results_dir);
    let _ = fs::write(&marker, format!("{}\n", std::process::id()));
    let bound = Duration::from_secs(env.cfg.cap_secs);
    let out = await_slot(
        bound,
        SlotWait {
            take: &mut || {
                let ahead = ticket.ahead()?;
                if ahead > 0 {
                    return Ok(Err(ahead));
                }
                Ok(crate::host::HostSlot::try_take(&env.cfg.state_dir, repo)?.ok_or(0))
            },
            holder: &|| crate::host::HostSlot::holder(&env.cfg.state_dir),
            elapsed: &mut || started.elapsed(),
            pause: &mut || std::thread::sleep(env.pool.wait_poll.max(Duration::from_millis(5))),
            beat: &mut |detail| {
                progress
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .detail(results_dir, detail.to_string())
            },
            say: &mut |line| eprintln!("round-vm run: {line}"),
            held: &mut |held| {
                let since = held.map_or(0, |d| {
                    crate::progress::now_secs().saturating_sub(d.as_secs())
                });
                crate::telemetry::push_slot_held(since, bound.saturating_mul(SLOT_ALARM_BOUNDS));
            },
        },
    );
    let _ = fs::remove_file(&marker);
    out
}

struct SlotWait<'a, S> {
    /// The slot, or how many live waiters are ahead; zero ahead means the slot itself is taken.
    take: &'a mut dyn FnMut() -> Result<Result<S, usize>, String>,
    holder: &'a dyn Fn() -> String,
    elapsed: &'a mut dyn FnMut() -> Duration,
    pause: &'a mut dyn FnMut(),
    beat: &'a mut dyn FnMut(&str),
    say: &'a mut dyn FnMut(&str),
    /// How long the holder has kept the slot as this pass has seen it, or `None` once this pass
    /// has taken it.
    held: &'a mut dyn FnMut(Option<Duration>),
}

/// Every poll beats with the holder and the place in line; the seconds change the detail, so a
/// long wait is not read as a stalled phase.
fn await_slot<S>(bound: Duration, w: SlotWait<S>) -> Result<(S, Option<Duration>), String> {
    let mut said: Option<Duration> = None;
    let mut bounds = 0u32;
    let mut stuck: Option<(String, Duration)> = None;
    let mut reported: Option<(Duration, String)> = None;
    loop {
        let ahead = match (w.take)() {
            Ok(Ok(slot)) => {
                if reported.is_some() {
                    (w.held)(None);
                }
                return Ok((slot, said.map(|_| (w.elapsed)())));
            }
            Ok(Err(ahead)) => ahead,
            Err(e) => return Err(format!("the host round slot is unreadable: {e}")),
        };
        let holder = (w.holder)();
        let waited = (w.elapsed)();
        let place = ahead + 1;
        if waited >= bound.saturating_mul(bounds + 1) {
            bounds += 1;
            (w.say)(&format!(
                "no slot after {}s, position {place}, holder {holder}",
                waited.as_secs()
            ));
        }
        let since = match &stuck {
            Some((h, at)) if *h == holder => *at,
            _ => {
                stuck = Some((holder.clone(), waited));
                waited
            }
        };
        if place == 1
            && reported
                .as_ref()
                .is_none_or(|(at, h)| *h != holder || waited.saturating_sub(*at) >= SLOT_SAY_EVERY)
        {
            (w.held)(Some(waited.saturating_sub(since)));
            reported = Some((waited, holder.clone()));
        }
        let detail = format!(
            "waiting for the host round slot held by {holder}, position {place} in the queue ({}s)",
            waited.as_secs(),
        );
        if said.is_none_or(|at| waited.saturating_sub(at) >= SLOT_SAY_EVERY) {
            (w.say)(&detail);
            said = Some(waited);
        }
        (w.beat)(&detail);
        (w.pause)();
    }
}

/// `present`, or `absent <tag>`: whether the host's store holds the image `commit` of `tree` needs.
pub fn image_check(host: &dyn Host, tree: &Path, commit: &str) -> Result<String, String> {
    let tag = host.image_tag(tree, commit)?;
    Ok(if host.image_present(&tag)? {
        "present".to_string()
    } else {
        format!("absent {tag}")
    })
}

/// [`image_check`] asked of `executor`: `absent <tag> executor=<adapter>` names who lacks it.
pub fn executor_image_check(
    host: &dyn Host,
    executor: &crate::executor::Executor,
    tree: &Path,
    commit: &str,
) -> Result<String, String> {
    let tag = host.image_tag(tree, commit)?;
    Ok(if executor.image(&tag)? {
        "present".to_string()
    } else {
        format!("absent {tag} executor={}", executor.label())
    })
}

/// The harness image tag the host's store lacks; a foreign round runs its declared image,
/// which its script pulls. A tree whose tag cannot be computed is not judged here: the
/// round's own preflight refuses it, and no round builds. `Err` is a backend that cannot say.
fn host_lacks_image(env: &RunEnv, args: &RunArgs, commit: &str) -> Result<Option<String>, String> {
    if args.ci_entry.is_some() {
        return env.host.backend_fit().map(|()| None);
    }
    let Ok(tag) = env.host.image_tag(&args.tree_dir, commit) else {
        return Ok(None);
    };
    Ok((!env.host.image_present(&tag)?).then_some(tag))
}

const PINNED_WHY: &str = "pinned: --place host";

/// `--place host`: the round runs on this host or not at all.
fn pin_to_host(
    env: &RunEnv,
    repo: Option<&str>,
    absent: Option<String>,
    nameless: Option<String>,
    progress: &Mutex<crate::progress::Progress>,
    results_dir: &Path,
) -> HostPlacement {
    let refuse = |why: String| HostPlacement::Refused {
        why: format!("{why}; the run was pinned by --place host and never runs on a VM"),
    };
    if let Some(tag) = absent {
        return refuse(format!("the host's container store does not hold localhost/spira-testenv:{tag}, and a round never builds an image"));
    }
    if let Some(why) = nameless {
        return refuse(why);
    }
    let Some(plan) = env.host_plan else {
        return refuse("this run cannot be placed on the host (the host is off)".into());
    };
    match wait_for_host_slot(env, repo, progress, results_dir) {
        Ok((slot, _)) => HostPlacement::Host(
            slot,
            Decision {
                why: PINNED_WHY.into(),
                load: (plan.load)(),
            },
        ),
        Err(why) => refuse(why),
    }
}

#[allow(clippy::too_many_arguments)]
fn on_vm(
    env: &RunEnv,
    args: &RunArgs,
    vm: &Vm,
    mode: AcquireMode,
    host_addr: &str,
    commit_sha: &str,
    tree_sha: &str,
    round_ref: &str,
    progress: crate::progress::Progress,
    results_dir: PathBuf,
    keep: &AtomicBool,
    facts: &Mutex<Facts>,
) -> i32 {
    let watch = crate::load::Watch::start(&vm.handle);
    let rc = on_vm_run(
        env,
        args,
        vm,
        mode,
        host_addr,
        commit_sha,
        tree_sha,
        round_ref,
        progress,
        results_dir,
        keep,
        facts,
    );
    watch.finish();
    rc
}

#[allow(clippy::too_many_arguments)]
fn on_vm_run(
    env: &RunEnv,
    args: &RunArgs,
    vm: &Vm,
    mode: AcquireMode,
    host_addr: &str,
    commit_sha: &str,
    tree_sha: &str,
    round_ref: &str,
    mut progress: crate::progress::Progress,
    results_dir: PathBuf,
    keep: &AtomicBool,
    facts: &Mutex<Facts>,
) -> i32 {
    let cfg = env.cfg;
    let maxpar = args.maxpar.unwrap_or(cfg.maxpar);
    progress.detail(
        &results_dir,
        format!("adopting VM {} at {}", vm.handle, vm.addr),
    );
    let reachable = (0..cfg.ssh_tries.max(1)).any(|i| {
        if i > 0 {
            std::thread::sleep(cfg.boot_poll);
            progress.tick(&results_dir);
        }
        env.remote.reachable(&vm.addr)
    });
    if !reachable {
        refuse(format_args!(
            "VM {} at {} never became reachable over ssh",
            vm.handle, vm.addr
        ));
        progress.marks().lose("never reachable over ssh");
        progress.finish(&results_dir, 2);
        return 2;
    }
    let held = match env.remote.pass_held() {
        Ok(h) => h,
        Err(e) => {
            refuse(format_args!("{e}"));
            progress
                .marks()
                .lose("the executor could not say whether it holds the pass");
            progress.finish(&results_dir, 2);
            return 2;
        }
    };
    if let (Some(run), false) = (&args.policy_run, held) {
        let staged = results_dir.join(crate::policy_run::STAGED_FIXTURES);
        let pushed = crate::policy_run::stage(run, &staged).and_then(|()| {
            if run.fixtures.is_empty() {
                Ok(())
            } else {
                env.remote.deliver_fixtures(&vm.addr, &staged)
            }
        });
        let _ = fs::remove_dir_all(&staged);
        if let Err(e) = pushed {
            refuse(format_args!(
                "the round checks' fixtures did not reach VM {}: {e}",
                vm.handle
            ));
            progress.marks().lose("a fixture did not reach the VM");
            progress.finish(&results_dir, 2);
            return 2;
        }
    }
    let container = pass_container(env.host_plan, &vm.handle);
    progress.enter(&results_dir, "build", Some(format!("VM {}", vm.handle)));
    // The harness round keeps its own cache settings.
    let (sccache_endpoint, check_sccache_endpoint) = args
        .ci_entry
        .as_ref()
        .map(|_| {
            sccache_endpoints(
                &cfg.sccache_addr,
                vm.handle == crate::host::HOST_HANDLE,
                args.ci_image.as_deref() == Some(ON_HOST),
            )
        })
        .unwrap_or_default();
    let job = BatchJob {
        host_addr: host_addr.to_string(),
        mirror_port: cfg.mirror_port,
        suites: args.suites.clone(),
        maxpar,
        toolchain: args.toolchain.clone().or_else(|| crate::recipe::tree_channel(&args.tree_dir)),
        components: crate::recipe::tree_components(&args.tree_dir),
        cache_home: if args.ci_entry.is_some() {
            foreign_cache_dir(cfg, args).filter(|_| vm.handle == crate::host::HOST_HANDLE).map(|d| d.display().to_string())
        } else {
            job_cache_home(vm.handle == crate::host::HOST_HANDLE, cfg.cache_home.as_deref(), cfg.cargo_home.as_deref(), std::env::var("HOME").ok().filter(|h| !h.is_empty()).as_deref())
        },
        testenv_registry: cfg.testenv_registry.clone(),
        setup_alarm_secs: cfg.setup_alarm_secs,
        cap_secs: cfg.cap_secs,
        testenv_limits: cfg.testenv_limits.clone(),
        pids_limit: cfg.pids_limit,
        testenv_network: cfg.testenv_network,
        testenv_security: cfg.testenv_security.clone(),
        tailscale: cfg.tailscale,
        post_guard_secs: cfg.post_guard_secs,
        ctr_fit_secs: cfg.ctr_fit_secs,
        lint: lints(args),
        image_tag: env.host.image_tag(&args.tree_dir, commit_sha).map_err(|e| eprintln!("round-vm run: no image tag for the preflight ({e}) — the round checks the image only after its builds")).ok(),
        round_ref: round_ref.to_string(),
        round_sha: commit_sha.to_string(),
        ssh_log: results_dir.join(SSH_LOG_FILE),
        ci_entry: match (&args.policy_run, &args.executor) {
            (Some(run), Some(_)) => Some(crate::policy_run::executor_entry(run)),
            _ => args.ci_entry.clone(),
        },
        ci_image: args.ci_image.clone(),
        ci_workdir: args.ci_workdir.clone(),
        resume_url: resume_url_for(&vm.handle, args.ci_entry.is_none() && args.executor.is_none(), cfg.resume_url.as_deref(), env.host_plan.map(|p| p.home.as_path())),
        resume_pass: None,
        fences: args.fences.clone().unwrap_or_default(),
        deny_list: args.deny_list.clone().unwrap_or_default(),
        only: match (&args.only, args.no_corpus && args.executor.is_some()) {
            (_, true) => ATTR_SETUP.to_string(),
            (only, false) => only.clone().unwrap_or_default(),
        },
        round_batch: args.round_batch.clone().unwrap_or_default(),
        members: lint_members(env, args),
        upgrade_members: lint_upgrade_members(env, args),
        sccache_endpoint,
        check_sccache_endpoint,
        container,
        cancel: Default::default(),
    };
    if let (Some(dir), None) = (&cfg.resume_credentials, &args.ci_entry) {
        if job
            .resume_url
            .as_deref()
            .is_some_and(|u| u.starts_with("s3://"))
        {
            push_resume_credentials(env.remote, &vm.addr, dir);
        }
    }
    if let Err(e) = env.remote.clear_results(&vm.addr) {
        eprintln!("round-vm run: clearing the earlier round's results: {e}");
    }
    let t0 = Instant::now();
    let stream_scratch = cfg
        .state_dir
        .join(format!(".pulled-stream.{}", std::process::id()));
    let mut refused: Option<String> = None;
    let Some(spool_dir) = args.attr_spool.clone() else {
        let mut watch = NoOutputWatch::new(cfg.no_output);
        let mut tally = PullTally::default();
        let streamed = std::thread::scope(|sc| {
            let batch = sc.spawn(|| env.remote.run_batch(&vm.addr, &job));
            let mut last: Option<Instant> = None;
            while !batch.is_finished() {
                if last.is_none_or(|l| l.elapsed() >= cfg.stream_every) {
                    watch.check(env.remote, &vm.addr, &job);
                    stream_pull(
                        env.remote,
                        &vm.addr,
                        &stream_scratch,
                        &results_dir,
                        &mut tally,
                    );
                    progress.update(&results_dir);
                    record_boundary(env, args, &mut progress, &mut refused);
                    last = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            tally.say();
            let _ = fs::remove_dir_all(&stream_scratch);
            batch
                .join()
                .unwrap_or_else(|_| Err("the batch thread panicked".into()))
        });
        let remote_rc = match streamed {
            Ok(255) if watch.fired => {
                return no_output_pass(env, args, vm, &watch, &mut progress, &results_dir)
            }
            Ok(255) if vm_lost(env, vm) => {
                lose_vm(env, args, &mut progress);
                progress.finish(&results_dir, VM_LOST_EXIT);
                return VM_LOST_EXIT;
            }
            Ok(255) => {
                match recover_dropped_ssh(env, args, vm, &job, &mut progress, &results_dir, keep) {
                    Some(rc) => rc,
                    None => {
                        progress.finish(&results_dir, 2);
                        return 2;
                    }
                }
            }
            Ok(rc) => rc,
            Err(e) => {
                refuse(format_args!("{e}"));
                progress.finish(&results_dir, 2);
                return 2;
            }
        };
        progress.update(&results_dir);
        record_boundary(env, args, &mut progress, &mut refused);
        progress.enter(&results_dir, "salvage", None);
        let code = after_batch(
            env,
            args,
            vm,
            mode,
            commit_sha,
            tree_sha,
            maxpar,
            remote_rc,
            t0.elapsed().as_secs(),
            keep,
        );
        let code = settle_boundary(env, args, &mut progress, &results_dir, &mut refused, code);
        progress.finish(&results_dir, code);
        publish_progress(env, args, &mut progress);
        return code;
    };

    // DESIGN.md §2.2a: stream results while the corpus runs; serve attribution reruns on this
    // VM until the batcher closes the spool.
    let pid = std::process::id();
    let in_flight = AtomicUsize::new(0);
    let mirror_lock = Mutex::new(());
    let tree_queue = crate::spool::TreeQueue::default();
    let attr_time = crate::spool::AttrTime::default();
    let code = std::thread::scope(|sc| {
        let mut server = Server {
            spool: Spool { dir: spool_dir },
            host: env.host,
            remote: env.remote,
            tree_dir: &args.tree_dir,
            addr: &vm.addr,
            host_addr,
            mirror_port: cfg.mirror_port,
            toolchain: args
                .toolchain
                .clone()
                .or_else(|| crate::recipe::tree_channel(&args.tree_dir)),
            scratch: cfg.state_dir.join(format!(".spool.{pid}")),
            taken: BTreeSet::new(),
            in_flight: &in_flight,
            mirror_lock: &mirror_lock,
            tree_queue: &tree_queue,
            attr_time: &attr_time,
        };
        if args.no_corpus {
            if args.executor.is_some() {
                set_up_attribution_home(env, vm, &job);
            }
            if let Err(e) = server.spool.corpus_done(0) {
                eprintln!("round-vm run: {e}");
            }
            linger(&mut server, sc, cfg.attr_linger, Duration::from_millis(200));
            return 0;
        }
        let batch = sc.spawn(|| env.remote.run_batch(&vm.addr, &job));
        let mut watch = NoOutputWatch::new(cfg.no_output);
        let mut last: Option<Instant> = None;
        let mut tally = PullTally::default();
        while !batch.is_finished() {
            if last.is_none_or(|l| l.elapsed() >= cfg.stream_every) {
                watch.check(env.remote, &vm.addr, &job);
                stream_pull(
                    env.remote,
                    &vm.addr,
                    &stream_scratch,
                    &results_dir,
                    &mut tally,
                );
                progress.update(&results_dir);
                record_boundary(env, args, &mut progress, &mut refused);
                last = Some(Instant::now());
            }
            server.serve(sc, false);
            std::thread::sleep(Duration::from_millis(50));
        }
        tally.say();
        let _ = fs::remove_dir_all(&stream_scratch);
        let judged = match batch.join() {
            _ if watch.fired => Err(no_output_pass(
                env,
                args,
                vm,
                &watch,
                &mut progress,
                &results_dir,
            )),
            Ok(Ok(255)) if vm_lost(env, vm) => {
                lose_vm(env, args, &mut progress);
                Err(VM_LOST_EXIT)
            }
            Ok(Ok(255)) => {
                recover_dropped_ssh(env, args, vm, &job, &mut progress, &results_dir, keep).ok_or(2)
            }
            Ok(Ok(rc)) => Ok(rc),
            Ok(Err(e)) => Err(refuse(format_args!("{e}"))),
            Err(_) => Err(refuse(format_args!("the batch thread panicked"))),
        };
        let (code, usable) = match judged {
            Ok(rc) => {
                progress.update(&results_dir);
                record_boundary(env, args, &mut progress, &mut refused);
                progress.enter(&results_dir, "salvage", None);
                let code = after_batch(
                    env,
                    args,
                    vm,
                    mode,
                    commit_sha,
                    tree_sha,
                    maxpar,
                    rc,
                    t0.elapsed().as_secs(),
                    keep,
                );
                (
                    settle_boundary(env, args, &mut progress, &results_dir, &mut refused, code),
                    true,
                )
            }
            Err(code) => (code, false),
        };
        progress.finish(&results_dir, code);
        publish_progress(env, args, &mut progress);
        if let Err(e) = server.spool.corpus_done(code) {
            eprintln!("round-vm run: {e}");
        }
        if usable {
            linger(&mut server, sc, cfg.attr_linger, Duration::from_millis(200));
        }
        code
    });
    facts
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .attribution_s = attr_time.secs();
    code
}

/// Sets an executor's home for this run up from the stock driver before any rerun is served,
/// so every rerun of the run finds it. A fault is not a verdict: the home then holds no launcher,
/// and each rerun answers `rc=2`.
fn set_up_attribution_home(env: &RunEnv, vm: &Vm, job: &BatchJob) {
    match env.remote.run_batch(&vm.addr, job) {
        Ok(0) => {}
        Ok(rc) => eprintln!("round-vm run: attribution set-up on {} ended with {rc}: reruns of this run answer rc=2", vm.addr),
        Err(e) => eprintln!("round-vm run: attribution set-up on {} failed: {e}: reruns of this run answer rc=2", vm.addr),
    }
}

/// The batch's ssh returned 255 on a VM that is still running. Reconnects and waits, within the
/// pass's own budgets, for the runner's recorded exit code and returns it. `None`: the pass is
/// incomplete, the VM is kept, and the cause is on every report.
fn recover_dropped_ssh(
    env: &RunEnv,
    args: &RunArgs,
    vm: &Vm,
    job: &BatchJob,
    progress: &mut crate::progress::Progress,
    results_dir: &Path,
    keep: &AtomicBool,
) -> Option<i32> {
    let cause = ssh_cause(&job.ssh_log);
    let within = Duration::from_secs(job.cap_secs + job.post_guard_secs);
    match env.remote.await_exit(&vm.addr, within, &job.ssh_log) {
        Ok(Some(rc)) => {
            eprintln!("round-vm run: ssh to {} dropped ({cause}); reconnected and the runner had finished with exit {rc}", vm.addr);
            return Some(rc);
        }
        Ok(None) => {
            refuse(format_args!(
                "ssh to {} failed (exit 255): {cause}; the runner recorded no exit within {}s",
                vm.addr,
                within.as_secs()
            ));
        }
        Err(e) => {
            refuse(format_args!(
                "ssh to {} failed (exit 255): {cause}; {e}",
                vm.addr
            ));
        }
    }
    progress.marks().lose(&format!("ssh dropped: {cause}"));
    keep_after_lost_ssh(env, vm, results_dir, progress.total(), keep);
    record_incomplete(env, args, &format!("the batch's ssh dropped: {cause}"));
    None
}

/// `run`'s exit when the VM answered ssh and showed no sign of the round script: no verdict, no
/// member at fault, the pass is run again on a fresh VM.
pub const VM_NO_OUTPUT_EXIT: i32 = 77;

/// Watches a running batch for the round script's first sign of life, so a VM that takes the
/// ssh connection and never starts the round does not hold the pass until its wall guard.
struct NoOutputWatch {
    limit: Duration,
    since: Instant,
    started: bool,
    fired: bool,
}

impl NoOutputWatch {
    fn new(limit: Duration) -> NoOutputWatch {
        NoOutputWatch {
            limit,
            since: Instant::now(),
            started: false,
            fired: false,
        }
    }

    fn check(&mut self, remote: &dyn Remote, addr: &str, job: &BatchJob) {
        // The foreign script writes no round-script log; its entry point has its own output.
        if self.started || self.fired || job.ci_entry.is_some() {
            return;
        }
        if remote.round_started(addr) {
            self.started = true;
        } else if self.since.elapsed() >= self.limit {
            self.fired = true;
            job.cancel.raise();
        }
    }
}

/// Names the fault, keeps the VM's boot log beside it before the VM is destroyed, and ends the
/// pass with no verdict and no member implicated.
fn no_output_pass(
    env: &RunEnv,
    args: &RunArgs,
    vm: &Vm,
    watch: &NoOutputWatch,
    progress: &mut crate::progress::Progress,
    results_dir: &Path,
) -> i32 {
    let fault = crate::vm_fault::no_output(watch.limit.as_secs());
    eprintln!("round-vm run: INCOMPLETE reason={}", fault.cause);
    let _ = fs::create_dir_all(results_dir);
    match env.remote.boot_log_tail(&vm.addr) {
        Ok(tail) => {
            let _ = fs::write(results_dir.join(crate::vm_fault::BOOT_TAIL_FILE), tail);
        }
        Err(e) => eprintln!(
            "round-vm run: the VM's boot log could not be read before it is destroyed: {e}"
        ),
    }
    if let Err(e) = fs::write(
        results_dir.join(crate::vm_fault::ROUND_FAULT_FILE),
        fault.render(),
    ) {
        eprintln!("round-vm run: {}: {e}", crate::vm_fault::ROUND_FAULT_FILE);
    }
    progress.marks().lose(crate::vm_fault::NO_OUTPUT);
    record_incomplete(
        env,
        args,
        &format!("vm-no-output: {}", crate::vm_fault::NO_OUTPUT),
    );
    progress.finish(results_dir, VM_NO_OUTPUT_EXIT);
    VM_NO_OUTPUT_EXIT
}

/// `run`'s exit when the VM died under the pass: no verdict, nothing to re-pull, retry the pass.
pub const VM_LOST_EXIT: i32 = 75;
/// Whether the hypervisor says `vm` is no longer running; a provider that cannot answer says no.
fn vm_lost(env: &RunEnv, vm: &Vm) -> bool {
    vm.handle != crate::host::HOST_HANDLE
        && (env.deps.factory)()
            .ok()
            .is_some_and(|a| matches!(a.provider.alive(&vm.handle), Ok(false)))
}

/// The VM is gone, so its lease is not kept: `run_pass` releases it on the way out.
fn lose_vm(env: &RunEnv, args: &RunArgs, progress: &mut crate::progress::Progress) {
    eprintln!("round-vm run: INCOMPLETE reason=vm-lost: the VM stopped running under the pass");
    progress.marks().lose("vm-lost");
    record_incomplete(env, args, "vm-lost");
}

/// One streaming pass: every verdict the VM has so far lands in `results_dir`, so a run cut
/// before its final pull keeps them.
fn stream_pull(
    remote: &dyn Remote,
    addr: &str,
    scratch: &Path,
    results_dir: &Path,
    tally: &mut PullTally,
) {
    let t0 = Instant::now();
    if remote.pull(addr, REMOTE_RESULTS, scratch).is_ok() {
        tally.pulls += 1;
        tally.bytes += dir_bytes(scratch);
        if let Err(e) = stream_into(scratch, results_dir) {
            eprintln!("round-vm run: streaming results: {e}");
        }
        // A foreign pass has no result leaf until its verdict, so `stream_into` carries none of these.
        copy_present(
            scratch,
            results_dir,
            PROGRESS_FILES
                .into_iter()
                .chain([CI_STARTED_FILE, PHASE_TIMES]),
        );
    }
    tally.elapsed += t0.elapsed();
}

/// What the streaming pulls of one pass cost, said once when the stream ends.
#[derive(Default)]
struct PullTally {
    pulls: u64,
    bytes: u64,
    elapsed: Duration,
}

impl PullTally {
    fn line(&self) -> String {
        format!(
            "round-vm: PROGRESS-PULL pulls={} bytes={} secs={}",
            self.pulls,
            self.bytes,
            self.elapsed.as_secs()
        )
    }

    fn say(&self) {
        eprintln!("{}", self.line());
    }
}

fn dir_bytes(dir: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(dir) else { return 0 };
    rd.flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => dir_bytes(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// The word the queue reads a `run` exit 2's cause from. Every such exit says one.
pub const REFUSED_PREFIX: &str = "round-vm: REFUSED: ";

/// Ends a `run` with exit 2, naming why.
pub fn refuse(why: std::fmt::Arguments) -> i32 {
    eprintln!("{REFUSED_PREFIX}{why}");
    2
}

/// `run`'s exit code for a non-zero remote exit (DESIGN.md §2.2): testenv's own contract
/// (1 red, 2/3 its harness faults, 4 workspace build) passes through; anything else — cargo's
/// 101, git's 128, a signal — never reached a testenv verdict and is round-vm's own fault, 2,
/// named on stderr (sp-dp872).
pub fn exit_for_remote(rc: i32) -> i32 {
    match rc {
        1..=4 | 124 => rc,
        round_codes::RELEASE_HOST_CONFLICT => rc,
        _ => {
            refuse(format_args!("the remote runner exited {rc}, outside testenv's contract (0-4) — no verdict; see its output above"))
        }
    }
}

/// A failed workspace build (testenv's code 4) ran no suite, so missing results are the verdict's
/// whole story, not a pull fault: the VM has nothing to re-pull.
fn build_failed_without_results(remote_rc: i32, has_results: bool) -> bool {
    remote_rc == 4 && !has_results
}

/// One pull, retried: a dropped ssh must not cost a finished corpus its results.
fn pull_retry(
    remote: &dyn Remote,
    cfg: &Config,
    addr: &str,
    remote_path: &str,
    local: &Path,
) -> bool {
    pull_retry_why(remote, cfg, addr, remote_path, local).is_ok()
}

/// [`pull_retry`], keeping why the last try failed.
fn pull_retry_why(
    remote: &dyn Remote,
    cfg: &Config,
    addr: &str,
    remote_path: &str,
    local: &Path,
) -> Result<(), PullError> {
    let tries = cfg.ssh_tries.max(3);
    let mut last = String::new();
    for i in 0..tries {
        if i > 0 {
            std::thread::sleep(cfg.boot_poll);
            let _ = fs::remove_dir_all(local);
        }
        match remote.pull(addr, remote_path, local) {
            Ok(()) => return Ok(()),
            Err(PullError::Missing(said)) => {
                eprintln!(
                    "round-vm run: pull {remote_path}: the VM has no such folder; nothing to pull"
                );
                return Err(PullError::Missing(said));
            }
            Err(PullError::Failed(e)) => {
                eprintln!(
                    "round-vm run: pull {remote_path} try {} of {tries}: {e}",
                    i + 1
                );
                if let Some(report) = host_disk_report(&e, local) {
                    eprintln!("round-vm run: {report}");
                }
                last = e;
            }
        }
    }
    Err(PullError::Failed(last))
}

/// An incomplete pass leaves the batch's CI_RUNNING so the next pass can start; a refusal is said aloud.
fn record_incomplete(env: &RunEnv, args: &RunArgs, why: &str) {
    let Some(batch) = args.round_batch.as_deref() else {
        return;
    };
    if let Err(e) = env
        .record
        .pass_incomplete(batch, args.round_repo.as_deref(), why)
    {
        eprintln!("round-vm run: {e}");
    }
}

/// A batch that ended before testing a tree: a RED cause is a red step (lint, a fence) and the
/// pass's verdict, naming the steps; any other cause, or a RED no red result names, is no verdict.
/// Each step is reported failed first: after the verdict a Failed is late and opens no mender.
fn record_treeless_end(env: &RunEnv, args: &RunArgs, cause: &str, results: &Path) {
    let red = red_steps(results);
    if !cause.starts_with("RED") || red.is_empty() {
        return record_incomplete(env, args, &format!("batch verdict {cause}"));
    }
    let Some(batch) = args.round_batch.as_deref() else {
        return;
    };
    for step in &red {
        if let Err(e) = env.record.failed(batch, args.round_repo.as_deref(), step) {
            eprintln!("round-vm run: {e}");
        }
    }
    if let Err(e) = env.record.pass_red(batch, args.round_repo.as_deref(), &red) {
        eprintln!("round-vm run: {e}");
    }
}

/// The steps and suites whose result in `dir` (or one subdirectory) is `red`, sorted.
fn red_steps(dir: &Path) -> Vec<String> {
    let mut red: Vec<String> = result_dirs(dir)
        .iter()
        .filter_map(|d| fs::read_dir(d).ok())
        .flat_map(|rd| rd.flatten().map(|e| e.path()).collect::<Vec<_>>())
        .filter(|p| fs::read_to_string(p).is_ok_and(|t| t.split_whitespace().next() == Some("red")))
        .filter_map(|p| {
            p.file_name()?
                .to_str()?
                .strip_suffix(".result")
                .map(str::to_string)
        })
        .collect();
    red.sort();
    red.dedup();
    red
}

/// What a lease serves: the round's batch, else the run's tree directory.
fn run_label(args: &RunArgs) -> String {
    args.round_batch.clone().unwrap_or_else(|| {
        args.tree_dir
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default()
    })
}

/// Marks the VM kept and takes it off this process's lease at once, so a signal arriving
/// before `run` returns cannot release a VM that `run` has said it is keeping.
fn keep_vm(env: &RunEnv, vm: &Vm, keep: &AtomicBool) {
    if vm.handle.starts_with(crate::executor::HANDLE_PREFIX) {
        return;
    }
    keep.store(true, Ordering::SeqCst);
    if let Err(e) = env.pool.hold(&vm.handle) {
        eprintln!("round-vm run: warning: could not hold {}: {e}", vm.handle);
    }
}

/// The batch's ssh dropped, so what the VM holds is unknown: take what it has and keep the VM.
fn keep_after_lost_ssh(
    env: &RunEnv,
    vm: &Vm,
    results_dir: &Path,
    expected: usize,
    keep: &AtomicBool,
) {
    keep_vm(env, vm, keep);
    let _pin = env.pool.pin_pull(&vm.handle);
    let scratch = env
        .cfg
        .state_dir
        .join(format!(".pulled-lost.{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    if pull_retry(env.remote, env.cfg, &vm.addr, REMOTE_RESULTS, &scratch) {
        let n = stream_into(&scratch, results_dir).unwrap_or(0);
        copy_present(&scratch, results_dir, [CI_STARTED_FILE]);
        eprintln!(
            "{}",
            incomplete_count_line(results_present(results_dir), expected, n)
        );
        env.pool.mark_pulled(&vm.handle);
    } else {
        eprintln!("round-vm run: INCOMPLETE: the batch's ssh dropped and the results pull failed");
    }
    let _ = fs::remove_dir_all(&scratch);
    keep_runner_output(
        env.remote,
        env.cfg,
        &vm.addr,
        &env.cfg
            .state_dir
            .join(format!(".pulled-runner.{}", std::process::id())),
        results_dir,
    );
    keep_launcher_output(
        env.remote,
        env.cfg,
        &vm.addr,
        &env.cfg
            .state_dir
            .join(format!(".pulled-launcher.{}", std::process::id())),
        results_dir,
    );
}

fn incomplete_count_line(present: usize, expected: usize, new: usize) -> String {
    format!("round-vm run: INCOMPLETE: {present} of {expected} suite results present ({new} new in the final pull)")
}

pub fn held_vm_line(handle: &str, addr: &str) -> String {
    format!("round-vm run: INCOMPLETE: holding VM {handle} at {addr}; release it with `round-vm release {handle}`")
}

fn results_present(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|d| {
            d.flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "result"))
                .count()
        })
        .unwrap_or(0)
}

/// What one of [`salvage_results`]' pulls brought back.
enum Salvaged {
    Corpus(bool),
    File {
        remote_path: String,
        kept: &'static str,
        pulled: Result<(), PullError>,
    },
}

/// A run cut by a signal still holds the verdicts and the log its VM produced: pulls them into
/// `results_dir` (results already there are kept) before the VM is released. Returns at `within`
/// whatever is still running, because the caller's kill-after is seconds away: the pulls' threads
/// are never joined, and only this thread writes `results_dir`. Returns how many results were new,
/// or `None` when the results pull itself failed or timed out.
pub fn salvage_results(
    remote: Arc<dyn Remote + Send + Sync>,
    addr: &str,
    results_dir: &Path,
    scratch: &Path,
    within: Duration,
) -> Option<usize> {
    let deadline = Instant::now() + within;
    let _ = fs::remove_dir_all(scratch);
    let corpus = scratch.join("results");
    let stamps =
        [crate::vm_fault::PHASE_FILE, PHASE_TIMES].map(|f| (format!("{REMOTE_RESULTS}{f}"), f));
    let logs = LAUNCHER_FILES.map(|(remote_name, kept)| (remote_name.to_string(), kept));
    let (tx, rx) = std::sync::mpsc::channel();
    for (remote_path, kept) in logs.into_iter().chain(stamps) {
        let (remote, addr, to, tx) = (
            remote.clone(),
            addr.to_string(),
            scratch.join(kept),
            tx.clone(),
        );
        std::thread::spawn(move || {
            let pulled = remote.pull_within(&addr, &remote_path, &to, within);
            let _ = tx.send(Salvaged::File {
                remote_path,
                kept,
                pulled,
            });
        });
    }
    let (addr, to) = (addr.to_string(), corpus.clone());
    std::thread::spawn(move || {
        let _ = tx.send(Salvaged::Corpus(
            remote
                .pull_within(&addr, REMOTE_RESULTS, &to, within)
                .is_ok(),
        ));
    });
    let mut new_results = None;
    // Each lands as its own pull returns: the kill may arrive while another is still coming.
    while let Ok(landed) = rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        match landed {
            Salvaged::Corpus(true) => {
                // A cut round may have no result at all, so its top files are carried by name.
                keep_top_files(&corpus, results_dir);
                new_results = Some(stream_into(&corpus, results_dir).unwrap_or(0));
            }
            Salvaged::Corpus(false) => {}
            Salvaged::File {
                remote_path,
                kept,
                pulled,
            } => {
                keep_salvaged(
                    pulled,
                    &remote_path,
                    &scratch.join(kept),
                    &results_dir.join(kept),
                );
            }
        }
    }
    let _ = fs::remove_dir_all(scratch);
    new_results
}

/// Keeps the one file `remote_path` pulled into `scratch` as `kept`; a pull that brought nothing leaves `kept` as it was.
fn keep_salvaged(pulled: Result<(), PullError>, remote_path: &str, scratch: &Path, kept: &Path) {
    if let Err(e) = pulled {
        eprintln!("round-vm run: the VM's {remote_path} could not be pulled: {e:?}");
        return;
    }
    if let Err(e) = keep_pulled(scratch, remote_path, kept) {
        eprintln!("round-vm run: {}: {e}", kept.display());
    }
}

/// Where the VM's runner writes its time-series rows.
const TSD_DIR: &str = "round-work/.runtime/spira/tsd/";

/// The scoped credentials the VM reads the resume prefix with, pushed beside the round and
/// never passed on a command line.
pub const REMOTE_RESUME_CREDENTIALS: &str = "round-resume-aws/";

/// The host has no instance role for the bucket, so its resume state is a directory under the
/// round's own home and no S3 call is made for it; a VM keeps the configured prefix.
fn resume_url_for(
    handle: &str,
    recording: bool,
    configured: Option<&str>,
    host_home: Option<&Path>,
) -> Option<String> {
    if !recording {
        return None;
    }
    match host_home.filter(|_| handle == crate::host::HOST_HANDLE) {
        Some(home) => Some(format!("dir:{}", home.join(HOST_RESUME_DIR).display())),
        None => configured.map(str::to_string),
    }
}

const HOST_RESUME_DIR: &str = "round-resume";

pub(crate) fn push_resume_credentials(remote: &dyn Remote, addr: &str, dir: &Path) {
    match remote.push(addr, dir, REMOTE_RESUME_CREDENTIALS) {
        Ok(()) => eprintln!("round-vm run: RESUME: credentials delivered to {addr}"),
        Err(e) => eprintln!("round-vm run: RESUME-FAILED: credentials for the resume prefix could not be delivered to {addr}: {e}"),
    }
}

/// The whole stdout and stderr of the VM's testenv run, kept with the round's results.
pub const REMOTE_RUNNER_OUT: &str = "round-runner.out";
pub const RUNNER_OUT_FILE: &str = "runner.out";

/// The launcher's capture of the script's stdout and stderr, kept with the results on every exit.
pub const LAUNCHER_FILES: [(&str, &str); 2] = [
    ("round-batch.out", crate::vm_fault::LAUNCHER_OUT_FILE),
    ("round-batch.err", crate::vm_fault::LAUNCHER_ERR_FILE),
];

fn keep_launcher_output(
    remote: &dyn Remote,
    cfg: &Config,
    addr: &str,
    scratch: &Path,
    results_dir: &Path,
) {
    for (remote_name, kept) in LAUNCHER_FILES {
        let _ = fs::remove_dir_all(scratch);
        let copied = pull_retry(remote, cfg, addr, remote_name, scratch)
            .then(|| keep_pulled(scratch, remote_name, &results_dir.join(kept)));
        match copied {
            Some(Ok(_)) => {}
            Some(Err(e)) => eprintln!("round-vm run: {kept}: {e}"),
            None => eprintln!("round-vm run: the VM's {remote_name} could not be pulled"),
        }
    }
    let _ = fs::remove_dir_all(scratch);
}

/// Copies the one file a pull of `remote_path` left in `scratch` to `kept`.
fn keep_pulled(scratch: &Path, remote_path: &str, kept: &Path) -> std::io::Result<()> {
    let name = Path::new(remote_path)
        .file_name()
        .ok_or_else(|| std::io::Error::other("the path names no file"))?;
    fs::create_dir_all(kept.parent().unwrap_or(Path::new(".")))?;
    fs::copy(scratch.join(name), kept).map(|_| ())
}

fn keep_runner_output(
    remote: &dyn Remote,
    cfg: &Config,
    addr: &str,
    scratch: &Path,
    results_dir: &Path,
) {
    let _ = fs::remove_dir_all(scratch);
    if pull_retry(remote, cfg, addr, REMOTE_RUNNER_OUT, scratch) {
        let kept = keep_pulled(
            scratch,
            REMOTE_RUNNER_OUT,
            &results_dir.join(RUNNER_OUT_FILE),
        );
        if let Err(e) = kept {
            eprintln!("round-vm run: {RUNNER_OUT_FILE}: {e}");
        }
    } else {
        eprintln!("round-vm run: the VM's runner output could not be pulled");
    }
    let _ = fs::remove_dir_all(scratch);
}

/// Where the VM's testenv writes the corpus's results.
pub const REMOTE_RESULTS: &str = "round-work/.runtime/spira/batch-results/";

/// Written by the foreign entry's own shell inside its image: the entry started, whatever became of its verdict.
pub const CI_STARTED_FILE: &str = "ci.started";

/// Everything after the remote corpus returned `remote_rc`: pull results, tsd and binaries,
/// write the manifest, install by tree sha. Returns `run`'s exit code.
/// The round's use-case coverage report and its delta against the last green round; a red round has
/// none, and a fault here is printed and never changes the round's verdict.
fn record_coverage(args: &RunArgs, state_dir: &Path, results_dir: &Path, round: &str, green: bool) {
    if !green || args.ci_entry.is_some() {
        return;
    }
    let script = args.tree_dir.join(round_reads::COVERAGE_ROUND);
    let out = command("bash")
        .arg(&script)
        .arg(&args.tree_dir)
        .arg(results_dir)
        .arg(state_dir)
        .arg(round)
        .arg("1")
        .stdin(Stdio::null())
        .counted()
        .output();
    match out {
        Ok(o) => eprint!("{}", String::from_utf8_lossy(&o.stderr)),
        Err(e) => eprintln!("round-vm run: coverage: {e}"),
    }
}

#[allow(clippy::too_many_arguments)]
fn after_batch(
    env: &RunEnv,
    args: &RunArgs,
    vm: &Vm,
    mode: AcquireMode,
    commit_sha: &str,
    tree_sha: &str,
    maxpar: u32,
    remote_rc: i32,
    wall: u64,
    keep: &AtomicBool,
) -> i32 {
    let cfg = env.cfg;
    let pid = std::process::id();
    let scratch = |name: &str| cfg.state_dir.join(format!(".pulled-{name}.{pid}"));
    let results_dir = args
        .results_dir
        .clone()
        .unwrap_or_else(|| cfg.run_dir.join("batch-results"));
    let mut own_fault: Option<String> = None;

    let pulled = scratch("results");
    let tsd = scratch("tsd");
    let bins = scratch("bins");
    for d in [&pulled, &tsd, &bins] {
        let _ = fs::remove_dir_all(d);
    }
    let _pin = env.pool.pin_pull(&vm.handle);
    let remote = env.remote;
    let pull_phase = |what: &str, remote_path: &str, local: &Path| {
        let t0 = std::time::Instant::now();
        let got = pull_retry_why(remote, cfg, &vm.addr, remote_path, local);
        eprintln!(
            "round-vm run: PULL {what}: {}s ({})",
            t0.elapsed().as_secs(),
            if got.is_ok() { "ok" } else { "failed" }
        );
        got
    };
    let (pulled_ok, tsd_ok, bins_pulled) = std::thread::scope(|sc| {
        let tsd_pull = sc.spawn(|| pull_phase("tsd", TSD_DIR, &tsd).is_ok());
        let bins_pull = sc.spawn(|| pull_phase("bins", REMOTE_BINS, &bins));
        let results_ok = pull_phase("results", REMOTE_RESULTS, &pulled).is_ok();
        let bins_pulled = bins_pull
            .join()
            .unwrap_or_else(|_| Err(PullError::Failed("the bins pull panicked".into())));
        (results_ok, tsd_pull.join().unwrap_or(false), bins_pulled)
    });
    let leaf = results_leaf(&pulled);
    if args.ci_entry.is_none() {
        keep_runner_output(remote, cfg, &vm.addr, &scratch("runner"), &results_dir);
    }
    let _ = fs::remove_file(results_dir.join(crate::vm_fault::FAULT_KIND_FILE));
    let _ = fs::remove_file(results_dir.join(PHASE_TIMES));
    for stale in crate::policy_run::unremoved_files(&results_dir) {
        let _ = fs::remove_file(results_dir.join(stale));
    }
    keep_top_files(&pulled, &results_dir);
    keep_launcher_output(remote, cfg, &vm.addr, &scratch("launcher"), &results_dir);
    if pulled_ok {
        settle_missing_verdict(&pulled, &results_dir, remote_rc);
    }
    if crate::bins::executables(&bins).is_empty() {
        show_setup_log(remote, cfg, &vm.addr, &scratch("setup-log"));
    }
    if build_failed_without_results(remote_rc, leaf.is_some()) {
        eprintln!("round-vm run: the workspace build failed on {}: no suite ran, so there is nothing to pull; releasing it", vm.handle);
        for d in [&pulled, &tsd, &bins] {
            let _ = fs::remove_dir_all(d);
        }
        return 4;
    }
    if let Some(leaf) = &leaf {
        if let Err(e) = copy_tree(leaf, &results_dir) {
            eprintln!("round-vm run: {e}");
            own_fault = Some(e.to_string());
            keep_vm(env, vm, keep);
        }
    } else if !pulled_ok || remote_rc == 0 {
        eprintln!(
            "round-vm run: no suite results came back from {}",
            vm.handle
        );
        own_fault = Some(format!("no suite results came back from {}", vm.handle));
        keep_vm(env, vm, keep);
    }
    for line in crate::policy_run::unremoved_lines(&results_dir) {
        eprintln!("{line}");
    }
    if let Some(why) = crate::policy_run::refusal(&results_dir) {
        return refuse(format_args!("{why}"));
    }
    if !pulled_ok {
        keep_vm(env, vm, keep);
        record_incomplete(env, args, "the results pull failed after retries");
        return refuse(format_args!(
            "INCOMPLETE: the results pull from {} failed after retries; this is not a verdict",
            vm.handle
        ));
    }
    let _ = fs::remove_dir_all(&pulled);
    let reported = reported_tree(&results_dir);
    let target = args.tree_dir.join("target").join("release");
    // A green pass that must produce a release is a verdict only with all of it, installed
    // here and before anything records the pass.
    let releases = remote_rc == 0 && args.produces_release();
    if releases && own_fault.is_none() {
        let installed = match bins_pulled {
            Ok(()) => install_bins(
                &bins,
                tree_sha,
                reported.as_deref(),
                batch_cause(&results_dir).as_deref(),
                &target,
            ),
            Err(PullError::Missing(said)) => Err(format!(
                "{REMOTE_BINS} is missing (fetch exit 66) {said} — nothing installed"
            )),
            Err(PullError::Failed(e)) => Err(format!(
                "the fetch of {REMOTE_BINS} failed after retries: {e} — nothing installed"
            )),
        };
        if let Err(why) = installed {
            keep_vm(env, vm, keep);
            record_incomplete(env, args, &why);
            for d in [&tsd, &bins] {
                let _ = fs::remove_dir_all(d);
            }
            return refuse(format_args!(
                "INCOMPLETE: the binaries of {} were not collected: {why}; this is not a verdict",
                vm.handle
            ));
        }
    }
    let suite_sum = suite_wall_sum(&results_dir);
    let build = build_wall(&results_dir);

    if tsd_ok {
        if let Err(e) = merge_tsd(
            &tsd,
            &cfg.run_dir,
            &vm.handle,
            cfg.vcpus,
            maxpar,
            crate::telemetry::endpoint().as_deref(),
        ) {
            eprintln!("round-vm run: tsd merge: {e}");
        }
    }
    let _ = fs::remove_dir_all(&tsd);

    let manifest = Manifest {
        tree_sha: tree_sha.to_string(),
        tree_sha_found: reported.clone(),
        commit_sha: commit_sha.to_string(),
        vm: vm.handle.clone(),
        acquire: mode,
        vcpus: cfg.vcpus,
        maxpar,
        batch_wall_secs: wall,
        build_wall_secs: build,
        suite_wall_secs_sum: suite_sum,
        provider: place_of(&vm.handle).to_string(),
    };
    let mdir = cfg.state_dir.join("manifests");
    let written = fs::create_dir_all(&mdir)
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::to_string(&manifest).map_err(|e| e.to_string()))
        .and_then(|j| {
            fs::write(mdir.join(format!("{tree_sha}.json")), j).map_err(|e| e.to_string())
        });
    if let Err(e) = written {
        eprintln!("round-vm run: manifest: {e}");
        own_fault = Some(format!("manifest: {e}"));
    }
    record_coverage(args, &cfg.state_dir, &results_dir, tree_sha, remote_rc == 0);
    let cause = batch_cause(&results_dir);
    if cause.as_deref().is_some_and(|c| c.starts_with("FAULT")) {
        match keep_fault_evidence(
            remote,
            cfg,
            &vm.addr,
            &scratch("fault-evidence"),
            &results_dir,
        ) {
            Some(p) => eprintln!(
                "round-vm run: the batch faulted; the VM's setup log and unit states are in {}",
                p.display()
            ),
            None => eprintln!(
                "round-vm run: the batch faulted and its evidence could not be written to {}",
                results_dir.display()
            ),
        }
    }
    if reported.is_none() && remote_rc != 0 {
        if let Some(c) = &cause {
            eprintln!("round-vm run: the batch ended without a tested tree: {c}");
            record_treeless_end(env, args, c, &results_dir);
        }
    }
    if !releases {
        if let Err(e) = overlay_bins(
            &bins,
            tree_sha,
            reported.as_deref(),
            cause.as_deref(),
            &target,
        ) {
            eprintln!("{e}");
            own_fault = Some(e.to_string());
        }
    }
    let _ = fs::remove_dir_all(&bins);

    if cause
        .as_deref()
        .is_some_and(|c| c.starts_with("FAULT over-cap"))
    {
        let detail = format!(
            "FAULT over-cap guard=testenv-suite-cap cap={}s unreached={} — testenv's suite cap fired; no member is implicated",
            suite_cap_s(&results_dir).unwrap_or_else(|| "?".into()),
            unreached_count(&results_dir),
        );
        eprintln!("round-vm run: OVER-CAP: {detail}");
        if let Err(e) =
            crate::vm_fault::write_kind(&results_dir, crate::vm_fault::KIND_OVER_CAP, &detail)
        {
            eprintln!(
                "round-vm run: {FAULT_KIND}: {e}",
                FAULT_KIND = crate::vm_fault::FAULT_KIND_FILE
            );
        }
        return 124;
    }
    if remote_rc != 0 {
        let code = exit_for_remote(remote_rc);
        if remote_rc == 2 {
            let cause = cause.map_or_else(String::new, |c| format!(": {c}"));
            refuse(format_args!("the VM's runner exited 2{cause}"));
        }
        return code;
    }
    match own_fault {
        Some(why) => refuse(format_args!("{why}")),
        None => 0,
    }
}

#[cfg(test)]
mod tests {

    #[test_id(t5xocpq)]
    #[test]
    fn every_phase_the_script_marks_is_a_round_step_and_every_listed_phase_is_marked() {
        let marked: Vec<&str> = REMOTE_SCRIPT
            .lines()
            .flat_map(|l| {
                let words: Vec<&str> = l.split_whitespace().collect();
                let at_start = words.first() == Some(&"phase");
                words
                    .windows(2)
                    .enumerate()
                    .filter(move |(i, w)| w[0] == "phase_failed" || (*i == 0 && at_start))
                    .map(|(_, w)| w[1])
                    .collect::<Vec<_>>()
            })
            .filter(|n| n.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
            .collect();
        assert!(
            marked.contains(&"image") && marked.contains(&"suites"),
            "{marked:?}"
        );
        for m in &marked {
            assert!(
                spira_config::round_step::is_step(m),
                "{m} is marked by the script but is not a round step"
            );
        }
        for p in spira_config::round_step::PHASES
            .iter()
            .filter(|p| **p != "start")
        {
            assert!(
                marked.contains(p),
                "{p} is listed but the script never marks it"
            );
        }
    }

    #[test_id(td3syxh)]
    #[test]
    fn a_progress_refusal_carries_the_reason_spira_lc_wrote_to_stdout() {
        let m = progress_refusal("b1", Some(2), b"cannot tell: no such column\n", b"");
        assert!(m.contains("rc=2") && m.contains("no such column"), "{m}");
        assert!(progress_refusal("b1", Some(2), b"", b"").contains("said nothing"));
    }
    use super::*;

    #[test_id(to5mjnj)]
    #[test]
    fn the_round_script_asks_for_its_probe_fixture_to_be_recorded() {
        let up = format!(
            "{}=1 testenv container up ",
            spira_config::pass_fixtures::RECORD_UP_ENV
        );
        assert!(REMOTE_SCRIPT.contains(&up));
        assert_eq!(REMOTE_SCRIPT.matches("testenv container up ").count(), 1);
    }

    #[test_id(tra34kz)]
    #[test]
    fn the_round_script_puts_its_testenv_runs_on_record_before_anything_runs() {
        let export = "export ROUND_PASS_HOME=\"$HOME\"\n";
        let at = REMOTE_SCRIPT.find(export).expect("exported");
        assert!(at < REMOTE_SCRIPT.find("host_addr=\"$1\"").unwrap());
    }

    use crate::config::Fields;
    use crate::host::LocalRemote;
    use crate::pool::Attempt;
    use crate::provider::Timing;
    use crate::testutil::{FakeAlarm, FakeProvider, TempDir};
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn args(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test_id(t0ksp8v)]
    #[test]
    fn log_tail_keeps_the_last_lines_and_none_when_empty() {
        assert_eq!(log_tail("a\nb\nc\n", 2).as_deref(), Some("b\nc"));
        assert_eq!(log_tail("a\n", 60).as_deref(), Some("a"));
        assert_eq!(log_tail("", 60), None);
    }

    #[test_id(tb783cl)]
    #[test]
    fn a_red_pass_runs_no_coverage_step_and_a_green_pass_runs_one() {
        let t = TempDir::new();
        fs::create_dir_all(t.path().join("spira")).unwrap();
        fs::write(
            t.path().join("spira/coverage-round.sh"),
            "touch \"$2/ran\"\n",
        )
        .unwrap();
        let a = RunArgs {
            tree_dir: t.path().to_path_buf(),
            ..Default::default()
        };
        record_coverage(&a, t.path(), t.path(), "r", false);
        assert!(
            !t.path().join("ran").exists(),
            "a red pass must not start the coverage script"
        );
        record_coverage(&a, t.path(), t.path(), "r", true);
        assert!(t.path().join("ran").exists(), "a green pass still reports");
        fs::remove_file(t.path().join("ran")).unwrap();
        let declared = RunArgs {
            ci_entry: Some("ci".into()),
            ..a
        };
        record_coverage(&declared, t.path(), t.path(), "r", true);
        assert!(
            !t.path().join("ran").exists(),
            "a declared CI entry has no Spira coverage report"
        );
    }

    #[test_id(thfkoq1)]
    #[test]
    fn a_failed_build_with_no_results_is_a_verdict_not_a_pull_fault() {
        assert!(build_failed_without_results(4, false));
        assert!(!build_failed_without_results(4, true));
        assert!(!build_failed_without_results(1, false));
        assert!(!build_failed_without_results(0, false));
    }

    #[test_id(tjgq485)]
    #[test]
    fn run_args_accept_both_spellings() {
        let r = parse_run_args(&args(&[
            "t",
            "--suites",
            "a,b",
            "--maxpar=24",
            "--toolchain",
            "1.82.0",
            "--results-dir=r",
        ]))
        .unwrap();
        assert_eq!(r.tree_dir, PathBuf::from("t"));
        assert_eq!(r.suites.as_deref(), Some("a,b"));
        assert_eq!(r.maxpar, Some(24));
        assert_eq!(r.toolchain.as_deref(), Some("1.82.0"));
        assert_eq!(r.results_dir, Some(PathBuf::from("r")));
    }

    #[test_id(tzjnlra)]
    #[test]
    fn run_args_errors_name_the_problem() {
        assert_eq!(parse_run_args(&[]).unwrap_err(), RUN_USAGE);
        assert!(parse_run_args(&args(&["t", "--bogus"]))
            .unwrap_err()
            .contains("unknown option: --bogus"));
        assert!(parse_run_args(&args(&["t", "--maxpar", "x"]))
            .unwrap_err()
            .contains("--maxpar"));
        assert!(parse_run_args(&args(&["t", "--suites"]))
            .unwrap_err()
            .contains("needs a value"));
    }

    #[test_id(tvt7pon)]
    #[test]
    fn the_round_installs_bubblewrap_before_any_test_binary_runs() {
        // sp-bt6ep3: a tree's test-binary sandbox (tools/test-sandbox/runner) refuses without bwrap,
        // and an image built before the recipe carried it has none.
        let install = REMOTE_SCRIPT
            .find("command -v bwrap >/dev/null || ")
            .expect("the round installs bubblewrap when the image lacks it");
        let step = &REMOTE_SCRIPT[install..install + REMOTE_SCRIPT[install..].find('\n').unwrap()];
        assert!(step.contains("apt-get install -y -qq bubblewrap"), "{step}");
        assert!(
            install > REMOTE_SCRIPT.find("phase toolchain").unwrap(),
            "beside the toolchain install"
        );
        assert!(
            install < REMOTE_SCRIPT.find("phase unit-tests").unwrap(),
            "before the unit stage"
        );
    }

    #[test_id(txsd7m4)]
    #[test]
    fn the_round_lets_bwrap_run_in_the_rootful_test_container_and_proves_it_before_any_suite() {
        // sp-7dmcls: Ubuntu's restrict_unprivileged_userns strips mount from a bwrap the
        // container's user starts, and only a probe in the round's own image shows the VM
        // grants what the test sandbox needs.
        let script = SshRemote::script(&harness_job());
        let sysctl = script
            .find("sysctl -w kernel.apparmor_restrict_unprivileged_userns=0")
            .expect("the round lifts the userns restriction");
        let step = &script[sysctl..sysctl + script[sysctl..].find('\n').unwrap()];
        assert!(
            step.contains("exit 5"),
            "a refused lift fails the round: {step}"
        );
        assert!(
            sysctl > script.find("command -v bwrap >/dev/null || ").unwrap(),
            "beside the bubblewrap install"
        );
        let probe = script
            .find(r#"testenv container exec --name "$probe_fixture" --user spirauser bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc true"#)
            .expect("the round probes bwrap inside its image");
        assert!(
            probe > script.find("phase image").unwrap(),
            "after the image is present or built"
        );
        assert!(sysctl < probe, "the lift is in force when the probe runs");
        assert!(
            probe < script.find("phase unit-tests").unwrap(),
            "before any suite"
        );
        let line = &script[probe..probe + script[probe..].find('\n').unwrap()];
        let after = &script[probe..probe + 600];
        assert!(line.contains("2>&1"), "bwrap's stderr is captured: {line}");
        assert!(
            after.contains("probe_red BWRAP-PROBE-FAILED")
                && after.contains("$bwrap_probe")
                && script.contains(PROBE_RED),
            "a refused probe fails the round naming bwrap's words: {after}"
        );
    }

    #[test_id(tyx6b1n)]
    #[test]
    fn a_round_on_an_existing_host_writes_no_host_setting_and_the_probe_alone_gates_it() {
        let script = LocalRemote::script(&harness_job());
        assert!(!script.contains("sysctl -w"), "no host-wide write");
        assert!(!script.contains("apparmor_restrict_unprivileged_userns"));
        let probe = script
            .find(r#"testenv container exec --name "$probe_fixture" --user spirauser bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc true"#)
            .expect("the round probes bwrap inside its image");
        assert!(probe > script.find("phase image").unwrap());
        assert!(probe < script.find("phase unit-tests").unwrap());
        let after = &script[probe..probe + 600];
        assert!(
            after.contains("probe_red BWRAP-PROBE-FAILED")
                && after.contains("$bwrap_probe")
                && script.contains(PROBE_RED),
            "{after}"
        );
        assert_eq!(LocalRemote::script(&sample_job()), FOREIGN_SCRIPT);
    }

    #[test_id(tu9kyt2)]
    #[test]
    fn the_remote_script_reports_bytes_used_per_filesystem_at_start_build_and_suites() {
        let nix = format!("{}nix", std::path::MAIN_SEPARATOR);
        let start = REMOTE_SCRIPT.find("disk_report start").unwrap();
        let func = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("fs_line() {").unwrap()..start];
        let build = REMOTE_SCRIPT
            .find("disk_report build")
            .expect("reported after the build");
        let suites = REMOTE_SCRIPT
            .find("disk_report_last suites")
            .expect("reported after the suites");
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(
            start < build && build < batch && batch < suites,
            "at start, after the build and after the suites"
        );
        let red = REMOTE_SCRIPT
            .find("UNIT-TESTS RED before the suites")
            .unwrap();
        let red_exit = red + REMOTE_SCRIPT[red..].find("exit 1").unwrap();
        assert!(
            REMOTE_SCRIPT[red..red_exit].contains("disk_report_last unit-red"),
            "a pass that ends at a red unit tier still reports its last usage"
        );
        for (label, path) in [
            ("fs-home", "\"$HOME\""),
            ("fs-tmpdir", "\"${TMPDIR:-/tmp}\""),
            ("fs-podman-graphroot", "\"$graph\""),
            ("fs-nix", nix.as_str()),
        ] {
            assert!(
                func.contains(&format!("fs_line \"$phase\" {label} {path}")),
                "{label} is read from its filesystem at {path}: {func}"
            );
        }
        assert!(
            func.contains("log_line \"$disk_out\" \"round-vm: DISK "),
            "the stderr log and the results file carry the same lines"
        );
        assert!(
            REMOTE_SCRIPT
                .contains("disk_out=\"$HOME/round-work/.runtime/spira/batch-results/disk-usage\""),
            "the lines land in the pass's results"
        );
    }

    #[test_id(tk9ygb3)]
    #[test]
    fn the_build_phase_runs_cargo_with_no_stored_build_lookup_or_upload() {
        let from = REMOTE_SCRIPT.find("\nphase build\n").unwrap();
        let to = from + REMOTE_SCRIPT[from..].find("\nphase unit-build\n").unwrap();
        assert!(REMOTE_SCRIPT[from..to].contains("if ! cargo build -j \"$(nproc)\" -q --profile release --workspace --config profile.release.incremental=false; then"));
        for gone in [
            "/artifacts",
            concat!("art_", "fetch"),
            concat!("art_", "store"),
            "curl -sS -f --max-time 600 -o /dev/null -T",
        ] {
            // not a path: URL and shell fragments
            assert!(
                !REMOTE_SCRIPT.contains(gone),
                "the round script still holds {gone:?}"
            );
        }
    }

    fn script_fn(name: &str) -> String {
        let a = REMOTE_SCRIPT
            .find(&format!("{name}() {{"))
            .unwrap_or_else(|| panic!("{name} is in the script"));
        let end = a + REMOTE_SCRIPT[a..].find("\n}\n").unwrap() + 3;
        REMOTE_SCRIPT[a..end].to_string()
    }

    #[test_id(tg3r9cq)]
    #[test]
    fn a_test_program_older_than_the_build_mark_is_reported_reused() {
        let d = TempDir::new();
        let at = |secs| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        for (name, secs) in [("kept-1", 10), ("mark", 20), ("linked-2", 30)] {
            let f = fs::File::create(d.path().join(name)).unwrap();
            f.set_modified(at(secs)).unwrap();
        }
        fs::write(
            d.path().join("log"),
            "  Executable unittests src/lib.rs (kept-1)\n   Compiling x\n  Executable tests/it.rs (linked-2)\n",
        )
        .unwrap();
        let out = std::process::Command::new("bash")
            .current_dir(d.path())
            .args([
                "-c",
                &format!(
                    "{}report_test_programs log mark",
                    script_fn("report_test_programs")
                ),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "round-vm: TEST-PROGRAMS linked=1 reused=1\n"
        );
    }

    #[test_id(tmjb8qo)]
    #[test]
    fn both_full_round_integration_paths_compile_the_daemon_tests_in_or_end_unjudged() {
        let body = REMOTE_SCRIPT;
        let only_from = body.find("if [ -n \"$only\" ]; then").unwrap();
        let only_to = only_from + body[only_from..].find("\n    exit \"$rc\"\nfi\n").unwrap();
        let only = format!("{}\n    exit \"$rc\"\nfi", &body[only_from..only_to]);
        let cargo_from = body.find("\ninteg_cargo() {").unwrap();
        let full_from = body[..cargo_from].rfind("\ntest_docker_ready ||").unwrap();
        let full_to = cargo_from + body[cargo_from..].find("\n}\n").unwrap() + 3;
        let full = format!("{}integ_cargo", &body[full_from..full_to]);
        let image = system_paths::round_docker_host!();
        let host = "unix:///srv/run/test-docker/spira-test-docker.sock";
        for (path, out_file) in [(only, Some("round-integration-tests.log")), (full, None)] {
            for (options, expected, named, listable) in [
                ("[name=rootless]", 0, None, true),
                ("[name=rootless]", 0, Some(host), true),
                ("[name=rootless]", 0, None, false),
                ("[name=seccomp]", 3, None, true),
            ] {
                let d = TempDir::new();
                fs::create_dir_all(d.path().join("round-vm")).unwrap();
                fs::write(
                    d.path().join("round-vm/Cargo.toml"),
                    "docker-rootless = []\n",
                )
                .unwrap();
                testkit::write_exe_answering(
                    d.path().join("docker"),
                    &format!("#!/bin/bash\necho \"$2\" > \"$HOME/asked\"\necho \"$*\" >> \"$HOME/calls\"\ncase \"$3\" in\nrun) echo '50000 100000' ;;\nps|images|volume) [ -e \"$HOME/unlisted\" ] && rm \"$HOME/unlisted\" && exit 1; cat \"$HOME/$3\" 2>/dev/null; exit 0 ;;\n*) echo '{options}' ;;\nesac\n"),
                );
                testkit::write_exe(d.path().join("busybox"), "#!/bin/bash\n");
                for kind in ["ps", "images", "volume"] {
                    fs::write(d.path().join(kind), format!("others-{kind}\n")).unwrap();
                }
                if !listable {
                    fs::write(d.path().join("unlisted"), "").unwrap();
                }
                let script = format!(
                    "set -uo pipefail\nphase() {{ :; }}\nphase_failed() {{ :; }}\nwrite_round_nextest_config() {{ :; }}\nwrite_integration_timings() {{ :; }}\ntest_env() {{ echo \"ran $* for=${{SPIRA_TEST_DOCKER_HOST:-}}\"; [ -z \"${{SPIRA_TEST_DOCKER_HOST:-}}\" ] || for k in ps images volume; do echo \"made-$k\" >> \"$HOME/$k\"; done; }}\nkill() {{ echo \"killed $*\"; }}\nonly=integration-tests sampler_pid=sampler\n{}\n{path}\n",
                    [
                        "test_daemon_holder",
                        "test_daemon_lock",
                        "test_daemon_unlock",
                        "test_daemon_unready",
                        "test_docker_ready",
                        "daemon_holds",
                        "daemon_clear",
                        "daemon_tests",
                    ]
                    .map(script_fn)
                    .concat()
                        + "container_step() { :; }\n",
                );
                let out = std::process::Command::new("bash")
                    .args(["-c", &script])
                    .current_dir(d.path())
                    .env_clear()
                    .envs(named.map(|h| ("ROUND_TEST_DOCKER_HOST", h)))
                    // Covered: on a round VM the image's socket directory is real.
                    .env(
                        "ROUND_TEST_DOCKER_LOCKED",
                        std::path::Path::new(image.trim_start_matches("unix://"))
                            .parent()
                            .unwrap(),
                    )
                    .env("TMPDIR", d.path())
                    .env("HOME", d.path())
                    .env(
                        "PATH",
                        format!("{}:{}", d.path().display(), testkit::script_path()),
                    )
                    .output()
                    .unwrap();
                let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
                if let Some(f) = out_file {
                    said += &fs::read_to_string(d.path().join(f)).unwrap_or_default();
                }
                let err = String::from_utf8_lossy(&out.stderr);
                assert_eq!(out.status.code(), Some(expected), "{said} {err}");
                let asked = fs::read_to_string(d.path().join("asked")).unwrap_or_default();
                assert_eq!(asked.trim(), named.unwrap_or(image), "{err}");
                if expected == 0 {
                    let ran: Vec<_> = said.lines().filter(|l| l.starts_with("ran ")).collect();
                    let [others, daemons] = ran[..] else {
                        panic!("{said} {err}")
                    };
                    let calls = fs::read_to_string(d.path().join("calls")).unwrap();
                    let removed: Vec<_> = calls
                        .lines()
                        .filter_map(|l| l.split_once(' ')?.1.split_once(' ').map(|w| w.1))
                        .filter(|c| c.contains("rm") && c.contains("--force"))
                        .collect();
                    let made: &[&str] = &[
                        "rm --force --volumes made-ps",
                        "rmi --force made-images",
                        "volume rm --force made-volume",
                    ];
                    assert_eq!(
                        removed,
                        if listable { made } else { &[] },
                        "the pass removes what appeared and nothing else: {calls}"
                    );
                    assert!(daemons.contains("--no-tests=fail"), "{daemons}");
                    assert!(others.ends_with("for="), "the daemon reached: {others}");
                    assert!(!others.contains("docker-rootless"), "{others}");
                    assert!(
                        daemons.contains("--features round-vm/docker-rootless")
                            && daemons.contains("test(~rootless_docker::)")
                            && daemons.ends_with(&format!("for={}", named.unwrap_or(image))),
                        "{daemons}"
                    );
                } else {
                    assert!(
                        said.contains("killed sampler") && !said.contains("ran "),
                        "{said}"
                    );
                    assert!(
                        err.contains("FAULT: need docker-rootless: docker at unix://"),
                        "{err}"
                    );
                }
            }
        }
    }

    fn skip_lines(module: &str, names: &[&str]) -> String {
        names
            .iter()
            .map(|n| {
                format!(
                    "        SKIP [         ] (───) a::it {module}::{n}::{}::t000000\n",
                    spira_config::nested_containers_module!()
                )
            })
            .collect()
    }

    /// The round's step after its integration tests (`only`: the `--only` rerun's), over a tree
    /// listing two names, with `testenv` answering `testenv_rc` and leaving a red test.
    fn container_step(
        only: bool,
        testenv_rc: i32,
        suites_rc: i32,
    ) -> (Option<i32>, String, String) {
        container_step_over(only, testenv_rc, suites_rc, &["first_one"], &["second_one"])
    }

    fn container_step_over(
        only: bool,
        testenv_rc: i32,
        suites_rc: i32,
        unit: &[&str],
        integration: &[&str],
    ) -> (Option<i32>, String, String) {
        let (from, to) = if only {
            (
                "\n        container_step $((",
                "\n        write_integration_timings",
            )
        } else {
            (
                "\nunit_registry_skips ~/round-deny-list ~/round-integration-tests.log",
                "\nphase post\n",
            )
        };
        let a = REMOTE_SCRIPT.find(from).unwrap();
        let b = a + REMOTE_SCRIPT[a..].find(to).unwrap();
        let d = TempDir::new();
        fs::write(d.path().join("round-unit-tests.log"), skip_lines("m", unit)).unwrap();
        fs::write(
            d.path().join("round-integration-tests.log"),
            skip_lines("n", integration)
                + "        SKIP [         ] (───) a::it m::ignored_for_another_reason::t000001\n",
        )
        .unwrap();
        testkit::write_exe(
            d.path().join("testenv"),
            &format!("#!/bin/bash\necho \"$*\" > \"$HOME/asked\"; [ -n \"${{CARGO_BUILD_JOBS:-}}\" ] || exit 2; mkdir -p \"$SPIRA_BATCH_RESULTS/k\"; echo 'FAIL first_one' > \"$SPIRA_BATCH_RESULTS/k/unit-tests.sh.out\"; exit {testenv_rc}\n"),
        );
        let fns: String = ["listed_names", "container_run", "container_step"]
            .map(script_fn)
            .concat();
        let script = format!(
            "set -uo pipefail\nphase() {{ :; }}\nphase_failed() {{ echo \"FAILED $*\"; }}\nunit_registry_skips() {{ :; }}\nwrite_integration_timings() {{ :; }}\ntest_daemon_record_held() {{ :; }}\ntest_phase_bound() {{ :; }}\ntest_phase_red() {{ echo \"RED-RECORD $1\"; cat \"$2\"; }}\nkill() {{ :; }}\nrc={suites_rc} integ_rc=0 integ_secs=0 integ_total=0 cap=60 sampler_pid= integ_stream_pid= integ_hung=\"$HOME/hung\" rdir=\"$HOME\" integ_load=\"$HOME/load\"\n: > \"$HOME/load\"\n{fns}\n{}\ncat \"$HOME/round-integration-tests.log\"\necho \"rc=$rc\"",
            &REMOTE_SCRIPT[a..b]
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env(
                "PATH",
                format!("{}:{}", d.path().display(), testkit::script_path()),
            )
            .output()
            .unwrap();
        let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
        said += &String::from_utf8_lossy(&out.stderr);
        let asked = fs::read_to_string(d.path().join("asked")).unwrap_or_default();
        (out.status.code(), said, asked)
    }

    #[test_id(tmy2g6z)]
    #[test]
    fn a_round_that_finds_no_marked_test_or_one_name_marked_twice_does_not_judge() {
        for (unit, integration) in [(&[][..], &[][..]), (&["same"][..], &["same"][..])] {
            let (code, said, asked) = container_step_over(true, 0, 0, unit, integration);
            assert_eq!(code, Some(3), "{said}");
            assert_eq!(asked, "", "nothing ran: {said}");
        }
    }

    #[test_id(twxgbiv)]
    #[test]
    fn a_round_runs_every_marked_test_through_testenv_and_one_failing_makes_it_red() {
        for only in [false, true] {
            let (code, said, asked) = container_step(only, 0, 0);
            assert_eq!(code, Some(0), "{said}");
            assert_eq!(
                asked.trim(),
                "--runner container --suites unit-tests --nested-containers first_one,second_one --tests first_one,second_one round"
            );
            assert!(said.contains("rc=0") && !said.contains("RED"), "{said}");
            let (_, said, _) = container_step(only, 1, 0);
            assert!(
                said.contains("FAIL first_one")
                    && (said.contains("rc=1") || said.contains("RED-RECORD integration-tests")),
                "{only}: {said}"
            );
            let (code, said, _) = container_step(only, 2, 0);
            assert_eq!(code, Some(3), "tests nothing judged are not a pass: {said}");
            let (_, said, _) = container_step(only, 2, 1);
            assert!(
                said.contains("were not judged: first_one,second_one") && said.contains("rc=1"),
                "an earlier red stands and the unjudged tests are named: {said}"
            );
        }
    }

    #[test_id(t8y213e)]
    #[test]
    fn an_empty_suite_list_runs_no_batch_and_reaches_the_integration_tests() {
        let from = REMOTE_SCRIPT.find("\nphase suites\n").unwrap();
        let to = from
            + REMOTE_SCRIPT[from..]
                .find("\nphase integration-tests\n")
                .unwrap()
            + "\nphase integration-tests".len();
        let d = TempDir::new();
        let work = d.path().join("round-work");
        fs::create_dir_all(&work).unwrap();
        for argv in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "x",
            ],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(argv)
                .output()
                .unwrap()
                .status
                .success());
        }
        let tree = String::from_utf8(
            std::process::Command::new("git")
                .arg("-C")
                .arg(&work)
                .args(["rev-parse", "HEAD^{tree}"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        let script = format!(
            "set -uo pipefail\nphase() {{ echo \"PHASE $1\"; }}\nphase_failed() {{ echo \"FAILED $1\"; }}\ntestenv() {{ echo TESTENV-CALLED; return 1; }}\n{}\n{}\ncap=60 suites='' rdir=\"$HOME/round-work/.runtime/spira/batch-results\"\n{}\necho \"rc=$rc\"",
            script_fn("suites_cap_guard"),
            script_fn("suites_mark_stream"),
            &REMOTE_SCRIPT[from..to]
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", std::env::var("PATH").unwrap())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !text.contains("TESTENV-CALLED") && !text.contains("FAILED"),
            "{text}"
        );
        assert!(
            text.contains("PHASE integration-tests") && text.contains("rc=0"),
            "{text}"
        );
        let res = work.join(".runtime/spira/batch-results");
        assert_eq!(
            fs::read_to_string(res.join("batch.meta")).unwrap().trim(),
            format!("tree={}", tree.trim())
        );
        assert!(fs::read_to_string(res.join("unit-tests.result"))
            .unwrap()
            .starts_with("ok "));
    }

    #[test_id(tn2kq7c)]
    #[test]
    fn a_green_batch_holding_only_the_unit_tier_result_exits_0_and_a_batch_with_none_exits_2() {
        let fx = fixture();
        let a = RunArgs {
            tree_dir: fx.d.path().join("tree"),
            maxpar: Some(24),
            base: Some("main".into()),
            ..Default::default()
        };
        let mut remote = FakeRemote::green();
        remote.files.insert(
            REMOTE_RESULTS,
            vec![
                ("KEY/batch.meta", "key=KEY\ntree=treesha\n"),
                ("KEY/unit-tests.result", "ok 1 0 - - - 0\n"),
            ],
        );
        assert_eq!(go(&fx, &remote, &a), 0);
        let mut none = FakeRemote::green();
        none.files
            .insert(REMOTE_RESULTS, vec![("runner.meta", "build_wall_s=1\n")]);
        assert_eq!(go(&fx, &none, &a), 2);
    }

    #[test_id(tycxyez)]
    #[test]
    fn an_image_absent_after_the_image_phase_is_a_red_fence_result_and_exit_1() {
        let d = TempDir::new();
        let script = format!(
            "{}\nimage_absent_red \"round-vm: IMAGE-ABSENT: x\"",
            script_fn("image_absent_red")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1));
        let res = d.path().join("round-work/.runtime/spira/batch-results");
        assert!(
            std::fs::read_to_string(res.join("fence-round-image.result"))
                .unwrap()
                .starts_with("red ")
        );
        assert!(std::fs::read_to_string(res.join("fence-round-image.out"))
            .unwrap()
            .contains("IMAGE-ABSENT: x"));
        assert!(String::from_utf8_lossy(&out.stderr).contains("IMAGE-ABSENT: x"));
        assert!(
            REMOTE_SCRIPT.matches("image_absent_red \"").count() == 2,
            "both image-phase branches go through it"
        );
    }

    #[test_id(tsg0ya1)]
    #[test]
    fn unit_env_states_jobs_and_test_threads_whatever_a_host_cargo_config_says() {
        let d = TempDir::new();
        let (home, bin) = (d.path().join("home"), d.path().join("home/spira-env/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(d.path().join(".cargo")).unwrap();
        std::fs::write(
            d.path().join(".cargo/config.toml"),
            "[build]\njobs = 99\n[env]\nRUST_TEST_THREADS = \"99\"\n",
        )
        .unwrap();
        testkit::write_exe(
            bin.join("cargo"),
            "#!/bin/sh\nprintf '%s,%s\\n' \"${RUST_TEST_THREADS:-}\" \"${CARGO_BUILD_JOBS:-}\"\n",
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &format!("{UNIT_ENV_FN}\nunit_env test")])
            .env_clear()
            .env("HOME", &home)
            .env("CARGO_HOME", d.path().join("ch"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .current_dir(d.path())
            .output()
            .unwrap();
        let got = String::from_utf8_lossy(&out.stdout);
        let cores = std::thread::available_parallelism().unwrap().get();
        assert_eq!(
            got.trim(),
            format!("{},{cores}", spira_config::admission::RUN_TEST_THREADS),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test_id(tsg0ya2)]
    #[test]
    fn every_cargo_call_in_the_round_scripts_states_its_jobs() {
        for (name, script) in [
            ("round", REMOTE_SCRIPT),
            ("attr", crate::spool::REMOTE_ATTR_SCRIPT),
        ] {
            let calls: Vec<&str> = script
                .lines()
                .filter(|l| !l.trim_start().starts_with('#'))
                .filter(|l| {
                    l.contains("cargo build")
                        || l.contains("cargo test")
                        || l.contains("cargo nextest")
                        || l.contains("cargo check")
                })
                .collect();
            assert!(!calls.is_empty(), "{name}");
            for l in calls {
                assert!(l.contains(" -j "), "{name}: a cargo call without jobs: {l}");
            }
        }
    }

    fn red_phase_out(log: &str, hung: &str) -> String {
        red_phase_files(log, hung).0
    }

    fn red_phase_files(log: &str, hung: &str) -> (String, String) {
        let d = TempDir::new();
        std::fs::write(d.path().join("log"), log).unwrap();
        std::fs::write(d.path().join("hung"), hung).unwrap();
        let script = format!(
            "set -uo pipefail\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\ncd \"$HOME\"\ntest_phase_red unit-tests log 101 7 hung unit-tests.out unit.json true\ncat unit-tests.out",
            script_fn("last_binary"),
            script_fn("nextest_reds"),
            script_fn("nextest_red_lines"),
            script_fn("nextest_fail_blocks"),
            script_fn("cargo_test_reds"),
            script_fn("long_running"),
            script_fn("long_running_end"),
            script_fn("test_phase_class"),
            script_fn("json_str"),
            script_fn("test_phase_red")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", std::env::var("PATH").unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (
            String::from_utf8(out.stdout).unwrap(),
            std::fs::read_to_string(d.path().join("unit.json")).unwrap(),
        )
    }

    fn red_phase_failures(log: &str) -> Option<String> {
        let d = TempDir::new();
        std::fs::write(d.path().join("log"), log).unwrap();
        std::fs::write(d.path().join("hung"), "").unwrap();
        let fns: Vec<String> = [
            "last_binary",
            "nextest_reds",
            "nextest_red_lines",
            "nextest_fail_blocks",
            "cargo_test_reds",
            "long_running",
            "long_running_end",
            "test_phase_class",
            "json_str",
            "test_phase_red",
        ]
        .iter()
        .map(|f| script_fn(f))
        .collect();
        let script = format!("set -uo pipefail\n{}\ncd \"$HOME\"\ntest_phase_red integration-tests log 100 7 hung integration-tests.out integration.json false", fns.join("\n"));
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::read_to_string(d.path().join("integration-tests-failures.out")).ok()
    }

    #[test_id(tqmq4at)]
    #[test]
    fn a_red_phase_keeps_each_failing_tests_nextest_block_and_nothing_of_the_passes() {
        let log = "    Starting 4 tests across 1 binary\n        PASS [   0.007s] (1/4) fx t::quick\n\
                   \x20       FAIL [   0.010s] (2/4) fx t::bad\n  stdout \u{2500}\u{2500}\u{2500}\n    running 1 test\n  stderr \u{2500}\u{2500}\u{2500}\n    thread 't::bad' panicked at fx/src/t.rs:9:5:\n    assertion `left == right` failed\n\
                   \x20       PASS [   0.011s] (3/4) fx t::fine\n\
                   \x20    TIMEOUT [   4.002s] (4/4) fx t::sleeper\n  stdout \u{2500}\u{2500}\u{2500}\n    waiting on the lock\n\
                   ------------\n     Summary [   4.005s] 4 tests run: 2 passed, 1 failed, 1 timed out\n        FAIL [   0.010s] (2/4) fx t::bad\n     TIMEOUT [   4.002s] (4/4) fx t::sleeper\n";
        let kept = red_phase_failures(log).expect("a red nextest phase keeps its failures");
        assert_eq!(
            kept,
            "        FAIL [   0.010s] (2/4) fx t::bad\n  stdout \u{2500}\u{2500}\u{2500}\n    running 1 test\n  stderr \u{2500}\u{2500}\u{2500}\n    thread 't::bad' panicked at fx/src/t.rs:9:5:\n    assertion `left == right` failed\n     TIMEOUT [   4.002s] (4/4) fx t::sleeper\n  stdout \u{2500}\u{2500}\u{2500}\n    waiting on the lock\n"
        );
    }

    #[test_id(tvtzudy)]
    #[test]
    fn a_nextest_log_quoted_in_a_failing_tests_output_is_no_red_of_the_phase() {
        let quoted = "    \u{2500}\u{2500}\u{2500}\n         TIMEOUT [   2.000s] (1/1) tiny t::hangs\n            FAIL [   0.010s] (1/1) tiny t::other\n         Summary [   2.000s] 1 test run: 0 passed, 1 timed out\n    after the quoted summary\n";
        let log = format!("        FAIL [   0.010s] (1/2) fx t::bad\n  stderr \u{2500}\u{2500}\u{2500}\n{quoted}        FAIL [   0.010s] (2/2) fx t::late\n------------\n     Summary [   2.005s] 2 tests run: 0 passed, 2 failed\n");
        let (out, json) = red_phase_files(&log, "");
        assert!(
            out.contains("failures=2") && out.contains("test t::late ... FAILED"),
            "{out}"
        );
        assert!(
            !out.contains("test t::hangs") && !out.contains("TIMEOUT tiny"),
            "{out}"
        );
        assert!(json.contains(r#""failed":["t::bad","t::late"]"#), "{json}");
        let kept = red_phase_failures(&log).unwrap();
        assert!(
            kept.contains("after the quoted summary") && kept.contains("fx t::late"),
            "{kept}"
        );
        let d = TempDir::new();
        std::fs::write(d.path().join("log"), &log).unwrap();
        let script = format!("{}\nunit_stream 2 ~/prog < log", script_fn("unit_stream"));
        let streamed = std::process::Command::new("bash")
            .args(["-c", &script])
            .current_dir(d.path())
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&streamed.stderr);
        assert!(
            said.contains("t::late FAIL")
                && !said.contains("t::hangs")
                && !said.contains("t::other"),
            "{said}"
        );
    }

    const DAEMON_RED: &str = "rootless_docker::check_containers::a_cut_or_cancelled_check_leaves_no_container_on_the_daemon_and_keeps_any_other::tfoktvy";

    // A green main run, then `daemon_tests`' red one appended to the same log.
    fn two_run_log() -> String {
        let fail = format!("        FAIL [  65.258s] (6/6) round-vm::it {DAEMON_RED}\n");
        let rule = "\u{2500}\u{2500}\u{2500}";
        format!(
            "    Starting 2 tests across 1 binary\n        PASS [   0.007s] (1/2) fx t::quick\n        PASS [   0.011s] (2/2) fx t::fine\n{rule}\n     Summary [  76.100s] 2 tests run: 2 passed, 0 skipped\n\
             {rule}\n    Starting 6 tests across 3 binaries (1261 tests skipped)\n        PASS [   1.813s] (5/6) round-vm::it rootless_docker::the_daemon_the_round_provides_is_rootless::tgb89b8\n{fail}  stderr {rule}\n\n    thread '{DAEMON_RED}' (1163) panicked at round-vm/tests/it/rootless_docker.rs:399:13:\n    the check never started:  / \n\n{rule}\n     Summary [  65.283s] 6 tests run: 5 passed, 1 failed, 1261 skipped\n{fail}error: test run failed\nDeleted Images:\ndeleted: sha256:00\n\nError response from daemon: Not Found\n"
        )
    }

    #[test_id(tzy1tps)]
    #[test]
    fn a_red_in_the_second_nextest_run_of_a_log_is_named_in_the_red_record() {
        let (out, json) = red_phase_files(&two_run_log(), "");
        let line = format!("FAIL round-vm::it {DAEMON_RED}");
        assert!(out.contains("failures=1\n"), "{out}");
        assert!(out.lines().any(|l| l == line), "{out}");
        assert_eq!(batcher::unitattr::failing_lines(&out), [line], "{out}");
        assert!(
            json.contains(&format!(r#""failed":["{DAEMON_RED}"]"#)),
            "{json}"
        );
    }

    #[test_id(trq5twm)]
    #[test]
    fn the_kept_failures_hold_the_block_of_a_red_in_the_second_nextest_run() {
        let kept = red_phase_failures(&two_run_log()).expect("the second run is red");
        assert!(
            kept.starts_with("        FAIL [  65.258s] (6/6) round-vm::it ")
                && kept.contains("panicked at round-vm/tests/it/rootless_docker.rs:399:13:")
                && !kept.contains("Summary")
                && !kept.contains("Deleted Images"),
            "{kept}"
        );
    }

    #[test_id(tylyyj1)]
    #[test]
    fn a_test_red_in_both_nextest_runs_of_a_log_is_counted_and_listed_once() {
        let red = "        FAIL [   0.010s] (1/1) round-vm::it rootless_docker::ungated\n";
        let run = format!("    Starting 1 test across 1 binary\n{red}     Summary [   0.010s] 1 test run: 0 passed, 1 failed\n{red}");
        let log = format!("{run}{run}");
        let (out, _) = red_phase_files(&log, "");
        assert!(out.contains("failures=1\n"), "{out}");
        let head = out.split("--- last output").next().unwrap();
        for line in [
            "test rootless_docker::ungated ... FAILED",
            "FAIL round-vm::it rootless_docker::ungated",
        ] {
            assert_eq!(head.lines().filter(|l| *l == line).count(), 1, "{out}");
        }
        let (prog, said) = stream_with_clock(&log, 0);
        assert_eq!(prog, "1 1 rootless_docker::ungated\n", "{said}");
    }

    #[test_id(tu4pk74)]
    #[test]
    fn a_timed_out_tests_stall_capture_sits_under_its_line_in_the_red_phase_out() {
        let log = "     TIMEOUT [   2.003s] (1/2) fx t::sleeper\n  stderr \u{2500}\u{2500}\u{2500}\n    stall-capture: wchan: thread 7 t::sleeper: pipe_read\n    stall-capture: io: rchar: 5\n        FAIL [   0.010s] (2/2) fx t::bad\n    stall-capture: not under a timeout\n     Summary [   2.005s] 2 tests run: 0 passed, 1 failed, 1 timed out\n";
        let out = red_phase_out(log, "");
        assert!(out.contains("TIMEOUT fx t::sleeper\n    stall-capture: wchan: thread 7 t::sleeper: pipe_read\n    stall-capture: io: rchar: 5\nFAIL fx t::bad\n"), "{out}");
        assert!(
            !out.split("--- last output")
                .next()
                .unwrap()
                .contains("not under a timeout"),
            "{out}"
        );
    }

    #[test_id(tp3cxll)]
    #[test]
    fn a_red_phase_with_no_failing_nextest_test_keeps_no_failures_file() {
        assert_eq!(red_phase_failures("error: could not compile `fx`\n"), None);
    }

    #[test_id(tba3wga)]
    #[test]
    fn a_test_binary_killed_by_a_signal_yields_a_red_naming_the_binary_and_the_signal() {
        let log = "     Running unittests src/lib.rs (target/debug/deps/crashy-0123456789abcdef)\nerror: test failed, to rerun pass `-p crashy --lib`\n\nCaused by:\n  process didn't exit successfully: `/w/target/debug/deps/crashy-0123456789abcdef` (signal: 11, SIGSEGV: invalid memory reference)\n";
        let out = red_phase_out(log, "");
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: SIGNAL binary=crashy signal: 11, SIGSEGV: invalid memory reference",
            "{out}"
        );
    }

    #[test_id(tszil2o)]
    #[test]
    fn a_unit_phase_the_guard_killed_is_a_timeout_naming_the_binary_it_was_running() {
        let log = "     Running unittests src/lib.rs (target/debug/deps/slow-0123456789abcdef)\n";
        let out = red_phase_out(log, "round-vm: UNIT-TESTS: HUNG guard=unit-cap\n");
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: TIMEOUT binary=slow",
            "{out}"
        );
    }

    const NEXTEST_LOG: &str = "    Starting 3 tests across 1 binary\n        PASS [   0.007s] (1/3) fx t::quick\n        SLOW [>  2.000s] (\u{2500}\u{2500}\u{2500}) fx t::sleeper\n\
         TERMINATING [>  4.000s] (\u{2500}\u{2500}\u{2500}) fx t::sleeper\n     TIMEOUT [   4.002s] ( 2/3) fx t::sleeper\n\
                 FAIL [   0.010s] ( 3/3) fx t::bad\n------------\n     Summary [   4.005s] 3 tests run: 1 passed, 1 failed, 1 timed out\n\
              TIMEOUT [   4.002s] ( 2/3) fx t::sleeper\n        FAIL [   0.010s] ( 3/3) fx t::bad\n";

    #[test_id(t2yfgcn)]
    #[test]
    fn a_unit_test_past_its_deadline_is_streamed_by_name_and_the_summary_is_not_counted_again() {
        let d = TempDir::new();
        std::fs::write(d.path().join("nextest.log"), NEXTEST_LOG).unwrap();
        let script = format!(
            "{}\nunit_stream 9 ~/prog < nextest.log",
            script_fn("unit_stream")
        );
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .current_dir(d.path())
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let said: Vec<&str> = err
            .lines()
            .filter(|l| !l.contains("PROGRESS-COST"))
            .collect();
        assert_eq!(
            said,
            [
                "round-vm: UNIT-TEST t::sleeper TIMEOUT (2/3)",
                "round-vm: UNIT-TEST t::bad FAIL (3/3)"
            ],
            "{err}"
        );
        assert_eq!(
            std::fs::read_to_string(d.path().join("prog"))
                .unwrap()
                .trim(),
            "3 3 t::sleeper t::bad"
        );
    }

    const LEAKED_LOG: &str = "    Starting 2 tests across 1 binary\n        PASS [   0.007s] (1/2) fx t::quick\n  FAIL + LEAK [   0.293s] ( 2/2) fx t::leaky\n------------\n     Summary [   0.5s] 2 tests run: 1 passed (1 leaky), 1 failed\n  FAIL + LEAK [   0.293s] ( 2/2) fx t::leaky\n";

    #[test_id(tvbf2fp)]
    #[test]
    fn a_red_that_also_leaked_is_streamed_by_name_as_a_fail() {
        let d = TempDir::new();
        std::fs::write(d.path().join("nextest.log"), LEAKED_LOG).unwrap();
        let script = format!(
            "{}\nunit_stream 9 ~/prog < nextest.log",
            script_fn("unit_stream")
        );
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .current_dir(d.path())
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.lines()
                .any(|l| l == "round-vm: UNIT-TEST t::leaky FAIL (2/2)"),
            "{err}"
        );
        assert_eq!(
            err.lines().filter(|l| l.contains("t::leaky")).count(),
            1,
            "{err}"
        );
    }

    #[test_id(tfde9xm)]
    #[test]
    fn a_red_that_also_leaked_is_counted_named_and_kept_as_a_failure_block() {
        let (out, json) = red_phase_files(LEAKED_LOG, "");
        assert!(out.contains("failures=1"), "{out}");
        assert!(out.lines().any(|l| l == "FAIL fx t::leaky"), "{out}");
        assert!(json.contains(r#""failed":["t::leaky"]"#), "{json}");
        let kept = red_phase_failures("  PASS [ 0.1s] ( 1/3) fx t::ok\n  FAIL + LEAK [   0.293s] ( 2/3) fx t::leaky\nboom\n  LEAK [ 0.1s] ( 3/3) fx t::ok2\nnot kept\n").expect("a leaked red keeps its failure block");
        assert_eq!(kept, "  FAIL + LEAK [   0.293s] ( 2/3) fx t::leaky\nboom\n");
    }

    #[test_id(twy151f)]
    #[test]
    fn the_red_context_greps_print_a_red_that_also_leaked_and_not_a_leaking_pass() {
        for (log, var) in [
            ("round-unit-tests.log", "unit"),
            ("round-integration-tests.log", "integration"),
        ] {
            let line = REMOTE_SCRIPT
                .lines()
                .find(|l| l.contains("grep -E -A3") && l.contains(log))
                .unwrap_or_else(|| panic!("no red-context grep over {log} ({var})"));
            let d = TempDir::new();
            std::fs::write(
                d.path().join(log),
                "  LEAK [ 0.1s] ( 1/2) fx t::ok\n  FAIL + LEAK [   0.293s] ( 2/2) fx t::leaky\n",
            )
            .unwrap();
            let out = std::process::Command::new("bash")
                .args(["-c", line.trim()])
                .env_clear()
                .env("HOME", d.path())
                .env("PATH", testkit::script_path())
                .output()
                .unwrap();
            assert_eq!(
                String::from_utf8_lossy(&out.stderr),
                "  FAIL + LEAK [   0.293s] ( 2/2) fx t::leaky\n",
                "{line}"
            );
        }
    }

    fn stream_with_clock(log: &str, tick_lines: u32) -> (String, String) {
        let d = TempDir::new();
        std::fs::write(d.path().join("nextest.log"), log).unwrap();
        let script = format!(
            "{}\nunit_stream 9 ~/prog unit {tick_lines} < nextest.log",
            script_fn("unit_stream")
        );
        let out = std::process::Command::new("bash")
            .arg("-c")
            .arg(&script)
            .current_dir(d.path())
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        (
            std::fs::read_to_string(d.path().join("prog")).unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }

    fn nextest_log(n: u32) -> String {
        let mut log = format!("    Starting {n} tests across 1 binary\n");
        for i in 1..=n {
            log.push_str(&format!("        PASS [   0.001s] ({i}/{n}) fx t::n{i}\n"));
        }
        log
    }

    #[test_id(t2ob6xc)]
    #[test]
    fn a_red_in_a_logs_second_nextest_run_streams_without_disturbing_the_first_runs_count() {
        let (prog, said) = stream_with_clock(&two_run_log(), 0);
        assert_eq!(prog, format!("2 2 {DAEMON_RED}\n"), "{said}");
        assert!(
            said.contains(&format!("UNIT-TEST {DAEMON_RED} FAIL (6/6)")),
            "{said}"
        );
    }

    #[test_id(t9c4yef)]
    #[test]
    fn on_the_real_clock_a_burst_of_results_is_a_few_writes_and_the_file_ends_on_the_last_count() {
        let (prog, err) = stream_with_clock(&nextest_log(5000), 0);
        assert_eq!(prog.trim(), "5000 5000");
        let writes: u64 = err
            .lines()
            .find(|l| l.contains("PROGRESS-COST"))
            .and_then(|l| l.split_whitespace().find_map(|w| w.strip_prefix("writes=")))
            .unwrap()
            .parse()
            .unwrap();
        assert!((2..100).contains(&writes), "{err}");
    }

    #[test_id(tn7d3qk)]
    #[test]
    fn nextests_starting_line_seeds_the_unit_count_before_any_test_finishes() {
        let (prog, _) = stream_with_clock("    Starting 11240 tests across 80 binaries\n", 0);
        assert_eq!(prog.trim(), "0 11240");
    }

    #[test_id(tgx5r2m)]
    #[test]
    fn the_progress_file_is_written_once_per_clock_tick_and_at_the_end_and_the_cost_is_said() {
        let log = nextest_log(950);
        let (prog, err) = stream_with_clock(&log, 100);
        assert_eq!(
            prog.trim(),
            "950 950",
            "the last count is the file's, though it lands mid-tick"
        );
        let cost = err
            .lines()
            .find(|l| l.starts_with("round-vm: PROGRESS-COST unit "))
            .unwrap_or_else(|| panic!("{err}"));
        let field = |k: &str| {
            cost.split_whitespace()
                .find_map(|w| w.strip_prefix(k))
                .unwrap()
                .parse::<u64>()
                .unwrap()
        };
        assert_eq!(field("lines="), 951);
        assert_eq!(
            field("writes="),
            10 + 1,
            "one per clock tick (ten, the seed in the first) and the final: {cost}"
        );
        field("user_ms=");
        field("sys_ms=");
    }

    #[test_id(tjh8c1v)]
    #[test]
    fn a_pull_without_a_results_leaf_still_carries_both_progress_files() {
        let d = TempDir::new();
        let scratch = d.path().join("scratch");
        let results = d.path().join("results");
        let mut remote = FakeRemote::green();
        remote.files.insert(
            REMOTE_RESULTS,
            vec![
                ("unit-progress", "3 9\n"),
                ("integration-progress", "0 4\n"),
                (PHASE_TIMES, "build 1 - -\n"),
            ],
        );
        let mut tally = PullTally::default();
        stream_pull(&remote, "addr", &scratch, &results, &mut tally);
        assert_eq!(
            std::fs::read_to_string(results.join("unit-progress")).unwrap(),
            "3 9\n"
        );
        assert_eq!(
            std::fs::read_to_string(results.join("integration-progress")).unwrap(),
            "0 4\n"
        );
        assert!(
            results.join(PHASE_TIMES).is_file(),
            "the build's steps are read while it runs"
        );
        assert_eq!((tally.pulls, tally.bytes), (1, 20));
        assert_eq!(
            tally.line(),
            "round-vm: PROGRESS-PULL pulls=1 bytes=20 secs=0"
        );
        let pulled = d.path().join("pulled");
        std::fs::create_dir_all(&pulled).unwrap();
        std::fs::write(pulled.join("unit-progress"), "1 2\n").unwrap();
        std::fs::write(pulled.join("integration-progress"), "0 1\n").unwrap();
        let kept = d.path().join("kept");
        keep_top_files(&pulled, &kept);
        assert!(
            kept.join("unit-progress").is_file() && kept.join("integration-progress").is_file()
        );
    }

    #[test_id(t2uzsml)]
    #[test]
    fn a_unit_test_terminated_at_its_deadline_is_the_named_cause_and_a_failed_test_of_the_red() {
        let (out, json) = red_phase_files(NEXTEST_LOG, "");
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: TIMEOUT test=t::sleeper",
            "{out}"
        );
        assert!(out.contains("failures=2"), "{out}");
        assert!(
            out.lines().any(|l| l == "FAIL fx t::bad")
                && out.lines().any(|l| l == "TIMEOUT fx t::sleeper"),
            "each red names its binary: {out}"
        );
        assert!(
            json.contains(r#""failed":["t::bad","t::sleeper"]"#),
            "{json}"
        );
    }

    fn long_running_log(end: &str) -> String {
        format!("     Running tests/it.rs (target/debug/deps/it-4f09aebfb8c24298)\ntest publish_notice::later_poll has been running for over 60 seconds\n{end}     Running tests/scratch_gate.rs (target/debug/deps/scratch_gate-4cad7cd61100b222)\n")
    }

    const LONG_HUNG: &str = "round-vm: INTEGRATION-TESTS: HUNG guard=cap\npublish_notice::later_poll\ttarget/debug/deps/it-4f09aebfb8c24298\n";

    #[test_id(tz37ks9)]
    #[test]
    fn a_test_over_libtests_threshold_that_then_passed_is_the_named_cause() {
        let (out, json) = red_phase_files(
            &long_running_log("test publish_notice::later_poll ... ok\n"),
            LONG_HUNG,
        );
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: TIMEOUT test=publish_notice::later_poll ran over 60 s, then passed",
            "{out}"
        );
        assert!(
            out.lines()
                .any(|l| l == "FAIL publish_notice::later_poll ran over 60 s, then passed"),
            "{out}"
        );
        assert!(json.contains(r#""long_running":[{"test":"publish_notice::later_poll","over_secs":60,"end":"passed"}]"#), "{json}");
        assert!(
            json.contains(r#""failed":["publish_notice::later_poll"]"#),
            "{json}"
        );
    }

    #[test_id(tscj6uo)]
    #[test]
    fn a_test_over_libtests_threshold_that_failed_or_never_ended_says_so() {
        let (out, json) = red_phase_files(
            &long_running_log("test publish_notice::later_poll ... FAILED\n"),
            LONG_HUNG,
        );
        assert!(
            out.lines()
                .any(|l| l == "FAIL test:it publish_notice::later_poll")
                && !out.lines().any(|l| l.starts_with("TIMEOUT ")),
            "{out}"
        );
        assert!(
            out.lines()
                .any(|l| l == "FAIL publish_notice::later_poll ran over 60 s, then failed"),
            "{out}"
        );
        assert!(
            json.contains(r#""end":"failed""#)
                && json.contains(r#""failed":["publish_notice::later_poll"]"#),
            "{json}"
        );
        let (out, json) = red_phase_files(&long_running_log(""), LONG_HUNG);
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: TIMEOUT test=publish_notice::later_poll ran over 60 s, did not finish",
            "{out}"
        );
        assert!(json.contains(r#""end":"unfinished""#), "{json}");
        assert!(
            out.lines()
                .any(|l| l == "TIMEOUT test:it publish_notice::later_poll"),
            "{out}"
        );
        assert_eq!(
            out.lines()
                .filter(|l| l.split_whitespace().count() == 3 && l.starts_with("TIMEOUT "))
                .count(),
            1,
            "{out}"
        );
    }

    #[test_id(t41q1di)]
    #[test]
    fn a_unit_phase_cargo_could_not_compile_is_a_build_red_naming_the_target() {
        let out = red_phase_out(
            "error: could not compile `widget` (lib test) due to 1 previous error\n",
            "",
        );
        assert_eq!(
            out.lines().next().unwrap(),
            "UNIT-TESTS-RED: BUILD binary=widget",
            "{out}"
        );
    }

    #[test_id(t82cj7d)]
    #[test]
    fn a_unit_phase_with_an_ordinary_failed_test_carries_no_class_line() {
        let out = red_phase_out("test a::b ... FAILED\n", "");
        assert!(out.starts_with("UNIT-TESTS-CAUSE:"), "{out}");
    }

    #[test_id(tqvii6v)]
    #[test]
    fn pruning_the_release_intermediates_keeps_the_executables_the_suites_and_fences_read() {
        let d = TempDir::new();
        let rel = d.path().join("round-work/target/release");
        for sub in ["deps", "build", ".fingerprint", "incremental", "examples"] {
            std::fs::create_dir_all(rel.join(sub)).unwrap();
            std::fs::write(rel.join(sub).join("big.rlib"), vec![0u8; 4096]).unwrap();
        }
        std::fs::write(rel.join("release"), "bin").unwrap();
        std::fs::write(rel.join("spira-lint.d"), "dep info").unwrap();
        let script = format!(
            "set -euo pipefail\n{}\nprune_release_intermediates\n",
            script_fn("prune_release_intermediates")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let mut left: Vec<String> = std::fs::read_dir(&rel)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["release", "spira-lint.d"]);
        let prune = REMOTE_SCRIPT
            .find("\nprune_release_intermediates\n")
            .unwrap();
        assert!(
            REMOTE_SCRIPT.find("release verify \"$rel_sha\"").unwrap() < prune,
            "pruned only once the release is verified"
        );
        assert!(
            prune < REMOTE_SCRIPT.find("disk_report build").unwrap(),
            "the build report sees the pruned tree"
        );
        assert!(prune < REMOTE_SCRIPT.find("testenv --mode parallel").unwrap());
    }

    fn prune_unit_fixture(
        listing: &str,
        files: &[&str],
        links: &[(&str, &str)],
    ) -> (std::process::Output, Vec<String>) {
        let d = TempDir::new();
        let deps = d.path().join("round-work/target/debug/deps");
        std::fs::create_dir_all(&deps).unwrap();
        for f in files {
            std::fs::write(deps.join(f), "0123456789").unwrap();
        }
        for (from, to) in links {
            std::fs::hard_link(
                deps.join(from),
                d.path().join("round-work/target/debug").join(to),
            )
            .unwrap();
        }
        let json = listing.replace(
            "{T}",
            &d.path().join("round-work/target/debug").to_string_lossy(),
        );
        std::fs::write(d.path().join("stub.json"), json).unwrap();
        let script = format!("set -euo pipefail\nunit_cargo() {{ [ \"$1\" = --message-format=json ] && cat \"$HOME/stub.json\"; }}\nunit_bins() {{ :; }}\n{}\nprune_superseded_unit\n", script_fn("prune_superseded_unit"));
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let mut left: Vec<String> = std::fs::read_dir(&deps)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        (out, left)
    }

    const H1: &str = "1111111111111111";
    const H2: &str = "2222222222222222";

    #[test_id(tnl4q2e)]
    #[test]
    fn in_cargos_new_layout_a_superseded_unit_goes_whole_and_build_scripts_and_named_units_stay() {
        let d = TempDir::new();
        let t = d.path().join("round-work/target/debug");
        let put = |rel: String| {
            let at = t.join(&rel);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, "0123456789").unwrap();
        };
        let (h3, h4, h5) = ("3333333333333333", "4444444444444444", "5555555555555555");
        for (pkg, hash, print, out) in [
            ("foo", H1, "dep-lib-foo", "libfoo-1.rlib"),
            ("foo", H2, "dep-lib-foo", "libfoo-2.rlib"),
            ("tool", h3, "dep-bin-tool", "tool"),
            ("foo", h4, "dep-build-script-x", "build_script_build"),
            ("foo", h5, "run-build-script-x", "generated"),
        ] {
            put(format!("build/{pkg}/{hash}/fingerprint/{print}"));
            put(format!("build/{pkg}/{hash}/out/{out}"));
        }
        std::fs::hard_link(t.join(format!("build/tool/{h3}/out/tool")), t.join("tool")).unwrap();
        let listing = format!(
            "{{\"filenames\":[\"{t}/build/foo/{H2}/out/libfoo-2.rlib\"]}}\n{{\"executable\":\"{t}/tool\"}}\n",
            t = t.display()
        );
        std::fs::write(d.path().join("stub.json"), listing).unwrap();
        let script = format!("set -euo pipefail\nunit_cargo() {{ cat \"$HOME/stub.json\"; }}\nunit_bins() {{ :; }}\n{}\nprune_superseded_unit\n", script_fn("prune_superseded_unit"));
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let left = |pkg: &str, hash: &str| t.join(format!("build/{pkg}/{hash}")).exists();
        assert_eq!(
            [
                left("foo", H1),
                left("foo", H2),
                left("tool", h3),
                left("foo", h4),
                left("foo", h5)
            ],
            [false, true, true, true, true]
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("removed 1 superseded files, 10 bytes"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test_id(tnl9d4m)]
    #[test]
    fn in_cargos_new_layout_only_a_compiles_program_without_dep_info_is_dropped() {
        let d = TempDir::new();
        let t = d.path().join("round-work/target/debug/build/p");
        let out = |hash: &str, print: &str, name: &str| {
            let unit = t.join(hash);
            std::fs::create_dir_all(unit.join("fingerprint")).unwrap();
            std::fs::create_dir_all(unit.join("out")).unwrap();
            std::fs::write(unit.join("fingerprint").join(print), "").unwrap();
            testkit::write_exe(unit.join("out").join(name), "x");
            unit.join("out").join(name)
        };
        let lost = out("1111111111111111", "dep-bin-tool", "tool");
        let described = out("2222222222222222", "dep-test-lib-p", "p-2222222222222222");
        std::fs::write(described.with_extension("d"), "").unwrap();
        let scripted = out("3333333333333333", "run-build-script-x", "helper");
        let script = format!(
            "set -euo pipefail\n{}\ndrop_unit_binaries_without_dep_info\n",
            script_fn("drop_unit_binaries_without_dep_info")
        );
        let ran = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        assert_eq!(
            [lost.exists(), described.exists(), scripted.exists()],
            [false, true, true]
        );
    }

    #[test_id(t2bb5ga)]
    #[test]
    fn pruning_the_superseded_unit_artifacts_keeps_the_named_library_its_dep_info_and_a_binary_known_by_hard_link(
    ) {
        let lib = format!("libfoo-{H2}.rlib");
        let old_lib = format!("libfoo-{H1}.rlib");
        let bin = format!("tool-{H2}");
        let old_bin = format!("tool-{H1}");
        let listing = format!(
            "{{\"reason\":\"compiler-artifact\",\"filenames\":[\"{{T}}/deps/{lib}\"],\"executable\":null}}\n{{\"reason\":\"compiler-artifact\",\"filenames\":[\"{{T}}/tool\"],\"executable\":\"{{T}}/tool\"}}\n{{\"reason\":\"build-finished\",\"success\":true}}\n"
        );
        let files = [
            lib.clone(),
            old_lib,
            format!("libfoo-{H2}.d"),
            format!("libfoo-{H1}.d"),
            bin.clone(),
            old_bin,
            "README".to_string(),
        ];
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let (out, left) = prune_unit_fixture(&listing, &refs, &[(&bin, "tool")]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            left,
            ["README".to_string(), format!("libfoo-{H2}.d"), lib, bin]
        );
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("removed 3 superseded files, 30 bytes"),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test_id(t94rm6f)]
    #[test]
    fn pruning_the_superseded_unit_artifacts_deletes_nothing_when_the_list_is_empty_or_cargo_fails()
    {
        let old = format!("libfoo-{H1}.rlib");
        let (out, left) = prune_unit_fixture(
            "{\"reason\":\"build-finished\",\"success\":true}\n",
            &[&old],
            &[],
        );
        assert!(out.status.success());
        assert_eq!(left, std::slice::from_ref(&old));
        assert!(String::from_utf8_lossy(&out.stderr).contains("named no files"));
        let d = TempDir::new();
        std::fs::create_dir_all(d.path().join("round-work/target/debug/deps")).unwrap();
        std::fs::write(
            d.path().join("round-work/target/debug/deps").join(&old),
            "x",
        )
        .unwrap();
        let script = format!(
            "set -euo pipefail\nunit_cargo() {{ return 101; }}\n{}\nprune_superseded_unit\n",
            script_fn("prune_superseded_unit")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "a failed listing does not change the verdict"
        );
        assert!(d
            .path()
            .join("round-work/target/debug/deps")
            .join(&old)
            .exists());
        assert!(String::from_utf8_lossy(&out.stderr).contains("listing failed"));
    }

    #[test_id(tu4goc7)]
    #[test]
    fn the_unit_prune_runs_after_the_build_and_outside_its_clock() {
        let call = REMOTE_SCRIPT.find("\nprune_superseded_unit\n").unwrap();
        assert!(
            REMOTE_SCRIPT
                .find("echo built > \"$unit_build_mark\"")
                .unwrap()
                < call
        );
        assert!(REMOTE_SCRIPT.find("unit_build_secs=$((").unwrap() < call);
    }

    #[test_id(tq7mb2x)]
    #[test]
    fn the_unit_build_builds_every_workspace_binary_so_a_crate_without_tests_still_has_its_program_built(
    ) {
        assert!(
            script_fn("unit_bins").contains("--features integration")
                && script_fn("unit_bins").contains("--workspace --bins"),
            "{}",
            script_fn("unit_bins")
        );
        let no_run = REMOTE_SCRIPT
            .find("if ! unit_cargo > ~/round-unit-build.log")
            .unwrap();
        let bins = REMOTE_SCRIPT
            .find("if ! unit_bins > ~/round-bins-build.log")
            .unwrap();
        let prune = REMOTE_SCRIPT.find("\nprune_superseded_unit\n").unwrap();
        assert!(no_run < bins && bins < prune);
        assert!(script_fn("prune_superseded_unit").contains("unit_bins --message-format=json"));
    }

    #[test_id(tivku49)]
    #[test]
    fn binaries_without_dep_info_are_dropped_before_the_unit_build_that_relinks_them() {
        let drop = REMOTE_SCRIPT
            .find("\ndrop_unit_binaries_without_dep_info\n")
            .unwrap();
        assert!(
            drop < REMOTE_SCRIPT
                .find("if ! unit_cargo > ~/round-unit-build.log")
                .unwrap()
        );
    }

    #[test_id(tykuu6t)]
    #[test]
    fn two_passes_at_different_heads_leave_one_release_and_the_log_names_the_removed() {
        let d = TempDir::new();
        let releases = d.path().join("round-releases");
        let pass = |sha: &str| {
            let dir = releases.join(sha);
            std::fs::create_dir_all(dir.join("bin")).unwrap();
            std::fs::write(dir.join("bin/tool"), "x").unwrap();
            if sha == "aaa" {
                for p in [dir.join("bin/tool"), dir.join("bin"), dir.clone()] {
                    std::fs::set_permissions(
                        &p,
                        std::os::unix::fs::PermissionsExt::from_mode(if p.is_dir() {
                            0o555
                        } else {
                            0o444
                        }),
                    )
                    .unwrap();
                }
            }
            let script = format!(
                "set -euo pipefail\n{}\nprune_other_releases {sha}\n",
                script_fn("prune_other_releases")
            );
            let out = std::process::Command::new("bash")
                .args(["-c", &script])
                .env_clear()
                .env("HOME", d.path())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8(out.stderr).unwrap()
        };
        assert_eq!(pass("aaa"), "");
        let log = pass("bbb");
        let left: Vec<_> = std::fs::read_dir(&releases)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(left, ["bbb"]);
        assert!(
            log.contains("removing superseded release") && log.contains("round-releases/aaa"),
            "{log}"
        );
        let verify = REMOTE_SCRIPT.find("release verify \"$rel_sha\"").unwrap();
        let prune = REMOTE_SCRIPT
            .find("\nprune_other_releases \"$rel_sha\"\n")
            .expect("the round prunes");
        assert!(
            verify < prune && prune < REMOTE_SCRIPT.find("export SPIRA_RELEASE=\"$HOME").unwrap()
        );
    }

    #[test_id(tqqstol)]
    #[test]
    fn the_hosts_disk_peak_is_the_largest_total_or_peak_and_unread_is_none() {
        let text = "round-vm: DISK start total 100 -\nround-vm: DISK build cargo-target 9999 /t\nround-vm: DISK build total 700+unread -\nround-vm: DISK suites peak 500 -\nround-vm: DISK suites total unread -\n";
        assert_eq!(tsd::pass::disk_peak_bytes(text), Some(700));
        assert_eq!(
            tsd::pass::disk_peak_bytes("round-vm: DISK suites peak unread -\n"),
            None
        );
        let d = TempDir::new();
        std::fs::create_dir_all(d.path().join("corpus")).unwrap();
        std::fs::write(d.path().join("corpus").join(DISK_USAGE), text).unwrap();
        assert_eq!(disk_peak(d.path(), 0), Some(700));
        assert_eq!(
            disk_peak(d.path(), u64::MAX / 4),
            None,
            "a file older than the pass is a previous pass's"
        );
    }

    #[test_id(tls2820)]
    #[test]
    fn the_sampler_appends_each_reading_as_a_disk_line_and_keeps_no_peak() {
        let sampler = script_fn("disk_sampler");
        assert!(
            sampler.contains("echo \"round-vm: DISK sample total $now -\" >> \"$disk_out\""),
            "{sampler}"
        );
        assert!(
            sampler.contains("now=unread"),
            "an unreadable tick is unread, never a zero: {sampler}"
        );
        assert!(
            !sampler.contains("peak") && !sampler.contains("disk_growth_file"),
            "the host takes the peak: {sampler}"
        );
        assert!(
            REMOTE_SCRIPT.contains("disk_sampler & disk_sampler_pid=$!"),
            "the sampler runs beside the pass"
        );
        assert!(!REMOTE_SCRIPT.contains("disk-growth"));
        assert!(
            sampler.contains("while kill -0 \"$$\"") && sampler.contains("sleep 5"),
            "the sampler ends with the pass and paces itself: {sampler}"
        );
        assert!(
            sampler.contains("''|*[!0-9]*) now=unread"),
            "a non-number reading is unread: {sampler}"
        );
        let last = script_fn("disk_report_last");
        assert!(
            last.contains("kill \"$disk_sampler_pid\"") && last.contains("disk_report \"$1\""),
            "{last}"
        );
        assert!(!last.contains("peak") && !last.contains("growth"), "{last}");
    }

    #[test_id(tsosahm)]
    #[test]
    fn a_filesystem_df_cannot_read_is_never_a_zero() {
        let func = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("fs_line() {").unwrap()
            ..REMOTE_SCRIPT.find("disk_report start").unwrap()];
        assert!(
            func.contains("''|*[!0-9]*) used=unread"),
            "no number read is unread, not 0"
        );
        assert!(
            func.contains("used=unread"),
            "an unnamed or unreadable filesystem is unread, not 0"
        );
        assert!(!func.contains("used=0"), "no fallback to zero");
    }

    #[test_id(t55ikol)]
    #[test]
    fn the_disk_report_walks_no_directory() {
        let func = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("fs_line() {").unwrap()
            ..REMOTE_SCRIPT.find("disk_report start").unwrap()];
        for walker in ["du ", "find ", "ncdu", "stat -c"] {
            assert!(
                !func.contains(walker),
                "the disk report runs {walker}: {func}"
            );
        }
        assert!(
            !REMOTE_SCRIPT.contains("du -s"),
            "no round step sizes a tree"
        );
        assert!(
            func.contains("df -B1"),
            "the report reads filesystem counters"
        );
    }

    #[test_id(togzlzt)]
    #[test]
    fn the_remote_script_says_whether_the_template_holds_the_rounds_image() {
        let clone = REMOTE_SCRIPT.find("git clone").unwrap();
        let check = clone
            + REMOTE_SCRIPT[clone..]
                .find("ctr_image_id \"localhost/spira-testenv:$tag\"")
                .unwrap();
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(
            clone < check && check < batch,
            "checked after the clone, before testenv starts"
        );
        assert!(REMOTE_SCRIPT.contains("template image: localhost/spira-testenv:$tag present"));
        assert!(
            !REMOTE_SCRIPT.contains("this round builds it"),
            "a round never cold-builds its image"
        );
        assert!(REMOTE_SCRIPT.contains("IMAGE-ABSENT: localhost/spira-testenv:$tag is not on this VM — refusing to cold-build it"));
        let absent = REMOTE_SCRIPT.find("refusing to cold-build it").unwrap();
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(absent < batch, "the refusal precedes the batch");
        assert!(
            REMOTE_SCRIPT[absent..batch].contains("exit 3"),
            "an absent image exits 3 before any batch runs"
        );
    }

    #[test_id(tpbyh6h)]
    #[test]
    fn the_round_builds_once_in_a_clean_tree_with_testenvs_own_flags() {
        assert!(
            !REMOTE_SCRIPT.contains("ln -sfn"),
            "a target symlink dirties the tree and dangles in the container"
        );
        assert!(REMOTE_SCRIPT.contains(&format!(
            "cargo build -j \"$(nproc)\" -q --profile release --workspace {}",
            spira_config::build::one_shot_words("release")
        )));
    }

    #[test_id(tnbgq6o)]
    #[test]
    fn conf_gen_is_warmed_once_before_the_workspace_build_and_the_suite_batch() {
        // sp-xjnzl-2: a fresh clone never carries conf.sh's gitignored generated fragments,
        // so every suite's own conf.sh sourcing would otherwise regenerate them independently
        // the moment the batch goes parallel — warming once, here, means none of them do.
        let clone = REMOTE_SCRIPT.find("git clone").unwrap();
        let warm = REMOTE_SCRIPT.find("bash spira/conf-gen.sh").unwrap();
        let build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(clone < warm && warm < build && build < batch, "conf-gen.sh must be warmed after the clone but before either the workspace build or the suite batch");
        assert!(REMOTE_SCRIPT.contains("bash spira/conf-gen.sh >&2 || true"), "non-fatal: conf.sh's own per-suite self-heal is still the fallback if this one warm attempt fails");
    }

    /// Before the launcher declares SPIRA_RELEASE (the release the round just built), the
    /// script runs only the steps that need no declared release: staging config, validating
    /// it, and building and verifying the release itself, whose children run from the stage.
    #[test_id(t1898rt)]
    #[test]
    fn nothing_before_the_built_release_is_declared_needs_spira_release() {
        let declared = REMOTE_SCRIPT
            .find("export SPIRA_RELEASE=\"$HOME/round-releases/$rel_sha\"")
            .expect("the launcher declares the built release");
        let allowed = [
            "target/release/release config-stage",
            // Lints the tree; reads no release.
            "target/release/gate spawn-tally",
            "target/release/spira-config get",
            "target/release/spira-config validate",
            "target/release/release build",
            "target/release/release verify",
        ];
        let before = &REMOTE_SCRIPT[..declared];
        for (at, _) in before.match_indices("target/release/") {
            let step = &before[at..];
            assert!(
                allowed.iter().any(|a| step.starts_with(a)) || step.starts_with("target/release\""),
                "runs a binary before SPIRA_RELEASE is declared: {}",
                step.lines().next().unwrap_or("")
            );
        }
    }

    #[test_id(t8leb4a)]
    #[test]
    fn the_delta_is_staged_over_the_round_bases_fixture_not_the_merged_trees() {
        let read_base = REMOTE_SCRIPT
            .lines()
            .find(|l| l.starts_with("git -C \"$HOME/round-work\" show origin/base:"))
            .expect("the fixture is read from the base tree");
        let from = REMOTE_SCRIPT.find("export SPIRA_TOML=").unwrap();
        let to = REMOTE_SCRIPT.find("# A layer can name a file").unwrap();
        let d = crate::testutil::TempDir::new();
        let fixture = d.path().join("round-work/spira/testlib");
        std::fs::create_dir_all(&fixture).unwrap();
        std::fs::write(fixture.join("complete.toml"), "merged\n").unwrap();
        let bin = d.path().join("round-work/target/release");
        std::fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(
            bin.join("release"),
            "#!/bin/sh\ncat \"${SPIRA_TOML%%:*}\" >&2\nprintf %s \"$SPIRA_TOML\"\n",
        );
        testkit::write_exe(
            d.path().join("git"),
            "#!/bin/sh\n[ \"$3 $4\" = 'show origin/base:spira/testlib/complete.toml' ] && echo base\n",
        );
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                &format!(
                    "set -euo pipefail\ncd \"$HOME/round-work\"\n{read_base}\n{}",
                    &REMOTE_SCRIPT[from..to]
                ),
            ])
            .env_clear()
            .env("HOME", d.path())
            .env(
                "PATH",
                format!("{}:{}", d.path().display(), testkit::script_path()),
            )
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{err}");
        assert_eq!(err, "base\n", "the first layer config-stage is handed");
    }

    #[test_id(tl3wm54)]
    #[test]
    fn a_config_delta_that_does_not_apply_ends_the_pass_red_not_as_a_harness_fault() {
        let stage = REMOTE_SCRIPT
            .lines()
            .find(|l| l.contains("release config-stage"))
            .expect("the stage line");
        assert!(
            stage.contains("CONFIG-DELTA: RED") && stage.ends_with("exit 4; }"),
            "{stage}"
        );
    }

    #[test_id(tn0yq5e)]
    #[test]
    fn the_remote_script_names_the_tree_files_declared_in_round_reads() {
        let commands: String = REMOTE_SCRIPT
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .map(|l| format!("{l}\n"))
            .collect();
        for used in [
            format!("bash {}", round_reads::CONF_GEN),
            format!("show origin/base:{}", round_reads::FIXTURE),
            format!("{} --around cargo", round_reads::SANDBOX_RUNNER),
        ] {
            assert!(
                commands.contains(&used),
                "no REMOTE_SCRIPT command contains `{used}`, a path round_reads declares"
            );
        }
    }

    #[test_id(t8bs28x)]
    #[test]
    fn the_heads_config_delta_is_staged_before_the_release_build_reads_config() {
        let export = REMOTE_SCRIPT
            .find("export SPIRA_TOML=\"$HOME/round-base-complete.toml:")
            .unwrap();
        let stage = REMOTE_SCRIPT
            .find("release config-stage \"$HOME/round-work\"")
            .expect("the delta must be applied");
        let build = REMOTE_SCRIPT.find("release build").unwrap();
        assert!(export < stage && stage < build);
    }

    #[test_id(tebetuq)]
    #[test]
    fn the_round_validates_the_staged_config_then_builds_and_verifies_the_release_before_any_suite()
    {
        let stage = REMOTE_SCRIPT
            .find("release config-stage \"$HOME/round-work\"")
            .unwrap();
        let validate = REMOTE_SCRIPT
            .find("target/release/spira-config validate")
            .expect("the staged layers are validated by the head's own schema");
        assert!(
            REMOTE_SCRIPT.contains("SPIRA_HOME=\"$HOME/round-work/spira\" SPIRA_TOML=\"$SPIRA_TOML\" target/release/spira-config validate"),
            "the validate step names the head's home: a registry read at run time needs it"
        );
        let build = REMOTE_SCRIPT.find("target/release/release build").unwrap();
        let verify = REMOTE_SCRIPT
            .find("target/release/release verify \"$rel_sha\" --no-pre-activate")
            .expect("the built release is verified");
        let tenv = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(stage < validate && validate < build && build < verify && verify < tenv);
        for step in ["config", "build", "verify"] {
            assert!(
                REMOTE_SCRIPT.contains(&format!("release_red \"{step}\"")),
                "{step} failure is a named red"
            );
        }
        assert!(REMOTE_SCRIPT.contains("RELEASE-VERIFY: RED at $1"));
        assert!(REMOTE_SCRIPT.contains("~/round-release.err >&2\n    exit 4"));
    }

    fn release_refusal(rc: i32, err: &str) -> (Option<i32>, String) {
        let d = TempDir::new();
        std::fs::write(d.path().join("round-release.err"), err).unwrap();
        let script = format!(
            "{}\n{}\nrelease_host_conflict build {rc}; release_red build",
            script_fn("release_host_conflict"),
            script_fn("release_red")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }

    #[test_id(tn3ur8x)]
    #[test]
    fn a_release_refused_by_the_hosts_own_executable_ends_unjudged_naming_the_host_path() {
        let (code, err) = release_refusal(
            round_codes::RELEASE_HOST_CONFLICT,
            "release: x is refused: bin/round-vm shadows /usr/local/bin/round-vm\n",
        );
        assert_eq!(code, Some(round_codes::RELEASE_HOST_CONFLICT), "{err}");
        assert!(err.contains("usr/local/bin/round-vm"), "{err}");
        assert!(err.contains("the host's"), "{err}");
        assert!(!err.contains("RELEASE-VERIFY: RED"), "{err}");
    }

    #[test_id(t7qk2dm)]
    #[test]
    fn a_release_refused_for_the_candidates_own_fault_is_still_red_at_exit_4() {
        for rc in [1, 2, 75] {
            let (code, err) =
                release_refusal(rc, "release: bin/node shadows /usr/local/bin/node\n");
            assert_eq!(code, Some(4), "rc {rc}: {err}");
            assert!(err.contains("RELEASE-VERIFY: RED at build"), "{err}");
        }
    }

    #[test_id(tp9w5hs)]
    #[test]
    fn the_script_reads_the_host_conflict_exit_and_the_image_record_the_recipe_writes() {
        assert!(REMOTE_SCRIPT.contains(&format!(
            "[ \"$2\" = {} ] || return 0",
            round_codes::RELEASE_HOST_CONFLICT
        )));
        assert_eq!(exit_for_remote(round_codes::RELEASE_HOST_CONFLICT), 83);
        let record = format!("{}/spira-round-image-entries", system_paths::ETC);
        assert!(REMOTE_SCRIPT.contains(&format!("image_entries={record}")));
        assert!(include_str!("../ami-setup.sh").contains(&format!("> {record}")));
        for step in ["build", "verify"] {
            assert!(REMOTE_SCRIPT.contains(&format!(
                "release_host_conflict {step} $?; release_red \"{step}\""
            )));
        }
    }

    #[test_id(tfhywcs)]
    #[test]
    fn a_release_red_names_every_undeclared_key_past_its_line_cap() {
        let d = TempDir::new();
        let lines: String = (1..=30)
            .map(|i| format!("warning: w{i}\n"))
            .chain((1..=30).map(|i| format!("K{i} is not declared\n")))
            .collect();
        std::fs::write(d.path().join("round-release.err"), lines).unwrap();
        let script = format!("{}\nrelease_red config", script_fn("release_red"));
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(4), "{err}");
        assert!(
            (1..=30).all(|i| err.contains(&format!("K{i} is not declared"))),
            "{err}"
        );
        assert!(
            err.contains("w20\n") && !err.contains("w21\n"),
            "other lines stay capped: {err}"
        );
    }

    #[test_id(t4544na)]
    #[test]
    fn the_staged_release_is_the_registry_home_before_the_first_command_that_reads_config() {
        let home = REMOTE_SCRIPT
            .find("export SPIRA_HOME=\"$SPIRA_RELEASE/spira\"")
            .expect("the launcher exports the staged release's registry home");
        let declared = REMOTE_SCRIPT
            .find("export SPIRA_RELEASE=\"$HOME/round-releases/$rel_sha\"")
            .unwrap();
        assert!(declared < home && home < REMOTE_SCRIPT.find("testenv container tag").unwrap());
        assert!(
            REMOTE_SCRIPT.contains("export SPIRA_HOME=%q"),
            "the attribution reruns source it from the launcher env"
        );
    }

    #[test_id(tn59tbc)]
    #[test]
    fn a_host_round_computes_its_image_tag_without_the_schedulers_registry_home() {
        let unset = REMOTE_SCRIPT
            .lines()
            .position(|l| l == "unset SPIRA_HOME")
            .expect("the script starts without an inherited registry home");
        assert!(unset <= 1, "before any command runs");
        let prelude: String = REMOTE_SCRIPT
            .lines()
            .take(unset + 1)
            .collect::<Vec<_>>()
            .join("\n");
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                &format!("{prelude}\nprintf %s \"${{SPIRA_HOME-unset}}\""),
            ])
            .env_clear()
            .env("SPIRA_HOME", "active/release/spira")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "unset",
            "positive control: the caller's value is gone"
        );
    }

    #[test_id(tqj0cgk)]
    #[test]
    fn the_vm_is_a_launcher_release_path_set_outright_before_any_harness_script() {
        let build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        let stage = REMOTE_SCRIPT.find("release build").unwrap();
        let path = REMOTE_SCRIPT
            .find("export PATH=\"$SPIRA_RELEASE/bin:$SPIRA_RELEASE/spira:")
            .unwrap();
        let first_script = REMOTE_SCRIPT.find("testenv container tag").unwrap();
        let tenv = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(build < stage && stage < path && path < first_script && path < tenv);
        assert!(REMOTE_SCRIPT.contains("export SPIRA_RELEASE=\"$HOME/round-releases/$rel_sha\""));
        // A release is not a checkout: testenv run from it names the repo by SPIRA_REPO, or
        // it cannot resolve the base ref (the first proof round: VERDICT FAULT reason=base-ref).
        assert!(REMOTE_SCRIPT.contains("export SPIRA_REPO=\"$HOME/round-work\""));
        assert!(REMOTE_SCRIPT.contains("export SPIRA_REPO=%q"));
        assert!(
            REMOTE_SCRIPT.contains("\"$SPIRA_RELEASE/bin/spira-config\""),
            "positive control on what PATH resolves"
        );
        assert!(
            !REMOTE_SCRIPT.contains(":$PATH"),
            "PATH is set outright, never appended to"
        );
        assert!(
            !REMOTE_SCRIPT.contains("cargo run"),
            "testenv runs from the staged release by name"
        );
        assert!(REMOTE_SCRIPT.contains(LAUNCHER_ENV));
        assert!(
            REMOTE_SCRIPT.contains("exit 4"),
            "a failed workspace build is testenv's build-failure code"
        );
    }

    #[test_id(te58ial)]
    #[test]
    fn host_preflight_finds_cargo_under_the_configured_cache_home_not_home() {
        let cargo = REMOTE_SCRIPT
            .find("export PATH=\"${cache_home:-$HOME/.cargo}/bin:")
            .expect("PATH is built from the configured cache home");
        let check = REMOTE_SCRIPT.find("command -v cargo").unwrap();
        assert!(cargo < check, "the lookup follows the PATH it is judged by");
    }

    #[test_id(t5ndard)]
    #[test]
    fn preflight_refuses_an_absent_image_before_any_checkout_or_build() {
        let fit = REMOTE_SCRIPT.find("ctr_fit || exit 2").unwrap();
        let image = REMOTE_SCRIPT
            .find("! ctr_image_id \"localhost/spira-testenv:$want_tag\"")
            .unwrap();
        let absent = REMOTE_SCRIPT
            .find("IMAGE-ABSENT: localhost/spira-testenv:$want_tag")
            .unwrap();
        let checkout = REMOTE_SCRIPT.find("phase checkout").unwrap();
        assert!(fit < image && image < absent && absent < checkout);
        assert!(REMOTE_SCRIPT[absent..checkout].contains("exit 3"));
    }

    #[test_id(twkom2x)]
    #[test]
    fn preflight_passes_a_present_image_on_to_the_checkout() {
        let init = REMOTE_SCRIPT.find("ctr_init || exit 2").unwrap();
        let checkout = REMOTE_SCRIPT.find("phase checkout").unwrap();
        assert!(init < checkout);
        assert!(
            REMOTE_SCRIPT.contains("if [ -n \"$want_tag\" ]; then ctr_fit || exit 2; fi"),
            "an empty tag skips the image check"
        );
    }

    #[test_id(tm4rk2e)]
    #[test]
    fn the_round_takes_sccache_from_its_spira_env_not_the_cargo_home() {
        let from = REMOTE_SCRIPT.find("\nexport RUSTC_WRAPPER=").unwrap();
        let to = from + REMOTE_SCRIPT[from..].find("\nfi\n").unwrap() + 4;
        let d = TempDir::new();
        let bin = d.path().join("spira-env/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(d.path().join("cargo/bin")).unwrap();
        testkit::write_exe(bin.join("sccache"), "#!/bin/sh\n");
        let run = format!("{}printf %s \"$RUSTC_WRAPPER\"", &REMOTE_SCRIPT[from..to]);
        let out = std::process::Command::new("bash")
            .args(["-c", &run])
            .env("HOME", d.path())
            .env("CARGO_HOME", d.path().join("cargo"))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            bin.join("sccache").to_string_lossy()
        );
    }

    #[test_id(tfo7k67)]
    #[test]
    fn an_early_preflight_exit_leaves_a_runner_output_to_pull() {
        let truncate = REMOTE_SCRIPT.find(": > ~/round-runner.out").unwrap();
        let init = REMOTE_SCRIPT.find("ctr_init || exit 2").unwrap();
        assert!(
            truncate < init,
            "the host's pull must find a runner output for any early exit"
        );
    }

    #[test_id(txskxax)]
    #[test]
    fn a_missing_toolchain_is_one_named_line_and_exit_127() {
        assert!(REMOTE_SCRIPT.contains("cargo not found on PATH ($PATH)"));
        assert!(REMOTE_SCRIPT.contains("is missing a Rust toolchain\" >&2\n    exit 127"));
    }

    #[test_id(trhyi9s)]
    #[test]
    fn the_spira_env_flake_ref_never_names_the_work_tree_so_the_store_gains_no_copy_of_it() {
        let line = REMOTE_SCRIPT
            .lines()
            .find(|l| l.starts_with("flake_ref="))
            .expect("flake_ref is set");
        assert!(
            !line.contains("round-work"),
            "a path: ref to the work tree copies target/ into the store: {line}"
        );
        assert!(
            REMOTE_SCRIPT.contains("env_flake=\"$HOME/spira-env-flake\"\n"),
            "the staging dir is not the work tree"
        );
        let stage = REMOTE_SCRIPT
            .find("cp ~/round-work/flake.nix ~/round-work/flake.lock \"$env_flake/\"")
            .expect("both flake files are staged");
        assert!(
            stage < REMOTE_SCRIPT.find("flake_ref=").unwrap()
                && stage < REMOTE_SCRIPT.find("build_env()").unwrap()
        );
        assert!(
            REMOTE_SCRIPT[stage..].contains("cannot stage flake.nix")
                && REMOTE_SCRIPT[stage..].find("cannot stage").unwrap()
                    < REMOTE_SCRIPT[stage..].find("build_env()").unwrap(),
            "a failed staging stops the round"
        );
    }

    #[test_id(t4j5c45)]
    #[test]
    fn the_round_runs_with_spira_env_from_its_own_tree_first_in_path() {
        let build = REMOTE_SCRIPT
            .find("flake_ref=\"path:$env_flake#spira-env\"")
            .expect("spira-env is built from the round's own flake files");
        let path = REMOTE_SCRIPT
            .find("export PATH=\"$HOME/spira-env/bin:")
            .expect("spira-env/bin first");
        let first_build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        assert!(build < path && path < first_build);
        assert!(
            REMOTE_SCRIPT.contains("round-vm: spira-env $env_path"),
            "the log prints the store path and versions"
        );
        assert!(
            REMOTE_SCRIPT.contains("PATH=\"$HOME/spira-env/bin:$CARGO_HOME/bin:"),
            "unit tests see it too"
        );
        assert!(
            REMOTE_SCRIPT.contains("$SPIRA_RELEASE/spira:$HOME/spira-env/bin:"),
            "the launcher PATH keeps it"
        );
    }

    #[test_id(tcs5scr)]
    #[test]
    fn every_cargo_call_of_a_pass_uses_the_port_it_claimed_and_exit_stops_only_that_server() {
        for fixed in ["=4231", "=4226", ":-4226"] {
            assert!(
                !REMOTE_SCRIPT.contains(&format!("SCCACHE_SERVER_PORT{fixed}")),
                "{fixed}"
            );
        }
        let begin = REMOTE_SCRIPT.find("if ! sccache_begin; then").unwrap();
        let build = REMOTE_SCRIPT.find("cargo build -j").unwrap();
        assert!(begin < build);
        let exit = REMOTE_SCRIPT.find("round_exit() {").unwrap();
        assert!(REMOTE_SCRIPT[exit..].contains("    sccache_end\n"));
        let launcher = line_of_script("> ~/round-launcher.env");
        assert!(launcher.contains("export SCCACHE_SERVER_PORT=%q"));
        assert!(launcher.contains("\"${SCCACHE_SERVER_PORT:-}\""));
        assert!(unit_env_words!().contains("SCCACHE_SERVER_PORT=\"${SCCACHE_SERVER_PORT:-}\""));
    }

    fn line_of_script(needle: &str) -> &'static str {
        REMOTE_SCRIPT.lines().find(|l| l.contains(needle)).unwrap()
    }

    #[test_id(tdoa5ht)]
    #[test]
    fn the_round_s_build_shares_the_hosts_own_cache_not_a_vm_local_one() {
        // sp-xjnzl: CARGO_HOME, RUSTC_WRAPPER and the webdav endpoint must all be set
        // BEFORE the launcher's first `cargo build` — that build, not just testenv's
        // in-place one, is the one the original fault actually hit.
        let cache_home = REMOTE_SCRIPT.find("export CARGO_HOME=\"$cache_home\"").expect("CARGO_HOME comes from the operator's own env (cache_home), never a hardcoded literal — a literal names one operator's box");
        let wrapper = REMOTE_SCRIPT
            .find("\nexport RUSTC_WRAPPER=")
            .expect("RUSTC_WRAPPER set outright, by absolute path");
        let endpoint = REMOTE_SCRIPT.find("export SCCACHE_WEBDAV_ENDPOINT=\"http://${host_addr}:9431\"").expect("the webdav endpoint reuses the VM's own host_addr, the same address the mirror already uses");
        let build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        assert!(
            cache_home < build && wrapper < build && endpoint < build,
            "the cache must be wired up before the first build, not just before testenv's"
        );
        // The VM's PATH must still find cargo/rustc (the pre-existing $HOME/.cargo/bin,
        // rustup's own shims) AND CARGO_HOME/bin (the round's toolchain) —
        // neither replaces the other.
        assert!(REMOTE_SCRIPT.contains("$CARGO_HOME/bin:$HOME/.cargo/bin:"));
        assert!(!REMOTE_SCRIPT.contains("/home/"), "no literal home directory — cache_home is an operator-supplied argument, not a hardcoded path");
    }

    #[test_id(tr5vbkc)]
    #[test]
    fn a_proxmox_vm_keeps_the_templates_cache_home() {
        assert_eq!(
            job_cache_home(false, Some("tmpl/.cargo"), Some("vol/cargo"), Some("me")),
            Some("tmpl/.cargo".to_string())
        );
        assert_eq!(
            job_cache_home(true, Some("tmpl/.cargo"), None, Some("me")),
            Some("tmpl/.cargo".to_string())
        );
        assert_eq!(
            job_cache_home(true, None, None, Some("me")),
            Some("me/.cargo".to_string())
        );
    }

    #[test_id(tsvz6nz)]
    #[test]
    fn a_host_round_gets_the_configured_cargo_home() {
        assert_eq!(
            job_cache_home(true, Some("tmpl/.cargo"), Some("vol/cargo"), None),
            Some("vol/cargo".to_string())
        );
        assert_eq!(
            job_cache_home(true, None, Some("vol/cargo"), None),
            Some("vol/cargo".to_string())
        );
        let export = REMOTE_SCRIPT
            .find("export CARGO_HOME=\"$cache_home\"")
            .unwrap();
        let mkdir = REMOTE_SCRIPT
            .find("mkdir -p \"$CARGO_HOME/bin\"")
            .expect("a fresh cargo home needs its bin before the toolchain links into it");
        assert!(export < mkdir);
    }

    #[test_id(t3ceaq8)]
    #[test]
    fn a_round_sent_no_cache_home_reads_the_images_record_before_building() {
        let at = REMOTE_SCRIPT
            .find(&format!("{}/spira-round-ami.env", system_paths::ETC))
            .expect("the script reads the image's own record");
        let build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        let guard = REMOTE_SCRIPT
            .find("sccache is missing from the round's spira-env")
            .expect("a missing sccache is named before the build");
        assert!(at < guard && guard < build);
    }

    #[test_id(txeb0qy)]
    #[test]
    fn the_warm_target_is_cleared_when_the_rustc_that_built_it_differs() {
        let install = REMOTE_SCRIPT
            .find("rustup toolchain install \"$toolchain\"")
            .unwrap();
        let stamp = REMOTE_SCRIPT
            .find("rustc -vV")
            .expect("identifies the active rustc");
        let clear = REMOTE_SCRIPT
            .find("warm target was built by another rustc")
            .expect("clears a foreign target");
        let build = REMOTE_SCRIPT.find("cargo build").unwrap_or(usize::MAX);
        assert!(install < stamp && stamp < clear && clear < build);
        assert!(REMOTE_SCRIPT.contains("target/.rustc-id"));
    }

    #[test_id(ti483fr)]
    #[test]
    fn a_round_installs_its_trees_toolchain_when_the_image_differs() {
        let home = REMOTE_SCRIPT
            .find("export CARGO_HOME=\"$cache_home\"")
            .unwrap();
        let install = REMOTE_SCRIPT
            .find("rustup toolchain install \"$toolchain\"")
            .expect("installs the round's toolchain");
        let relink = REMOTE_SCRIPT
            .find("ln -sf \"$b\" \"$CARGO_HOME/bin/${b##*/}\"")
            .expect("relinks cargo/rustc");
        assert!(home < install && install < relink);
        assert!(REMOTE_SCRIPT.contains("installed at round time; the image has"));
    }

    #[test_id(tnmuykb)]
    #[test]
    fn every_toolchain_install_carries_the_components_the_tree_declares() {
        let template = include_str!("template.sh");
        let block = |from: &str, to: &str| {
            let a = template.find(from).unwrap();
            &template[a..a + template[a..].find(to).unwrap()]
        };
        let installs = [
            ("run.rs", REMOTE_SCRIPT, true),
            (
                "template.sh toolchain",
                block("# toolchain-begin", "# toolchain-end"),
                true,
            ),
            (
                "template.sh default",
                block("# default-begin", "# default-end"),
                false,
            ),
        ];
        for (name, script, skips) in installs {
            assert!(
                script.contains(
                    "for c in $components; do component_args+=(--component \"$c\"); done"
                ),
                "{name}: the components come from the declared list"
            );
            assert!(
                script.contains("rustup toolchain install \"$toolchain\" --profile minimal \"${component_args[@]}\" --no-self-update"),
                "{name}"
            );
            if skips {
                assert!(
                    script.contains("[ \"$have\" != \"$toolchain\" ] || [ -n \"$lacks\" ]"),
                    "{name}: a right rustc with a missing component installs"
                );
                assert!(
                    script.contains("if command -v rustup >/dev/null 2>&1; then\n    if installed=\"$(RUSTUP_HOME=\"$CARGO_HOME/rustup\" rustup component list --installed --toolchain \"$toolchain\" 2>/dev/null)\"; then"),
                    "{name}: only a rustup that is there is asked what the toolchain has, and its failure is not read as an answer"
                );
                assert!(
                    script.contains("grep -qxF -e \"$c\" -e \"$c-$host\" || lacks="),
                    "{name}: a listed name is the declared one or it plus the host triple, never a substring"
                );
            }
        }
        for (name, script) in [("run.rs", REMOTE_SCRIPT), ("template.sh", template)] {
            for gone in [
                "--component clippy",
                "--component rustfmt",
                "cargo-clippy",
                "cargo-fmt",
            ] {
                assert!(!script.contains(gone), "{name} names {gone}");
            }
        }
        assert!(REMOTE_SCRIPT.contains("components=\"${29:-}\""));
        assert!(template.contains("components=\"${5:-}\""));
        assert!(include_str!("../ami-setup.sh").contains("\"${SPIRA_TEMPLATE_COMPONENTS:-}\" < "));

        let workspace = crate::recipe::INPUTS
            .iter()
            .find(|(n, _)| *n == "rust-toolchain.toml")
            .unwrap()
            .1;
        let fixture = "[toolchain]\nchannel = \"1.2.3\"\ncomponents = [\"clippy\", \"rustfmt\", \"rust-src\"]\n";
        let tmp = testkit::TempDir::new("components");
        for (text, want) in [
            (workspace, "clippy rustfmt"),
            (fixture, "clippy rustfmt rust-src"),
        ] {
            std::fs::write(tmp.path().join("rust-toolchain.toml"), text).unwrap();
            let components = crate::recipe::tree_components(tmp.path());
            assert_eq!(components.join(" "), want);
            let mut job = sample_job();
            job.components = components.clone();
            assert_eq!(
                remote_args(&job)[28],
                want,
                "the round's script reads it as $29"
            );
            let c =
                crate::template::setup_command("w", "h", "1.2.3", "c", "s", &components.join(" "));
            assert!(
                c.contains(&format!("SPIRA_TEMPLATE_COMPONENTS='{want}'")),
                "{c}"
            );
        }
    }

    #[test_id(tosn1w4)]
    #[test]
    fn the_round_tree_is_fetched_into_a_kept_tree_and_only_cloned_when_that_fails() {
        let fetch = REMOTE_SCRIPT
            .find("fetch --quiet --prune origin")
            .expect("fetches into the kept tree");
        let reset = REMOTE_SCRIPT.find("&& checkout_round").unwrap();
        assert!(
            REMOTE_SCRIPT.contains("checkout --quiet --force -B round FETCH_HEAD"),
            "testenv runs the branch `round`; a detached HEAD leaves it on the image's old commit"
        );
        assert!(
            !REMOTE_SCRIPT.contains("origin/HEAD"),
            "the mirror's HEAD is shared and never read"
        );
        let clean = REMOTE_SCRIPT
            .find("clean --quiet -fdx -e /target")
            .expect("the clean spares the warm target");
        let clone = REMOTE_SCRIPT.find("git clone").unwrap();
        assert!(fetch < reset && reset < clean && clean < clone);
        assert!(
            !REMOTE_SCRIPT.contains("rm -rf ~/round-work ~/round-bins"),
            "the tree, and its target, is not deleted up front"
        );
    }

    #[test_id(tb17apa)]
    #[test]
    fn the_unit_test_binaries_compile_in_the_build_phase_and_the_run_is_the_same_command() {
        let build = REMOTE_SCRIPT
            .find("cargo build -j \"$(nproc)\" -q --profile release --workspace")
            .unwrap();
        let no_run = REMOTE_SCRIPT
            .find("unit_cargo > ~/round-unit-build.log")
            .unwrap();
        let suites = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        let run = REMOTE_SCRIPT
            .find("unit_nextest > ~/round-unit-tests.log")
            .unwrap();
        assert!(
            build < no_run && no_run < suites && no_run < run,
            "the compile precedes the suites and the run"
        );
        let body = script_fn("unit_cargo");
        assert!(
            body.contains(&format!(
                "unit_env {}",
                spira_config::unit_tier::build_words(Some("dev"), "--workspace")
            )),
            "{body}"
        );
        for gone in ["llvm-cov", "unit_cov", "COVERAGE:", "profraw"] {
            assert!(
                !REMOTE_SCRIPT.contains(gone),
                "the round script carries no line-coverage step ({gone})"
            );
        }
        assert_eq!(
            REMOTE_SCRIPT.matches("        cargo \"$@\"\n").count(),
            1,
            "one definition of the cargo environment, shared by compile and both runs"
        );
    }

    #[test_id(t7qpg7i)]
    #[test]
    fn a_killed_unit_run_saves_its_cause_and_its_last_output() {
        let f = REMOTE_SCRIPT
            .find("cause=\"killed by signal")
            .expect("the cause");
        let tail = &REMOTE_SCRIPT[f..];
        assert!(
            tail.contains("killed by signal") && tail.contains("${secs}s"),
            "{tail}"
        );
        assert!(
            tail.contains("tail -100 \"$log\""),
            "the saved output ends with the log's own tail"
        );
        assert!(
            !REMOTE_SCRIPT.contains("^test result:' ~/round-unit-tests.log | head"),
            "passing binaries no longer fill the head"
        );
    }

    #[test_id(t0naa0l)]
    #[test]
    fn a_unit_run_the_cap_guard_killed_still_makes_the_round_red() {
        assert!(REMOTE_SCRIPT
            .contains("[ ! -s \"$unit_hung\" ] || [ \"$unit_rc\" -ne 0 ] || unit_rc=1"));
        assert!(
            REMOTE_SCRIPT.contains("binary=${running:-none-started}; killed"),
            "the post-guard kill names the binary running"
        );
    }

    #[test_id(tokqkia)]
    #[test]
    fn the_unit_tier_alone_runs_under_a_per_test_deadline_read_from_config_and_the_rest_is_unchanged(
    ) {
        let cfg = REMOTE_SCRIPT
            .find("spira-config get spira.unit_test_deadline_secs")
            .unwrap();
        let run = REMOTE_SCRIPT
            .find("unit_nextest > ~/round-unit-tests.log 2>&1 &")
            .unwrap();
        assert!(
            cfg < run
                && REMOTE_SCRIPT.contains("spira-config get spira.unit_test_deadline_periods")
        );
        let round = script_fn("write_round_nextest_config");
        for key in [
            "spira.integration_test_deadline_secs",
            "spira.integration_test_deadline_periods",
        ] {
            assert!(
                round.contains(&format!("spira-config get {key}")),
                "{round}"
            );
        }
        let call = REMOTE_SCRIPT[..run]
            .rfind("\nwrite_round_nextest_config\n")
            .expect("the keys are read before unit_nextest runs");
        assert!(call < run);
        assert!(round.contains("write_unit_nextest_config \"$secs\" \"$periods\" \"$tsecs\" \"$tperiods\" \"$HOME/round-nextest.toml\""));
        let body = script_fn("unit_nextest");
        let words = spira_config::unit_tier::unit_words(
            "\"$HOME/round-nextest.toml\"",
            Some("dev"),
            "--workspace",
            None,
        );
        assert!(
            body.contains(&format!("test_env {words}")),
            "the definition's words: {body}"
        );
        assert!(body.contains("--cargo-profile dev --features integration --config profile.dev.incremental=false --workspace"), "same profile and flags as the compile: {body}");
        let cfg = REMOTE_SCRIPT
            .split("write_unit_nextest_config() {")
            .nth(1)
            .and_then(|a| a.split("\n}\n").next())
            .unwrap();
        assert!(
            cfg.contains(spira_config::unit_tier_config_printf!()),
            "{cfg}"
        );
        assert!(
            !body.contains("nice"),
            "no niceness: the unit tier's wall is what it is today"
        );
        let integ = script_fn("integ_cargo");
        assert!(
            integ.contains(&spira_config::unit_tier::integration_words(
                "\"$HOME/round-nextest.toml\"",
                Some("dev"),
                "--workspace",
                None
            )),
            "the integration tier runs under the same deadline: {integ}"
        );
        assert!(
            !REMOTE_SCRIPT.contains("unit_hang_watch"),
            "nextest terminates the test; no watcher kills the binary"
        );
    }

    fn results_with_unit_timings(age_secs: u64) -> (TempDir, u64) {
        let dir = TempDir::new();
        let path = dir.path().join(UNIT_TIMINGS);
        let log = "        PASS [   2.000s] ( 1/2) gate a::t\n        FAIL [   9.500s] ( 2/2) queue b::u\n     Summary [  9.600s] 2 tests run: 1 passed, 1 failed, 0 skipped\n";
        fs::write(&path, spira_config::unit_tier::render(41, 73, log)).unwrap();
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - 100;
        let at = std::time::UNIX_EPOCH + Duration::from_secs(started + 50 - age_secs);
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(at)
            .unwrap();
        (dir, started)
    }

    #[test_id(tc72857)]
    #[test]
    fn a_fresh_unit_timings_file_fills_the_passs_four_unit_fields() {
        let (dir, started) = results_with_unit_timings(0);
        let u = unit_timings(dir.path(), started);
        assert_eq!((u.build_secs, u.run_secs, u.timings.tests), (41, 73, 2));
        let r = with_unit_timings(green_pass("b", "", &[]), &u);
        assert_eq!(
            (
                r.unit_build_secs,
                r.unit_run_secs,
                r.unit_tests,
                r.unit_slowest.as_str()
            ),
            (41, 73, 2, "queue/b::u:9.5,gate/a::t:2")
        );
    }

    #[test_id(todgqvh)]
    #[test]
    fn a_unit_timings_file_older_than_the_pass_is_not_counted() {
        let (dir, started) = results_with_unit_timings(10_000);
        assert_eq!(unit_timings(dir.path(), started), Default::default());
        let r = with_unit_timings(green_pass("b", "", &[]), &unit_timings(dir.path(), started));
        assert_eq!(
            (
                r.unit_build_secs,
                r.unit_run_secs,
                r.unit_tests,
                r.unit_slowest.as_str()
            ),
            (0, 0, 0, "")
        );
        assert_eq!(
            unit_timings(&dir.path().join("none"), started),
            Default::default()
        );
    }

    /// `app` depends on `lib`; the metadata is cargo's own shape, cut to what the reader reads.
    const METADATA: &str = r#"{"workspace_root":"/w","workspace_members":["a","l"],"packages":[
        {"id":"a","name":"app","manifest_path":"/w/app/Cargo.toml","dependencies":[{"path":"/w/lib"}],"targets":[{"kind":["lib"],"name":"app"}]},
        {"id":"l","name":"lib","manifest_path":"/w/lib/Cargo.toml","dependencies":[],"targets":[{"kind":["lib"],"name":"lib"}]}]}"#;
    const TREES: &str = "040000 tree aaa\tapp\n040000 tree bbb\tlib\n100644 blob ccc\tCargo.lock\n";

    /// A pass's pulled results: three unit tests, two integration tests, and what they are hashed from.
    fn results_with_test_timings() -> (TempDir, u64) {
        let dir = TempDir::new();
        let unit = "load1 1.5\n        PASS [   0.250s] (1/3) app a::t0aaaaa\n        FAIL [   1.000s] (2/3) lib b\n     TIMEOUT [  60.000s] (3/3) lib c\n     Summary [  61.000s] 3 tests run: 1 passed, 2 failed, 0 skipped\n        FAIL [   1.000s] (2/3) lib b\n";
        let integration = "load1 7.25\n        PASS [   2.000s] (1/2) app::it d\n        PASS [   3.000s] (2/2) lib::it e\n     Summary [   5.000s] 2 tests run: 2 passed, 0 skipped\n";
        for (name, text) in [
            (UNIT_TIMINGS, spira_config::unit_tier::render(1, 61, unit)),
            (
                INTEGRATION_TIMINGS,
                spira_config::unit_tier::render(0, 5, integration),
            ),
        ] {
            fs::write(dir.path().join(name), text).unwrap();
        }
        fs::write(dir.path().join(WORKSPACE_METADATA), METADATA).unwrap();
        fs::write(dir.path().join(WORKSPACE_TREES), TREES).unwrap();
        fs::write(dir.path().join("batch.meta"), "key=k\ntree=29518c0d\n").unwrap();
        let leaf = dir.path().join("KEY");
        fs::create_dir(&leaf).unwrap();
        fs::write(leaf.join("a.sh.result"), "ok 1 2 - - - 0\n").unwrap();
        fs::write(
            leaf.join("results.jsonl"),
            "{\"suite\":\"a.sh\",\"case\":\"x\",\"status\":\"pass\",\"seconds\":2}\n{\"suite\":\"a.sh\",\"case\":\"y\",\"status\":\"fail\",\"seconds\":0.5}\n",
        )
        .unwrap();
        let started = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - 100;
        (dir, started)
    }

    fn green_pass(batch: &str, instance_type: &str, members: &[&str]) -> tsd::pass::PassRecord {
        let row = serde_json::json!({"repo": "r", "batch": batch, "pass": "1", "members": members, "instance_type": instance_type, "where": "proxmox", "cause": "green", "capacity_wait_s": 0, "boot_s": 0, "build_s": 0, "suites_s": 0});
        tsd::pass::PassRecord::from_row(&row).unwrap()
    }

    fn pass_of_two_members() -> tsd::pass::PassRecord {
        green_pass("round-9", "c7i.8xlarge", &["sp-a", "sp-b"])
    }

    fn text_of(e: &spira_otel::fixture::Event, key: &str) -> String {
        match e.attr(key) {
            Some(spira_otel::logs::Attr::Str(s)) => s.clone(),
            other => panic!("{key}: {other:?}"),
        }
    }

    #[test_id(t8zeopa)]
    #[test]
    fn every_unit_and_integration_test_of_a_pass_is_one_test_result_record() {
        use spira_otel::logs::Attr;
        let (dir, started) = results_with_test_timings();
        let fake = spira_otel::fixture::Collector::start();
        emit_test_results(
            fake.addr(),
            dir.path(),
            started,
            None,
            &pass_of_two_members(),
        );
        let member = |name: &str, deps: &[&str]| spira_config::input_hash::Member {
            name: name.into(),
            dir: name.into(),
            deps: deps.iter().map(|d| d.to_string()).collect(),
            build_deps: deps.iter().map(|d| d.to_string()).collect(),
            test_bins: vec![],
        };
        let hashes = spira_config::input_hash::input_hashes(
            &[member("app", &["lib"]), member("lib", &[])],
            TREES,
        );
        assert_ne!(
            hashes["app"], hashes["lib"],
            "positive control: the two crates hash apart"
        );
        let got: Vec<_> = fake
            .events()
            .into_iter()
            .filter(|e| text_of(e, "tier") != "suite")
            .collect();
        let rows: Vec<[String; 4]> = got
            .iter()
            .map(|e| ["name", "crate", "tier", "outcome"].map(|k| text_of(e, k)))
            .collect();
        let want = [
            ["a::t0aaaaa", "app", "unit", "pass"],
            ["b", "lib", "unit", "fail"],
            ["c", "lib", "unit", "timeout"],
            ["d", "app", "integration", "pass"],
            ["e", "lib", "integration", "pass"],
        ];
        assert_eq!(rows, want.map(|r| r.map(String::from)));
        assert_eq!(text_of(&got[0], "test_id"), "t0aaaaa");
        assert_eq!(got[0].attr("duration_ms"), Some(&Attr::Int(250)));
        for e in &got {
            assert_eq!(e.body, spira_otel::testresult::EVENT);
            assert_eq!(
                ["source", "round", "tree", "runner", "repo"].map(|k| text_of(e, k)),
                ["round", "round-9", "29518c0d", "proxmox:c7i.8xlarge", "r"]
            );
            assert_eq!(
                e.attr("members"),
                Some(&Attr::Strs(vec!["sp-a".into(), "sp-b".into()]))
            );
            assert_eq!(text_of(e, "input_hash"), hashes[&text_of(e, "crate")]);
            let load1 = if text_of(e, "tier") == "unit" {
                1.5
            } else {
                7.25
            };
            assert_eq!(e.attr("load1"), Some(&Attr::Float(load1)));
        }
    }

    #[test_id(t1ur6fa)]
    #[test]
    fn a_timings_file_older_than_the_pass_sends_none_of_its_tiers_tests() {
        let (dir, started) = results_with_test_timings();
        let stale = std::time::UNIX_EPOCH + Duration::from_secs(started - 1);
        fs::File::options()
            .write(true)
            .open(dir.path().join(INTEGRATION_TIMINGS))
            .unwrap()
            .set_modified(stale)
            .unwrap();
        let fake = spira_otel::fixture::Collector::start();
        emit_test_results(
            fake.addr(),
            dir.path(),
            started,
            None,
            &pass_of_two_members(),
        );
        let tiers: Vec<String> = fake
            .events()
            .iter()
            .map(|e| text_of(e, "tier"))
            .filter(|t| t != "suite")
            .collect();
        assert_eq!(tiers, ["unit", "unit", "unit"]);
    }

    #[test_id(tdleexk)]
    #[test]
    fn every_shell_suite_case_a_round_ran_is_one_test_result_record_of_the_rounds_tree() {
        use spira_otel::logs::Attr;
        let (dir, started) = results_with_test_timings();
        let fake = spira_otel::fixture::Collector::start();
        assert_eq!(
            emit_test_results(
                fake.addr(),
                dir.path(),
                started,
                None,
                &pass_of_two_members()
            ),
            7
        );
        let got = fake.events();
        let suite: Vec<_> = got
            .iter()
            .filter(|e| text_of(e, "tier") == "suite")
            .collect();
        assert_eq!(got.len() - suite.len(), 5);
        let rows: Vec<[String; 4]> = suite
            .iter()
            .map(|e| ["test_id", "name", "crate", "outcome"].map(|k| text_of(e, k)))
            .collect();
        assert_eq!(
            rows,
            [["a.sh::x", "x", "", "pass"], ["a.sh::y", "y", "", "fail"]]
                .map(|r| r.map(String::from))
        );
        assert_eq!(suite[1].attr("duration_ms"), Some(&Attr::Int(500)));
        for e in suite {
            let want = [
                "round",
                "round-9",
                "proxmox:c7i.8xlarge",
                "r",
                "29518c0d",
                "29518c0d",
            ];
            assert_eq!(
                ["source", "round", "runner", "repo", "tree", "input_hash"].map(|k| text_of(e, k)),
                want
            );
            assert_eq!(
                e.attr("members"),
                Some(&Attr::Strs(vec!["sp-a".into(), "sp-b".into()]))
            );
            assert_eq!(
                e.attr("load1"),
                Some(&Attr::Float(1.5)),
                "the unit tier's load"
            );
        }
    }

    #[test_id(thwn1i0)]
    #[test]
    fn a_results_jsonl_older_than_the_pass_sends_no_shell_suite_record() {
        let (dir, started) = results_with_test_timings();
        let stale = std::time::UNIX_EPOCH + Duration::from_secs(started - 1);
        fs::File::options()
            .write(true)
            .open(dir.path().join("KEY/results.jsonl"))
            .unwrap()
            .set_modified(stale)
            .unwrap();
        let fake = spira_otel::fixture::Collector::start();
        assert_eq!(
            emit_test_results(
                fake.addr(),
                dir.path(),
                started,
                None,
                &pass_of_two_members()
            ),
            5
        );
        assert!(fake.events().iter().all(|e| text_of(e, "tier") != "suite"));
    }

    #[test_id(tfk4o9x)]
    #[test]
    fn a_pass_red_before_any_suite_names_the_tree_the_host_sent() {
        let (dir, started) = results_with_test_timings();
        fs::remove_file(dir.path().join("batch.meta")).unwrap();
        let fake = spira_otel::fixture::Collector::start();
        emit_test_results(
            fake.addr(),
            dir.path(),
            started,
            Some("sent-tree"),
            &pass_of_two_members(),
        );
        let got = fake.events();
        assert_eq!(got.len(), 7);
        assert!(
            got.iter().all(|e| text_of(e, "tree") == "sent-tree"),
            "{got:?}"
        );
    }

    #[test_id(tfion2d)]
    #[test]
    fn an_empty_endpoint_sends_no_test_result_and_leaves_the_pass_record_unchanged() {
        let (dir, started) = results_with_test_timings();
        let (record, before) = (pass_of_two_members(), pass_of_two_members());
        assert_eq!(emit_test_results("", dir.path(), started, None, &record), 0);
        assert_eq!(record, before);
        let fake = spira_otel::fixture::Collector::start();
        assert_eq!(
            emit_test_results(fake.addr(), dir.path(), started, None, &record),
            7,
            "positive control: the same pass has seven to send"
        );
    }

    #[test_id(t7qjkta)]
    #[test]
    fn the_workspace_files_and_integration_timings_are_pulled_with_the_unit_timings() {
        let pulled = TempDir::new();
        let kept = TempDir::new();
        let names = [INTEGRATION_TIMINGS, WORKSPACE_METADATA, WORKSPACE_TREES];
        for name in names {
            fs::write(pulled.path().join(name), "x").unwrap();
        }
        keep_top_files(pulled.path(), kept.path());
        for name in names {
            assert!(kept.path().join(name).is_file(), "{name}");
        }
    }

    #[test_id(tqupoiw)]
    #[test]
    fn the_script_writes_unit_timings_after_the_unit_tier_on_the_green_and_the_red_path() {
        let write = REMOTE_SCRIPT
            .find("write_unit_timings\n")
            .expect("the unit tier's timings are written by a call");
        let took = REMOTE_SCRIPT.find("UNIT-TESTS took").unwrap();
        let red = REMOTE_SCRIPT.find("test_phase_red unit-tests").unwrap();
        let green = REMOTE_SCRIPT.find("UNIT-TESTS: PASS").unwrap();
        assert!(
            took < write && write < green && write < red,
            "after the unit run, before either verdict branch"
        );
        let body = script_fn("write_unit_timings");
        assert!(
            body.contains("unit_build_secs")
                && body.contains("unit_secs")
                && body.contains("$rdir/unit-timings")
                && body.contains("round-unit-tests.log"),
            "{body}"
        );
        assert!(
            body.contains(&format!(
                "grep -E '{}'",
                spira_config::unit_tier_timing_lines!()
            )),
            "{body}"
        );
        let grep = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!(
                "printf '  FAIL + LEAK [   0.293s] ( 2/2) fx t::leaky\\n' | grep -E '{}'",
                spira_config::unit_tier_timing_lines!()
            ))
            .output()
            .unwrap();
        assert!(
            grep.status.success(),
            "the timing grep keeps a red that also leaked"
        );
        assert!(
            body.contains(r#"echo "load1 $(cut -d' ' -f1 /proc/loadavg)""#),
            "{body}"
        );
        let integ = script_fn("write_integration_timings");
        assert!(
            integ.contains("$rdir/integration-timings")
                && integ.contains("round-integration-tests.log")
                && integ.contains(r#"echo "load1 $2""#),
            "{integ}"
        );
        assert!(
            integ.contains(&format!(
                "grep -E '{}'",
                spira_config::unit_tier_timing_lines!()
            )),
            "{integ}"
        );
        assert!(
            REMOTE_SCRIPT.contains(
                r#"date +%s > "$integ_end"; cut -d' ' -f1 /proc/loadavg > "$integ_load"; exit "$r""#
            ),
            "the load is read at the tier's own end, not after the suites"
        );
        let call = REMOTE_SCRIPT
            .find("\nwrite_integration_timings \"$integ_secs\" \"$(cat \"$integ_load\")\"\n")
            .expect("the corpus path writes them");
        assert!(
            call < REMOTE_SCRIPT.find("INTEGRATION-TESTS: PASS").unwrap()
                && call < REMOTE_SCRIPT.find("INTEGRATION-TESTS: FAIL").unwrap(),
            "before either verdict branch"
        );
        assert!(
            REMOTE_SCRIPT.contains("write_integration_timings \"$(( $(date +%s) - only_t0 ))\""),
            "and the one-step path"
        );
        let (checkout, build) = (
            REMOTE_SCRIPT.find("\nphase checkout\n").unwrap(),
            REMOTE_SCRIPT.find("\nphase build\n").unwrap(),
        );
        for write in [
            r#"cargo metadata --format-version 1 --no-deps --offline > "$rdir/workspace-metadata.json""#,
            r#"{ git -C ~/round-work ls-tree -r -d HEAD && git -C ~/round-work ls-tree HEAD; } > "$rdir/workspace-trees""#,
        ] {
            let at = REMOTE_SCRIPT
                .find(write)
                .unwrap_or_else(|| panic!("{write}"));
            assert!(checkout < at && at < build, "{write}");
        }
    }

    #[test_id(tcplfb7)]
    #[test]
    fn the_registry_skips_are_reported_after_the_timings_before_either_verdict_line() {
        let call = REMOTE_SCRIPT
            .find("\nunit_registry_skips ~/round-deny-list ~/round-unit-tests.log\n")
            .expect("the call");
        let write = REMOTE_SCRIPT.find("write_unit_timings\n").unwrap();
        let green = REMOTE_SCRIPT.find("UNIT-TESTS: PASS").unwrap();
        let fail = REMOTE_SCRIPT.find("UNIT-TESTS: FAIL").unwrap();
        assert!(
            write < call && call < green && call < fail,
            "one call ahead of the PASS and FAIL branches"
        );
    }

    #[test_id(tqbdekl)]
    #[test]
    fn the_unit_timings_file_is_pulled_beside_the_fence_times() {
        let pulled = TempDir::new();
        let kept = TempDir::new();
        fs::write(
            pulled.path().join(UNIT_TIMINGS),
            "unit_build_secs 1\nunit_secs 2\n",
        )
        .unwrap();
        keep_top_files(pulled.path(), kept.path());
        assert!(kept.path().join(UNIT_TIMINGS).is_file());
    }

    #[test_id(t9de9dw)]
    #[test]
    fn a_preflight_fence_ships_its_kept_log_and_stage_times_on_rc_0_and_on_red() {
        let func = REMOTE_SCRIPT.find("fence_excerpt() {").unwrap();
        let loop_at = REMOTE_SCRIPT
            .find("fence_run \"$fname\" \"$fcmd\"")
            .unwrap();
        let body = &REMOTE_SCRIPT[func..loop_at];
        let body = body[..body.find("\nphase fences").unwrap()].to_string();
        for rc in [0, 1] {
            let home = TempDir::new();
            fs::create_dir_all(home.path().join("round-work")).unwrap();
            fs::write(home.path().join("k.log"), "kept output\n").unwrap();
            let cmd = format!(
                "echo 'round-image-preflight: stage seconds: apt=3'; echo 'round-image-preflight: kept log: {}/k.log'; exit {rc}",
                home.path().display()
            );
            let script = format!(
                "phase_failed() {{ :; }}\nfence_res=\"$HOME/res\"\n{body}\nfence_run pf \"$1\"\n"
            );
            let status = std::process::Command::new("bash")
                .args(["-c", &script, "bash", &cmd])
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", testkit::script_path())
                .status()
                .unwrap();
            assert!(status.success());
            let res = home.path().join("res");
            assert_eq!(
                fs::read_to_string(res.join("preflight-kept.log")).unwrap(),
                "kept output\n",
                "rc {rc}"
            );
            assert!(
                fs::read_to_string(res.join("preflight-stage-times"))
                    .unwrap()
                    .contains("apt=3"),
                "rc {rc}"
            );
        }
    }

    #[test_id(tzro1mx)]
    #[test]
    fn the_preflight_kept_files_survive_keep_top_files() {
        let pulled = TempDir::new();
        let kept = TempDir::new();
        for f in PREFLIGHT_KEPT_FILES {
            fs::write(pulled.path().join(f), "x\n").unwrap();
        }
        keep_top_files(pulled.path(), kept.path());
        for f in PREFLIGHT_KEPT_FILES {
            assert!(kept.path().join(f).is_file(), "{f}");
        }
    }

    #[test_id(t5og7pn)]
    #[test]
    fn the_fences_finish_before_the_unit_tier_starts() {
        let fences = REMOTE_SCRIPT
            .find("fence_run \"$fname\" \"$fcmd\"")
            .expect("the fence loop");
        let early = REMOTE_SCRIPT
            .find("LINT/FENCE RED before the suites")
            .unwrap();
        let units = REMOTE_SCRIPT
            .find("unit_nextest > ~/round-unit-tests.log 2>&1 &")
            .expect("the unit tier's launch");
        assert!(
            fences < early && early < units,
            "the fences run in the foreground and the unit tier starts only after them"
        );
        assert!(
            !REMOTE_SCRIPT[fences..fences + 80].contains('&'),
            "the fence loop is not backgrounded"
        );
    }

    #[test_id(tpxgipw)]
    #[test]
    fn a_fence_runs_with_the_step_inputs_file_in_the_results_it_ships() {
        let func = REMOTE_SCRIPT.find("fence_excerpt() {").unwrap();
        let loop_at = REMOTE_SCRIPT
            .find("fence_run \"$fname\" \"$fcmd\"")
            .unwrap();
        let body = &REMOTE_SCRIPT[func..loop_at];
        let names =
            |text: &str| text.contains("STEP_INPUTS_FILE=\"$fence_res/step-inputs.jsonl\" bash -c");
        assert!(!names("bash -c \"$cmd\""), "the matcher can fail");
        assert!(names(body), "{body}");
    }

    #[test_id(tf5wrcb)]
    #[test]
    fn a_fences_verdict_lines_are_shown_ahead_of_a_noisy_head() {
        let func = REMOTE_SCRIPT.find("fence_excerpt() {").unwrap();
        let loop_at = REMOTE_SCRIPT
            .find("fence_run \"$fname\" \"$fcmd\"")
            .unwrap();
        let body = &REMOTE_SCRIPT[func..loop_at];
        let body = body[..body.find("\nphase fences").unwrap()].to_string();
        for (rc, verdict) in [
            (75, "alert-drill: could not run: r: why"),
            (1, "alert-drill: red: r: did not fire"),
            (0, "alert-drill: r: fired, its post was lost: why"),
        ] {
            let home = TempDir::new();
            fs::create_dir_all(home.path().join("round-work")).unwrap();
            let cmd =
                format!("for i in $(seq 60); do echo noise; done; echo '{verdict}'; exit {rc}");
            let script = format!(
                "phase_failed() {{ :; }}\nfence_res=\"$HOME/res\"\n{body}\nfence_run g \"$1\"\n"
            );
            let out = std::process::Command::new("bash")
                .args(["-c", &script, "bash", &cmd])
                .env_clear()
                .env("HOME", home.path())
                .env("PATH", testkit::script_path())
                .output()
                .unwrap();
            let said = String::from_utf8_lossy(&out.stderr);
            let shown = said.find(verdict).unwrap_or_else(|| panic!("{said}"));
            let noise = said.find("noise");
            assert_eq!(noise.is_none(), rc == 0, "{said}");
            assert!(noise.is_none_or(|n| shown < n), "{said}");
        }
    }

    #[test_id(tz5raxb)]
    #[test]
    fn a_fence_that_exits_75_ends_the_pass_unjudged_not_red() {
        let func = REMOTE_SCRIPT.find("fence_excerpt() {").unwrap();
        let loop_at = REMOTE_SCRIPT
            .find("fence_run \"$fname\" \"$fcmd\"")
            .unwrap();
        let body = &REMOTE_SCRIPT[func..loop_at];
        let branch = body
            .find("\"$frc\" -eq 75")
            .expect("fence_run has a branch for rc 75");
        let red = body.find("\"$frc\" -ne 0").unwrap();
        let unjudged = &body[branch..red];
        assert!(
            unjudged.contains("fault_phase=\"fence-$name\""),
            "{unjudged}"
        );
        assert!(
            !unjudged.contains(".result") && !unjudged.contains("fence_fail="),
            "{unjudged}"
        );
        let exit3 = REMOTE_SCRIPT[loop_at..]
            .find("exit 3")
            .expect("an exit 3 for it")
            + loop_at;
        let red_block = REMOTE_SCRIPT.find("verdict RED lint-or-fence").unwrap();
        let guard = REMOTE_SCRIPT[loop_at..]
            .find("[ -n \"$fence_unjudged\" ]")
            .expect("exit 3 is guarded by the unjudged fences")
            + loop_at;
        let lint_red = REMOTE_SCRIPT[loop_at..]
            .find("[ -n \"$fence_fail\" ]")
            .unwrap()
            + loop_at;
        assert!(
            guard < exit3 && exit3 - guard < 200 && exit3 < lint_red,
            "the guard leads to exit 3 ahead of the red condition"
        );
        assert!(
            loop_at < exit3 && exit3 < red_block,
            "the no-verdict exit sits between the fence loop and the RED block"
        );
    }

    #[test_id(tn1me3y)]
    #[test]
    fn the_unit_tier_is_waited_for_before_any_suite_starts() {
        let launch = REMOTE_SCRIPT
            .find("unit_nextest > ~/round-unit-tests.log 2>&1 &")
            .expect("the unit tier's launch");
        let waited = REMOTE_SCRIPT
            .find("wait \"$unit_pid\"; unit_rc=$?")
            .expect("the unit wait");
        let early = REMOTE_SCRIPT
            .find("UNIT-TESTS RED before the suites: no suite was run")
            .expect("the early exit");
        let corpus = REMOTE_SCRIPT
            .find("testenv --mode parallel")
            .expect("the corpus's start");
        assert!(
            launch < waited && waited < early && early < corpus,
            "the unit verdict is settled before any suite runs"
        );
        assert_eq!(
            REMOTE_SCRIPT.matches("wait \"$unit_pid\"").count(),
            1,
            "one unit wait, before the suites; none after them"
        );
        assert!(
            !REMOTE_SCRIPT.contains("beside the suites, on the binaries"),
            "the unit phase no longer runs beside the suites"
        );
        let integ = REMOTE_SCRIPT
            .find("( integ_cargo; r=$?;")
            .expect("the integration phase's launch");
        let integ_wait = REMOTE_SCRIPT
            .find("wait \"$integ_pid\"; integ_rc=$?")
            .expect("the integration wait");
        let stop = REMOTE_SCRIPT
            .find("if [ -e \"$suites_mark\" ]; then suites_clock=")
            .unwrap();
        assert!(
            early < integ && integ < corpus && stop < integ_wait,
            "the integration phase starts once the unit phase passed and runs beside the suites"
        );
    }

    #[test_id(tmq9lr3)]
    #[test]
    fn the_unit_phase_runs_only_the_tests_inside_src_and_the_integration_phase_the_rest() {
        let f = REMOTE_SCRIPT.find("integ_cargo() {").unwrap();
        let integ = &REMOTE_SCRIPT[f..f + REMOTE_SCRIPT[f..].find("\n}\n").unwrap()];
        assert!(
            integ.contains(&spira_config::unit_tier::integration_words(
                "\"$HOME/round-nextest.toml\"",
                Some("dev"),
                "--workspace",
                None
            )),
            "{integ}"
        );
        assert!(REMOTE_SCRIPT.contains(
            "unit_lib_total=$(grep -c '^ *Executable unittests ' ~/round-unit-build.log)"
        ));
        for line in [
            "round-vm: UNIT-TESTS took ${unit_secs}s",
            "round-vm: INTEGRATION-TESTS took ${integ_secs}s",
        ] {
            assert!(
                REMOTE_SCRIPT.contains(line),
                "each phase says how long it took: {line}"
            );
        }
    }

    #[test_id(tzdtf2x)]
    #[test]
    fn a_plain_cargo_test_log_yields_one_fail_line_per_failed_test_naming_its_crate_directory() {
        let log = "     Running tests/it/main.rs (target/debug/deps/it-0123456789abcdef)\ntest a::b ... FAILED\n     Running spira-runtime/tests/it/x.rs (target/y)\ntest c ... ok\ntest d::e ... FAILED\n     Running unittests src/lib.rs (t)\ntest z ... FAILED\n";
        let f = REMOTE_SCRIPT.find("cargo_test_reds() {").unwrap();
        let func = &REMOTE_SCRIPT[f..f + REMOTE_SCRIPT[f..].find("\n}\n").unwrap() + 3];
        let d = crate::testutil::TempDir::new();
        std::fs::write(d.path().join("log"), log).unwrap();
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                &format!("{func}\ncargo_test_reds \"$1\""),
                "bash",
                d.path().join("log").to_str().unwrap(),
            ])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "FAIL test:it a::b\nFAIL dir:spira-runtime d::e\n"
        );
    }

    #[test_id(tidridf)]
    #[test]
    fn base_is_parsed_and_asks_the_job_to_lint() {
        let a = parse_run_args(&["t".into(), "--base".into(), "local/main".into()]).unwrap();
        assert_eq!(a.base.as_deref(), Some("local/main"));
        assert!(parse_run_args(&["t".into()]).unwrap().base.is_none());
    }

    fn sample_job() -> BatchJob {
        BatchJob {
            host_addr: "10.0.0.1".into(),
            mirror_port: 9430,
            suites: None,
            maxpar: 16,
            toolchain: Some("1.82.0".into()),
            components: vec![],
            cache_home: Some("opt/spira/cargo".into()),
            resume_url: None,
            resume_pass: None,
            testenv_registry: Some("registry.example/spira".into()),
            setup_alarm_secs: 45,
            cap_secs: 900,
            testenv_limits: "testenv_suite_cap = 600\n".into(),
            post_guard_secs: 600,
            ctr_fit_secs: 120,
            lint: false,
            image_tag: None,
            ssh_log: PathBuf::from("ssh.log"),
            round_ref: "refs/rounds/7-abc".into(),
            round_sha: "abc".into(),
            ci_entry: Some("deploy/ci.sh all".into()),
            ci_image: Some("registry.example/rust:1".into()),
            ci_workdir: Some("work".into()),
            fences: String::new(),
            deny_list: String::new(),
            only: String::new(),
            pids_limit: 32768,
            testenv_network: Network::Default,
            testenv_security: FixtureSecurity::Builtin,
            tailscale: true,
            round_batch: String::new(),
            members: Vec::new(),
            upgrade_members: Vec::new(),
            sccache_endpoint: String::new(),
            check_sccache_endpoint: String::new(),
            container: Backend::Podman,
            cancel: Default::default(),
        }
    }

    fn offline_job() -> BatchJob {
        BatchJob {
            testenv_network: Network::Offline,
            ..sample_job()
        }
    }

    #[test_id(t6kzocl)]
    #[test]
    fn the_executor_job_and_the_ssh_arguments_carry_the_controllers_network_profile() {
        for (job, want) in [(sample_job(), "default"), (offline_job(), "offline")] {
            let json: serde_json::Value =
                serde_json::from_str(&crate::executor::job_json(&job, "p")).unwrap();
            assert_eq!(json["testenv_network"], want);
            assert_reads_match_one(REMOTE_SCRIPT, &job, "testenv_network", want);
        }
    }

    fn assert_reads_match_one(script: &str, job: &BatchJob, name: &str, want: &str) {
        let (_, pos) = positional_reads(script)
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap_or_else(|| panic!("the script does not read {name}"));
        assert_eq!(remote_args(job)[pos - 1], want);
    }

    #[test_id(tzlgzal)]
    #[test]
    fn the_round_config_declares_the_controllers_network_profile_to_the_passs_testenv() {
        let start = REMOTE_SCRIPT.find("<<ROUNDCFG").unwrap();
        let end = start + REMOTE_SCRIPT[start..].find("\n[repo.spira]").unwrap();
        assert!(
            REMOTE_SCRIPT[start..end].contains("\ntestenv_network = \"$testenv_network\"\n"),
            "declared under [spira], over the tree's fixture"
        );
    }

    const BUILTIN_LIST: &str = r#"["builtin"]"#;
    const PROBE_RED: &str = r#"probe_red() { echo "round-vm: $1: $2" >&2; exit 3; }"#;
    const PASS_DOCKER: &str = "unix:///run/user/1000/docker.sock";

    // These run bash because the config writer and the pre-suite check exist only as shell text.
    // Their programs are shell stubs, so no test builds or launches a binary of the workspace;
    // the real readers judge the same lines in tests/it/rootless_docker.rs.

    /// The config layers the round's own lines freeze for `job`, run under bash over the
    /// complete fixture with `release config-stage` appending `delta` as a last layer.
    fn frozen_round_config(job: &BatchJob, delta: Option<&str>) -> (TempDir, String, String) {
        let header_from = REMOTE_SCRIPT.find("host_addr=\"$1\"").unwrap();
        let header_to = header_from + REMOTE_SCRIPT[header_from..].find("\nrm -rf").unwrap();
        let from = REMOTE_SCRIPT
            .find("cat > \"$HOME/round-config.toml\"")
            .unwrap();
        let to = REMOTE_SCRIPT.find("SPIRA_HOME=\"$HOME/round-work/spira\" SPIRA_TOML=\"$SPIRA_TOML\" target/release/spira-config validate").unwrap();
        let d = TempDir::new();
        let bin = d.path().join("round-work/target/release");
        std::fs::create_dir_all(&bin).unwrap();
        let complete = std::fs::read_to_string(
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("testlib/complete.toml"),
        )
        .unwrap();
        std::fs::write(d.path().join("round-base-complete.toml"), complete).unwrap();
        if let Some(delta) = delta {
            std::fs::write(d.path().join("delta.toml"), delta).unwrap();
        }
        testkit::write_exe(
            bin.join("release"),
            "#!/bin/sh\nif [ -f \"$HOME/delta.toml\" ]; then printf '%s:%s' \"$SPIRA_TOML\" \"$HOME/delta.toml\"; else printf '%s' \"$SPIRA_TOML\"; fi\n",
        );
        testkit::write_exe(
            bin.join("spira-config"),
            "#!/bin/sh\nkey=${2#spira.}\nfor f in $(printf %s \"$SPIRA_TOML\" | tr : ' '); do v=$(sed -n \"s/^$key = //p\" \"$f\"); [ -z \"$v\" ] || out=$v; done\nprintf '%s\\n' \"$out\" | sed 's/^\"\\(.*\\)\"$/\\1/'\n",
        );
        let args: Vec<String> = remote_args(job).iter().map(|a| shell_quote(a)).collect();
        let script = format!(
            "set -Eeuo pipefail\nset -- {}\n{}\nCARGO_HOME=cargo\ncd \"$HOME/round-work\"\nexport SPIRA_TOML=\"$HOME/round-base-complete.toml:$HOME/round-config.toml\"\n{}\nprintf %s \"$SPIRA_TOML\"",
            args.join(" "),
            &REMOTE_SCRIPT[header_from..header_to],
            &REMOTE_SCRIPT[from..to]
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        let spec = String::from_utf8(out.stdout).unwrap();
        (d, spec, err)
    }

    /// The keys the controller owns, as the layers resolve them.
    fn round_owned_values(spec: &str) -> [String; 5] {
        let doc = spira_config::load(Path::new(spec)).unwrap();
        [
            "container_backend",
            "docker_host",
            "testenv_network",
            "tailscale",
            "testenv_fixture_security",
        ]
        .map(|k| spira_config::get_path(&doc, &format!("spira.{k}")).unwrap())
    }

    fn docker_offline_job() -> BatchJob {
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.container = Backend::Docker {
            endpoint: PASS_DOCKER.into(),
        };
        BatchJob {
            container: pass_container(Some(&plan), crate::host::HOST_HANDLE),
            testenv_network: Network::Offline,
            tailscale: false,
            ..harness_job()
        }
    }

    /// The fixture declares Podman, no endpoint and Tailscale on: none of it reaches a pass.
    #[test_id(tjfj0g4)]
    #[test]
    fn a_host_passs_config_declares_the_controllers_backend_network_and_tailscale_setting() {
        let fixture = std::fs::read_to_string(
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("testlib/complete.toml"),
        )
        .unwrap();
        for line in [
            "container_backend = \"podman\"",
            "docker_host = \"\"",
            "tailscale = true",
        ] {
            assert!(
                fixture.lines().any(|l| l == line),
                "positive control: {line}"
            );
        }
        let (_d, spec, err) = frozen_round_config(&docker_offline_job(), None);
        assert_eq!(
            round_owned_values(&spec),
            ["docker", PASS_DOCKER, "offline", "false", BUILTIN_LIST]
        );
        assert!(!err.contains("ROUND-OWNED"), "{err}");
    }

    #[test_id(t31yj0m)]
    #[test]
    fn a_vm_passs_config_declares_podman_no_endpoint_and_the_controllers_settings() {
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.container = Backend::Docker {
            endpoint: PASS_DOCKER.into(),
        };
        let job = BatchJob {
            container: pass_container(Some(&plan), "vm-3"),
            ..docker_offline_job()
        };
        let (_d, spec, _) = frozen_round_config(&job, None);
        assert_eq!(
            round_owned_values(&spec),
            ["podman", "", "offline", "false", BUILTIN_LIST]
        );
    }

    #[test_id(twi8oa2)]
    #[test]
    fn a_heads_config_delta_cannot_change_what_its_own_round_runs_on_and_is_named_when_it_tries() {
        let delta =
            "[spira]\ncontainer_backend = \"podman\"\ntailscale = true\nlc_ship_secs = 17\n";
        let (_d, spec, err) = frozen_round_config(&docker_offline_job(), Some(delta));
        assert_eq!(
            round_owned_values(&spec),
            ["docker", PASS_DOCKER, "offline", "false", BUILTIN_LIST]
        );
        for line in [
            "round-vm: ROUND-OWNED: the head's config delta makes container_backend 'podman'; this round runs on 'docker'",
            "round-vm: ROUND-OWNED: the head's config delta makes tailscale 'true'; this round runs on 'false'",
        ] {
            assert!(err.contains(line), "{err}");
        }
        assert_eq!(err.matches("ROUND-OWNED").count(), 2, "{err}");
        let doc = spira_config::load(Path::new(&spec)).unwrap();
        assert_eq!(
            spira_config::get_path(&doc, "spira.lc_ship_secs").as_deref(),
            Some("17"),
            "every other delta key still reaches the pass"
        );
    }

    /// The pre-suite check over a frozen config reading `frozen` for `container_backend`.
    fn round_owned_check(frozen: &str, endpoint: &str) -> std::process::Output {
        let script = format!(
            "set -Eeuo pipefail\nctr_backend=docker ctr_endpoint={} testenv_network=offline tailscale=false testenv_fixture_security='[\"builtin\"]'\nspira-config() {{ [ \"$1\" = get ] || {{ case \"$ctr_endpoint\" in unix://*) return 0 ;; *) return 1 ;; esac; }}; case \"$2\" in spira.container_backend) echo {frozen} ;; spira.docker_host) echo \"$ctr_endpoint\" ;; spira.testenv_network) echo offline ;; spira.tailscale) echo false ;; spira.testenv_fixture_security) echo '[\"builtin\"]' ;; esac; }}\n{}check_round_owned\necho went-on\n",
            shell_quote(endpoint),
            script_fn("check_round_owned"),
        );
        std::process::Command::new("bash")
            .args(["-c", &script])
            .output()
            .unwrap()
    }

    #[test_id(tw4cvaz)]
    #[test]
    fn a_frozen_config_that_disagrees_with_the_controller_ends_the_round_before_any_suite() {
        let ok = round_owned_check("docker", PASS_DOCKER);
        assert!(ok.status.success(), "{ok:?}");
        assert_eq!(String::from_utf8_lossy(&ok.stdout), "went-on\n");
        for (frozen, endpoint, named) in [
            (
                "podman",
                PASS_DOCKER,
                &["container_backend", "'podman'", "'docker'"][..],
            ),
            (
                "docker",
                "tcp://host:1",
                &["docker_host", "'tcp://host:1'"][..],
            ),
        ] {
            let out = round_owned_check(frozen, endpoint);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{err}");
            assert!(out.stdout.is_empty(), "the round went on");
            for part in named {
                assert!(err.contains(part), "{part}: {err}");
            }
        }
        let call = REMOTE_SCRIPT.find("\ncheck_round_owned\n").expect("called");
        assert!(
            REMOTE_SCRIPT
                .find("got=\"$(command -v spira-config")
                .unwrap()
                < call
        );
        assert!(call < REMOTE_SCRIPT.find("\nphase suites\n").unwrap());
        assert!(call < REMOTE_SCRIPT.find("testenv --mode parallel").unwrap());
    }

    #[test_id(tkvywi1)]
    #[test]
    fn the_executor_job_and_the_ssh_arguments_carry_the_controllers_tailscale_setting() {
        for (tailscale, want) in [(true, "true"), (false, "false")] {
            let job = BatchJob {
                tailscale,
                ..sample_job()
            };
            let json: serde_json::Value =
                serde_json::from_str(&crate::executor::job_json(&job, "p")).unwrap();
            assert_eq!(json["tailscale"], tailscale);
            assert_reads_match_one(REMOTE_SCRIPT, &job, "tailscale", want);
        }
        let from = REMOTE_SCRIPT.find("case \"$tailscale\" in").unwrap();
        let line = REMOTE_SCRIPT[from..].lines().next().unwrap();
        for (value, code) in [("", 2), ("1", 2), ("true", 0), ("false", 0)] {
            let out = std::process::Command::new("bash")
                .args(["-c", &format!("tailscale='{value}'\n{line}")])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(code), "{value:?}: {out:?}");
        }
    }

    /// The round's own probe lines run under bash over a stand-in `testenv` whose `fail` step
    /// refuses; returns the exit, stderr and every call made. Only the shell can run shell text.
    fn run_probe(fail: &str) -> (Option<i32>, String, Vec<String>) {
        let from = REMOTE_SCRIPT.find(PROBE_RED).expect("the probe");
        let to = from
            + REMOTE_SCRIPT[from..]
                .find("\nsetup_secs=")
                .expect("its end");
        let script = format!(
            r#"set -Eeuo pipefail
tag=t t_start=1 probe_fixture=""
testenv() {{
    echo "$*" >> "$HOME/calls"
    case "$2:$*" in
        up:*) [ {fail} != up ] || {{ echo "engine: invalid CapAdd" >&2; return 1; }} ;;
        probe:*) [ {fail} != session ] || return 1
            [ {fail} != late-session ] || [ "$(grep -c '^container probe ' "$HOME/calls")" -ge 3 ] || return 1 ;;
        exec:*bwrap*) [ {fail} != bwrap ] || {{ echo "bwrap: No permissions to create new namespace" >&2; return 1; }} ;;
        exec:*) echo "session: offline" ;;
    esac
}}
ctr() {{ echo "ctr $*" >> "$HOME/calls"; }}
sleep() {{ :; }}
{}trap drop_probe_fixture EXIT
{}
"#,
            script_fn("drop_probe_fixture"),
            &REMOTE_SCRIPT[from..to]
        );
        let home = TempDir::new();
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        let calls = fs::read_to_string(home.path().join("calls"))
            .unwrap()
            .replace(&home.path().display().to_string(), "HOME")
            .lines()
            .map(str::to_string)
            .collect();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code(), err, calls)
    }

    const PROBE_UP: &str =
        "container up --no-build --name spira-probe-PID-1 --checkout HOME/round-work";

    fn without_pid(call: &str) -> String {
        match call.split_once("spira-probe-") {
            Some((head, tail)) => {
                let tail = tail.trim_start_matches(|c: char| c.is_ascii_digit());
                format!("{head}spira-probe-PID{tail}")
            }
            None => call.to_string(),
        }
    }

    #[test_id(tnhl8kl)]
    #[test]
    fn a_probe_whose_fixture_session_or_bwrap_fails_exits_3_in_that_parts_own_words() {
        for (fail, line, words) in [
            ("up", "BWRAP-PROBE-START-FAILED", "engine: invalid CapAdd"),
            ("session", "BWRAP-PROBE-SESSION-FAILED", "session: offline"),
            (
                "bwrap",
                "BWRAP-PROBE-FAILED",
                "bwrap: No permissions to create new namespace",
            ),
        ] {
            let (rc, err, calls) = run_probe(fail);
            assert_eq!(rc, Some(3), "{fail}: {err}");
            assert!(
                err.contains(&format!("round-vm: {line}:")) && err.contains(words),
                "{fail}: {err}"
            );
            assert!(
                calls.iter().any(|c| c.starts_with("container down ")),
                "{fail}: the fixture is removed: {calls:?}"
            );
        }
        let (rc, err, calls) = run_probe("nothing");
        assert_eq!(rc, Some(0), "{err}");
        assert!(err.contains("BWRAP-PROBE: ok"), "{err}");
        let calls: Vec<String> = calls.iter().map(|c| without_pid(c)).collect();
        assert_eq!(
            calls,
            [
                PROBE_UP,
                "container probe --name spira-probe-PID-1",
                "container exec --name spira-probe-PID-1 --user spirauser bwrap --unshare-user --unshare-pid --ro-bind / / --proc /proc true",
                "container down --name spira-probe-PID-1 --volumes --no-grace --force-foreign",
            ]
        );
    }

    #[test_id(t97dwu8)]
    #[test]
    fn a_session_that_comes_up_after_the_fixture_started_is_waited_for() {
        let (rc, err, calls) = run_probe("late-session");
        assert_eq!(rc, Some(0), "{err}");
        assert!(err.contains("BWRAP-PROBE: ok"), "{err}");
        let asks = calls.iter().filter(|c| c.starts_with("container probe "));
        assert_eq!(asks.count(), 3, "{calls:?}");
    }

    /// The controller's argument and the frozen config's `get` must spell one list alike.
    #[test_id(twvdd66)]
    #[test]
    fn a_site_list_is_sent_as_the_frozen_configs_get_prints_it() {
        let words = ["--security-opt", "seccomp=/etc/spira/fixture \"a\".json"]
            .map(String::from)
            .to_vec();
        let job = BatchJob {
            testenv_security: FixtureSecurity::Site(words.clone()),
            ..harness_job()
        };
        let doc: spira_config::SpiraToml = toml::from_str(&format!(
            "[spira]\ntestenv_fixture_security = {}\n",
            toml::Value::from(words)
        ))
        .unwrap();
        assert_eq!(
            spira_config::get_path(&doc, "spira.testenv_fixture_security"),
            remote_args(&job).get(32).cloned()
        );
    }

    /// `up` takes the network and security arguments from the config it runs under, so the probe's
    /// fixture and a suite's are alike when the probe passes none of its own and that config
    /// declares the controller's.
    #[test_id(terb079)]
    #[test]
    fn the_probes_fixture_is_testenvs_own_up_under_the_controllers_backend_security_and_network() {
        let site = FixtureSecurity::Site(
            [
                "--security-opt",
                "seccomp=/etc/spira/fixture seccomp.json",
                "--cap-add",
                "SYS_ADMIN",
            ]
            .map(String::from)
            .to_vec(),
        );
        for container in [
            Backend::Podman,
            Backend::Docker {
                endpoint: PASS_DOCKER.into(),
            },
        ] {
            for security in [FixtureSecurity::Builtin, site.clone()] {
                for network in [Network::Default, Network::Offline] {
                    let job = BatchJob {
                        container: container.clone(),
                        testenv_security: security.clone(),
                        testenv_network: network,
                        ..harness_job()
                    };
                    let (_d, spec, err) = frozen_round_config(&job, None);
                    assert!(!err.contains("ROUND-OWNED"), "{err}");
                    let [backend, _, profile, _, declared] = round_owned_values(&spec);
                    assert_eq!(backend, container.name());
                    assert_eq!(profile, network.name());
                    let declared: Vec<String> = serde_json::from_str(&declared).unwrap();
                    assert_eq!(FixtureSecurity::parse(&declared), Ok(security.clone()));
                }
            }
        }
        let (_, _, calls) = run_probe("nothing");
        assert_eq!(without_pid(&calls[0]), PROBE_UP);
        assert!(!calls.iter().any(|c| c.starts_with("ctr ")), "{calls:?}");
    }

    #[test_id(thq6lcy)]
    #[test]
    fn a_script_given_no_fixture_security_profile_exits_2_naming_it() {
        let line = REMOTE_SCRIPT
            .lines()
            .find(|l| l.starts_with("case \"$testenv_fixture_security\" in"))
            .expect("the check");
        for (value, code) in [(BUILTIN_LIST, 0), ("", 2), ("builtin", 2), ("[]", 2)] {
            let out = std::process::Command::new("bash")
                .args(["-c", &format!("testenv_fixture_security='{value}'\n{line}")])
                .output()
                .unwrap();
            assert_eq!(out.status.code(), Some(code), "{value:?}: {out:?}");
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).contains("testenv fixture security profile"),
                code == 2
            );
        }
    }

    #[test_id(tn0repu)]
    #[test]
    fn an_offline_rounds_bwrap_probe_runs_with_the_fixtures_network_and_no_other_change() {
        for container in [
            Backend::Podman,
            Backend::Docker {
                endpoint: PASS_DOCKER.into(),
            },
        ] {
            let owned = |testenv_network| {
                let job = BatchJob {
                    container: container.clone(),
                    testenv_network,
                    ..harness_job()
                };
                round_owned_values(&frozen_round_config(&job, None).1)
            };
            let usual = owned(Network::Default);
            let mut offline = owned(Network::Offline);
            assert_eq!(offline[2], Network::Offline.name());
            offline[2].clone_from(&usual[2]);
            assert_eq!(offline, usual);
        }
        let (_, _, calls) = run_probe("nothing");
        assert!(!calls.iter().any(|c| c.contains("--network")), "{calls:?}");
    }

    #[test_id(t4zo14p)]
    #[test]
    fn remote_command_keeps_empty_arguments_in_place() {
        let cmd = remote_command(&sample_job());
        assert_eq!(cmd, format!("bash -c {} launcher '10.0.0.1' '9430' '' '16' '1.82.0' 'opt/spira/cargo' 'registry.example/spira' '45' '900' '600' '' 'refs/rounds/7-abc' 'abc' 'deploy/ci.sh all' 'testenv_suite_cap = 600\n' '' '' '' '' '' 'registry.example/rust:1' 'work' '' '32768' '' '' 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''", shell_quote(REMOTE_LAUNCHER)));
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }

    /// A job that runs the harness round rather than a repository's own CI entry.
    fn harness_job() -> BatchJob {
        BatchJob {
            ci_entry: None,
            ..sample_job()
        }
    }

    /// The 1-based position of each `name="$N"` / `name="${N...}"` read ahead of the script's first
    /// function; past it, `$N` is a function's own argument.
    fn positional_reads(script: &str) -> Vec<(&str, usize)> {
        script
            .lines()
            .take_while(|l| !l.contains("() {"))
            .flat_map(str::split_whitespace)
            .filter_map(|word| {
                let (name, value) = word.split_once("=\"$")?;
                let digits: String = value
                    .trim_start_matches('{')
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                Some((name, digits.parse().ok()?))
            })
            .collect()
    }

    fn assert_reads_match(script: &str, job: &BatchJob, expected: &[(&str, String)]) {
        let args = remote_args(job);
        let reads = positional_reads(script);
        for (name, want) in expected {
            let (_, pos) = reads
                .iter()
                .find(|(n, _)| n == name)
                .unwrap_or_else(|| panic!("the script no longer reads {name}"));
            assert_eq!(
                args.get(pos - 1),
                Some(want),
                "{name} reads position {pos} of {} arguments",
                args.len()
            );
        }
        for (name, pos) in reads {
            assert!(
                expected.iter().any(|(n, _)| *n == name),
                "{name} reads position {pos} and no field is pinned to it"
            );
        }
    }

    #[test_id(tjtrw29)]
    #[test]
    fn every_testenv_the_round_script_starts_is_told_the_rounds_batch_id() {
        let runs: Vec<&str> = REMOTE_SCRIPT
            .lines()
            .filter(|l| l.contains("--mode parallel") && l.contains("testenv "))
            .collect();
        assert_eq!(
            runs.len(),
            2,
            "positive control: the one-step run and the suite batch: {runs:#?}"
        );
        for l in runs {
            assert!(
                l.trim_start()
                    .starts_with("SPIRA_ROUND_BATCH_ID=\"${round_batch:-}\" testenv "),
                "{l}"
            );
        }
    }

    #[test_id(trwfg36)]
    #[test]
    fn foreign_script_reads_image_and_workdir_where_remote_args_puts_them() {
        let job = BatchJob {
            ci_entry: Some("entry-sentinel".into()),
            ci_image: Some("registry.example/rust:1".into()),
            ci_workdir: Some("work".into()),
            deny_list: "disabled\ttest:t0aaaaa\tsp-1\t-\n".into(),
            sccache_endpoint: "http://entry:1".into(),
            check_sccache_endpoint: "http://check:2".into(),
            ..sample_job()
        };
        assert_reads_match(
            FOREIGN_SCRIPT,
            &job,
            &[
                ("deny_list", job.deny_list.clone()),
                ("cache_home", "opt/spira/cargo".into()),
                ("image", "registry.example/rust:1".into()),
                ("workdir", "work".into()),
                ("pids_limit", "32768".into()),
                ("entry", "entry-sentinel".into()),
                ("round_ref", job.round_ref.clone()),
                ("round_sha", job.round_sha.clone()),
                ("host_addr", job.host_addr.clone()),
                ("port", job.mirror_port.to_string()),
                ("ctr_backend", "podman".into()),
                ("ctr_endpoint", String::new()),
                ("ctr_fit_secs", job.ctr_fit_secs.to_string()),
                ("sccache_endpoint", "http://entry:1".into()),
                ("check_sccache_endpoint", "http://check:2".into()),
            ],
        );
    }

    #[test_id(txj2leo)]
    #[test]
    fn remote_script_reads_every_argument_where_remote_args_puts_it() {
        let deny_list = "disabled\ttest:t0aaaaa\tsp-1\t-\n";
        let job = BatchJob {
            suites: Some("test-a.sh".into()),
            resume_url: Some("dir:resume".into()),
            resume_pass: None,
            lint: true,
            image_tag: Some("tag-sentinel".into()),
            fences: "fence\ttrue\n".into(),
            deny_list: deny_list.into(),
            only: "integration-tests".into(),
            round_batch: "batch-sentinel".into(),
            members: vec!["sp-a".into(), "sp-b".into()],
            upgrade_members: vec!["sp-a".into()],
            ..sample_job()
        };
        let filter = spira_config::unit_tier::DenyList::parse(deny_list)
            .unwrap()
            .config_filter_line();
        assert_reads_match(
            REMOTE_SCRIPT,
            &job,
            &[
                ("host_addr", "10.0.0.1".into()),
                ("port", "9430".into()),
                ("suites", "test-a.sh".into()),
                ("maxpar", "16".into()),
                ("toolchain", "1.82.0".into()),
                ("cache_home", "opt/spira/cargo".into()),
                ("registry", "registry.example/spira".into()),
                ("setup_alarm", "45".into()),
                ("cap", "900".into()),
                ("post_guard", "600".into()),
                ("lint", "1".into()),
                ("round_ref", "refs/rounds/7-abc".into()),
                ("round_sha", "abc".into()),
                ("testenv_limits", "testenv_suite_cap = 600\n".into()),
                ("resume_url", "dir:resume".into()),
                ("fences", "fence\ttrue\n".into()),
                ("want_tag", "tag-sentinel".into()),
                ("deny_list", deny_list.into()),
                ("deny_filter_line", filter),
                ("only", "integration-tests".into()),
                ("round_batch", "batch-sentinel".into()),
                ("members", "sp-a sp-b".into()),
                ("ctr_backend", "podman".into()),
                ("ctr_endpoint", String::new()),
                ("components", String::new()),
                ("ctr_fit_secs", job.ctr_fit_secs.to_string()),
                ("testenv_network", "default".into()),
                ("tailscale", "true".into()),
                ("testenv_fixture_security", BUILTIN_LIST.into()),
                ("resume_pass", String::new()),
                ("upgrade_members", "sp-a".into()),
            ],
        );
    }

    #[test_id(ts05wap)]
    #[test]
    fn the_foreign_script_mounts_the_warm_cache_only_when_it_is_sent_one() {
        let (_, rest) = FOREIGN_SCRIPT
            .split_once(r#"if [ -n "$cache_home" ]; then"#)
            .expect("conditional on $6");
        let (mounts, _) = rest.split_once("\nfi\n").expect("closed");
        for want in [
            format!(
                r#"-v "$cache_home/target:{}""#,
                spira_config::foreign_cache::CACHE_TARGET
            ),
            format!(
                r#"-v "$cache_home/cargo:{}""#,
                spira_config::foreign_cache::CACHE_CARGO
            ),
            format!(
                "-e CARGO_TARGET_DIR={}",
                spira_config::foreign_cache::CACHE_TARGET
            ),
            format!("-e CARGO_HOME={}", spira_config::foreign_cache::CACHE_CARGO),
            "-e CARGO_INCREMENTAL=0".to_string(),
        ] {
            assert!(mounts.contains(&want), "{want} missing from {mounts}");
        }
        assert!(FOREIGN_SCRIPT.contains("cache=()\n"));
    }

    #[test_id(to0fk8c)]
    #[test]
    fn a_ci_entry_needs_its_image_and_takes_a_workdir() {
        let a = |v: &[&str]| parse_run_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        let ok = a(&[
            "t",
            "--ci-entry",
            "X",
            "--ci-image",
            "I",
            "--ci-workdir",
            "w",
        ])
        .unwrap();
        assert_eq!(
            (
                ok.ci_entry.as_deref(),
                ok.ci_image.as_deref(),
                ok.ci_workdir.as_deref()
            ),
            (Some("X"), Some("I"), Some("w"))
        );
        let err = a(&["t", "--ci-entry", "X"]).unwrap_err();
        assert!(
            err.contains("--ci-entry") && err.contains("--ci-image"),
            "{err}"
        );
    }

    #[test_id(tm1uymr)]
    #[test]
    fn the_foreign_scripts_on_vm_word_is_the_one_the_flag_sends() {
        assert!(FOREIGN_SCRIPT.contains(&format!("on_host=\"{ON_HOST}\"")));
        let r = parse_run_args(&[
            "t".into(),
            "--ci-entry".into(),
            "X".into(),
            "--ci-on-host".into(),
        ])
        .unwrap();
        assert_eq!(r.ci_image.as_deref(), Some(ON_HOST));
    }

    #[test_id(t536igw)]
    #[test]
    fn the_foreign_script_runs_the_entry_inside_the_declared_image_unless_told_to_run_on_the_vm() {
        assert!(FOREIGN_SCRIPT.contains("\"${ctr_argv[@]}\" run --cidfile \"$rec.cid\" --rm -v \"$HOME/round-work:$workdir:Z\" -w \"$workdir\" --pids-limit \"$pids_limit\" \"${cache[@]}\" \"${deny[@]}\" \"${shared[@]}\" \"$image\" bash -c ': > .runtime/spira/batch-results/ci.started; printf \"round-vm: container pids.max %s\\n\" \"$(cat /sys/fs/cgroup/pids.max 2>&1)\"; exec bash -c \"$1\"' round-vm \"$entry\" 2>&1"));
        let marker = format!(
            "bash -c ': > {}{CI_STARTED_FILE}; ",
            REMOTE_RESULTS.trim_start_matches("round-work/")
        );
        let at = FOREIGN_SCRIPT
            .find(&marker)
            .expect("the container's shell writes the marker where the host pulls it from");
        assert!(
            at < FOREIGN_SCRIPT.find(r#"exec bash -c "$1""#).unwrap(),
            "the marker precedes the entry"
        );
        assert_eq!(
            FOREIGN_SCRIPT.matches(CI_STARTED_FILE).count(),
            2,
            "only the entry's own shell writes the marker: once in the container, once on the VM"
        );
        assert!(!FOREIGN_SCRIPT
            .lines()
            .any(|l| l.starts_with(r#"bash -c "$entry" 2>&1"#)));
        assert!(FOREIGN_SCRIPT.contains("round-vm: $ctr_backend pull $image failed"));
        let refusal = FOREIGN_SCRIPT.find(r#"[ -n "$pids_limit" ] || { echo "round-vm: the host sent no pids limit" >&2; exit 2; }"#).expect("an empty limit is refused");
        assert!(
            refusal < FOREIGN_SCRIPT.find("git clone").unwrap(),
            "refused before the clone"
        );
    }

    #[test_id(t38qtx9)]
    #[test]
    fn the_foreign_script_stamps_each_phase_and_cuts_the_entry_at_the_declared_cap() {
        for phase in ["clone", "pull", "entry"] {
            assert!(
                FOREIGN_SCRIPT.contains(&format!("\nphase {phase}\n")),
                "phase {phase} is stamped"
            );
        }
        assert!(FOREIGN_SCRIPT
            .contains(">> \"$HOME/round-work/.runtime/spira/batch-results/round-phases\""));
        assert!(FOREIGN_SCRIPT.contains("> \"$res/round-phase\""));
        let entry = FOREIGN_SCRIPT.find("\nphase entry\n").unwrap();
        let run = FOREIGN_SCRIPT
            .find("timeout -k 5 \"$9\" \"${ctr_argv[@]}\" run ")
            .expect("the entry runs under the cap");
        assert!(
            entry < run && !FOREIGN_SCRIPT[..entry].contains("timeout -k"),
            "the cap covers the entry alone"
        );
        let cut = &FOREIGN_SCRIPT[run..FOREIGN_SCRIPT.find("> \"$res/ci.result\"").unwrap()];
        assert!(
            cut.contains("[ \"$rc\" -eq 124 ] || [ \"$rc\" -eq 137 ]"),
            "{cut}"
        );
        assert!(
            cut.contains(
                "echo \"over-cap guard=ci-entry-cap phase=entry elapsed=${spent}s cap=${9}s"
            ),
            "{cut}"
        );
        assert!(
            cut.contains("> \"$res/round-fault-kind\"") && cut.contains("exit 124"),
            "a cut writes no ci.result: {cut}"
        );
    }

    #[test_id(t0p6ycb)]
    #[test]
    fn a_deny_list_file_is_read_at_parse_time_and_a_bad_or_missing_one_is_refused() {
        let d = crate::testutil::TempDir::new();
        let good = d.path().join("good");
        std::fs::write(&good, "disabled\ttest:t0aaaaa\t-\t-\n").unwrap();
        let a = parse_run_args(&["t".into(), "--deny-list".into(), good.display().to_string()])
            .unwrap();
        assert_eq!(
            a.deny_list.as_deref(),
            Some("disabled\ttest:t0aaaaa\t-\t-\n")
        );
        assert!(parse_run_args(&["t".into()]).unwrap().deny_list.is_none());
        let bad = d.path().join("bad");
        std::fs::write(&bad, "nonsense\n").unwrap();
        assert!(
            parse_run_args(&["t".into(), "--deny-list".into(), bad.display().to_string()])
                .unwrap_err()
                .contains("line 1")
        );
        assert!(parse_run_args(&[
            "t".into(),
            "--deny-list".into(),
            d.path().join("nonexistent").display().to_string()
        ])
        .is_err());
    }

    #[test_id(t10nz32)]
    #[test]
    fn remote_command_carries_the_deny_list_and_its_composed_words_last() {
        let text = "disabled\ttest:t0aaaaa\tsp-1\t-\ndisabled\ttest:t0bbbbb\tsp-2\t-\n";
        let deny = spira_config::unit_tier::DenyList::parse(text).unwrap();
        let mut job = BatchJob {
            deny_list: text.into(),
            ..sample_job()
        };
        let cmd = remote_command(&job);
        let tail = format!(
            "'{}' '{}' 'registry.example/rust:1' 'work' '' '32768' '' '' 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''",
            text,
            deny.config_filter_line()
        );
        assert!(cmd.ends_with(&tail), "{cmd}");
        job.deny_list = String::new();
        assert!(remote_command(&job).ends_with(
            " '' '' 'registry.example/rust:1' 'work' '' '32768' '' '' 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''"
        ));
    }

    #[test_id(thuax12)]
    #[test]
    fn only_names_one_step_the_vm_runs_after_set_up_and_the_round_lints_nothing_around_it() {
        let a = parse_run_args(&args(&["t", "--base", "main", "--only", "test-x.sh"])).unwrap();
        assert_eq!(a.only.as_deref(), Some("test-x.sh"));
        assert!(
            !lints(&a)
                && lints(&RunArgs {
                    only: None,
                    ..a.clone()
                })
        );
        for bad in [
            &["t", "--only", "a b"][..],
            &["t", "--only", ""],
            &["t", "--only", "x", "--suites", "y"],
            &["t", "--only"],
        ] {
            assert!(
                parse_run_args(&args(bad)).unwrap_err().contains("--only"),
                "{bad:?}"
            );
        }
        let job = BatchJob {
            only: "integration-tests".into(),
            ..sample_job()
        };
        assert!(remote_command(&job).ends_with(
            " 'work' 'integration-tests' '32768' '' '' 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''"
        ));
        let only = REMOTE_SCRIPT.find("if [ -n \"$only\" ]; then").unwrap();
        let exit = only + REMOTE_SCRIPT[only..].find("exit \"$rc\"\nfi\n").unwrap();
        assert!(
            REMOTE_SCRIPT[exit..].starts_with("exit \"$rc\"\nfi\nphase unit-tests\n"),
            "the only step ends the script before the unit tier"
        );
        assert!(
            REMOTE_SCRIPT[only..exit].contains("--suites \"$only\" round")
                && !REMOTE_SCRIPT[only..exit].contains("spira-lint")
        );
    }

    #[test_id(t30t2bt)]
    #[test]
    fn the_script_exports_the_deny_list_before_the_first_testenv_and_into_the_launcher_env() {
        let export = REMOTE_SCRIPT
            .find("export SPIRA_TEST_DENY_LIST=\"$HOME/round-deny-list\"")
            .unwrap();
        assert!(
            REMOTE_SCRIPT
                .find("printf '%s' \"$deny_list\" > ~/round-deny-list")
                .unwrap()
                < export
        );
        assert!(export < REMOTE_SCRIPT.find("testenv container tag").unwrap());
        assert!(export < REMOTE_SCRIPT.find("testenv --mode parallel").unwrap());
        assert!(
            REMOTE_SCRIPT.contains("export SPIRA_TEST_DENY_LIST=%q"),
            "the attribution reruns source it"
        );
        assert!(
            !script_fn("integ_cargo").contains("skip"),
            "the deny list reaches the tier through the nextest config"
        );
        assert!(REMOTE_SCRIPT.contains("\"$HOME/round-nextest.toml\" \"$deny_filter_line\""));
    }

    #[test_id(tt7rdl5)]
    #[test]
    fn the_rounds_test_runs_enter_the_sandbox_once_and_its_build_does_not() {
        let enters = |name: &str| script_fn(name).contains("test_env ");
        assert!(enters("unit_nextest") && enters("integ_cargo"));
        let only = REMOTE_SCRIPT
            .split("    integration-tests)\n")
            .nth(1)
            .and_then(|a| a.split(";;").next())
            .unwrap();
        assert!(
            only.contains("test_env ") && !only.contains("unit_env "),
            "--only integration-tests: {only}"
        );
        assert!(
            !script_fn("unit_cargo").contains("test_env"),
            "the build stays outside the sandbox"
        );
        let tail = |f: &str| {
            UNIT_ENV_FN
                .split(f)
                .nth(1)
                .unwrap()
                .lines()
                .find(|l| l.contains("cargo \"$@\""))
                .unwrap()
                .trim()
                .to_string()
        };
        assert!(tail("test_env() {").ends_with("tools/test-sandbox/runner --around cargo \"$@\""));
        assert_eq!(tail("unit_env() {"), "cargo \"$@\"");
    }

    #[test_id(tlprmgr)]
    #[test]
    fn the_rounds_integration_command_is_nextest_over_the_rounds_config_and_passes_no_skips() {
        let body = script_fn("integ_cargo");
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                &format!(
                    "daemon_tests() {{ echo daemon-pass; }}\ntest_env() {{ echo \"$*\"; }}\n{body}\ninteg_cargo"
                ),
            ])
            .output()
            .unwrap();
        let first = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap()
            .to_string();
        let words = spira_config::unit_tier::integration_words(
            "\"$HOME/round-nextest.toml\"",
            Some("dev"),
            "--workspace",
            None,
        )
        .replace('\'', "");
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            first,
            words.replace("\"$HOME", &home).replace("toml\"", "toml")
        );
        assert!(first.starts_with("nextest run --config-file "), "{first}");
    }

    #[test_id(tjqo63r)]
    #[test]
    fn the_config_the_script_writes_is_the_one_the_gate_writes() {
        let deny =
            spira_config::unit_tier::DenyList::parse("disabled\ttest:t0aaaaa\t-\t-\n").unwrap();
        let d = crate::testutil::TempDir::new();
        let f = REMOTE_SCRIPT.find("write_unit_nextest_config() {").unwrap();
        let func = &REMOTE_SCRIPT[f..f + REMOTE_SCRIPT[f..].find("\n}\n").unwrap() + 3];
        let out = d.path().join("c.toml");
        let ok = std::process::Command::new("bash")
            .args([
                "-c",
                &format!("{func}\nwrite_unit_nextest_config 7 3 11 4 \"$1\" \"$2\""),
                "bash",
                out.to_str().unwrap(),
                &deny.config_filter_line(),
            ])
            .status()
            .unwrap();
        assert!(ok.success());
        assert_eq!(
            std::fs::read_to_string(out).unwrap(),
            spira_config::unit_tier::nextest_config((7, 3), (11, 4), &deny, "debug")
        );
    }

    #[test_id(t319hcz)]
    #[test]
    fn the_round_config_writer_is_defined_before_the_script_first_calls_it() {
        let defined = REMOTE_SCRIPT
            .find("\nwrite_round_nextest_config() {")
            .expect("defined");
        let called = REMOTE_SCRIPT
            .match_indices("write_round_nextest_config\n")
            .map(|(i, _)| i)
            .next()
            .expect("called");
        assert!(
            defined < called,
            "bash runs top down: the ONLY integration-tests step calls it first"
        );
    }

    // Runs bash: the writer exists only as shell text. spira-config is stubbed so a test builds no binary.
    #[test_id(ta7a5ym)]
    #[test]
    fn each_round_deadline_comes_from_its_own_config_key_and_an_unreadable_tests_key_refuses() {
        let d = crate::testutil::TempDir::new();
        std::fs::create_dir_all(d.path().join("target/release")).unwrap();
        testkit::write_exe(
            d.path().join("target/release/spira-config"),
            "#!/bin/sh\n[ \"$2\" != \"$FAIL_KEY\" ] || exit 1\ncase \"$2\" in\nspira.unit_test_deadline_secs) echo 7 ;;\nspira.unit_test_deadline_periods) echo 3 ;;\nspira.integration_test_deadline_secs) echo 11 ;;\nspira.integration_test_deadline_periods) echo 4 ;;\n*) exit 1 ;;\nesac\n",
        );
        let body = format!(
            "{}{}write_round_nextest_config",
            script_fn("write_unit_nextest_config"),
            script_fn("write_round_nextest_config")
        );
        let run = |fail: &str| {
            std::process::Command::new("bash")
                .args(["-c", &body])
                .current_dir(d.path())
                .env("HOME", d.path())
                .env("FAIL_KEY", fail)
                .env("deny_filter_line", "")
                .output()
                .unwrap()
        };
        assert!(run("").status.success());
        let written = std::fs::read_to_string(d.path().join("round-nextest.toml")).unwrap();
        assert_eq!(
            written,
            spira_config::unit_tier::nextest_config((7, 3), (11, 4), &Default::default(), "debug")
        );
        for key in [
            "spira.integration_test_deadline_secs",
            "spira.integration_test_deadline_periods",
        ] {
            let out = run(key);
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{key}: {err}");
            assert!(
                err.contains("spira.integration_test_deadline_secs")
                    && err.contains("spira.integration_test_deadline_periods"),
                "{err}"
            );
        }
    }

    /// A rerun checks the survivors' tree out over `round-work`, so layers that name files
    /// inside it would change under every later leg; the legs must read a copy.
    #[test_id(tazaxh0)]
    #[test]
    fn the_rounds_config_layers_survive_a_later_checkout_of_the_survivors_tree() {
        let from = REMOTE_SCRIPT
            .find("export SPIRA_TOML=\"$HOME/round-base-complete.toml:")
            .unwrap();
        let to = REMOTE_SCRIPT.find("SPIRA_HOME=\"$HOME/round-work/spira\" SPIRA_TOML=\"$SPIRA_TOML\" target/release/spira-config validate").unwrap();
        let d = crate::testutil::TempDir::new();
        std::fs::create_dir_all(d.path().join("round-work/target/release")).unwrap();
        let complete = std::fs::read_to_string(
            spira_config::resolve::locate_home_for_process()
                .unwrap()
                .join("testlib/complete.toml"),
        )
        .unwrap();
        let base_fixture = d.path().join("round-base-complete.toml");
        std::fs::write(&base_fixture, &complete).unwrap();
        std::fs::write(
            d.path().join("round-config.toml"),
            "[spira]\nrun = \"/vm/run\"\n",
        )
        .unwrap();
        let stage = d.path().join("round-work/target/release/release");
        testkit::write_exe(&stage, "#!/bin/sh\nprintf '%s' \"$SPIRA_TOML\"\n");
        let out = std::process::Command::new("bash")
            .args([
                "-c",
                &format!(
                    "set -euo pipefail\nctr_backend=podman ctr_endpoint= testenv_network=default tailscale=true testenv_fixture_security='[\"builtin\"]'\ncd \"$HOME/round-work\"\n{}\nprintf %s \"$SPIRA_TOML\"",
                    &REMOTE_SCRIPT[from..to]
                ),
            ])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let spec = String::from_utf8(out.stdout).unwrap();
        let without_key: String = complete
            .lines()
            .filter(|l| !l.starts_with("lc_ship_secs"))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&base_fixture, without_key).unwrap();
        let declared = spira_config::load(std::path::Path::new(&spec))
            .unwrap()
            .spira
            .unwrap()
            .get_u32("SPIRA_LC_SHIP_SECS")
            .unwrap();
        assert_eq!(
            declared,
            Some(3),
            "the legs' config still declares the key after the checkout; spec {spec}"
        );
    }

    #[test_id(tyhrkou)]
    #[test]
    fn the_round_config_carries_the_hosts_testenv_limits_not_the_fixtures() {
        let cfg = REMOTE_SCRIPT
            .find("cat > \"$HOME/round-config.toml\"")
            .unwrap();
        let end = cfg + REMOTE_SCRIPT[cfg..].find("ROUNDCFG\nexport").unwrap();
        assert!(
            REMOTE_SCRIPT[cfg..end].contains("\n$testenv_limits\n"),
            "the heredoc declares the host's limits over the fixture"
        );
        assert!(
            REMOTE_SCRIPT.contains("[ -n \"$testenv_limits\" ] ||"),
            "no limits sent is a refusal"
        );
    }

    #[test_id(tpumj7v)]
    #[test]
    fn the_round_config_declares_testenvs_scratch_root_outside_the_checkout() {
        let cfg = REMOTE_SCRIPT
            .find("cat > \"$HOME/round-config.toml\"")
            .unwrap();
        let end = cfg + REMOTE_SCRIPT[cfg..].find("ROUNDCFG\nexport").unwrap();
        assert!(
            REMOTE_SCRIPT[cfg..end].contains("\ntestenv_scratch_root = \"$HOME/round-scratch\"\n"),
            "testenv refuses a round whose config leaves its scratch root undeclared"
        );
    }

    #[test_id(tb8m9c6)]
    #[test]
    fn the_round_config_declares_the_preflights_cache_root_beside_the_scratch_root() {
        let cfg = REMOTE_SCRIPT
            .find("cat > \"$HOME/round-config.toml\"")
            .unwrap();
        let end = cfg + REMOTE_SCRIPT[cfg..].find("ROUNDCFG\nexport").unwrap();
        assert!(
            REMOTE_SCRIPT[cfg..end]
                .contains("\npreflight_cache_root = \"$HOME/round-preflight\"\n"),
            "the preflight refuses a round whose config leaves its cache root undeclared"
        );
    }

    #[test_id(tndmqyg)]
    #[test]
    fn an_early_lint_red_exit_stops_the_sampler_that_holds_the_ssh_channel_open() {
        let red = REMOTE_SCRIPT
            .find("LINT/FENCE RED before the suites")
            .expect("the early exit");
        let exit = red + REMOTE_SCRIPT[red..].find("exit 1").unwrap();
        assert!(
            REMOTE_SCRIPT[red..exit].contains("kill \"$sampler_pid\""),
            "a live background sampler keeps ssh waiting after the script exits"
        );
    }

    #[test_id(t63ylop)]
    #[test]
    fn the_round_config_places_the_home_repo_at_the_vm_checkout_with_its_base() {
        let start = REMOTE_SCRIPT.find("<<ROUNDCFG").unwrap();
        let end = start + REMOTE_SCRIPT[start..].find("\nROUNDCFG\n").unwrap();
        let cfg = &REMOTE_SCRIPT[start..end];
        let sec = cfg
            .find("[repo.spira]")
            .expect("the round config declares where spira is on the VM");
        assert!(cfg[sec..].contains("path = \"$HOME/round-work\""), "{cfg}");
        assert!(cfg[sec..].contains("base = \"origin/base\""), "{cfg}");
    }

    /// The VM's own tool directories, declared: every child PATH a tree's binary builds is
    /// the declared release plus `spira.path`, never the script's inherited PATH, and the
    /// VM's dolt and cargo live outside the release. The scratch root is declared with it.
    #[test_id(tclbqrc)]
    #[test]
    fn the_round_config_declares_the_vms_toolchain_and_scratch_root() {
        let start = REMOTE_SCRIPT.find("<<ROUNDCFG").unwrap();
        let end = start + REMOTE_SCRIPT[start..].find("\nROUNDCFG\n").unwrap();
        let cfg = &REMOTE_SCRIPT[start..end];
        let spira = &cfg[..cfg.find("[repo.spira]").unwrap()];
        assert!(
            spira.contains("\npath = \"$HOME/spira-env/bin:$CARGO_HOME/bin:$HOME/.cargo/bin\"\n"),
            "{cfg}"
        );
        assert!(
            spira.contains("\ntestenv_scratch_root = \"$HOME/round-scratch\"\n"),
            "{cfg}"
        );
        let mk = REMOTE_SCRIPT
            .find("mkdir -p \"$HOME/round-work/.runtime/spira\" \"$HOME/round-scratch\"")
            .expect("the scratch root is made before the config names it");
        assert!(
            mk < start,
            "the scratch root exists before any tree binary reads the config"
        );
    }

    /// The rendered round config parses as strict TOML: release config-stage on the VM refuses
    /// a duplicate key, so two writers landing the same line kill every round before its suites.
    #[test_id(twaoxth)]
    #[test]
    fn the_rendered_round_config_parses_as_strict_toml_with_each_key_once() {
        let start = REMOTE_SCRIPT.find("<<ROUNDCFG\n").unwrap() + "<<ROUNDCFG\n".len();
        let end = start + REMOTE_SCRIPT[start..].find("\nROUNDCFG\n").unwrap();
        let rendered = REMOTE_SCRIPT[start..end]
            .replace("$maxpar", "16")
            .replace("$testenv_limits", "testenv_suite_cap = 600")
            .replace("$testenv_network", "offline")
            .replace("$testenv_fixture_security", BUILTIN_LIST)
            .replace("$ctr_backend", "podman")
            .replace("$ctr_endpoint", "")
            .replace("$tailscale", "false")
            .replace("$HOME", system_paths::ROOT_HOME)
            .replace("$CARGO_HOME", "opt/spira/cargo");
        assert!(
            !rendered.contains('$'),
            "every heredoc variable is rendered: {rendered}"
        );
        let cfg: toml::Table =
            toml::from_str(&rendered).unwrap_or_else(|e| panic!("{e}\n{rendered}"));
        assert_eq!(
            cfg["spira"]["testenv_scratch_root"].as_str(),
            Some(format!("{}/round-scratch", system_paths::ROOT_HOME).as_str())
        );
    }

    #[test_id(txrvaak)]
    #[test]
    fn the_round_config_names_the_home_repo_not_its_path() {
        let scripts = [
            ("run.rs", REMOTE_SCRIPT, "ROUNDCFG\nexport"),
            (
                "template.sh",
                include_str!("template.sh"),
                "TEMPLATECFG\nexport",
            ),
        ];
        for (name, script, end) in scripts {
            let cfg = script
                .find("home_repo")
                .unwrap_or_else(|| panic!("{name} declares home_repo"));
            let line = script[cfg..].lines().next().unwrap();
            assert!(script[cfg..].contains(end), "{name}");
            assert!(
                !line.contains('/') && !line.contains('$'),
                "a path as the repo name is an unsafe resume key segment ({name}): {line}"
            );
        }
    }

    #[test_id(tkefv03)]
    #[test]
    fn a_host_round_resumes_from_a_local_directory_and_makes_no_s3_call() {
        let home = Path::new("round/home");
        let url = resume_url_for(
            crate::host::HOST_HANDLE,
            true,
            Some("s3://bkt/pre"),
            Some(home),
        )
        .unwrap();
        assert_eq!(url, "dir:round/home/round-resume");
        assert_eq!(
            resume_url_for("i-1", true, Some("s3://bkt/pre"), Some(home)).as_deref(),
            Some("s3://bkt/pre")
        );
        assert_eq!(
            resume_url_for(
                crate::host::HOST_HANDLE,
                false,
                Some("s3://bkt/pre"),
                Some(home)
            ),
            None
        );
        let dir_branch = REMOTE_SCRIPT
            .find(r#"elif [ "${resume_url#dir:}""#)
            .expect("a dir: prefix has its own branch");
        let probe = REMOTE_SCRIPT.find("resume_probe() {").unwrap();
        assert!(dir_branch < probe, "the dir: branch precedes the S3 probe");
    }

    #[test_id(tcwugs4)]
    #[test]
    fn resume_credentials_reach_only_a_proxmox_vm_and_never_the_command_line() {
        let job = BatchJob {
            host_addr: "h".into(),
            mirror_port: 1,
            suites: None,
            maxpar: 1,
            toolchain: None,
            components: vec![],
            cache_home: None,
            testenv_registry: None,
            resume_url: Some("s3://bkt/pre".into()),
            resume_pass: None,
            setup_alarm_secs: 1,
            cap_secs: 1,
            testenv_limits: "x".into(),
            post_guard_secs: 1,
            ctr_fit_secs: 1,
            lint: false,
            image_tag: None,
            ssh_log: PathBuf::from("ssh.log"),
            round_ref: "r".into(),
            round_sha: "s".into(),
            ci_entry: None,
            ci_image: None,
            ci_workdir: None,
            fences: String::new(),
            deny_list: String::new(),
            only: String::new(),
            pids_limit: 1,
            testenv_network: Network::Default,
            testenv_security: FixtureSecurity::Builtin,
            tailscale: true,
            round_batch: String::new(),
            members: Vec::new(),
            upgrade_members: Vec::new(),
            sccache_endpoint: String::new(),
            check_sccache_endpoint: String::new(),
            container: Backend::Podman,
            cancel: Default::default(),
        };
        assert!(remote_command(&job).ends_with(
            "'x' 's3://bkt/pre' '' '' '' '' '' '' '' '1' '' '' 'podman' '' '' '1' 'default' 'true' '[\"builtin\"]' '' '' '' ''"
        ));
        assert!(
            !REMOTE_SCRIPT.contains("AWS_SECRET_ACCESS_KEY"),
            "the script never carries a key"
        );
        let remote = FakeRemote::green();
        push_resume_credentials(&remote, "10.0.0.2", Path::new("creds"));
        assert_eq!(
            *remote.pushes.lock().unwrap(),
            vec![(
                PathBuf::from("creds"),
                REMOTE_RESUME_CREDENTIALS.to_string()
            )]
        );
    }

    #[test_id(t1144ma)]
    #[test]
    fn remote_script_checks_cargo_before_paying_for_the_clone() {
        let check = REMOTE_SCRIPT
            .find("command -v cargo")
            .expect("checks for cargo");
        let clone = REMOTE_SCRIPT.find("git clone").expect("clones the mirror");
        assert!(
            check < clone,
            "cargo must be checked before the clone, not after it fails"
        );
        let path_export = REMOTE_SCRIPT
            .find(r#"export PATH="${cache_home:-$HOME/.cargo}/bin:$system_path""#)
            .expect("puts cargo's install dirs on PATH");
        assert!(
            path_export < check,
            "PATH must be widened before the check that reads it"
        );
    }

    #[test_id(t6uqvyw)]
    #[test]
    fn measurement_reads_flat_nested_and_empty_results() {
        let d = TempDir::new();
        let flat = d.path().join("flat");
        fs::create_dir_all(&flat).unwrap();
        fs::write(
            flat.join("test-a.sh.result"),
            "ok 1 3 - serial explicit 0\n",
        )
        .unwrap();
        fs::write(
            flat.join("test-b.sh.result"),
            "ok 1 4 - serial explicit 0\n",
        )
        .unwrap();
        assert_eq!(results_leaf(&flat), Some(flat.clone()));
        assert_eq!(suite_wall_sum(&flat), 7);
        let nested = d.path().join("nested");
        fs::create_dir_all(nested.join("deadbeef")).unwrap();
        fs::write(
            nested.join("deadbeef/test-c.sh.result"),
            "ok 1 5 - serial explicit 0\n",
        )
        .unwrap();
        assert_eq!(results_leaf(&nested), Some(nested.join("deadbeef")));
        let empty = d.path().join("empty");
        fs::create_dir_all(&empty).unwrap();
        assert_eq!(results_leaf(&empty), None);
        assert_eq!(suite_wall_sum(&empty), 0);
        fs::write(
            flat.join("runner.meta"),
            "nproc=8\nmaxpar=16\nbuild_wall_s=42\n",
        )
        .unwrap();
        assert_eq!(build_wall(&flat), Some(42));
        assert_eq!(build_wall(&empty), None);
    }

    fn manifest(dir: &Path, tree: &str, exes: &[(&str, &str)]) {
        use sha2::{Digest, Sha256};
        let listed: Vec<Value> = exes
            .iter()
            .map(|(name, body)| {
                let sha: String = Sha256::digest(body.as_bytes())
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                serde_json::json!({"name": name, "sha256": sha})
            })
            .collect();
        let text = serde_json::json!({"schema": 1, "tree": tree, "executables": listed});
        fs::write(dir.join(crate::bins::MANIFEST_FILE), text.to_string()).unwrap();
    }

    fn exe(p: &Path) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        exe_with(p, "x");
    }

    /// An executable-moded fixture written in-process: no test here runs it, so no forked
    /// child can hold its write descriptor across an exec (the ETXTBSY race testkit::write_exe
    /// exists for), and a unit test spawns no shell to make it.
    fn exe_with(p: &Path, body: &str) {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o755)
            .open(p)
            .unwrap();
        f.write_all(body.as_bytes()).unwrap();
    }

    #[test_id(tfphs7n)]
    #[test]
    fn a_full_filesystem_failure_is_reported_with_its_five_largest_entries() {
        let d = testkit::TempDir::new("hostdisk");
        for (name, n) in [
            ("a", 1usize),
            ("b", 7),
            ("c", 3),
            ("d", 9),
            ("e", 5),
            ("f", 2),
            ("g", 8),
        ] {
            fs::write(d.path().join(name), vec![0u8; n * 1024]).unwrap();
        }
        let largest: Vec<String> = largest_entries(d.path(), 5)
            .iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(largest, ["d", "g", "b", "e", "c"]);
        let report = host_disk_report(
            "tar: spira-install: Cannot write: Disk quota exceeded",
            d.path(),
        )
        .expect("a quota failure is reported");
        assert!(
            report.contains(spira_config::host_disk::REPORT_MARK)
                && report.contains("is full")
                && report.contains("largest:"),
            "{report}"
        );
        assert_eq!(host_disk_report("Permission denied", d.path()), None);
    }

    #[test_id(twgl663)]
    #[test]
    fn binaries_of_another_tree_are_refused_and_nothing_installed() {
        let d = TempDir::new();
        let (pulled, target) = (d.path().join("pulled"), d.path().join("wt/target/release"));
        exe(&pulled.join("fakebin"));
        let e = install_bins(&pulled, "expectedsha", Some("wrongsha"), None, &target).unwrap_err();
        assert!(e.contains("wrongsha") && e.contains("expectedsha"), "{e}");
        assert!(e.contains("refusing binaries"), "{e}");
        let none = install_bins(
            &pulled,
            "expectedsha",
            None,
            Some("FAULT install (last phase up)"),
            &target,
        )
        .unwrap_err();
        assert!(
            none.contains("batch verdict FAULT install (last phase up)"),
            "{none}"
        );
        let none = install_bins(&pulled, "expectedsha", None, None, &target).unwrap_err();
        assert!(
            none.contains("reported no tested tree")
                && !none.contains("refusing")
                && !none.contains("<none"),
            "{none}"
        );
        assert!(!target.exists());
    }

    #[test_id(t9806u1)]
    #[test]
    fn the_batch_cause_is_its_last_verdict_and_the_phase_it_died_in() {
        let d = TempDir::new();
        let sub = d.path().join("key");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(batch_cause(d.path()), None);
        fs::write(
            sub.join("run.events"),
            "1 phase resolve\n2 phase up\n3 verdict FAULT install\n",
        )
        .unwrap();
        assert_eq!(
            batch_cause(d.path()).as_deref(),
            Some("FAULT install (last phase up)")
        );
    }

    #[test_id(tz745mr)]
    #[test]
    fn binaries_of_this_tree_land_where_land_local_reads_them() {
        let d = TempDir::new();
        let (pulled, target) = (d.path().join("pulled"), d.path().join("wt/target/release"));
        exe(&pulled.join("fakebin"));
        fs::write(pulled.join("not-executable"), "x").unwrap();
        manifest(&pulled, "expectedsha", &[("fakebin", "x")]);
        let killed = d.path().join("wt/target/.release.installing");
        exe(&killed.join("leftover"));
        install_bins(&pulled, "expectedsha", Some("expectedsha"), None, &target).unwrap();
        assert!(target.join("fakebin").is_file());
        assert!(!target.join("not-executable").exists());
        assert!(!killed.exists());
        assert!(!target.join("leftover").exists());
        let none = install_bins(
            &d.path().join("absent"),
            "expectedsha",
            Some("expectedsha"),
            None,
            &target,
        )
        .unwrap_err();
        assert!(none.contains(crate::bins::MANIFEST_FILE), "{none}");
    }

    // In this tier because the round script's functions are private to this module.
    #[test_id(ty7du98)]
    #[test]
    fn what_the_round_script_stages_is_accepted_as_the_build_of_its_tree() {
        let d = TempDir::new();
        let work = d.path().join("round-work");
        let release = work.join("target/release");
        fs::create_dir_all(release.join("deps")).unwrap();
        testkit::git(&work, &["init", "-q"]);
        fs::write(work.join("f"), "x").unwrap();
        testkit::git(&work, &["add", "f"]);
        testkit::git(&work, &["commit", "-qm", "tree"]);
        for (name, body) in [("alpha", "a"), ("beta", "b")] {
            exe_with(&release.join(name), body);
        }
        fs::write(release.join("alpha.d"), "not executable").unwrap();
        let script = format!(
            "set -euo pipefail\n{}\ncd \"$HOME/round-work\"\nstage_bins",
            script_fn("stage_bins")
        );
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", d.path())
            .env("PATH", testkit::script_path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let tree = testkit::git(&work, &["rev-parse", "HEAD^{tree}"]);
        let built = crate::bins::verify(&d.path().join("round-bins"), tree.trim()).unwrap();
        let names: Vec<&str> = built.executables.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["alpha", "beta"]);
    }

    #[test_id(tuqkffl)]
    #[test]
    fn a_manifest_with_an_unknown_field_or_an_unlisted_executable_is_refused() {
        let d = TempDir::new();
        let pulled = d.path().join("pulled");
        exe(&pulled.join("alpha"));
        manifest(&pulled, "t", &[("alpha", "x")]);
        crate::bins::verify(&pulled, "t").unwrap();
        exe(&pulled.join("extra"));
        let e = crate::bins::verify(&pulled, "t").unwrap_err();
        assert!(e.contains("extra is not listed"), "{e}");
        fs::remove_file(pulled.join("extra")).unwrap();
        let text = fs::read_to_string(pulled.join(crate::bins::MANIFEST_FILE)).unwrap();
        let text = text.replacen('{', r#"{"note":1,"#, 1);
        fs::write(pulled.join(crate::bins::MANIFEST_FILE), text).unwrap();
        let e = crate::bins::verify(&pulled, "t").unwrap_err();
        assert!(e.contains("malformed") && e.contains("note"), "{e}");
        manifest(&pulled, "t", &[("alpha", "other bytes")]);
        let e = crate::bins::verify(&pulled, "t").unwrap_err();
        assert!(e.contains("alpha: listed sha256"), "{e}");
    }

    #[test_id(t8a1353)]
    #[test]
    fn tsd_rows_are_tagged_and_deduplicated() {
        let d = TempDir::new();
        let src = d.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(
            src.join("suite.jsonl"),
            "{\"suite\":\"a\",\"secs\":3}\nnot json\n{\"suite\":\"b\"}\n",
        )
        .unwrap();
        let run = d.path().join("run");
        assert_eq!(merge_tsd(&src, &run, "123", 16, 24, None).unwrap(), 2);
        assert_eq!(
            merge_tsd(&src, &run, "123", 16, 24, None).unwrap(),
            0,
            "a re-merge adds nothing"
        );
        let rows: Vec<Value> = fs::read_to_string(run.join("tsd/suite.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["ran_on"], "123");
        assert_eq!(rows[0]["vcpus"], 16);
        assert_eq!(rows[0]["maxpar"], 24);
        assert_eq!(rows[0]["secs"], 3);
    }

    #[test_id(ttbvtys)]
    #[test]
    fn vm_signals_go_to_the_store_and_a_re_merge_adds_no_second_row() {
        let d = TempDir::new();
        let src = d.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("vm-signals.jsonl"), "{\"ts\":\"2026-10-22T10:00:00Z\",\"host\":\"vm\",\"family\":\"vm-signals\",\"iowait_pct\":4.5,\"steal_pct\":0.0}\n").unwrap();
        let run = d.path().join("run");
        let store = spira_otel::fixture::FakeStore::start();
        merge_tsd(&src, &run, "123", 16, 24, Some(store.addr())).unwrap();
        merge_tsd(&src, &run, "123", 16, 24, Some(store.addr())).unwrap();
        assert!(
            !run.join("tsd/vm-signals.jsonl").exists(),
            "a moved family has no file"
        );
        let rows = tsd::store::Reader::new(Some(store.addr()))
            .unwrap()
            .rows("vm-signals", 0)
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (
                rows[0]["iowait_pct"].as_f64(),
                rows[0]["ran_on"].as_str(),
                rows[0]["vcpus"].as_i64()
            ),
            (Some(4.5), Some("123"), Some(16))
        );
        let err = merge_tsd(&src, &run, "123", 16, 24, None).unwrap_err();
        assert!(
            err.contains("not stored"),
            "an unreachable store is an error, not a silent drop: {err}"
        );
    }

    // ── run end to end against fakes ────────────────────────────────────────────────

    #[test_id(tcaamz0)]
    #[test]
    fn a_mirror_daemon_starts_in_its_own_unit_and_never_detaches() {
        let argv = mirror_start_argv(
            Path::new("bin/git"),
            "10.0.0.1",
            9430,
            Path::new("s"),
            Path::new("s/git-daemon.pid"),
        );
        assert_eq!(argv[0], "systemd-run");
        for want in ["--user", "--unit=round-vm-mirror", "--collect"] {
            assert!(argv.iter().any(|a| a == want), "{want} missing: {argv:?}");
        }
        let dash = argv
            .iter()
            .position(|a| a == "--")
            .expect("a -- before the command");
        assert_eq!(argv[dash + 1], "bin/git");
        assert!(!argv.iter().any(|a| a == "--detach"));
    }

    #[test_id(tk20u6k)]
    #[test]
    fn a_live_mirror_in_a_round_scope_is_replaced_not_reused() {
        let app = "0::/user.slice/user-1000.slice/user@1000.service/app.slice/"; // not a path: a /proc/<pid>/cgroup line
        let scope = format!("{app}spira-round-spira.5c9f91aac11e-1796154452-0.scope");
        let unit = format!("{app}round-vm-mirror.service");
        assert_eq!(
            mirror_action(true, Some("a"), "a", &scope),
            MirrorAction::Replace
        );
        assert_eq!(
            mirror_action(true, Some("a"), "a", &unit),
            MirrorAction::Reuse
        );
        assert_eq!(
            mirror_action(false, Some("a"), "a", &unit),
            MirrorAction::Start
        );
        assert_eq!(
            mirror_action(true, Some("b"), "a", &unit),
            MirrorAction::Replace
        );
    }

    #[test_id(tk424mp)]
    #[test]
    fn a_lost_start_race_waits_for_the_winner() {
        assert!(start_lost_race(
            "Unit round-vm-mirror.service already exists."
        ));
        assert!(!start_lost_race(
            "Failed to connect to bus: No such file or directory"
        ));
    }

    #[test_id(tfbdpj5)]
    #[test]
    fn host_addresses_reads_ip_br_addr() {
        let out = "lo UNKNOWN 127.0.0.1/8 ::1/128\neth0 UP 192.168.15.174/22 fe80::1/64\n";
        let a = host_addresses(out);
        assert!(a.iter().any(|x| x == "192.168.15.174") && a.iter().any(|x| x == "127.0.0.1"));
        assert!(!a.iter().any(|x| x == "192.168.1.56"));
    }

    const DOWN: &str = "container backend docker at unix:///run/user/1/docker.sock: the daemon does not answer (refused)";
    const DOCKER: &str = "unix:///run/user/1/docker.sock";

    struct FakeHost;
    impl Host for FakeHost {
        fn is_checkout(&self, tree: &Path) -> bool {
            !tree.ends_with("not-a-repo")
        }
        fn head(&self, _: &Path) -> Result<(String, String), String> {
            Ok(("commitsha".into(), "treesha".into()))
        }
        fn prepare_mirror(&self, _: &Path, _: &str) -> Result<(), String> {
            Ok(())
        }
        fn drop_round_ref(&self, _: &str) {}
        fn image_tag(&self, tree: &Path, rev: &str) -> Result<String, String> {
            if rev == "main" {
                Ok("tagA".into())
            } else if tree.ends_with("tag-unreadable") {
                Err("no closure".into())
            } else if tree.ends_with("newer-image") {
                Ok("tagB".into())
            } else if tree.ends_with("backend-down") {
                Ok("tagDown".into())
            } else {
                Ok("tagA".into())
            }
        }
        fn image_present(&self, tag: &str) -> Result<bool, String> {
            if tag == "tagDown" {
                return Err(DOWN.into());
            }
            Ok(tag != "tagB")
        }
        fn backend_fit(&self) -> Result<(), String> {
            Ok(())
        }
        fn mirror_ref(&self, _: &Path, branch: &str, _: &str) -> Result<String, String> {
            if branch == "missing" {
                Err("no such branch".into())
            } else {
                Ok(branch.split('@').next().unwrap_or(branch).to_string())
            }
        }
        fn fences(&self, tree: &Path) -> Result<String, String> {
            if tree.ends_with("fences-unreadable") {
                Err("gate.steps: unknown directive".into())
            } else {
                Ok(FAKE_FENCES.into())
            }
        }
    }

    const FAKE_FENCES: &str = "lifecycle-guard\texport SPIRA_GUARD_BIN=target/release/lifecycle-guard; \"$SPIRA_GUARD_BIN\" --gate .\nboundary\tbash spira/boundary.sh check\n";

    #[test_id(td5hu5w)]
    #[test]
    fn a_tree_whose_fences_cannot_be_listed_is_refused_before_a_vm_is_taken() {
        let fx = fixture();
        let remote = FakeRemote::green();
        let a = RunArgs {
            tree_dir: fx.d.path().join("fences-unreadable"),
            maxpar: Some(24),
            base: Some("main".into()),
            ..Default::default()
        };
        assert_eq!(go(&fx, &remote, &a), 2);
        assert!(remote.jobs.lock().unwrap().is_empty(), "no batch ran");
    }

    static CHANGED: (Mutex<()>, std::sync::Condvar) = (Mutex::new(()), std::sync::Condvar::new());

    /// Wakes every `wait_until`; called after each change a fake remote makes to what one waits on.
    fn changed() {
        let _held = CHANGED.0.lock().unwrap_or_else(|e| e.into_inner());
        CHANGED.1.notify_all();
    }

    /// Blocks until every `names` file is in `dir`, woken by the directory's own change events.
    fn wait_for_files(dir: &Path, names: &[&str]) {
        fs::create_dir_all(dir).unwrap();
        for name in names {
            let made = |p: &Path| p.is_file().then_some(());
            testkit::await_file(&dir.join(name), std::time::Duration::from_secs(60), made);
        }
    }

    fn wait_until(cond: impl Fn() -> bool) {
        let _held = CHANGED
            .1
            .wait_while(CHANGED.0.lock().unwrap_or_else(|e| e.into_inner()), |_| {
                !cond()
            });
    }

    /// A VM whose remote tree is a map of remote path → files it holds.
    struct FakeRemote {
        reachable: bool,
        rc: Result<i32, String>,
        files: BTreeMap<&'static str, Vec<(&'static str, &'static str)>>,
        jobs: Mutex<Vec<String>>,
        pushes: Mutex<Vec<(PathBuf, String)>>,
        /// the corpus runs until the first attribution rerun has started (no sleep to race)
        hold_for_attr: bool,
        /// (job id, whether the batch was still running when the job started)
        attrs: Mutex<Vec<(String, bool)>>,
        batch_running: std::sync::atomic::AtomicBool,
        /// the corpus runs until its results have been pulled once, then the connection drops
        hold_for_stream: bool,
        result_pulls: std::sync::atomic::AtomicUsize,
        /// how many results pulls fail before one succeeds
        fail_result_pulls: std::sync::atomic::AtomicUsize,
        /// how many results pulls succeed before `fail_result_pulls` applies
        result_pulls_before_failing: usize,
        /// every path pulled from the files map, in order
        pull_paths: Mutex<Vec<String>>,
        /// the VM is stopped under the batch, as a hard-stop would
        kill_vm: Option<crate::testutil::FakeProvider>,
        /// the exit code the runner recorded on the VM, as a dropped session finds it
        recorded_exit: Option<i32>,
        /// what ssh logged for the batch connection before it dropped
        ssh_log_text: Option<&'static str>,
        /// answers ssh, holds the batch, and never writes the round script's log
        never_starts: bool,
        attr_live: std::sync::atomic::AtomicUsize,
        attr_overlap: std::sync::atomic::AtomicBool,
        /// each attribution run waits until a second is live beside it
        pair_attrs: bool,
    }
    /// What the round script records for [`FakeRemote::green`]'s one binary.
    const MANIFEST: &str = concat!(
        r#"{"schema":1,"tree":"treesha","executables":[{"name":"batcher","sha256":""#,
        "51a1f05af85e342e3c849b47d387086476282d5f50dc240c19216d6edfb1eb5a",
        r#""}]}"#
    );

    impl FakeRemote {
        fn green() -> FakeRemote {
            let mut files = BTreeMap::new();
            files.insert(
                "round-work/.runtime/spira/batch-results/",
                vec![
                    ("KEY/test-a.sh.result", "ok 1 30 - p e 0\n"),
                    ("KEY/test-b.sh.result", "ok 1 12 - p e 0\n"),
                    ("KEY/runner.meta", "build_wall_s=90\n"),
                    ("KEY/batch.meta", "key=KEY\ntree=treesha\n"),
                ],
            );
            files.insert(
                "round-work/.runtime/spira/tsd/",
                vec![("suite.jsonl", "{\"suite\":\"a\"}\n")],
            );
            files.insert(
                REMOTE_BINS,
                vec![("batcher", "bin"), (crate::bins::MANIFEST_FILE, MANIFEST)],
            );
            files.insert(
                REMOTE_RUNNER_OUT,
                vec![(
                    REMOTE_RUNNER_OUT,
                    "batch: resumed: test-a.sh passed in run/attempt local\n",
                )],
            );
            files.insert(
                "attr-results/j1/",
                vec![("K2/test-a.sh.result", "ok 1 2 - p e 0\n")],
            );
            files.insert(
                "attr-results/j2/",
                vec![
                    ("K3/test-a.sh.result", "red 1 2 fp p e 1\n"),
                    ("K3/batch.meta", "tree=t2\n"),
                ],
            );
            FakeRemote {
                reachable: true,
                rc: Ok(0),
                files,
                jobs: Mutex::new(vec![]),
                pull_paths: Mutex::new(vec![]),
                pushes: Mutex::new(vec![]),
                hold_for_attr: false,
                attrs: Mutex::new(vec![]),
                batch_running: std::sync::atomic::AtomicBool::new(false),
                hold_for_stream: false,
                result_pulls: std::sync::atomic::AtomicUsize::new(0),
                fail_result_pulls: std::sync::atomic::AtomicUsize::new(0),
                result_pulls_before_failing: 0,
                kill_vm: None,
                recorded_exit: None,
                ssh_log_text: None,
                never_starts: false,
                attr_live: std::sync::atomic::AtomicUsize::new(0),
                attr_overlap: std::sync::atomic::AtomicBool::new(false),
                pair_attrs: false,
            }
        }
    }
    impl Remote for FakeRemote {
        fn reachable(&self, _: &str) -> bool {
            self.reachable
        }
        fn run_batch(&self, _: &str, job: &BatchJob) -> Result<i32, String> {
            self.jobs.lock().unwrap().push(remote_command(job));
            self.batch_running
                .store(true, std::sync::atomic::Ordering::SeqCst);
            changed();
            if self.never_starts {
                job.cancel.wait();
                return Ok(255);
            }
            if self.hold_for_attr {
                wait_until(|| !self.attrs.lock().unwrap().is_empty());
            }
            if self.hold_for_stream {
                wait_until(|| self.result_pulls.load(std::sync::atomic::Ordering::SeqCst) > 0);
            }
            self.batch_running
                .store(false, std::sync::atomic::Ordering::SeqCst);
            changed();
            if let Some(text) = self.ssh_log_text {
                fs::create_dir_all(job.ssh_log.parent().unwrap()).unwrap();
                fs::write(&job.ssh_log, text).unwrap();
            }
            if let Some(fp) = &self.kill_vm {
                for vm in fp.live_vms() {
                    crate::provider::Provider::stop(fp, &vm).unwrap();
                }
            }
            self.rc.clone()
        }
        fn clear_results(&self, _: &str) -> Result<(), String> {
            self.jobs.lock().unwrap().push("clear-results".into());
            Ok(())
        }
        fn round_started(&self, _: &str) -> bool {
            !self.never_starts
        }
        fn boot_log_tail(&self, _: &str) -> Result<String, String> {
            Ok("cloud-init: Failed to start Network Manager\n--- kernel log\nOut of memory: Killed process 412\n".into())
        }
        fn await_exit(&self, _: &str, _: Duration, _: &Path) -> Result<Option<i32>, String> {
            Ok(self.recorded_exit)
        }
        fn run_attr(&self, _: &str, job: &crate::spool::AttrJob) -> Result<i32, String> {
            if self.hold_for_attr && job.job == "j1" {
                wait_until(|| self.batch_running.load(std::sync::atomic::Ordering::SeqCst));
            }
            assert_ne!(job.job, "j-panics", "the fake rerun panics");
            let running = self.batch_running.load(std::sync::atomic::Ordering::SeqCst);
            self.attrs.lock().unwrap().push((job.job.clone(), running));
            changed();
            if self
                .attr_live
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                > 0
            {
                self.attr_overlap
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                changed();
            }
            if self.pair_attrs {
                wait_until(|| self.attr_overlap.load(std::sync::atomic::Ordering::SeqCst));
            }
            self.attr_live
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            Ok(if job.job == "j2" { 1 } else { 0 })
        }
        fn push(&self, _: &str, local: &Path, remote_path: &str) -> Result<(), String> {
            self.pushes
                .lock()
                .unwrap()
                .push((local.to_path_buf(), remote_path.to_string()));
            Ok(())
        }
        fn pull(&self, _: &str, remote_path: &str, local: &Path) -> Result<(), PullError> {
            if remote_path == REMOTE_RESULTS {
                let earlier = self
                    .result_pulls
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                changed();
                let failing = earlier >= self.result_pulls_before_failing
                    && self
                        .fail_result_pulls
                        .try_update(
                            std::sync::atomic::Ordering::SeqCst,
                            std::sync::atomic::Ordering::SeqCst,
                            |n| n.checked_sub(1),
                        )
                        .is_ok();
                if failing {
                    return Err("rsync exited 255".into());
                }
            }
            self.pull_paths
                .lock()
                .unwrap()
                .push(remote_path.to_string());
            let files = self
                .files
                .get(remote_path)
                .ok_or_else(|| PullError::Missing("no such remote dir".into()))?;
            for (rel, body) in files {
                let p = local.join(rel);
                fs::create_dir_all(p.parent().unwrap()).unwrap();
                if remote_path == REMOTE_BINS && *rel != crate::bins::MANIFEST_FILE {
                    exe_with(&p, body);
                } else {
                    fs::write(&p, body).unwrap();
                }
            }
            Ok(())
        }
    }

    struct Fixture {
        d: TempDir,
        fp: FakeProvider,
        cfg: Config,
        said: Arc<Mutex<Vec<Value>>>,
    }

    impl Fixture {
        fn say(&self) -> crate::progress::Say {
            let into = self.said.clone();
            Arc::new(move |_: &str, body: &Value| into.lock().unwrap().push(body.clone()))
        }

        fn last_said(&self) -> Value {
            self.said
                .lock()
                .unwrap()
                .last()
                .expect("progress was said")
                .clone()
        }
    }

    fn fixture() -> Fixture {
        let d = TempDir::new();
        let run_dir = d.path().join("run");
        let key = d.path().join("host_key");
        fs::write(&key, "k").unwrap();
        // Values passed directly to Config::build (DESIGN.md / round-vm's config migration
        // notes) — this used to be a fake env Config::load read through; now it is the
        // Fields literal the old defaults would have produced, with this fixture's own
        // overrides (host_key/host_addr/cache_home/ssh_tries/boot_poll) spelled out alongside
        // them instead of layered on top by Config::load itself.
        let cfg = Config::build(Fields {
            run: run_dir.to_string_lossy().to_string(),
            spira_home: None,
            pve_env: String::new(),
            ssh_user: "root".to_string(),
            ssh_port: 22,
            state_dir: run_dir.join("round-vm").to_string_lossy().to_string(),
            host_key: key.to_string_lossy().to_string(),
            host_pubkey: format!("{}.pub", key.to_string_lossy()),
            host_addr: Some("192.168.1.10".to_string()),
            cache_home: Some("opt/spira/cargo".to_string()),
            cargo_home: None,
            resume_url: None,
            resume_credentials: None,
            testenv_registry: None,
            vcpus: 16,
            mem_mib: 0,
            maxpar: 16,
            max_retries: 0,
            retry_interval_secs: 60,
            mirror_port: 9430,
            setup_alarm_secs: 180,
            acquire_deadline_secs: 3600,
            mailbox: "operator".to_string(),
            net_iface: "ens18".to_string(),
            boot_tries: 60,
            boot_poll_secs: 0,
            ssh_tries: 2,
            stream_every_secs: 10,
            attr_linger_secs: 3600,
            cap_secs: 1234,
            testenv_limits: "testenv_suite_cap = 600\n".into(),
            pids_limit: 12345,
            sccache_addr: String::new(),
            testenv_network: Network::Default,
            testenv_security: FixtureSecurity::Builtin,
            tailscale: true,
            post_guard_secs: 77,
            vm_budget_secs: 300,
            build_budget_secs: 600,
            no_output_secs: 0,
            ctr_fit_secs: 120,
            collector_endpoint: String::new(),
        });
        Fixture {
            d,
            fp: FakeProvider::new(),
            cfg,
            said: Default::default(),
        }
    }

    fn go(fx: &Fixture, remote: &FakeRemote, a: &RunArgs) -> i32 {
        go_recording(fx, remote, &FakeRecorder::default(), a)
    }

    fn go_recording(fx: &Fixture, remote: &FakeRemote, record: &FakeRecorder, a: &RunArgs) -> i32 {
        go_saying(fx, remote, record, None, a)
    }

    fn go_saying(
        fx: &Fixture,
        remote: &FakeRemote,
        record: &FakeRecorder,
        say: Option<&crate::progress::Say>,
        a: &RunArgs,
    ) -> i32 {
        let pool = Pool {
            state_dir: fx.cfg.state_dir.clone(),
            retry_interval: Duration::ZERO,
            max_retries: 1,
            wait_poll: Duration::ZERO,
            acquire_deadline: Duration::ZERO,
        };
        let fp = fx.fp.clone();
        let f = move || {
            Ok(Attempt {
                provider: Box::new(fp.clone()),
                iface: "ens18".into(),
                ssh_user: "root".into(),
                pubkey: "k".into(),
                timing: Timing {
                    boot_tries: 1,
                    poll: Duration::ZERO,
                    gone_tries: 1,
                },
                metrics: None,
            })
        };
        let alarm = FakeAlarm::default();
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
        };
        run(
            &RunEnv {
                cfg: &fx.cfg,
                pool: &pool,
                deps: &deps,
                host: &FakeHost,
                remote,
                record,
                say,
                host_plan: None,
            },
            a,
        )
    }

    #[derive(Default)]
    struct FakeRecorder {
        /// The lifecycle machine cannot say the batch's pass or members.
        unreadable: bool,
        /// The one batch it cannot say them for.
        unreadable_batch: Option<&'static str>,
        calls: Mutex<Vec<String>>,
        bodies: Mutex<Vec<(String, String)>>,
        reasons: Mutex<Vec<String>>,
        refuse: bool,
        upgrade_items: &'static [&'static str],
        /// The suites boundary is refused as late: the pass already has its verdict.
        late: bool,
        refuse_record: bool,
    }

    impl Recorder for FakeRecorder {
        fn failed(&self, batch: &str, _: Option<&str>, step: &str) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("failed {batch} {step}"));
            Ok(())
        }
        fn pass_red(&self, batch: &str, _: Option<&str>, red: &[String]) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("red {batch} {}", red.join(",")));
            Ok(())
        }
        fn pass_started(&self, batch: &str, _: Option<&str>) -> Result<(), String> {
            self.calls.lock().unwrap().push(format!("start {batch}"));
            Ok(())
        }
        fn pass_incomplete(&self, batch: &str, _: Option<&str>, why: &str) -> Result<(), String> {
            self.reasons.lock().unwrap().push(why.to_string());
            self.calls
                .lock()
                .unwrap()
                .push(format!("incomplete {batch}"));
            Ok(())
        }
        fn suites_started(&self, batch: &str, repo: Option<&str>) -> Result<(), String> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("{batch} {}", repo.unwrap_or("-")));
            if self.late {
                return Err(format!("queue round suites-started refused for {batch} (rc=1): refused: Some(LateBoundary {{ state: \"ATTRIBUTING (pass 3)\", event: \"SuitesStarted {{ n: 3 }}\", pass: 3 }})"));
            }
            if self.refuse {
                Err("the batch is ATTRIBUTING, not CI_RUNNING".into())
            } else {
                Ok(())
            }
        }
        fn progress(&self, batch: &str, body: &str) -> Result<(), String> {
            self.bodies
                .lock()
                .unwrap()
                .push((batch.to_string(), body.to_string()));
            Ok(())
        }
        fn pass_context(&self, batch: &str) -> Option<(u64, Vec<String>)> {
            let members: &[&str] = if batch == "r-parent" {
                &["p1"]
            } else {
                &["m1", "m2"]
            };
            let readable = !self.unreadable && self.unreadable_batch != Some(batch);
            readable.then(|| (3, members.iter().map(|m| m.to_string()).collect()))
        }
        fn is_upgrade_item(&self, id: &str) -> bool {
            self.upgrade_items.contains(&id)
        }
        fn pass_record(&self, root: &Path, rec: &tsd::pass::PassRecord) -> Result<(), String> {
            if self.refuse_record {
                return Err("disk full".into());
            }
            rec.write(root, "h", "2026-10-14T00:00:00Z")
        }
    }

    /// Runs a round, then the lint section of its [`REMOTE_SCRIPT`] under the arguments that
    /// round sent, with a spira-lint that records its argv. Returns the home, the argv it was
    /// called with, and the step's exit code and report.
    fn lint_step(
        record: FakeRecorder,
        round: impl Fn(RunArgs) -> RunArgs,
    ) -> (TempDir, Option<String>, String) {
        let fx = fixture();
        let remote = FakeRemote::green();
        let a = round(RunArgs {
            base: Some("main".into()),
            ..round_args(&fx)
        });
        go_recording(&fx, &remote, &record, &a);
        let launched = format!("{} launcher ", shell_quote(REMOTE_LAUNCHER));
        let sent = remote
            .jobs
            .lock()
            .unwrap()
            .iter()
            .find_map(|c| c.split_once(&launched).map(|(_, args)| args.to_string()))
            .expect("a batch was sent");
        let reads = REMOTE_SCRIPT.find("\nhost_addr=\"$1\"").unwrap();
        let reads = &REMOTE_SCRIPT[reads
            ..reads
                + REMOTE_SCRIPT[reads..]
                    .find("\nrm -rf ~/round-bins")
                    .unwrap()];
        let from = REMOTE_SCRIPT.find("\nphase lint\n").unwrap();
        let step = &REMOTE_SCRIPT
            [from..from + REMOTE_SCRIPT[from..].find("\n# THE TREE'S FENCES").unwrap()];
        let home = TempDir::new();
        let release = home.path().join("round-work/target/release");
        fs::create_dir_all(&release).unwrap();
        testkit::write_exe(
            release.join("spira-lint"),
            "#!/bin/sh\nprintf '%s ' \"$@\" > \"$HOME/argv\"\n",
        );
        let script = format!("set -uo pipefail\nset -- {sent}\nphase() {{ :; }}\nphase_failed() {{ :; }}\n{reads}\n{step}\necho \"lint_rc=$lint_rc\"\n[ \"$lint_rc\" = 0 ] || cat ~/round-lint.report");
        let out = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", std::env::var("PATH").unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let argv = fs::read_to_string(home.path().join("argv")).ok();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        (home, argv, said)
    }

    #[test_id(tuc61hk)]
    #[test]
    fn the_rounds_lint_is_handed_the_rounds_deny_list_and_every_member() {
        let (home, argv, said) = lint_step(FakeRecorder::default(), |a| a);
        let argv = argv.expect("spira-lint ran");
        let deny = format!(" --deny-list {}/round-deny-list ", home.path().display());
        assert!(argv.contains(&deny), "{argv}");
        assert!(
            argv.contains(" --gate-bead m1 ") && argv.contains(" --gate-bead m2 "),
            "{argv}"
        );
        assert!(said.contains("lint_rc=0"), "{said}");
    }

    #[test_id(t4tsd1r)]
    #[test]
    fn a_round_whose_members_cannot_be_read_is_a_lint_red_naming_them_and_runs_no_spira_lint() {
        let unreadable = lint_step(
            FakeRecorder {
                unreadable: true,
                ..Default::default()
            },
            |a| a,
        );
        let no_batch = lint_step(FakeRecorder::default(), |a| RunArgs {
            round_batch: None,
            ..a
        });
        for (_home, argv, said) in [unreadable, no_batch] {
            assert_eq!(
                argv, None,
                "spira-lint must not judge without the members: {said}"
            );
            assert!(
                !said.contains("lint_rc=0") && said.contains("members"),
                "{said}"
            );
        }
    }

    #[test_id(tol4vfc)]
    #[test]
    fn a_mixed_rounds_lint_is_told_only_the_labelled_members_as_upgrades() {
        let record = FakeRecorder {
            upgrade_items: &["m2"],
            ..Default::default()
        };
        let (_home, argv, said) = lint_step(record, |a| a);
        let argv = argv.expect("spira-lint ran");
        assert!(argv.contains(" --upgrade-member m2 "), "{argv}");
        assert!(!argv.contains("--upgrade-member m1"), "{argv}");
        assert!(!argv.contains("--upgrade-item"), "{argv}");
        assert!(said.contains("lint_rc=0"), "{said}");
    }

    #[test_id(tkbqrd5)]
    #[test]
    fn a_stacked_rounds_lint_is_told_the_members_of_both_batches() {
        let stacked = |a| RunArgs {
            lint_batch: Some("r-parent".into()),
            progress_batch: None,
            ..a
        };
        let (_home, argv, said) = lint_step(FakeRecorder::default(), stacked);
        let argv = argv.expect("spira-lint ran");
        for m in ["m1", "m2", "p1"] {
            assert!(argv.contains(&format!(" --gate-bead {m} ")), "{argv}");
        }
        assert!(said.contains("lint_rc=0"), "{said}");
    }

    #[test_id(tdxz9zn)]
    #[test]
    fn a_stacked_rounds_lint_judges_no_partial_member_set() {
        let stacked = |a| RunArgs {
            lint_batch: Some("r-parent".into()),
            progress_batch: None,
            ..a
        };
        for gone in ["r-parent", "r-1"] {
            let (_home, argv, said) = lint_step(
                FakeRecorder {
                    unreadable_batch: Some(gone),
                    ..Default::default()
                },
                stacked,
            );
            assert_eq!(argv, None, "{gone}: {said}");
            assert!(
                !said.contains("lint_rc=0") && said.contains("members"),
                "{said}"
            );
        }
    }

    #[test_id(tsc6ivj)]
    #[test]
    fn a_batchs_pass_and_members_are_read_from_its_lifecycle_row_without_the_ejected() {
        let d = TempDir::new();
        let lc = d.path().join("spira-lc");
        testkit::write_exe(
            &lc,
            r#"#!/bin/sh
[ "$*" = "list --batches --batch r-1" ] || { echo '{"batch_id":"r-1","pass":2}'; exit 0; }
echo '[{"batch_id":"r-1","pass":"2","members":[{"bead_id":"sp-a"},{"bead_id":"sp-b"},{"bead_id":"sp-c"}],"ejected":[{"bead_id":"sp-b"}]}]'
"#,
        );
        let _env = testkit::env(&[(
            spira_store::lifecycle_row::LC_BIN_ENV,
            Some(lc.to_str().unwrap()),
        )]);
        assert_eq!(
            QueueRecorder.pass_context("r-1"),
            Some((2, vec!["sp-a".to_string(), "sp-c".to_string()]))
        );
    }

    /// A round pass whose pulled results hold two unit tests and no `batch.meta`, as a red unit tier leaves them.
    fn unit_red_round(endpoint: &str) -> (Fixture, i32, Value) {
        let mut fx = fixture();
        fx.cfg.collector_endpoint = endpoint.to_string();
        let mut remote = FakeRemote::green();
        remote.rc = Ok(1);
        remote.files.insert(REMOTE_RESULTS, vec![
            (UNIT_TIMINGS, "unit_build_secs 1\nunit_secs 2\nload1 0.5\n PASS [ 1.000s] (1/2) app a\n FAIL [ 1.000s] (2/2) app b\n"),
            ("KEY/unit-tests.result", "red 1 2 - - - 1\n"),
        ]);
        let code = go(&fx, &remote, &round_args(&fx));
        let rows = fs::read_to_string(fx.cfg.run_dir.join("tsd/cert-pass.jsonl")).unwrap();
        let mut row: Value =
            serde_json::from_str(rows.lines().last().expect("a pass row")).unwrap();
        for timed in [
            "capacity_wait_s",
            "boot_s",
            "build_s",
            "suites_s",
            "attribution_s",
            "total_s",
        ] {
            row.as_object_mut().unwrap().remove(timed);
        }
        (fx, code, row)
    }

    #[test_id(tv2ckn7)]
    #[test]
    fn a_rounds_pass_sends_its_pulled_tests_and_sending_changes_neither_its_record_nor_its_exit_code(
    ) {
        let fake = spira_otel::fixture::Collector::start();
        let (_fx, code, row) = unit_red_round(fake.addr());
        let got = fake.events();
        assert_eq!(got.len(), 2, "{got:?}");
        let sent_tree = FakeHost.head(Path::new("tree")).unwrap().1;
        for e in &got {
            assert_eq!(
                ["round", "runner", "tree"].map(|k| text_of(e, k)),
                [
                    "r-1".to_string(),
                    format!(
                        "{}:{}",
                        row["where"].as_str().unwrap(),
                        row["instance_type"].as_str().unwrap()
                    ),
                    sent_tree.clone()
                ]
            );
            assert_eq!(
                e.attr("members"),
                Some(&spira_otel::logs::Attr::Strs(vec![
                    "m1".into(),
                    "m2".into()
                ]))
            );
        }
        let (_fx, silent_code, silent_row) = unit_red_round("");
        assert_eq!((code, row), (silent_code, silent_row));
    }

    #[test_id(t54txxd)]
    #[test]
    fn a_green_rounds_pulled_results_leaf_reaches_the_collector_as_suite_records() {
        let fake = spira_otel::fixture::Collector::start();
        let mut fx = fixture();
        fx.cfg.collector_endpoint = fake.addr().to_string();
        let mut remote = FakeRemote::green();
        remote.files.insert(
            REMOTE_RESULTS,
            vec![
                ("KEY/batch.meta", "key=KEY\ntree=treesha\n"),
                ("KEY/a.sh.result", "ok 1 2 - - - 0\n"),
                (
                    "KEY/results.jsonl",
                    "{\"suite\":\"a.sh\",\"case\":\"x\",\"status\":\"pass\",\"seconds\":2}\n",
                ),
            ],
        );
        assert_eq!(go(&fx, &remote, &round_args(&fx)), 0);
        let got: Vec<[String; 4]> = fake
            .events()
            .iter()
            .map(|e| ["tier", "test_id", "round", "tree"].map(|k| text_of(e, k)))
            .collect();
        assert_eq!(
            got,
            [["suite", "a.sh::x", "r-1", "treesha"].map(String::from)]
        );
    }

    #[test_id(tlk1tpj)]
    #[test]
    fn the_round_flags_are_parsed() {
        let a = parse_run_args(&args(&["t", "--round-batch", "r-1", "--round-repo=sp"])).unwrap();
        assert_eq!(
            (a.round_batch.as_deref(), a.round_repo.as_deref()),
            (Some("r-1"), Some("sp"))
        );
    }

    fn tree(fx: &Fixture) -> RunArgs {
        RunArgs {
            tree_dir: fx.d.path().join("tree"),
            maxpar: Some(24),
            ..Default::default()
        }
    }

    #[test_id(tqp0388)]
    #[test]
    fn the_remote_script_never_builds_an_image_and_refuses_an_absent_one() {
        assert!(
            !REMOTE_SCRIPT.contains("container image"),
            "no round builds an image"
        );
        assert!(!REMOTE_SCRIPT.contains("build_image"));
        let absent = REMOTE_SCRIPT
            .find("is not on this VM — refusing to cold-build it")
            .unwrap();
        let setup = REMOTE_SCRIPT
            .find("setup_secs=$(( $(date +%s) - t_start - unit_build_secs ))")
            .unwrap();
        assert!(absent < setup && REMOTE_SCRIPT[absent..setup].contains("exit 3"));
    }

    #[test_id(telzkwp)]
    #[test]
    fn the_remote_script_reports_setup_against_suites_and_alarms_over_the_limit() {
        let setup = REMOTE_SCRIPT
            .find("setup_secs=$(( $(date +%s) - t_start - unit_build_secs ))")
            .expect("setup is measured");
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        assert!(setup < batch, "setup ends where the suites start");
        assert!(REMOTE_SCRIPT.contains("round-vm: setup ${setup_secs}s, suites ${suites_secs}s"));
        assert!(REMOTE_SCRIPT.contains("SETUP-SLOW"));
        assert!(REMOTE_SCRIPT.contains("[ \"$setup_secs\" -gt \"$setup_alarm\" ]"));
    }

    #[test_id(toqzrqf)]
    #[test]
    fn the_cap_clock_covers_the_suites_only() {
        let start = REMOTE_SCRIPT
            .find("t_suites=$(date +%s)")
            .expect("the clock starts");
        let corpus = REMOTE_SCRIPT
            .find("testenv --mode parallel")
            .expect("the corpus runs");
        let guard = REMOTE_SCRIPT
            .find("suites_cap_guard \"$suites_mark\"")
            .expect("the guard times the corpus");
        let stop = REMOTE_SCRIPT
            .find("if [ -e \"$suites_mark\" ]; then suites_clock=")
            .expect("the clock stops");
        let unit_wait = REMOTE_SCRIPT.find("wait \"$unit_pid\"").unwrap();
        let bins = REMOTE_SCRIPT.rfind("stage_bins || echo").unwrap();
        assert!(
            unit_wait < start && start < corpus && corpus < guard && guard < stop && stop < bins,
            "the unit tier is settled before the clock starts"
        );
        assert!(
            REMOTE_SCRIPT[guard..stop].contains("\"$testenv_pid\" &"),
            "the corpus runs under the cap"
        );
        assert!(
            !REMOTE_SCRIPT[start..stop].contains("timeout -k 5 \"$cap\""),
            "no timer counts from before the first suite"
        );
        assert!(
            !REMOTE_SCRIPT.contains("bare_pid") && !REMOTE_SCRIPT.contains("bare-suites"),
            "no bare lane runs beside the corpus"
        );
        assert!(
            REMOTE_SCRIPT.contains("round-vm: OVER-CAP: guard=suites-cap elapsed=")
                && REMOTE_SCRIPT.contains("if [ -n \"$over_cap\" ]; then exit 124; fi")
        );
        assert!(
            REMOTE_SCRIPT.contains("> \"$batch_results/round-fault-kind\"")
                && REMOTE_SCRIPT.contains("echo \"over-cap guard=suites-cap"),
            "the script records the typed kind beside its stderr line"
        );
        assert_eq!(crate::vm_fault::FAULT_KIND_FILE, "round-fault-kind");
        assert!(
            REMOTE_SCRIPT[..unit_wait].contains("test_phase_bound \"$unit_pid\" \"$cap\""),
            "the unit phase's wait has its own guard, outside the cap clock"
        );
        assert!(
            REMOTE_SCRIPT[stop..bins].contains("test_phase_bound \"$integ_pid\" \"$post_guard\""),
            "the integration phase's wait after the suites has its own guard"
        );
        assert_eq!(
            exit_for_remote(124),
            124,
            "over-cap reaches the caller as itself"
        );
    }

    #[test_id(toqhf2k)]
    #[test]
    fn a_round_clears_the_earlier_rounds_results_before_its_batch_starts() {
        let fx = fixture();
        let remote = FakeRemote::green();
        let a = RunArgs {
            tree_dir: fx.d.path().join("tree"),
            maxpar: Some(24),
            base: Some("main".into()),
            ..Default::default()
        };
        go(&fx, &remote, &a);
        let jobs = remote.jobs.lock().unwrap();
        assert_eq!(
            jobs.first().map(String::as_str),
            Some("clear-results"),
            "{jobs:?}"
        );
        assert_eq!(jobs.len(), 2, "{jobs:?}");
    }

    #[test_id(tfupc5z)]
    #[test]
    fn the_vms_runner_output_is_kept_with_the_results() {
        let fx = fixture();
        let remote = FakeRemote::green();
        let results = fx.cfg.run_dir.join("kept");
        keep_runner_output(
            &remote,
            &fx.cfg,
            "addr",
            &fx.cfg.state_dir.join(".runner-test"),
            &results,
        );
        let kept = fs::read_to_string(results.join(RUNNER_OUT_FILE)).unwrap();
        assert!(kept.contains("batch: resumed: test-a.sh"), "{kept}");
    }

    fn session_ending_after_the_build() -> FakeRemote {
        let mut log: Vec<String> = (1..=60)
            .map(|i| format!("round-vm: setup line {i}"))
            .collect();
        log.push("round-vm: built the round in 12s".into());
        log.push("round-vm: cannot apply the head's config delta".into());
        let log: &'static str = Box::leak(log.join("\n").into_boxed_str());
        let mut remote = FakeRemote::green();
        remote.rc = Ok(2);
        remote.files.insert(
            REMOTE_RESULTS,
            vec![
                (crate::vm_fault::PHASE_FILE, "phase=release rc=2\n"),
                (crate::vm_fault::SCRIPT_LOG_FILE, log),
            ],
        );
        remote.files.insert("round-batch.err", vec![("round-batch.err", "release: config-delta.toml: TOML parse error at line 3\nround-vm: cannot apply the head's config delta\n")]);
        remote
            .files
            .insert("round-batch.out", vec![("round-batch.out", "")]);
        remote
    }

    #[test_id(thf6icn)]
    #[test]
    fn a_session_that_ends_after_the_build_phase_is_a_named_fault_carrying_its_logs_tail() {
        let fx = fixture();
        let remote = session_ending_after_the_build();
        let pulled = fx.cfg.state_dir.join(".pulled-results-test");
        let results = fx.cfg.run_dir.join("faulted");
        remote.pull("addr", REMOTE_RESULTS, &pulled).unwrap();
        keep_top_files(&pulled, &results);
        keep_launcher_output(
            &remote,
            &fx.cfg,
            "addr",
            &fx.cfg.state_dir.join(".launcher-test"),
            &results,
        );
        assert!(
            fs::read_to_string(results.join(crate::vm_fault::LAUNCHER_ERR_FILE))
                .unwrap()
                .contains("TOML parse error"),
            "the launcher's stderr is kept"
        );
        let fault = settle_missing_verdict(&pulled, &results, 2)
            .expect("a pass with no verdict is a named fault");
        assert_eq!(
            fault.cause,
            "FAULT phase=release rc=2: round-vm: cannot apply the head's config delta"
        );
        let kept = fs::read_to_string(results.join(crate::vm_fault::ROUND_FAULT_FILE)).unwrap();
        assert!(
            kept.starts_with("ROUND-FAULT: FAULT phase=release rc=2: "),
            "{kept}"
        );
        assert!(
            kept.contains("round-vm: setup line 23\n")
                && !kept.contains("round-vm: setup line 22\n"),
            "the last 40 lines: {kept}"
        );
        assert!(kept.contains("round-vm: built the round in 12s"), "{kept}");
    }

    #[test_id(tyjaeh9)]
    #[test]
    fn an_over_cap_kind_the_vm_left_reaches_the_results_and_a_stale_one_does_not_survive_the_next_pull(
    ) {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.insert(
            REMOTE_RESULTS,
            vec![(
                crate::vm_fault::FAULT_KIND_FILE,
                "over-cap guard=suites-cap cap=900s\n",
            )],
        );
        let pulled = fx.cfg.state_dir.join(".pulled-cap-test");
        let results = fx.cfg.run_dir.join("capped");
        remote.pull("addr", REMOTE_RESULTS, &pulled).unwrap();
        keep_top_files(&pulled, &results);
        let kind = fs::read_to_string(results.join(crate::vm_fault::FAULT_KIND_FILE)).unwrap();
        assert_eq!(kind, "over-cap guard=suites-cap cap=900s\n");
        let clean = fx.cfg.state_dir.join(".pulled-clean-test");
        FakeRemote::green()
            .pull("addr", REMOTE_RESULTS, &clean)
            .unwrap();
        let _ = fs::remove_file(results.join(crate::vm_fault::FAULT_KIND_FILE));
        keep_top_files(&clean, &results);
        assert!(!results.join(crate::vm_fault::FAULT_KIND_FILE).exists());
    }

    #[test_id(tcnycbd)]
    #[test]
    fn a_pass_with_a_verdict_or_a_build_red_names_no_fault() {
        let fx = fixture();
        let pulled = fx.cfg.state_dir.join(".pulled-green-test");
        FakeRemote::green()
            .pull("addr", REMOTE_RESULTS, &pulled)
            .unwrap();
        assert_eq!(
            settle_missing_verdict(&pulled, &fx.cfg.run_dir.join("green"), 1),
            None,
            "testenv's results are the verdict"
        );
        let empty = fx.cfg.state_dir.join(".pulled-empty-test");
        fs::create_dir_all(&empty).unwrap();
        assert!(!verdict_missing(&empty, 0) && !verdict_missing(&empty, 4));
        fs::write(empty.join("unit.json"), "{}").unwrap();
        assert!(!verdict_missing(&empty, 1), "a unit red is its own record");
    }

    /// A `tee` that dies the way the host's did: it panics and exits without reading its input.
    fn dying_tee(home: &TempDir) -> String {
        let bin = home.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        testkit::write_exe(bin.join("tee"), "#!/bin/sh\necho \"thread 'main' panicked at src/uu/tee/src/tee.rs:188:21:\" >&2\nexit 101\n");
        format!("{}:{}", bin.display(), testkit::script_path())
    }

    fn bash(home: &TempDir, path: &str, script: &str) -> std::process::Output {
        std::process::Command::new("bash")
            .args(["-c", script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", path)
            .output()
            .unwrap()
    }

    #[test_id(tzejfzu)]
    #[test]
    fn no_round_script_runs_tee() {
        let tee_words = |s: &str| {
            s.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .filter(|w| *w == "tee")
                .count()
        };
        assert_eq!(
            tee_words("echo x | tee -a f; exec 2> >(tee f)"),
            2,
            "the matcher finds a planted tee"
        );
        for (name, script) in [
            ("round", REMOTE_SCRIPT),
            ("foreign", FOREIGN_SCRIPT),
            ("attr", crate::spool::REMOTE_ATTR_SCRIPT),
        ] {
            let found: Vec<&str> = script.lines().filter(|l| tee_words(l) > 0).collect();
            assert!(found.is_empty(), "{name}: {found:?}");
        }
    }

    #[test_id(tazhion)]
    #[test]
    fn a_foreign_pass_retries_the_entry_container_an_earlier_one_left_before_discarding_its_record()
    {
        let (from_start, _) = FOREIGN_SCRIPT.split_once("\nctr_init || exit 2\n").unwrap();
        for (refuses, kept) in [(true, 1), (false, 0)] {
            let home = TempDir::new();
            let bin = TempDir::new();
            testkit::write_exe(
                bin.path().join("docker"),
                &format!(
                    "#!/bin/sh\necho \"$*\" >> \"$HOME/calls\"\ncase \"$*\" in\n*inspect*) [ -e \"$HOME/removed\" ] || {{ echo id; exit 0; }}; echo 'No such container' >&2; exit 1 ;;\n*' rm '*) if {refuses}; then echo refused >&2; exit 1; fi; : > \"$HOME/removed\" ;;\nesac\n"
                ),
            );
            let path = format!("{}:{}", bin.path().display(), testkit::script_path());
            let fixed = "export PATH=\"";
            let at = from_start.find(fixed).unwrap();
            let end = at + from_start[at..].find('\n').unwrap();
            let script = format!(
                "set -- 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 100 25 26 podman '' 29 30\n{}export PATH=\"{path}\"{}\n",
                &from_start[..at],
                &from_start[end..]
            );
            fs::write(home.path().join("round-entry.cid"), "earlier").unwrap();
            fs::write(
                home.path().join("round-entry"),
                "SPIRA_CONTAINER_BACKEND=docker\nSPIRA_DOCKER_HOST=unix:///earlier.sock\n",
            )
            .unwrap();
            // law-a-unit-test-calls-no-binary: the script is the unit under test.
            let out = bash(&home, &path, &script);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "{err}");
            let calls = fs::read_to_string(home.path().join("calls")).unwrap_or_default();
            assert!(
                calls.contains("-H unix:///earlier.sock rm --force --volumes earlier"),
                "{calls} / {err}"
            );
            let held: Vec<String> = fs::read_dir(home.path())
                .unwrap()
                .flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with("round-entry") && n.ends_with(".cid"))
                .collect();
            assert_eq!(held.len(), kept, "{held:?} / {err}");
            assert_eq!(home.path().join("round-entry").exists(), refuses);
            if refuses {
                assert!(err.contains("earlier could not be removed"), "{err}");
                let record = home.path().join(held[0].trim_end_matches(".cid"));
                assert!(fs::read_to_string(record).unwrap().contains("earlier.sock"));
                let left = crate::host::reap_entry_containers(home.path(), &|b| {
                    crate::host::Client::scripted(
                        b,
                        std::sync::Arc::new(|_| Ok(crate::host::reply(1, "", "down"))),
                    )
                });
                assert!(
                    left[0].contains("earlier"),
                    "a kept record is still reaped: {left:?}"
                );
            }
        }
    }

    #[test_id(tojnj25)]
    #[test]
    fn a_foreign_entry_cut_at_the_cap_removes_the_container_it_recorded() {
        let from = FOREIGN_SCRIPT.find("round_copy() (").unwrap();
        let to = FOREIGN_SCRIPT.find("exec 2> >(round_copy").unwrap();
        let entry = &FOREIGN_SCRIPT[FOREIGN_SCRIPT.find("\nphase entry\n").unwrap()..];
        let home = TempDir::new();
        let bin = TempDir::new();
        testkit::write_exe(
            bin.path().join("docker"),
            "#!/bin/sh\necho \"$*\" >> \"$HOME/calls\"\nwhile [ $# -gt 0 ]; do [ \"$1\" = --cidfile ] && printf cut-id > \"$2\"; shift; done\n",
        );
        let path = format!("{}:{}", bin.path().display(), testkit::script_path());
        // The entry's `timeout -k` answers as a cut one does; a cap of 0 has already passed.
        let script = format!(
            "set -euo pipefail\n{}phase() {{ :; }}\ntimeout() {{ if [ \"$1\" = -k ]; then shift 3; \"$@\"; return 124; fi; shift; \"$@\"; }}\nres=\"$HOME/res\"; mkdir -p \"$res\"\nctr_backend=docker ctr_endpoint=unix:///d.sock\nset -- 1 2 3 4 5 6 7 8 0\nimage=img workdir=/work pids_limit=64 on_host=- entry=true cache=() deny=() sccache_endpoint= check_sccache_endpoint=\nctr_init\n{entry}",
            &FOREIGN_SCRIPT[from..to],
        );
        // law-a-unit-test-calls-no-binary: the script is the unit under test.
        let out = bash(&home, &path, &script);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(124), "{err}");
        let calls = fs::read_to_string(home.path().join("calls")).unwrap();
        assert!(
            calls.contains("-H unix:///d.sock rm --force --volumes cut-id"),
            "{calls} / {err}"
        );
    }

    #[test_id(t7hlvaj)]
    #[test]
    fn the_disk_lines_reach_the_results_and_stderr_when_tee_dies() {
        let home = TempDir::new();
        let path = dying_tee(&home);
        let funcs = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("fs_line() {").unwrap()
            ..REMOTE_SCRIPT
                .find("# The phase reports see only their instants")
                .unwrap()];
        let script = format!("set -Eeuo pipefail\ndisk_out=\"$HOME/disk-usage\"\n{ROUND_COPY_FN}\n{funcs}fs_used() {{ echo 42; }}\nctr() {{ :; }}\nctr_backend=podman\ndisk_report build\nwait\n");
        // law-a-unit-test-calls-no-binary: the script is the unit under test.
        let out = bash(&home, &path, &script);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{err}");
        let kept = fs::read_to_string(home.path().join("disk-usage")).unwrap_or_default();
        for text in [kept.as_str(), &err] {
            assert_eq!(
                text.lines()
                    .filter(|l| l.starts_with("round-vm: DISK build "))
                    .count(),
                6,
                "{text}"
            );
        }
    }

    #[test_id(ttopkib)]
    #[test]
    fn a_copier_whose_outputs_are_all_dead_reads_to_the_end_and_leaves_the_producers_status_alone()
    {
        let home = TempDir::new();
        let script = format!("{ROUND_COPY_FN}\nhead -c 200000 /dev/zero | tr '\\0' 'x' | fold -w 100 | round_copy \"$HOME\" 1</dev/null\necho \"${{PIPESTATUS[@]}}\"\nexec 3> >(true)\nwait $!\nprintf 'a\\nb\\n' | round_copy \"$HOME/copy\" >&3\necho \"${{PIPESTATUS[@]}}\"\nlog_line \"$HOME/copy\" c 2>&3\necho alive\n");
        // law-a-unit-test-calls-no-binary: the script is the unit under test.
        let out = bash(&home, &testkit::script_path(), &script);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "0 0 0 0\n0 0\nalive\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            fs::read_to_string(home.path().join("copy")).unwrap(),
            "a\nb\nc\n"
        );
    }

    #[test_id(tx02qdi)]
    #[test]
    fn a_script_wide_copier_gone_before_the_script_ends_is_named_in_the_phase_marker() {
        let head = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("round_phase=start").unwrap()
            ..REMOTE_SCRIPT.find("trap round_exit EXIT").unwrap()];
        for (out_copy, dead) in [("", "stderr"), ("$!", "stdout,stderr")] {
            let home = TempDir::new();
            fs::write(home.path().join("round-script.log"), "").unwrap();
            let script = format!("set -Eeuo pipefail\ntrue &\nscript_err_copy=$! script_out_copy={out_copy}\nwait\n{head}trap round_exit EXIT\nexit 0\n");
            // law-a-unit-test-calls-no-binary: the script is the unit under test.
            let out = bash(&home, &testkit::script_path(), &script);
            assert_eq!(out.status.code(), Some(0));
            let marker = fs::read_to_string(
                home.path()
                    .join("round-work/.runtime/spira/batch-results/round-phase"),
            )
            .unwrap();
            assert_eq!(marker, format!("phase=start rc=0 copier=dead:{dead}\n"));
        }
    }

    #[test_id(tid8ar8)]
    #[test]
    fn a_suite_runs_streams_reach_the_runner_log_and_their_own_outputs_and_keep_testenvs_status() {
        let testenv =
            "testenv() { echo 'batch: running 1 suite(s)'; echo to-stderr >&2; return 3; }";
        let from = REMOTE_SCRIPT.find("\nsuites_mark_stream() {").unwrap();
        let to = from + REMOTE_SCRIPT[from..].find("\ntestenv_pid=$!\n").unwrap();
        let home = TempDir::new();
        let script = format!("set +e -uo pipefail\n{ROUND_COPY_FN}\nphase() {{ :; }}\n{testenv}\ncap=60 suites=s.sh rdir=\"$HOME\"{}\nwait $!\nexit $?\n", &REMOTE_SCRIPT[from..to]);
        // law-a-unit-test-calls-no-binary: the script is the unit under test.
        let out = bash(&home, &testkit::script_path(), &script);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert_eq!(out.status.code(), Some(3), "{stderr}");
        assert_eq!(stdout, "batch: running 1 suite(s)\n");
        assert!(
            stderr.contains("to-stderr\n") && !stderr.contains("batch: running"),
            "{stderr}"
        );
        let mut kept: Vec<String> = fs::read_to_string(home.path().join("round-runner.out"))
            .unwrap()
            .lines()
            .map(str::to_string)
            .collect();
        kept.sort();
        assert_eq!(kept, ["batch: running 1 suite(s)", "to-stderr"]);
        assert!(home.path().join("round-suites-mark").exists());

        let from = REMOTE_SCRIPT
            .find("        : > ~/round-runner.out\n")
            .unwrap();
        let end = "|| phase_failed \"$only\" \"$rc\"\n";
        let to = from + REMOTE_SCRIPT[from..].find(end).unwrap() + end.len();
        let home = TempDir::new();
        let script = format!("set +e -uo pipefail\n{ROUND_COPY_FN}\nphase_failed() {{ echo \"FAILED $1 $2\"; }}\n{testenv}\nonly=s.sh\n{}", &REMOTE_SCRIPT[from..to]);
        // law-a-unit-test-calls-no-binary: the script is the unit under test.
        let out = bash(&home, &testkit::script_path(), &script);
        assert_eq!(String::from_utf8_lossy(&out.stdout), "FAILED s.sh 3\n");
        let kept = fs::read_to_string(home.path().join("round-runner.out")).unwrap();
        assert_eq!(kept, "batch: running 1 suite(s)\nto-stderr\n");
        assert_eq!(String::from_utf8_lossy(&out.stderr), kept);
    }

    #[test_id(tyilxpn)]
    #[test]
    fn every_exit_of_the_remote_script_leaves_its_phase_and_its_log_in_the_results() {
        let s = REMOTE_SCRIPT;
        let err = s
            .find("exec 2> >(round_copy ~/round-script.log ~/round-setup.log >&2)")
            .expect("stderr is kept in the script log");
        let out = s
            .find("exec > >(round_copy ~/round-script.log)")
            .expect("stdout too: testenv's VERDICT line is on it");
        let trap = s.find("trap round_exit EXIT").expect("an EXIT trap");
        let first_exit = s.find("exit 2;").unwrap();
        assert!(
            out < trap && err < trap && trap < first_exit,
            "the log and the trap are in place before the first exit"
        );
        let exit_fn = &s[s.find("round_exit() {").unwrap()..trap];
        assert!(
            exit_fn.contains("cp -f ~/round-script.log \"$dir/round-script.log\""),
            "{exit_fn}"
        );
        assert!(exit_fn.contains("round_marker \"$rc\""), "{exit_fn}");
        assert!(
            exit_fn.contains("dir=\"$HOME/round-work/.runtime/spira/batch-results\""),
            "into the dir REMOTE_RESULTS pulls"
        );
        assert_eq!(REMOTE_RESULTS, "round-work/.runtime/spira/batch-results/");
        let wait = s.find("wait \"$testenv_pid\"").unwrap();
        assert!(
            s[wait..].starts_with(
                "wait \"$testenv_pid\"\nrc=$?\n[ \"$rc\" -eq 0 ] || phase_failed suites \"$rc\""
            ),
            "testenv's refusal is the failed phase, not whatever ran after it"
        );
        for p in ["checkout", "build", "release", "unit-tests", "suites"] {
            assert!(s.contains(&format!("\nphase {p}\n")), "phase {p} is marked");
        }
    }

    #[test_id(ty1qlil)]
    #[test]
    fn a_command_killed_by_set_e_is_named_in_the_phase_marker_without_the_tee() {
        let home = TempDir::new();
        let head = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("round_phase=start").unwrap()
            ..REMOTE_SCRIPT.find("trap round_exit EXIT").unwrap()];
        let script = format!("set -Eeuo pipefail\nscript_out_copy= script_err_copy=\n{head}trap round_exit EXIT\nfalse\n");
        let st = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", testkit::script_path())
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(1));
        let marker = fs::read_to_string(
            home.path()
                .join("round-work/.runtime/spira/batch-results/round-phase"),
        )
        .unwrap();
        assert!(
            marker.starts_with("phase=start rc=1 line=")
                && marker.trim_end().ends_with("cmd=false"),
            "{marker}"
        );
    }

    #[test_id(tc7jsbs)]
    #[test]
    fn a_named_failed_phase_leaves_a_marker_without_a_command() {
        let home = TempDir::new();
        fs::write(home.path().join("round-script.log"), "").unwrap();
        let head = &REMOTE_SCRIPT[REMOTE_SCRIPT.find("round_phase=start").unwrap()
            ..REMOTE_SCRIPT.find("trap round_exit EXIT").unwrap()];
        let script = format!("set -Eeuo pipefail\nscript_out_copy= script_err_copy=\n{head}trap round_exit EXIT\nphase suites\n(exit 3) || true\nfalse || phase_failed suites 2\nexit 2\n");
        let st = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", testkit::script_path())
            .status()
            .unwrap();
        assert_eq!(st.code(), Some(2));
        let marker = fs::read_to_string(
            home.path()
                .join("round-work/.runtime/spira/batch-results/round-phase"),
        )
        .unwrap();
        assert_eq!(marker, "phase=suites rc=2\n");
    }

    const PLANTED: &str = "preflight 100 1000000 0\nbuild 110 3000000 4096\nunit-tests 130 -  -\npost 160 9000000 8192\nend 170 9500000 9000\n";

    fn facts<'a>(result: &'a str, fault_phase: Option<&'a str>) -> RoundFacts<'a> {
        RoundFacts {
            subject: "b-1",
            repo: Some("r"),
            place: "host",
            result,
            fault_phase,
            unit_tests: Some(7),
            integration_tests: Some(9),
        }
    }

    #[test_id(t5af7p2)]
    #[test]
    fn phase_ops_gives_one_op_per_phase_with_its_duration_and_cost_and_the_last_takes_the_pass_result(
    ) {
        let ops = phase_ops(PLANTED, &facts("green", None));
        let got: Vec<_> = ops
            .iter()
            .map(|o| {
                (
                    o.phase.as_deref().unwrap(),
                    o.duration.as_secs(),
                    o.result.as_str(),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("preflight", 10, "ok"),
                ("build", 20, "ok"),
                ("unit-tests", 30, "ok"),
                ("post", 10, "green")
            ]
        );
        let c = ops[0].cost.as_ref().unwrap();
        assert_eq!((c.write_bytes, c.cpu_seconds), (4096, 2.0));
        assert!(ops.iter().all(|o| o.operation == "round"
            && o.subject == "b-1"
            && o.place.as_deref() == Some("host")
            && o.repo.as_deref() == Some("r")));
        assert_eq!(ops[2].tests, Some(7));
        assert_eq!(ops[0].tests, None);
    }

    #[test_id(tcr6ll8)]
    #[test]
    fn a_phase_line_with_dash_counters_gives_an_op_without_cost() {
        let ops = phase_ops(PLANTED, &facts("green", None));
        assert!(ops[1].cost.is_none() && ops[2].cost.is_none(), "{ops:?}");
    }

    #[test_id(tfq2m31)]
    #[test]
    fn a_failed_phase_named_by_the_marker_is_the_red_op_and_earlier_ones_are_ok() {
        let ops = phase_ops(PLANTED, &facts("red", Some("unit-tests")));
        let got: Vec<_> = ops.iter().map(|o| o.result.as_str()).collect();
        assert_eq!(got, ["ok", "ok", "red", "ok"]);
    }

    #[test_id(txcwz5u)]
    #[test]
    fn a_text_with_no_phase_lines_gives_no_ops() {
        assert!(phase_ops("end 5 - -\n", &facts("green", None)).is_empty());
        assert!(phase_ops("", &facts("green", None)).is_empty());
    }

    fn script_fn_body(name: &str) -> &'static str {
        let from = REMOTE_SCRIPT.find(&format!("\n{name}() {{")).unwrap() + 1;
        let to = from + REMOTE_SCRIPT[from..].find("\n}\n").unwrap();
        &REMOTE_SCRIPT[from..to]
    }

    #[test_id(teb40w3)]
    #[test]
    fn marking_a_phase_appends_to_round_phases_without_starting_a_process() {
        let stamp = script_fn_body("phase_stamp");
        assert!(
            stamp.contains(">> \"$HOME/round-work/.runtime/spira/batch-results/round-phases\""),
            "{stamp}"
        );
        assert!(script_fn_body("phase").contains("phase_stamp \"$1\""));
        assert!(script_fn_body("round_exit").contains("phase_stamp end"));
        for body in [stamp, script_fn_body("phase")] {
            for banned in [
                "$(", "`", "date ", "cat ", "awk", "sed ", "grep", "mkdir", "cut ", "tr ",
            ] {
                assert!(!body.contains(banned), "{banned} in {body}");
            }
        }
        assert!(SCRIPT_FILES.contains(&PHASE_TIMES));
    }

    #[test_id(trnmbze)]
    #[test]
    fn marking_phases_in_a_real_shell_writes_a_line_per_phase_and_an_end_line() {
        let home = TempDir::new();
        fs::write(home.path().join("round-script.log"), "").unwrap();
        let from = REMOTE_SCRIPT.find("phase_stamp() {").unwrap();
        let head = &REMOTE_SCRIPT[from..REMOTE_SCRIPT.find("phase_failed() {").unwrap()];
        let script = format!("set -Eeuo pipefail\nmkdir -p \"$HOME/round-work/.runtime/spira/batch-results\"\nround_phase=start\n{head}phase one\nphase two\nphase_stamp end\n");
        let st = std::process::Command::new("bash")
            .args(["-c", &script])
            .env_clear()
            .env("HOME", home.path())
            .env("PATH", testkit::script_path())
            .stderr(Stdio::null())
            .status()
            .unwrap();
        assert!(st.success());
        let text = fs::read_to_string(
            home.path()
                .join("round-work/.runtime/spira/batch-results/round-phases"),
        )
        .unwrap();
        let names: Vec<_> = text.lines().map(|l| l.split(' ').next().unwrap()).collect();
        assert_eq!(names, ["one", "two", "end"], "{text}");
        assert!(text.lines().all(|l| l.split(' ').count() == 4), "{text}");
    }

    #[test_id(thzgu9u)]
    #[test]
    fn a_signalled_run_salvages_the_verdicts_its_vm_already_produced() {
        let fx = fixture();
        let remote = FakeRemote::green();
        let dest = fx.cfg.run_dir.join("salvaged");
        let scratch = fx.cfg.state_dir.join(".salvage-test");
        let n = salvage_results(
            Arc::new(remote),
            "addr",
            &dest,
            &scratch,
            Duration::from_secs(5),
        );
        assert_eq!(n, Some(2));
        assert!(dest.join("test-a.sh.result").is_file());
        assert!(!scratch.exists(), "scratch is removed");
        let mut none = FakeRemote::green();
        none.files.clear();
        assert_eq!(
            salvage_results(
                Arc::new(none),
                "addr",
                &dest,
                &scratch,
                Duration::from_secs(5)
            ),
            None,
            "an unreachable VM salvages nothing and says the pull failed"
        );
    }

    #[test_id(tno3dii)]
    #[test]
    fn a_signalled_run_keeps_the_vms_own_log_and_phase_stamps_though_no_suite_reported() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.insert(
            REMOTE_RESULTS,
            vec![
                (PHASE_TIMES, "clone 1 - -\nentry 2 - -\n"),
                (crate::vm_fault::PHASE_FILE, "phase=entry rc=-\n"),
            ],
        );
        remote.files.insert(
            "round-batch.out",
            vec![("round-batch.out", "the entry's output\n")],
        );
        remote.files.insert(
            "round-batch.err",
            vec![("round-batch.err", "round-vm: PHASE entry\n")],
        );
        let dest = fx.cfg.run_dir.join("cut");
        let scratch = fx.cfg.state_dir.join(".salvage-cut-test");
        assert_eq!(
            salvage_results(
                Arc::new(remote),
                "addr",
                &dest,
                &scratch,
                Duration::from_secs(5)
            ),
            Some(0)
        );
        let read =
            |f: &str| fs::read_to_string(dest.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        assert_eq!(
            read(crate::vm_fault::LAUNCHER_OUT_FILE),
            "the entry's output\n"
        );
        assert_eq!(
            read(crate::vm_fault::LAUNCHER_ERR_FILE),
            "round-vm: PHASE entry\n"
        );
        assert!(read(PHASE_TIMES).ends_with("entry 2 - -\n"));
        assert_eq!(read(crate::vm_fault::PHASE_FILE), "phase=entry rc=-\n");
        assert!(!scratch.exists(), "scratch is removed");
    }

    /// Holds the corpus pull until the log and the phase stamps are already in the results dir, as
    /// they must be when the caller's kill-after lands on a pull that never returns.
    struct CorpusWaits(FakeRemote, PathBuf);
    impl Remote for CorpusWaits {
        fn round_started(&self, a: &str) -> bool {
            self.0.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.0.boot_log_tail(a)
        }
        fn reachable(&self, a: &str) -> bool {
            self.0.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            self.0.run_batch(a, j)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.0.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.0.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.0.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.0.clear_results(a)
        }
        fn pull(&self, a: &str, r: &str, l: &Path) -> Result<(), PullError> {
            if r == REMOTE_RESULTS {
                wait_for_files(
                    &self.1,
                    &[
                        crate::vm_fault::LAUNCHER_OUT_FILE,
                        crate::vm_fault::LAUNCHER_ERR_FILE,
                        PHASE_TIMES,
                    ],
                );
            }
            self.0.pull(a, r, l)
        }
    }

    #[test_id(tjb0qe5)]
    #[test]
    fn a_signalled_run_has_the_log_and_phase_stamps_in_the_results_while_the_corpus_pull_is_still_running(
    ) {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.insert(
            "round-work/.runtime/spira/batch-results/round-phases",
            vec![(PHASE_TIMES, "entry 2 - -\n")],
        );
        remote
            .files
            .insert("round-batch.out", vec![("round-batch.out", "out\n")]);
        remote
            .files
            .insert("round-batch.err", vec![("round-batch.err", "err\n")]);
        let dest = fx.cfg.run_dir.join("slow");
        let waits = CorpusWaits(remote, dest.clone());
        assert_eq!(
            salvage_results(
                Arc::new(waits),
                "addr",
                &dest,
                &fx.cfg.state_dir.join(".salvage-slow-test"),
                Duration::from_secs(90)
            ),
            Some(2)
        );
    }

    /// Answers only the time-limited pull: a salvage that calls `pull` gets nothing.
    struct BoundedPullsOnly(FakeRemote, Duration);
    impl Remote for BoundedPullsOnly {
        fn round_started(&self, a: &str) -> bool {
            self.0.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.0.boot_log_tail(a)
        }
        fn reachable(&self, a: &str) -> bool {
            self.0.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            self.0.run_batch(a, j)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.0.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.0.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.0.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.0.clear_results(a)
        }
        fn pull(&self, _: &str, r: &str, _: &Path) -> Result<(), PullError> {
            Err(format!("{r}: pulled with no time limit").into())
        }
        fn pull_within(
            &self,
            a: &str,
            r: &str,
            l: &Path,
            within: Duration,
        ) -> Result<(), PullError> {
            if within != self.1 {
                return Err(format!("{r}: limited to {within:?}").into());
            }
            self.0.pull(a, r, l)
        }
    }

    #[test_id(t7ybvwd)]
    #[test]
    fn every_salvage_pull_carries_the_salvages_time_limit() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote
            .files
            .insert("round-batch.out", vec![("round-batch.out", "out\n")]);
        let dest = fx.cfg.run_dir.join("bounded");
        let within = Duration::from_secs(90);
        let bounded = Arc::new(BoundedPullsOnly(remote, within));
        assert_eq!(
            salvage_results(
                bounded,
                "addr",
                &dest,
                &fx.cfg.state_dir.join(".salvage-bounded-test"),
                within
            ),
            Some(2)
        );
        assert!(dest.join(crate::vm_fault::LAUNCHER_OUT_FILE).is_file());
    }

    /// Every pull blocks until the test releases it: the VM that is hung at the signal.
    struct HungPulls(
        FakeRemote,
        std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>,
    );
    impl Remote for HungPulls {
        fn round_started(&self, a: &str) -> bool {
            self.0.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.0.boot_log_tail(a)
        }
        fn reachable(&self, a: &str) -> bool {
            self.0.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            self.0.run_batch(a, j)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.0.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.0.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.0.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.0.clear_results(a)
        }
        fn pull(&self, a: &str, r: &str, l: &Path) -> Result<(), PullError> {
            let (released, wake) = &*self.1;
            drop(
                wake.wait_while(released.lock().unwrap(), |released| !*released)
                    .unwrap(),
            );
            self.0.pull(a, r, l)
        }
    }

    #[test_id(tpo5bif)]
    #[test]
    fn a_hung_pull_does_not_hold_the_salvage_past_its_deadline() {
        let fx = fixture();
        let release = std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        let hung = HungPulls(FakeRemote::green(), release.clone());
        let dest = fx.cfg.run_dir.join("hung");
        let scratch = fx.cfg.state_dir.join(".salvage-hung-test");
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(salvage_results(
                Arc::new(hung),
                "addr",
                &dest,
                &scratch,
                Duration::from_millis(100),
            ));
        });
        let got = rx.recv_timeout(Duration::from_secs(30));
        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        assert_eq!(
            got.expect("salvage_results joined a pull still running"),
            None
        );
    }

    #[test_id(tl6im3h)]
    #[test]
    fn a_salvage_pulls_rsync_is_ended_by_timeout_at_the_deadline() {
        let ssh = SshRemote {
            user: "root".into(),
            port: 2222,
            key: PathBuf::from("k"),
        };
        let argv = |within| {
            let cmd = ssh.pull_command("vm", "dir/", Path::new("to"), within);
            std::iter::once(cmd.get_program())
                .chain(cmd.get_args())
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let shell = format!("ssh {}", ssh.ssh_opts().join(" "));
        let plain = ["rsync", "-a", "-e", &shell, "root@vm:dir/", "to/"];
        assert_eq!(argv(None), plain);
        assert_eq!(
            argv(Some(Duration::from_secs(3))),
            [["timeout", "-k", "1", "3"].as_slice(), &plain].concat()
        );
        assert_eq!(
            argv(Some(Duration::from_millis(2900)))[3],
            "3",
            "a part second is not cut off the budget"
        );
        assert_eq!(
            argv(Some(Duration::ZERO))[3],
            "1",
            "timeout reads 0 as no limit"
        );
    }

    #[test_id(t8u1apv)]
    #[test]
    fn the_signal_handlers_salvage_ends_before_the_queues_kill_after() {
        assert!(crate::cli::SALVAGE_WITHIN < Duration::from_secs(5), "queue/src/real.rs runs round-vm under `timeout -k 5`: the salvage must leave time to release the VM");
    }

    #[test_id(t2pn393)]
    #[test]
    fn the_remote_script_records_vm_wide_signals_beside_the_suite_times() {
        let sampler = REMOTE_SCRIPT
            .find("sampler_pid=$!")
            .expect("a sampler is started");
        let batch = REMOTE_SCRIPT.find("testenv --mode parallel").unwrap();
        let stop = REMOTE_SCRIPT
            .rfind("kill \"$sampler_pid\"")
            .expect("and stopped");
        assert!(sampler < batch && batch < stop, "it brackets the suites");
        for f in [
            "vm-signals",
            "iowait_pct",
            "steal_pct",
            "io_psi_some_avg10",
            "disk_inflight",
            "tsd/vm-signals.jsonl",
        ] {
            assert!(REMOTE_SCRIPT.contains(f), "{f}");
        }
    }

    /// sp-dp872: testenv has two binaries (testenv, bd-meter); an unqualified `cargo run -p
    /// testenv` cannot choose and exits 101 before a suite runs.
    #[test_id(t3euuo0)]
    #[test]
    fn every_remote_cargo_run_names_the_testenv_binary() {
        for script in [REMOTE_SCRIPT, crate::spool::REMOTE_ATTR_SCRIPT] {
            for line in script.lines().filter(|l| l.contains("cargo run")) {
                assert!(
                    line.contains("--bin testenv"),
                    "unqualified cargo run: {line}"
                );
            }
        }
    }

    #[test_id(tygs167)]
    #[test]
    fn preflight_errors_exit_2_before_any_vm_is_cloned() {
        let fx = fixture();
        let a = RunArgs {
            tree_dir: fx.d.path().join("not-a-repo"),
            ..Default::default()
        };
        assert_eq!(go(&fx, &FakeRemote::green(), &a), 2);

        let mut fx2 = fixture();
        fx2.cfg.host_addr = None;
        assert_eq!(go(&fx2, &FakeRemote::green(), &tree(&fx2)), 2);

        let mut fx3 = fixture();
        fx3.cfg.host_key = fx3.d.path().join("no-such-key");
        assert_eq!(go(&fx3, &FakeRemote::green(), &tree(&fx3)), 2);

        // sp-xjnzl-2: never an ambient CARGO_HOME fallback — unset is refused, named, before
        // any VM is touched. The exact fault a production sweep hit when its systemd unit
        // (unlike an interactive shell) never set CARGO_HOME at all.
        let mut fx4 = fixture();
        fx4.cfg.cache_home = None;
        assert_eq!(go(&fx4, &FakeRemote::green(), &tree(&fx4)), 2);

        let mut fx5 = fixture();
        fx5.cfg.vm_blank = Some("round-vm: SPIRA_ROUND_VM_SSH_PORT is blank".into());
        assert_eq!(go(&fx5, &FakeRemote::green(), &tree(&fx5)), 2);

        for f in [&fx, &fx2, &fx3, &fx4, &fx5] {
            assert_eq!(f.fp.count("clone"), 0);
        }
    }

    /// Each (batch, phase) a run of `a` said, with the same phase said once.
    fn phases_said(a: impl FnOnce(&Fixture) -> RunArgs) -> Vec<(String, String)> {
        let fx = fixture();
        let said: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        let into = said.clone();
        let say: crate::progress::Say = Arc::new(move |batch: &str, body: &Value| {
            let phase = body["phase"].as_str().unwrap_or_default().to_string();
            into.lock().unwrap().push((batch.to_string(), phase));
        });
        let a = a(&fx);
        go_saying(
            &fx,
            &FakeRemote::green(),
            &FakeRecorder::default(),
            Some(&say),
            &a,
        );
        let mut said = said.lock().unwrap().clone();
        said.dedup();
        said
    }

    #[test_id(tq3rc6s)]
    #[test]
    fn a_pass_says_each_phase_for_its_round_from_the_first_to_done() {
        let said = phases_said(round_args);
        assert!(said.iter().all(|(b, _)| b == "r-1"), "{said:?}");
        let ends = (said.first().cloned(), said.last().cloned());
        let at = |p: &str| Some(("r-1".to_string(), p.to_string()));
        assert_eq!(ends, (at("vm"), at("done")), "{said:?}");
        assert!(said.contains(&("r-1".into(), "build".into())), "{said:?}");
    }

    #[test_id(tj8fkm8)]
    #[test]
    fn a_pass_it_does_not_record_says_its_progress_for_the_batch_its_caller_names() {
        let said = phases_said(|fx| RunArgs {
            round_batch: None,
            round_repo: None,
            lint_batch: Some("r-parent".into()),
            progress_batch: Some("r-own".into()),
            ..round_args(fx)
        });
        assert!(
            !said.is_empty() && said.iter().all(|(b, _)| b == "r-own"),
            "{said:?}"
        );
    }

    fn round_args(fx: &Fixture) -> RunArgs {
        RunArgs {
            round_batch: Some("r-1".into()),
            round_repo: Some("sp".into()),
            results_dir: Some(fx.cfg.run_dir.join("results")),
            ..tree(fx)
        }
    }

    fn host_plan(remote: FakeRemote, load: crate::pressure::HostLoad) -> crate::host::HostPlan {
        crate::host::HostPlan {
            target_root: None,
            home: PathBuf::from("unused"),
            container: Backend::Podman,
            load: Box::new(move || load),
            remote: Box::new(remote),
            foreign_remote: Box::new(FakeRemote::green()),
            cache_pause: Box::new(|_| {}),
        }
    }

    #[test_id(t2fjgnq)]
    #[test]
    fn a_host_round_builds_under_the_target_root_and_says_what_it_kept() {
        let fx = fixture();
        let mut plan = host_plan(FakeRemote::green(), CALM);
        let (home, root) = (fx.cfg.run_dir.join("home"), fx.cfg.run_dir.join("targets"));
        std::fs::create_dir_all(home.join("round-work/.git")).unwrap();
        plan.home = home.clone();
        plan.target_root = Some(root.clone());
        assert_eq!(
            go_with_host(&fx, &FakeRemote::green(), &plan, &round_args(&fx)),
            0
        );
        assert_eq!(
            std::fs::read_link(home.join("round-work/target/debug")).unwrap(),
            root.join(gate::handoff::DIR).join("debug")
        );
        // The fake round runs no script, so it leaves no record: the landing is told that.
        let built = root.join(gate::handoff::DIR).join("built");
        let why: Vec<String> = std::fs::read_dir(built)
            .unwrap()
            .map(|e| std::fs::read_to_string(e.unwrap().path().join("why")).unwrap())
            .collect();
        assert!(why.len() == 1 && why[0].contains("no record"), "{why:?}");
    }

    #[test_id(tbedqp6)]
    #[test]
    fn a_host_round_cleans_before_it_builds_and_stamps_after() {
        let clean = REMOTE_SCRIPT
            .find("bash spira/target-clean.sh \"$HOME/round-work\"")
            .expect("cleans");
        let build = REMOTE_SCRIPT.find("cargo build -j").unwrap();
        let unit = REMOTE_SCRIPT.find("\nprune_superseded_unit\n").unwrap();
        let stamp = REMOTE_SCRIPT
            .find("bash spira/target-clean.sh --stamp")
            .expect("stamps");
        assert!(clean < build && unit < stamp);
    }

    #[test_id(tn4d7ha)]
    #[test]
    fn a_host_round_takes_the_gates_build_between_its_release_and_test_builds() {
        let at = |needle: &str| REMOTE_SCRIPT.find(needle).expect(needle);
        let take = at("\"${take[@]}\"");
        assert!(at("cargo build -j") < take && take < at("if ! unit_cargo"));

        let home = testkit::TempDir::new("round-take");
        let file = home.path().join("round-take");
        let args = parse_run_args(&["t".into(), "--round-repo".into(), "r".into()]).unwrap();
        write_take(
            home.path(),
            Some(Path::new("root")),
            &args,
            Path::new("work"),
        );
        let words = fs::read_to_string(&file).unwrap();
        assert!(
            words.ends_with("\ntake-programs\nroot\nr\nt\nwork\n"),
            "{words}"
        );
        write_take(home.path(), None, &args, Path::new("work"));
        assert!(
            !file.exists(),
            "a round with nothing to take keeps no stale command"
        );
    }

    fn go_with_host(
        fx: &Fixture,
        remote: &FakeRemote,
        plan: &crate::host::HostPlan,
        a: &RunArgs,
    ) -> i32 {
        let pool = Pool {
            state_dir: fx.cfg.state_dir.clone(),
            retry_interval: Duration::ZERO,
            max_retries: 1,
            wait_poll: Duration::ZERO,
            acquire_deadline: Duration::ZERO,
        };
        let fp = fx.fp.clone();
        let f = move || {
            Ok(Attempt {
                provider: Box::new(fp.clone()),
                iface: "ens18".into(),
                ssh_user: "root".into(),
                pubkey: "k".into(),
                timing: Timing {
                    boot_tries: 1,
                    poll: Duration::ZERO,
                    gone_tries: 1,
                },
                metrics: None,
            })
        };
        let alarm = FakeAlarm::default();
        let deps = Deps {
            factory: &f,
            alarm: &alarm,
        };
        run(
            &RunEnv {
                cfg: &fx.cfg,
                pool: &pool,
                deps: &deps,
                host: &FakeHost,
                remote,
                record: &FakeRecorder::default(),
                say: Some(&fx.say()),
                host_plan: Some(plan),
            },
            a,
        )
    }

    #[test_id(tq7wn3d)]
    #[test]
    fn a_host_round_runs_with_every_vm_only_setting_empty() {
        let mut fx = fixture();
        fx.cfg.host_key = PathBuf::new();
        fx.cfg.host_pubkey = PathBuf::new();
        fx.cfg.cache_home = None;
        fx.cfg.cargo_home = None;
        fx.cfg.vm_blank = Some("round-vm: SPIRA_ROUND_VM_SSH_PORT is blank".into());
        let host = FakeRemote::green();
        let mut plan = host_plan(host, CALM);
        plan.home = fx.cfg.run_dir.join("home");
        for a in [round_args(&fx), pinned(&fx)] {
            assert_eq!(go_with_host(&fx, &FakeRemote::green(), &plan, &a), 0);
        }
        // The host's store lacks this tree's image, so the round would need a VM.
        let elsewhere = RunArgs {
            tree_dir: fx.d.path().join("newer-image"),
            ..round_args(&fx)
        };
        assert_eq!(
            go_with_host(&fx, &FakeRemote::green(), &plan, &elsewhere),
            2
        );
        assert_eq!(fx.fp.count("clone"), 0);
    }

    fn recorded_where(fx: &Fixture) -> String {
        let rows =
            fs::read_to_string(fx.cfg.run_dir.join("tsd/cert-pass.jsonl")).unwrap_or_default();
        let row: Value = serde_json::from_str(rows.lines().last().expect("a pass row")).unwrap();
        row["where"].as_str().unwrap().to_string()
    }

    const CALM: crate::pressure::HostLoad = crate::pressure::HostLoad {
        io_full: Some(crate::pressure::Pressure { value: 1.0 }),
        cpu_some: Some(crate::pressure::Pressure { value: 1.0 }),
    };

    #[test_id(ta6d8d0)]
    #[test]
    fn a_round_with_the_host_slot_free_runs_on_the_host_and_leases_no_vm() {
        let fx = fixture();
        let vm_remote = FakeRemote::green();
        let plan = host_plan(FakeRemote::green(), CALM);
        let code = go_with_host(&fx, &vm_remote, &plan, &round_args(&fx));
        assert_ne!(code, 2);
        assert_eq!(fx.fp.count("clone"), 0, "no VM is cloned for a host round");
        assert!(
            vm_remote.jobs.lock().unwrap().is_empty(),
            "the VM's ssh is never touched"
        );
        assert_eq!(recorded_where(&fx), "host");
        let placed = runner_place(&fx);
        assert_eq!(placed["place"], "host");
        assert_eq!(placed["why"], "the host round slot was free");
        assert_eq!(placed["io_full_avg300"], "1.0");
    }

    fn runner_place(fx: &Fixture) -> std::collections::HashMap<String, String> {
        let t = fs::read_to_string(fx.cfg.run_dir.join("results").join(RUNNER_PLACE_FILE))
            .expect("runner.place is written");
        t.lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    struct SharedRemote(std::sync::Arc<FakeRemote>);
    impl Remote for SharedRemote {
        fn reachable(&self, a: &str) -> bool {
            self.0.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            self.0.run_batch(a, j)
        }
        fn round_started(&self, a: &str) -> bool {
            self.0.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.0.boot_log_tail(a)
        }
        fn pull(&self, a: &str, r: &str, l: &Path) -> Result<(), PullError> {
            self.0.pull(a, r, l)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.0.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.0.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.0.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.0.clear_results(a)
        }
    }

    #[test_id(tjjxn75)]
    #[test]
    fn a_host_round_is_handed_a_local_resume_directory_and_its_credentials_are_not_pushed() {
        let mut fx = fixture();
        fx.cfg.resume_url = Some("s3://bkt/pre".into());
        fx.cfg.resume_credentials = Some(PathBuf::from("creds"));
        let host_remote = std::sync::Arc::new(FakeRemote::green());
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.home = PathBuf::from("round/home");
        plan.remote = Box::new(SharedRemote(host_remote.clone()));
        go_with_host(&fx, &FakeRemote::green(), &plan, &round_args(&fx));
        let jobs = host_remote.jobs.lock().unwrap();
        let batch = jobs
            .iter()
            .find(|j| j.contains("dir:"))
            .unwrap_or_else(|| panic!("{jobs:?}"));
        assert!(
            batch.contains("'dir:round/home/round-resume'") && !batch.contains("s3://"),
            "{batch}"
        );
        assert!(
            host_remote.pushes.lock().unwrap().is_empty(),
            "no S3 credentials go to the host"
        );
    }

    #[test_id(tljb85q)]
    #[test]
    fn an_image_the_host_lacks_sends_the_round_to_the_pool_though_the_host_is_quiet() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let vm_remote = FakeRemote::green();
        let a = RunArgs {
            tree_dir: fx.d.path().join("newer-image"),
            base: Some("main".into()),
            ..round_args(&fx)
        };
        go_with_host(&fx, &vm_remote, &plan, &a);
        assert_eq!(fx.fp.count("clone"), 1, "a VM was leased");
        assert_ne!(recorded_where(&fx), "host");
        assert!(runner_place(&fx)["why"].contains("does not hold the round's image"));
    }

    #[test_id(t1szouc)]
    #[test]
    fn a_pinned_round_whose_image_the_host_lacks_is_refused_naming_the_tag() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let a = RunArgs {
            tree_dir: fx.d.path().join("newer-image"),
            base: Some("main".into()),
            pin_host: true,
            ..round_args(&fx)
        };
        assert_eq!(go_with_host(&fx, &FakeRemote::green(), &plan, &a), 2);
        assert_eq!(fx.fp.count("clone"), 0);
        let v = fx.last_said();
        assert!(
            v["placement"]["refusal"]
                .as_str()
                .unwrap()
                .contains("localhost/spira-testenv:tagB"),
            "{v}"
        );
    }

    #[test_id(tvzuie5)]
    #[test]
    fn a_vm_pass_is_sent_podman_and_no_endpoint_though_the_controller_selected_docker() {
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.container = Backend::Docker {
            endpoint: DOCKER.into(),
        };
        let mut job = sample_job();
        job.container = pass_container(Some(&plan), "vm-3");
        assert_eq!(job.container, Backend::Podman);
        let cmd = remote_command(&job);
        assert!(
            cmd.ends_with(" 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''"),
            "{cmd}"
        );
        assert!(!cmd.contains("docker"), "{cmd}");
    }

    #[test_id(t3o5qec)]
    #[test]
    fn a_host_pass_is_sent_the_selected_backend_and_its_endpoint() {
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.container = Backend::Docker {
            endpoint: DOCKER.into(),
        };
        let mut job = sample_job();
        job.container = pass_container(Some(&plan), crate::host::HOST_HANDLE);
        let cmd = remote_command(&job);
        assert!(
            cmd.ends_with(&format!(
                " 'docker' '{DOCKER}' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''"
            )),
            "{cmd}"
        );
        assert_eq!(
            pass_container(None, crate::host::HOST_HANDLE),
            Backend::Podman
        );
    }

    #[test_id(tbeung8)]
    #[test]
    fn a_backend_that_cannot_say_ends_the_round_with_no_verdict_naming_it_and_leases_no_vm() {
        for pin_host in [false, true] {
            let fx = fixture();
            let plan = host_plan(FakeRemote::green(), CALM);
            let a = RunArgs {
                tree_dir: fx.d.path().join("backend-down"),
                base: Some("main".into()),
                pin_host,
                ..round_args(&fx)
            };
            assert_eq!(
                go_with_host(&fx, &FakeRemote::green(), &plan, &a),
                2,
                "pinned: {pin_host}"
            );
            assert_eq!(fx.fp.count("clone"), 0, "no VM is leased");
            let refusal = fx.last_said()["placement"]["refusal"]
                .as_str()
                .unwrap()
                .to_string();
            assert!(
                refusal.contains(DOCKER) && refusal.contains("docker"),
                "{refusal}"
            );
            assert!(
                !refusal.contains("does not hold"),
                "an unusable backend is not an absent image: {refusal}"
            );
        }
    }

    #[test_id(t5hsrc6)]
    #[test]
    fn the_scripts_start_containers_only_through_the_selected_client() {
        let client = container_client_fn!();
        for (name, script) in [("round", REMOTE_SCRIPT), ("foreign", FOREIGN_SCRIPT)] {
            let rest = script.replace(client, "");
            for verb in ["run", "pull", "image", "info", "rm", "exec"] {
                assert!(
                    !rest.contains(&format!("podman {verb}")),
                    "{name} starts `podman {verb}` outside the client"
                );
            }
            assert!(rest.contains("ctr_backend=\"${27}\""), "{name}");
        }
    }

    #[test_id(tbj84wa)]
    #[test]
    fn image_check_says_present_or_absent_with_the_tag() {
        assert_eq!(
            image_check(&FakeHost, Path::new("t"), "x").unwrap(),
            "present"
        );
        assert_eq!(
            image_check(&FakeHost, Path::new("newer-image"), "x").unwrap(),
            "absent tagB"
        );
        assert!(image_check(&FakeHost, Path::new("tag-unreadable"), "x").is_err());
    }

    /// Runs the round while the test holds the host slot, and frees it once the round says it
    /// is waiting, or once the round has ended without waiting. Returns what it said.
    fn round_over_a_busy_slot(
        fx: &Fixture,
        vm_remote: &FakeRemote,
        plan: &crate::host::HostPlan,
        a: &RunArgs,
    ) -> (i32, Option<String>) {
        let held = crate::host::HostSlot::try_take(&fx.cfg.state_dir, None)
            .unwrap()
            .expect("the slot was free");
        let heard = fx.said.clone();
        std::thread::scope(|sc| {
            let run = sc.spawn(|| go_with_host(fx, vm_remote, plan, a));
            let mut said = None;
            for _ in 0..2000 {
                said = heard
                    .lock()
                    .unwrap()
                    .iter()
                    .filter_map(|v| v["detail"].as_str())
                    .find(|d| d.contains("waiting for the host round slot"))
                    .map(str::to_string);
                if said.is_some() || run.is_finished() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5)); // clock-safe: a cap on the wait for the round to say it is waiting
            }
            drop(held);
            (run.join().unwrap(), said)
        })
    }

    #[test_id(t5rutcl)]
    #[test]
    fn a_round_with_the_host_slot_taken_waits_for_it_and_runs_on_the_host() {
        let fx = fixture();
        let vm_remote = FakeRemote::green();
        let plan = host_plan(FakeRemote::green(), CALM);
        let (code, _) = round_over_a_busy_slot(&fx, &vm_remote, &plan, &round_args(&fx));
        assert_ne!(code, 2);
        assert_eq!(fx.fp.count("clone"), 0, "no VM is leased for a busy slot");
        assert_eq!(recorded_where(&fx), "host");
        let placed = runner_place(&fx);
        assert_eq!(placed["place"], "host");
        assert!(
            placed["why"].starts_with("the host round slot was free after ")
                && placed["why"].ends_with("s of waiting"),
            "{placed:?}"
        );
    }

    #[test_id(tyj6p6l)]
    #[test]
    fn a_round_waiting_for_the_slot_names_the_holder_in_its_progress() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let (_, said) = round_over_a_busy_slot(&fx, &FakeRemote::green(), &plan, &round_args(&fx));
        let holder = format!("held by pid {}", std::process::id());
        assert!(
            said.as_deref().is_some_and(|d| d.contains(&holder)),
            "{said:?}"
        );
    }

    #[test_id(txaygtk)]
    #[test]
    fn a_round_whose_host_slot_cannot_be_read_leases_no_vm() {
        let fx = fixture();
        fs::create_dir_all(fx.cfg.state_dir.join(crate::host::SLOT_FILE)).unwrap();
        let plan = host_plan(FakeRemote::green(), CALM);
        assert_eq!(
            go_with_host(&fx, &FakeRemote::green(), &plan, &round_args(&fx)),
            2
        );
        assert_eq!(fx.fp.count("clone"), 0);
        let why = refusal(&fx);
        assert!(why.contains("the host round slot is unreadable"), "{why}");
    }

    #[test_id(tti7i1m)]
    #[test]
    fn a_long_wait_for_the_slot_beats_every_poll_and_keeps_speaking_on_stderr() {
        let fx = fixture();
        let results = fx.cfg.run_dir.join("results");
        let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock = {
            let now = now.clone();
            Box::new(move || now.load(Ordering::SeqCst))
        };
        let budgets = crate::progress::Budgets {
            vm: 300,
            build: 600,
        };
        let heard = fx.say();
        let mut p =
            crate::progress::Progress::start_with_clock(&results, "c", "t", 0, 900, budgets, clock)
                .saying(move |body| heard("r-1", body));
        let (mut polls, mut beats, mut said) = (0u64, Vec::new(), Vec::new());
        let mut held: Vec<Option<Duration>> = Vec::new();
        let mut lines: Vec<String> = Vec::new();
        let taken = await_slot::<()>(
            Duration::from_secs(900),
            SlotWait {
                take: &mut || match now.load(Ordering::SeqCst) {
                    0..=2000 => Ok(Err(1)),
                    _ => Ok(Ok(())),
                },
                holder: &|| "pid 7".to_string(),
                elapsed: &mut || Duration::from_secs(now.load(Ordering::SeqCst)),
                pause: &mut || {
                    now.fetch_add(1, Ordering::SeqCst);
                    polls += 1;
                },
                beat: &mut |d| {
                    p.detail(&results, d.to_string());
                    let v = fx.last_said();
                    beats.push((
                        v["updated_at"].as_u64().unwrap(),
                        v["detail"].as_str().unwrap().to_string(),
                    ));
                },
                say: &mut |l| {
                    lines.push(l.to_string());
                    said.push(now.load(Ordering::SeqCst))
                },
                held: &mut |t| held.push(t),
            },
        );
        assert!(taken.is_ok(), "a wait past the wall is not a refusal");
        let bounds: Vec<&String> = lines
            .iter()
            .filter(|l| l.starts_with("no slot after"))
            .collect();
        assert_eq!(
            bounds,
            [
                "no slot after 900s, position 2, holder pid 7",
                "no slot after 1800s, position 2, holder pid 7"
            ]
        );
        assert_eq!(
            held,
            [],
            "only the pass at the head of the line reports the holder"
        );
        assert_eq!(beats.len() as u64, polls, "each poll beats");
        for (at, (updated, detail)) in beats.iter().enumerate() {
            assert_eq!(*updated, at as u64, "the progress advances with the wait");
            assert!(
                detail.starts_with("waiting for the host round slot held by pid 7, position 2"),
                "{detail}"
            );
        }
        assert_eq!(said.first(), Some(&0));
        assert!(
            said.windows(2)
                .all(|w| w[1] - w[0] <= 30 || w[1] - w[0] == 1),
            "{said:?}"
        );
    }

    #[test_id(tslt4a1)]
    #[test]
    fn the_head_waiter_reports_how_long_the_same_holder_has_kept_the_slot_until_it_has_it() {
        let now = std::cell::Cell::new(0u64);
        let mut held: Vec<Option<u64>> = Vec::new();
        let taken = await_slot::<()>(
            Duration::from_secs(10),
            SlotWait {
                take: &mut || match now.get() {
                    0..=95 => Ok(Err(0)),
                    _ => Ok(Ok(())),
                },
                holder: &|| match now.get() {
                    0..=44 => "pid 7".to_string(),
                    _ => "pid 8".to_string(),
                },
                elapsed: &mut || Duration::from_secs(now.get()),
                pause: &mut || now.set(now.get() + 1),
                beat: &mut |_| {},
                say: &mut |_| {},
                held: &mut |t| held.push(t.map(|d| d.as_secs())),
            },
        );
        assert!(taken.is_ok());
        assert_eq!(
            held,
            [Some(0), Some(30), Some(0), Some(30), None],
            "the count starts over with a new holder and ends when this pass has the slot"
        );
    }

    #[test_id(t9dqm0v)]
    #[test]
    fn a_pass_that_finds_the_slot_free_reports_no_holder() {
        let mut held = Vec::new();
        let taken = await_slot::<()>(
            Duration::from_secs(10),
            SlotWait {
                take: &mut || Ok(Ok(())),
                holder: &|| "nobody".to_string(),
                elapsed: &mut || Duration::from_secs(1000),
                pause: &mut || {},
                beat: &mut |_| {},
                say: &mut |_| {},
                held: &mut |t| held.push(t),
            },
        );
        assert!(taken.is_ok());
        assert_eq!(held, []);
    }

    #[test_id(tslq9fi)]
    #[test]
    fn two_rounds_asking_while_a_third_holds_the_slot_past_the_wall_both_run_in_the_order_they_asked(
    ) {
        let d = TempDir::new();
        let state = d.path().to_path_buf();
        let held = crate::host::HostSlot::try_take(&state, None)
            .unwrap()
            .expect("slot free");
        let order = Mutex::new(Vec::new());
        let lines = Mutex::new(Vec::<(usize, String)>::new());
        let ticks = AtomicUsize::new(0);
        let said_wall = AtomicUsize::new(0);
        let (release, released) = std::sync::mpsc::channel::<()>();
        let (second_said, second_heard) = std::sync::mpsc::channel::<()>();
        let second_heard = Mutex::new(second_heard);
        std::thread::scope(|sc| {
            for who in 0..2usize {
                let (state, order, lines, ticks, said_wall) =
                    (&state, &order, &lines, &ticks, &said_wall);
                let (release, second_said, second_heard) =
                    (release.clone(), second_said.clone(), &second_heard);
                let ticket = crate::host::SlotTicket::join(state).unwrap();
                sc.spawn(move || {
                    let taken = await_slot(
                        Duration::from_millis(30),
                        SlotWait {
                            take: &mut || {
                                let ahead = ticket.ahead()?;
                                if ahead > 0 {
                                    return Ok(Err(ahead));
                                }
                                Ok(crate::host::HostSlot::try_take(state, None)?.ok_or(0))
                            },
                            holder: &|| crate::host::HostSlot::holder(state),
                            elapsed: &mut || {
                                Duration::from_millis(10 * ticks.load(Ordering::SeqCst) as u64)
                            },
                            pause: &mut || {
                                ticks.fetch_add(1, Ordering::SeqCst);
                                std::thread::yield_now();
                            },
                            beat: &mut |_| {},
                            say: &mut |l| {
                                if l.starts_with("no slot after") {
                                    if said_wall.fetch_or(1 << who, Ordering::SeqCst) | (1 << who)
                                        == 0b11
                                    {
                                        release.send(()).ok();
                                    }
                                    if who == 1 {
                                        second_said.send(()).ok();
                                    }
                                }
                                lines.lock().unwrap().push((who, l.to_string()))
                            },
                            held: &mut |_| {},
                        },
                    );
                    let (slot, waited) = taken.expect("a waiter is never refused for waiting");
                    assert!(waited.is_some_and(|w| w >= Duration::from_millis(30)));
                    order.lock().unwrap().push(who);
                    if who == 0 {
                        second_heard.lock().unwrap().recv().unwrap();
                    }
                    drop(slot);
                });
            }
            released.recv().unwrap();
            drop(held);
        });
        assert_eq!(
            *order.lock().unwrap(),
            [0, 1],
            "served in the order they asked"
        );
        let lines = lines.into_inner().unwrap();
        for who in 0..2usize {
            let own: Vec<&String> = lines
                .iter()
                .filter(|(w, _)| *w == who)
                .map(|(_, l)| l)
                .collect();
            assert!(
                own.iter().any(|l| l.starts_with("no slot after")
                    && l.contains(&format!("position {}", who + 1))
                    && l.contains(&format!("holder pid {}", std::process::id()))),
                "{who}: {own:?}"
            );
        }
    }

    fn refusal(fx: &Fixture) -> String {
        fx.last_said()["placement"]["refusal"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    #[test_id(tpza3st)]
    #[test]
    fn a_round_under_host_pressure_runs_on_the_host() {
        let fx = fixture();
        let hot = crate::pressure::HostLoad {
            io_full: Some(crate::pressure::Pressure { value: 99.0 }),
            cpu_some: Some(crate::pressure::Pressure { value: 99.0 }),
        };
        let plan = host_plan(FakeRemote::green(), hot);
        go_with_host(&fx, &FakeRemote::green(), &plan, &round_args(&fx));
        assert_eq!(fx.fp.count("clone"), 0);
        assert_eq!(recorded_where(&fx), "host");
        let placed = runner_place(&fx);
        assert_eq!(placed["place"], "host");
        assert_eq!(placed["why"], "the host round slot was free");
        assert_eq!(placed["io_full_avg300"], "99.0");
        assert_eq!(placed["cpu_some_avg300"], "99.0");
    }

    #[test_id(tqiad2d)]
    #[test]
    fn a_foreign_repos_ci_round_runs_on_the_host_when_the_slot_is_free() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        go_with_host(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx));
        assert_eq!(recorded_where(&fx), "host");
        assert_eq!(fx.fp.count("clone"), 0, "no VM is leased for a host round");
    }

    #[test_id(t1sjgev)]
    #[test]
    fn a_pass_that_refused_where_it_ran_exits_with_no_verdict() {
        let fx = fixture();
        let run = spira_config::check_policy::RoundRun {
            isolation: Some(spira_config::check_policy::Isolation::Offline),
            checks: vec![],
            fixtures: vec![],
        };
        let args = RunArgs {
            policy_run: Some(run),
            ..foreign_args(&fx)
        };
        let code = |refused: Option<&'static str>| {
            let mut remote = FakeRemote::green();
            remote.rc = Ok(3);
            // The round script records an entry that exits non-zero as a red `ci.result`.
            let mut results = vec![
                ("batch.meta", "tree=treesha\n"),
                ("ci.result", "red 1 1 - - - 3\n"),
            ];
            results.extend(refused.map(|why| (spira_config::check_policy::ISOLATION_REFUSED, why)));
            remote
                .files
                .insert("round-work/.runtime/spira/batch-results/", results);
            go(&fx, &remote, &args)
        };
        assert_ne!(
            code(None),
            2,
            "without the refusal the exit is the pass's own"
        );
        assert_eq!(code(Some("round-vm: not rootless\n")), 2);
    }

    #[test_id(t9gerdq)]
    #[test]
    fn a_foreign_round_with_the_host_slot_taken_waits_for_it() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let (code, said) =
            round_over_a_busy_slot(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx));
        assert_ne!(code, 2);
        assert!(said.is_some(), "the round said it was waiting");
        assert_eq!(fx.fp.count("clone"), 0);
        assert_eq!(recorded_where(&fx), "host");
    }

    #[test_id(t9lyvlv)]
    #[test]
    fn a_foreign_round_with_the_host_off_says_so() {
        let fx = fixture();
        go(&fx, &FakeRemote::green(), &foreign_args(&fx));
        let why = &runner_place(&fx)["why"];
        assert!(why.contains("the host is off"), "{why}");
    }

    #[test_id(t2hp3ij)]
    #[test]
    fn a_foreign_round_is_offered_the_host_though_the_harness_image_is_absent() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let a = RunArgs {
            tree_dir: fx.d.path().join("newer-image"),
            base: Some("main".into()),
            ..foreign_args(&fx)
        };
        go_with_host(&fx, &FakeRemote::green(), &plan, &a);
        assert_eq!(recorded_where(&fx), "host");
    }

    #[test_id(thu2lu5)]
    #[test]
    fn a_pinned_foreign_round_runs_on_the_host() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let a = RunArgs {
            pin_host: true,
            ..foreign_args(&fx)
        };
        go_with_host(&fx, &FakeRemote::green(), &plan, &a);
        assert_eq!(recorded_where(&fx), "host");
        assert_eq!(fx.fp.count("clone"), 0);
    }

    #[test_id(tumq9nx)]
    #[test]
    fn a_foreign_round_naming_no_repository_has_no_cache_and_stays_off_the_host() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        let a = RunArgs {
            round_batch: None,
            round_repo: None,
            ..foreign_args(&fx)
        };
        go_with_host(&fx, &FakeRemote::green(), &plan, &a);
        assert_eq!(fx.fp.count("clone"), 1);
        assert!(runner_place(&fx)["why"].contains("--round-repo"));
        let pinned = fixture();
        assert_eq!(
            go_with_host(
                &pinned,
                &FakeRemote::green(),
                &plan,
                &RunArgs {
                    pin_host: true,
                    round_batch: None,
                    round_repo: None,
                    ..foreign_args(&pinned)
                }
            ),
            2
        );
        assert_eq!(pinned.fp.count("clone"), 0);
    }

    #[test_id(tuowkte)]
    #[test]
    fn a_foreign_round_runs_its_entry_once_the_gate_frees_the_cache() {
        let fx = fixture();
        let cache = fx.cfg.run_dir.join("foreign-cache/sp");
        spira_config::foreign_cache::prepare(&cache).unwrap();
        let gate =
            spira_config::foreign_cache::try_flock(&cache, libc::LOCK_SH).expect("a gate attaches");
        let ran = std::sync::Arc::new(FakeRemote::green());
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.foreign_remote = Box::new(SharedRemote(ran.clone()));
        let heard = fx.said.clone();
        let gate = Mutex::new(Some(gate));
        let held_while_waiting = std::sync::Arc::new(Mutex::new(None));
        let (seen, ran_in_pause) = (held_while_waiting.clone(), ran.clone());
        plan.cache_pause = Box::new(move |_| {
            let said = heard
                .lock()
                .unwrap()
                .iter()
                .any(|v| v.to_string().contains("waiting for the warm cache"));
            seen.lock()
                .unwrap()
                .get_or_insert(said && ran_in_pause.jobs.lock().unwrap().is_empty());
            drop(gate.lock().unwrap().take());
        });
        go_with_host(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx));
        assert_eq!(
            *held_while_waiting.lock().unwrap(),
            Some(true),
            "the entry waits while the gate holds the cache"
        );
        assert!(!ran.jobs.lock().unwrap().is_empty());
    }

    #[test_id(tefovod)]
    #[test]
    fn a_foreign_round_waiting_for_the_cache_is_named_as_the_waiting_writer() {
        let fx = fixture();
        let cache = fx.cfg.run_dir.join("foreign-cache/sp");
        spira_config::foreign_cache::prepare(&cache).unwrap();
        let gate =
            spira_config::foreign_cache::try_flock(&cache, libc::LOCK_SH).expect("a gate attaches");
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.foreign_remote = Box::new(FakeRemote::green());
        let gate = Mutex::new(Some(gate));
        let named = std::sync::Arc::new(Mutex::new(None));
        let (seen, watched) = (named.clone(), cache.clone());
        plan.cache_pause = Box::new(move |_| {
            seen.lock()
                .unwrap()
                .get_or_insert(spira_config::foreign_cache::waiting_writer(&watched));
            drop(gate.lock().unwrap().take());
        });
        go_with_host(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx));
        let named = named.lock().unwrap().clone().flatten();
        assert!(
            named.as_deref().is_some_and(|n| n.starts_with("round-vm ")),
            "{named:?}"
        );
        assert_eq!(spira_config::foreign_cache::waiting_writer(&cache), None);
    }

    fn foreign_args(fx: &Fixture) -> RunArgs {
        RunArgs {
            ci_entry: Some("deploy/ci.sh".into()),
            ci_image: Some("registry.example/rust:1".into()),
            ..round_args(fx)
        }
    }

    #[test_id(txrd1my)]
    #[test]
    fn a_runs_batch_carries_the_configured_task_limit() {
        let fx = fixture();
        let remote = FakeRemote::green();
        go(&fx, &remote, &foreign_args(&fx));
        let jobs = remote.jobs.lock().unwrap();
        assert!(
            jobs.iter().any(|j| j.starts_with("bash -c ")
                && j.ends_with(
                    " '12345' 'r-1' '' 'podman' '' '' '120' 'default' 'true' '[\"builtin\"]' '' '' '' ''"
                )),
            "{jobs:?}"
        );
    }

    /// Records, while the batch runs, whether a gate could take the cache's shared lock.
    struct CacheProbe {
        inner: std::sync::Arc<FakeRemote>,
        cache: PathBuf,
        gate_could_attach: std::sync::Arc<Mutex<Vec<bool>>>,
    }
    impl Remote for CacheProbe {
        fn reachable(&self, a: &str) -> bool {
            self.inner.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            let free = spira_config::foreign_cache::try_flock(&self.cache, libc::LOCK_SH).is_some();
            self.gate_could_attach.lock().unwrap().push(free);
            self.inner.run_batch(a, j)
        }
        fn round_started(&self, a: &str) -> bool {
            self.inner.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.inner.boot_log_tail(a)
        }
        fn pull(&self, a: &str, r: &str, l: &Path) -> Result<(), PullError> {
            self.inner.pull(a, r, l)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.inner.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.inner.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.inner.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.inner.clear_results(a)
        }
    }

    #[test_id(t7731vu)]
    #[test]
    fn a_host_foreign_round_builds_in_the_gates_cache_and_holds_its_lock_for_the_entry() {
        let fx = fixture();
        let cache = fx.cfg.run_dir.join("foreign-cache/sp");
        let ran = std::sync::Arc::new(FakeRemote::green());
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.foreign_remote = Box::new(CacheProbe {
            inner: ran.clone(),
            cache: cache.clone(),
            gate_could_attach: seen.clone(),
        });
        go_with_host(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx));
        let jobs = ran.jobs.lock().unwrap();
        assert!(
            jobs.iter()
                .any(|j| j.contains(&format!("'{}'", cache.display()))),
            "{jobs:?}"
        );
        assert_eq!(
            *seen.lock().unwrap(),
            vec![false],
            "a gate cannot attach while the entry runs"
        );
        assert!(
            cache.join("target").is_dir() && cache.join("cargo").is_dir(),
            "podman refuses a missing mount source"
        );
        assert!(
            spira_config::foreign_cache::try_flock(&cache, libc::LOCK_EX).is_some(),
            "freed when the round ends"
        );
    }

    #[test_id(t7fkn7g)]
    #[test]
    fn a_host_foreign_round_cleans_stale_workspace_units_and_records_only_a_green_build() {
        let fx = fixture();
        let args = foreign_args(&fx);
        let tree = &args.tree_dir;
        fs::create_dir_all(tree.join("src")).unwrap();
        fs::write(tree.join("Cargo.toml"), "[package]\nname = \"solo\"\n").unwrap();
        fs::write(tree.join("src/lib.rs"), "pub fn v() -> u32 { 1 }\n").unwrap();

        let cache = fx.cfg.run_dir.join("foreign-cache/sp");
        let target = cache.join("target");
        let stale = target.join("debug/build/solo/0123456789abcdef/fingerprint");
        let ext = target.join("debug/build/ext/1111111111111111/fingerprint");
        fs::create_dir_all(&stale).unwrap();
        fs::create_dir_all(&ext).unwrap();
        fs::write(stale.join("invoked.timestamp"), "").unwrap();
        fs::write(ext.join("invoked.timestamp"), "").unwrap();

        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.foreign_remote = Box::new(FakeRemote::green());
        let rc = go_with_host(&fx, &FakeRemote::green(), &plan, &args);
        assert_eq!(rc, 0);
        assert!(
            !target.join("debug/build/solo/0123456789abcdef").exists(),
            "the round removes the stale workspace unit"
        );
        assert!(ext.exists(), "external dependency stays warm");
        assert!(
            target
                .join(spira_config::foreign_cache::guard::RECORD_FILE)
                .is_file(),
            "a passing round records the target"
        );

        // A failing round clears the record and does not write a new one.
        let mut red = FakeRemote::green();
        red.rc = Ok(1);
        let mut plan_red = host_plan(FakeRemote::green(), CALM);
        plan_red.foreign_remote = Box::new(red);
        let rc_red = go_with_host(&fx, &FakeRemote::green(), &plan_red, &args);
        assert_ne!(rc_red, 0);
        assert!(
            !target
                .join(spira_config::foreign_cache::guard::RECORD_FILE)
                .exists(),
            "a failing round leaves the target unrecorded"
        );
    }

    #[test_id(tw2ktzs)]
    #[test]
    fn a_foreign_round_whose_cache_a_gate_never_frees_does_not_run_the_entry() {
        let mut fx = fixture();
        fx.cfg.cap_secs = 0;
        let cache = fx.cfg.run_dir.join("foreign-cache/sp");
        spira_config::foreign_cache::prepare(&cache).unwrap();
        let _gate =
            spira_config::foreign_cache::try_flock(&cache, libc::LOCK_SH).expect("a gate attaches");
        let ran = std::sync::Arc::new(FakeRemote::green());
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.foreign_remote = Box::new(SharedRemote(ran.clone()));
        assert_eq!(
            go_with_host(&fx, &FakeRemote::green(), &plan, &foreign_args(&fx)),
            2
        );
        assert!(ran.jobs.lock().unwrap().is_empty());
    }

    #[test_id(t0r7boe)]
    #[test]
    fn a_foreign_round_on_a_vm_is_sent_no_cache_home() {
        let fx = fixture();
        let vm_remote = FakeRemote::green();
        go(&fx, &vm_remote, &foreign_args(&fx));
        let jobs = vm_remote.jobs.lock().unwrap();
        let template = fx
            .cfg
            .cache_home
            .clone()
            .expect("the fixture names a template cache home");
        assert!(
            !jobs.is_empty()
                && jobs
                    .iter()
                    .all(|j| !j.contains(&template) && !j.contains("foreign-cache")),
            "{jobs:?}"
        );
    }

    #[test_id(tnoh70f)]
    #[test]
    fn a_ci_entry_is_sent_the_shared_cache_address_for_the_place_it_runs_in() {
        const LAN: &str = "http://192.0.2.5:9431";
        const NAMED: &str = "http://host.containers.internal:9431";
        let sent = |addr: &str, on_this_host: bool, args: fn(&Fixture) -> RunArgs| {
            let mut fx = fixture();
            fx.cfg.sccache_addr = addr.into();
            let ran = std::sync::Arc::new(FakeRemote::green());
            if on_this_host {
                let mut plan = host_plan(FakeRemote::green(), CALM);
                plan.foreign_remote = Box::new(SharedRemote(ran.clone()));
                plan.remote = Box::new(SharedRemote(ran.clone()));
                go_with_host(&fx, &FakeRemote::green(), &plan, &args(&fx));
            } else {
                go(&fx, &ran, &args(&fx));
            }
            let jobs = ran.jobs.lock().unwrap();
            let job = jobs.iter().find(|j| j.starts_with("bash -c ")).unwrap();
            let mut last: Vec<_> = job.rsplit(' ').take(2).map(str::to_string).collect();
            last.reverse();
            last.join(" ")
        };
        let both = |a: &str, b: &str| format!("'{a}' '{b}'");
        let outside = |fx: &Fixture| RunArgs {
            ci_image: Some(ON_HOST.into()),
            ..foreign_args(fx)
        };
        let addr = "192.0.2.5:9431";
        assert_eq!(sent(addr, true, foreign_args), both(NAMED, NAMED));
        assert_eq!(sent(addr, false, foreign_args), both(LAN, LAN));
        assert_eq!(sent(addr, true, outside), both(LAN, NAMED));
        assert_eq!(sent("", true, foreign_args), both("", ""));
        assert_eq!(sent("", false, foreign_args), both("", ""));
        assert_eq!(sent(addr, false, round_args), both("", ""), "harness round");
    }

    fn pinned(fx: &Fixture) -> RunArgs {
        RunArgs {
            pin_host: true,
            ..round_args(fx)
        }
    }

    /// A host remote over a real home: the round script's folders come into being when the batch runs, as the script makes them.
    struct HomeProbe {
        inner: FakeRemote,
        home: PathBuf,
        present_at_start: std::sync::Arc<Mutex<Vec<bool>>>,
    }
    impl HomeProbe {
        fn the_script_makes_its_folders(&self) {
            let mut seen = self.present_at_start.lock().unwrap();
            if seen.is_empty() {
                seen.push(
                    crate::host::RECLAIMED
                        .iter()
                        .any(|n| self.home.join(n).exists()),
                );
            }
            for n in crate::host::RECLAIMED {
                fs::create_dir_all(self.home.join(n).join("sub")).unwrap();
                fs::write(self.home.join(n).join("sub/f"), "x").unwrap();
            }
        }
    }
    impl Remote for HomeProbe {
        fn reachable(&self, a: &str) -> bool {
            self.inner.reachable(a)
        }
        fn run_batch(&self, a: &str, j: &BatchJob) -> Result<i32, String> {
            self.the_script_makes_its_folders();
            self.inner.run_batch(a, j)
        }
        fn round_started(&self, a: &str) -> bool {
            self.inner.round_started(a)
        }
        fn boot_log_tail(&self, a: &str) -> Result<String, String> {
            self.inner.boot_log_tail(a)
        }
        fn pull(&self, a: &str, r: &str, l: &Path) -> Result<(), PullError> {
            self.inner.pull(a, r, l)
        }
        fn push(&self, a: &str, l: &Path, r: &str) -> Result<(), String> {
            self.inner.push(a, l, r)
        }
        fn await_exit(&self, a: &str, w: Duration, s: &Path) -> Result<Option<i32>, String> {
            self.inner.await_exit(a, w, s)
        }
        fn run_attr(&self, a: &str, j: &crate::spool::AttrJob) -> Result<i32, String> {
            self.inner.run_attr(a, j)
        }
        fn clear_results(&self, a: &str) -> Result<(), String> {
            self.the_script_makes_its_folders();
            self.inner.clear_results(a)
        }
    }

    const KEPT: [&str; 3] = ["round-work/target/debug", "round-resume", "round-releases"];

    fn plant_home(home: &Path) {
        for n in crate::host::RECLAIMED.iter().chain(KEPT.iter()) {
            fs::create_dir_all(home.join(n).join("deep")).unwrap();
            fs::write(home.join(n).join("deep/big"), "0123456789").unwrap();
        }
        let locked = home.join("round-scratch/deep");
        fs::set_permissions(
            locked.join("big"),
            std::os::unix::fs::PermissionsExt::from_mode(0o444),
        )
        .unwrap();
        fs::set_permissions(&locked, std::os::unix::fs::PermissionsExt::from_mode(0o555)).unwrap();
    }

    fn host_round_over_a_real_home(
        fx: &Fixture,
        inner: FakeRemote,
        a: &RunArgs,
    ) -> (i32, Vec<bool>, PathBuf) {
        let home = fx.d.path().join("host-home");
        plant_home(&home);
        let seen = std::sync::Arc::new(Mutex::new(vec![]));
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.home = home.clone();
        plan.remote = Box::new(HomeProbe {
            inner,
            home: home.clone(),
            present_at_start: seen.clone(),
        });
        let code = go_with_host(fx, &FakeRemote::green(), &plan, a);
        let at_start = seen.lock().unwrap().clone();
        (code, at_start, home)
    }

    fn assert_reclaimed(home: &Path) {
        for n in crate::host::RECLAIMED {
            assert!(!home.join(n).exists(), "{n} was left behind");
        }
        for n in KEPT {
            assert!(home.join(n).join("deep/big").exists(), "{n} was removed");
        }
    }

    #[test_id(t2sisu7)]
    #[test]
    fn a_green_host_round_leaves_none_of_its_scratch_and_attribution_folders_and_finds_none_at_its_start(
    ) {
        let fx = fixture();
        let (code, at_start, home) =
            host_round_over_a_real_home(&fx, FakeRemote::green(), &round_args(&fx));
        assert_ne!(code, 2);
        assert_eq!(
            at_start,
            [false],
            "leftovers were still there when the pass started"
        );
        assert_reclaimed(&home);
    }

    #[test_id(tg9ds1r)]
    #[test]
    fn a_red_host_round_leaves_none_of_its_scratch_and_attribution_folders() {
        let fx = fixture();
        let mut red = FakeRemote::green();
        red.rc = Ok(1);
        let (_, at_start, home) = host_round_over_a_real_home(&fx, red, &round_args(&fx));
        assert_eq!(at_start, [false]);
        assert_reclaimed(&home);
    }

    #[test_id(t8dua6k)]
    #[test]
    fn an_attribution_only_host_round_leaves_none_of_its_scratch_and_attribution_folders() {
        let fx = fixture();
        let spool = fx.d.path().join("spool");
        fs::create_dir_all(spool.join("req")).unwrap();
        fs::write(spool.join("close"), "").unwrap();
        let a = RunArgs {
            tree_dir: fx.d.path().join("tree"),
            attr_spool: Some(spool),
            no_corpus: true,
            pin_host: true,
            ..Default::default()
        };
        let (code, at_start, home) = host_round_over_a_real_home(&fx, FakeRemote::green(), &a);
        assert_eq!(code, 0);
        assert_eq!(
            at_start,
            [false],
            "leftovers were still there when the pass started"
        );
        assert!(
            !home.join("attr-target").exists()
                && !home.join("attr").exists()
                && !home.join("attr-results").exists()
                && !home.join("round-scratch").exists()
        );
        assert!(home.join("round-resume/deep/big").exists());
    }

    #[test_id(t9beebd)]
    #[test]
    fn a_vm_round_does_not_reclaim_the_hosts_folders() {
        let fx = fixture();
        let home = fx.d.path().join("host-home");
        plant_home(&home);
        let mut plan = host_plan(FakeRemote::green(), CALM);
        plan.home = home.clone();
        let a = RunArgs {
            tree_dir: fx.d.path().join("newer-image"),
            base: Some("main".into()),
            ..round_args(&fx)
        };
        go_with_host(&fx, &FakeRemote::green(), &plan, &a);
        assert_eq!(fx.fp.count("clone"), 1, "the round went to a VM");
        for n in crate::host::RECLAIMED {
            assert!(
                home.join(n).join("deep/big").exists(),
                "{n} was reclaimed by a VM round"
            );
        }
    }

    #[test_id(ty2w5sk)]
    #[test]
    fn place_host_is_a_run_option_and_any_other_place_is_refused() {
        assert!(
            parse_run_args(&args(&["t", "--place", "host"]))
                .unwrap()
                .pin_host
        );
        assert!(!parse_run_args(&args(&["t"])).unwrap().pin_host);
        assert!(parse_run_args(&args(&["t", "--place=ec2"]))
            .unwrap_err()
            .contains("--place"));
    }

    #[test_id(tfeku4h)]
    #[test]
    fn a_pinned_round_whose_host_slot_frees_runs_on_the_host_under_heavy_load() {
        let fx = fixture();
        let held = crate::host::HostSlot::try_take(&fx.cfg.state_dir, None)
            .unwrap()
            .expect("slot free");
        let hot = crate::pressure::HostLoad {
            io_full: Some(crate::pressure::Pressure { value: 99.0 }),
            ..CALM
        };
        let plan = host_plan(FakeRemote::green(), hot);
        let vm_remote = FakeRemote::green();
        let code = std::thread::scope(|sc| {
            let run = sc.spawn(|| go_with_host(&fx, &vm_remote, &plan, &pinned(&fx)));
            drop(held);
            run.join().unwrap()
        });
        assert_ne!(code, 2);
        assert_eq!(fx.fp.count("clone"), 0);
        let placed = runner_place(&fx);
        assert_eq!(placed["place"], "host");
        assert_eq!(placed["why"], "pinned: --place host");
    }

    fn holds_open(path: &Path) -> bool {
        let want = fs::canonicalize(path).unwrap();
        spira_config::proc_table::open_files(std::process::id())
            .unwrap()
            .contains(&want)
    }

    #[test_id(ta844fh)]
    #[test]
    fn the_host_slot_is_free_again_once_a_host_round_ends() {
        let fx = fixture();
        let plan = host_plan(FakeRemote::green(), CALM);
        go_with_host(&fx, &FakeRemote::green(), &plan, &round_args(&fx));
        assert!(
            !holds_open(&fx.cfg.state_dir.join(crate::host::SLOT_FILE)),
            "this process still holds the host slot after the round ended"
        );
    }

    #[test_id(tdle9bg)]
    #[test]
    fn a_held_host_slot_is_seen_as_held_by_this_process() {
        let fx = fixture();
        fs::create_dir_all(&fx.cfg.state_dir).unwrap();
        let held = crate::host::HostSlot::try_take(&fx.cfg.state_dir, None).unwrap();
        assert!(holds_open(&fx.cfg.state_dir.join(crate::host::SLOT_FILE)));
        drop(held);
        assert!(!holds_open(&fx.cfg.state_dir.join(crate::host::SLOT_FILE)));
    }

    #[test_id(twrzgfj)]
    #[test]
    fn a_vm_that_answers_ssh_and_never_starts_the_round_is_the_named_no_output_fault() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.never_starts = true;
        let rec = FakeRecorder::default();
        let code = {
            let pool = Pool {
                state_dir: fx.cfg.state_dir.clone(),
                retry_interval: Duration::ZERO,
                max_retries: 1,
                wait_poll: Duration::ZERO,
                acquire_deadline: Duration::ZERO,
            };
            let fp = fx.fp.clone();
            let f = move || {
                Ok(Attempt {
                    provider: Box::new(fp.clone()),
                    iface: "ens18".into(),
                    ssh_user: "root".into(),
                    pubkey: "k".into(),
                    timing: Timing {
                        boot_tries: 1,
                        poll: Duration::ZERO,
                        gone_tries: 1,
                    },
                    metrics: None,
                })
            };
            let alarm = FakeAlarm::default();
            let deps = Deps {
                factory: &f,
                alarm: &alarm,
            };
            run(
                &RunEnv {
                    cfg: &fx.cfg,
                    pool: &pool,
                    deps: &deps,
                    host: &FakeHost,
                    remote: &remote,
                    record: &rec,
                    say: None,
                    host_plan: None,
                },
                &round_args(&fx),
            )
        };
        assert_eq!(code, VM_NO_OUTPUT_EXIT);
        let results = fx.cfg.run_dir.join("results");
        let fault = fs::read_to_string(results.join(crate::vm_fault::ROUND_FAULT_FILE)).unwrap();
        assert!(
            fault.starts_with("ROUND-FAULT: FAULT vm-no-output: VM produced no output"),
            "{fault}"
        );
        let boot = fs::read_to_string(results.join(crate::vm_fault::BOOT_TAIL_FILE)).unwrap();
        assert!(
            boot.contains("Failed to start Network Manager") && boot.contains("Out of memory"),
            "{boot}"
        );
        assert_eq!(
            *rec.reasons.lock().unwrap(),
            vec!["vm-no-output: VM produced no output".to_string()],
            "the round records the fault by name"
        );
        assert_eq!(
            fx.fp.live_vms().len(),
            0,
            "the VM is destroyed, so the re-drive gets a fresh one"
        );
    }

    #[test_id(tn30gpz)]
    #[test]
    fn a_green_pass_without_its_binaries_is_recorded_incomplete_and_keeps_its_vm() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.remove(REMOTE_BINS);
        let record = FakeRecorder::default();
        assert_eq!(go_recording(&fx, &remote, &record, &round_args(&fx)), 2);
        let calls = record.calls.lock().unwrap();
        assert!(calls.contains(&"incomplete r-1".to_string()), "{calls:?}");
        let reasons = record.reasons.lock().unwrap();
        assert!(reasons[0].contains(REMOTE_BINS), "{reasons:?}");
        assert_eq!(fx.fp.live_vms().len(), 1, "the VM is kept for its results");
    }

    #[test_id(tzne9jq)]
    #[test]
    fn a_red_pass_still_leaves_its_binaries_in_the_release() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.rc = Ok(1);
        assert_eq!(go(&fx, &remote, &round_args(&fx)), 1);
        assert!(fx.d.path().join("tree/target/release/batcher").is_file());
    }

    #[test_id(trp0oca)]
    #[test]
    fn a_red_pass_of_another_tree_installs_nothing() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.rc = Ok(1);
        remote.files.insert(
            "round-work/.runtime/spira/batch-results/",
            vec![
                ("KEY/test-a.sh.result", "red 1 2 fp p e 1\n"),
                ("KEY/batch.meta", "key=KEY\ntree=othersha\n"),
            ],
        );
        assert_eq!(go(&fx, &remote, &round_args(&fx)), 1);
        assert!(!fx.d.path().join("tree/target/release/batcher").exists());
    }

    #[test_id(tt1sc82)]
    #[test]
    fn a_complete_set_that_cannot_be_installed_is_incomplete_and_changes_nothing() {
        let fx = fixture();
        let release = fx.d.path().join("tree/target/release");
        // A directory where a binary belongs: the copy into the staged release fails.
        fs::create_dir_all(release.join("batcher")).unwrap();
        exe_with(&release.join("stale"), "stale bytes");
        let record = FakeRecorder::default();
        let remote = FakeRemote::green();
        assert_eq!(go_recording(&fx, &remote, &record, &round_args(&fx)), 2);
        assert!(release.join("batcher").is_dir());
        assert_eq!(
            fs::read_to_string(release.join("stale")).unwrap(),
            "stale bytes"
        );
        assert!(
            !release.with_file_name(".release.installing").exists(),
            "no staging directory is left"
        );
        let calls = record.calls.lock().unwrap();
        assert!(calls.contains(&"incomplete r-1".to_string()), "{calls:?}");
    }

    #[test_id(t8rc4bv)]
    #[test]
    fn the_probe_looks_where_the_round_script_writes_its_log() {
        let probe = round_started_command();
        let path = probe
            .trim_start_matches("test -s \"")
            .trim_end_matches('"')
            .replace("$HOME", "~");
        assert_eq!(path, "~/round-script.log");
        assert!(
            REMOTE_SCRIPT.contains(&format!("round_copy {path}")),
            "the script must write {path}"
        );
    }

    #[test_id(tt8s3hm)]
    #[test]
    fn a_vm_whose_round_script_has_begun_is_not_a_no_output_fault() {
        let fx = fixture();
        assert_ne!(
            go(&fx, &FakeRemote::green(), &round_args(&fx)),
            VM_NO_OUTPUT_EXIT
        );
    }

    /// A foreign VM as the host streams it: no testenv leaf, only what the VM script left at the top.
    fn foreign_vm(top: Vec<(&'static str, &'static str)>) -> FakeRemote {
        let mut remote = FakeRemote::green();
        remote.files.insert(REMOTE_RESULTS, top);
        remote.hold_for_stream = true;
        remote
    }

    /// The foreign pass whose ssh dropped on a live VM with no exit recorded: its exit and results dir.
    fn dropped_foreign_pass(top: Vec<(&'static str, &'static str)>) -> (i32, PathBuf, Fixture) {
        let fx = fixture();
        let mut remote = foreign_vm(top);
        remote.rc = Ok(255);
        let a = foreign_args(&fx);
        let code = go(&fx, &remote, &a);
        (code, a.results_dir.unwrap(), fx)
    }

    #[test_id(tmcvtw6)]
    #[test]
    fn a_ci_entry_that_started_before_ssh_was_lost_leaves_its_marker_in_the_results() {
        let (code, results, _fx) = dropped_foreign_pass(vec![
            ("ci.started", ""),
            ("round-phase", "phase=entry rc=-\n"),
        ]);
        assert_eq!(code, 2);
        assert!(!results.join("ci.result").exists());
        assert!(results.join("ci.started").is_file(), "the entry started");
    }

    #[test_id(tu8g8c0)]
    #[test]
    fn a_ci_entry_that_never_started_before_ssh_was_lost_leaves_no_marker() {
        let (code, results, _fx) = dropped_foreign_pass(vec![("round-phase", "phase=pull rc=-\n")]);
        assert_eq!(code, 2);
        assert!(
            !results.join("ci.started").exists(),
            "nothing started the entry"
        );
    }

    /// A foreign pass whose stream pull fails, so only a later pull can carry the marker.
    fn foreign_pass_with_no_stream_pull(rc: i32) -> (i32, PathBuf, Fixture) {
        let fx = fixture();
        let mut remote = foreign_vm(vec![("ci.started", "")]);
        remote.rc = Ok(rc);
        remote
            .fail_result_pulls
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let a = foreign_args(&fx);
        let code = go(&fx, &remote, &a);
        (code, a.results_dir.unwrap(), fx)
    }

    #[test_id(tew9hfy)]
    #[test]
    fn the_pull_after_an_unrecovered_ssh_drop_carries_the_marker() {
        let (code, results, _fx) = foreign_pass_with_no_stream_pull(255);
        assert_eq!(code, 2);
        assert!(results.join("ci.started").is_file());
    }

    #[test_id(tv5czp8)]
    #[test]
    fn the_final_results_pull_carries_the_marker() {
        let (_, results, _fx) = foreign_pass_with_no_stream_pull(1);
        assert!(results.join("ci.started").is_file());
    }

    #[test_id(tfxztrm)]
    #[test]
    fn a_ci_entry_whose_final_results_pull_failed_keeps_the_marker_the_stream_carried() {
        let fx = fixture();
        let mut remote = foreign_vm(vec![("ci.started", "")]);
        remote.result_pulls_before_failing = 1;
        remote
            .fail_result_pulls
            .store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
        let a = foreign_args(&fx);
        assert_eq!(go(&fx, &remote, &a), 2);
        assert!(
            remote
                .result_pulls
                .load(std::sync::atomic::Ordering::SeqCst)
                > 1,
            "the final pull ran and failed"
        );
        assert!(a.results_dir.unwrap().join("ci.started").is_file());
    }

    #[test_id(tj2xr2z)]
    #[test]
    fn an_acquire_that_gives_up_is_exit_2_and_never_runs_the_batch() {
        let fx = fixture();
        fx.fp.fail(crate::testutil::Step::NextId);
        let remote = FakeRemote::green();
        assert_eq!(go(&fx, &remote, &tree(&fx)), 2);
        assert!(
            remote.jobs.lock().unwrap().is_empty(),
            "no local mode, no batch without a VM"
        );
    }

    // ── --attr-spool (DESIGN.md §2.2a) ───────────────────────────────────────────────

    #[test_id(tvfwybn)]
    #[test]
    fn every_ssh_and_rsync_to_a_round_vm_carries_keepalives() {
        let opts = SshRemote {
            user: "u".into(),
            port: 22,
            key: "k".into(),
        }
        .ssh_opts()
        .join(" ");
        assert!(
            opts.contains("-o ServerAliveInterval=10 -o ServerAliveCountMax=3"),
            "{opts}"
        );
    }

    #[test_id(tjc9w4g)]
    #[test]
    fn an_empty_ssh_log_says_ssh_wrote_no_diagnostic() {
        let fx = fixture();
        let log = fx.d.path().join("ssh.log");
        assert_eq!(ssh_cause(&log), "ssh wrote no diagnostic");
        fs::write(&log, "\n").unwrap();
        assert_eq!(ssh_cause(&log), "ssh wrote no diagnostic");
    }

    #[test_id(t5j97d1)]
    #[test]
    fn a_dropped_pass_reports_one_count_and_never_promises_a_re_pull() {
        assert_eq!(
            incomplete_count_line(2, 2, 0),
            "round-vm run: INCOMPLETE: 2 of 2 suite results present (0 new in the final pull)"
        );
        let held = held_vm_line("h-1", "10.0.0.5");
        assert!(
            held.contains("round-vm release h-1") && !held.contains("re-pull"),
            "{held}"
        );
    }

    #[test_id(tytq5lf)]
    #[test]
    fn a_salvage_whose_pull_fails_is_none_not_zero() {
        let fx = fixture();
        let remote = FakeRemote::green();
        remote
            .fail_result_pulls
            .store(1, std::sync::atomic::Ordering::SeqCst);
        let remote = Arc::new(remote);
        let dest = fx.cfg.run_dir.join("salvaged");
        let scratch = fx.cfg.state_dir.join(".salvage-fail");
        assert_eq!(
            salvage_results(
                remote.clone(),
                "addr",
                &dest,
                &scratch,
                Duration::from_secs(5)
            ),
            None
        );
        assert_eq!(
            salvage_results(
                remote.clone(),
                "addr",
                &dest,
                &scratch,
                Duration::from_secs(5)
            ),
            Some(2),
            "the re-pull recovers every result"
        );
    }

    fn pulls_of(remote: &FakeRemote, path: &str) -> usize {
        remote
            .pull_paths
            .lock()
            .unwrap()
            .iter()
            .filter(|p| *p == path)
            .count()
    }

    #[test_id(t9098cz)]
    #[test]
    fn a_round_whose_vm_made_no_bins_or_tsd_folder_pulls_each_once() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.remove(REMOTE_BINS);
        remote.files.remove(TSD_DIR);
        let a = RunArgs {
            tree_dir: fx.d.path().join("tree"),
            maxpar: Some(24),
            base: Some("main".into()),
            ..Default::default()
        };
        go(&fx, &remote, &a);
        assert_eq!(pulls_of(&remote, REMOTE_BINS), 1);
        assert_eq!(pulls_of(&remote, TSD_DIR), 1);
    }

    #[test_id(t3d0lep)]
    #[test]
    fn a_failed_results_pull_is_retried_up_to_ssh_tries() {
        let fx = fixture();
        let remote = FakeRemote::green();
        remote
            .fail_result_pulls
            .store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
        let scratch = fx.cfg.state_dir.join(".retry-failed");
        assert!(!pull_retry(
            &remote,
            &fx.cfg,
            "addr",
            REMOTE_RESULTS,
            &scratch
        ));
        assert_eq!(
            remote
                .result_pulls
                .load(std::sync::atomic::Ordering::SeqCst),
            fx.cfg.ssh_tries.max(3) as usize
        );
    }

    #[test_id(tcz4qdz)]
    #[test]
    fn a_missing_remote_folder_is_pulled_once_not_retried() {
        let fx = fixture();
        let mut remote = FakeRemote::green();
        remote.files.remove(REMOTE_BINS);
        remote.files.remove(TSD_DIR);
        let scratch = fx.cfg.state_dir.join(".retry-missing");
        assert!(!pull_retry(&remote, &fx.cfg, "addr", REMOTE_BINS, &scratch));
        assert!(!pull_retry(&remote, &fx.cfg, "addr", TSD_DIR, &scratch));
        assert_eq!(pulls_of(&remote, REMOTE_BINS), 1);
        assert_eq!(pulls_of(&remote, TSD_DIR), 1);
    }

    #[test_id(tgmq5ut)]
    #[test]
    fn rsync_stderr_for_a_missing_source_is_missing_and_an_ssh_drop_is_failed() {
        let said = b"rsync: [sender] change_dir \"/root/round-bins\" failed: No such file or directory (2)\nrsync error: some files/attrs were not transferred (code 23)\n";
        assert!(matches!(
            classify_pull_failure("round-bins/", 23, said),
            PullError::Missing(_)
        ));
        assert!(matches!(
            classify_pull_failure(
                "round-bins/",
                255,
                b"ssh: connect to host x port 22: Connection refused\n"
            ),
            PullError::Failed(_)
        ));
        assert!(matches!(
            classify_pull_failure(
                "round-bins/",
                23,
                b"rsync: send_files failed to open: Permission denied (13)\n"
            ),
            PullError::Failed(_)
        ));
        assert!(
            matches!(
                classify_pull_failure("round-bins/", 255, said),
                PullError::Failed(_)
            ),
            "only exit 23 settles it"
        );
    }

    #[test_id(tud9jb0)]
    #[test]
    fn a_missing_local_file_mid_stream_does_not_abort_the_rest() {
        let d = TempDir::new();
        let pulled = d.path().join("pulled/KEY");
        fs::create_dir_all(&pulled).unwrap();
        for n in ["a", "b", "c"] {
            fs::write(pulled.join(format!("test-{n}.sh.out")), "o").unwrap();
            fs::write(
                pulled.join(format!("test-{n}.sh.result")),
                "ok 1 1 - p e 0\n",
            )
            .unwrap();
        }
        fs::write(pulled.join("test-b.sh.out.streaming"), "").unwrap();
        fs::create_dir(pulled.parent().unwrap().join("x")).unwrap();
        let out = d.path().join("out");
        fs::create_dir_all(out.join("test-b.sh.out.streaming")).unwrap();
        assert_eq!(
            stream_into(&d.path().join("pulled"), &out).unwrap(),
            2,
            "a and c land; b's blocked write is skipped"
        );
        assert!(out.join("test-c.sh.result").is_file());
    }

    #[test_id(t41whn4)]
    #[test]
    fn no_corpus_without_an_attr_spool_is_a_usage_error_naming_both_flags() {
        let e = parse_run_args(&["t".into(), "--no-corpus".into()]).unwrap_err();
        assert!(
            e.contains("--no-corpus") && e.contains("--attr-spool"),
            "{e}"
        );
        assert!(
            parse_run_args(&[
                "t".into(),
                "--no-corpus".into(),
                "--attr-spool".into(),
                "s".into()
            ])
            .unwrap()
            .no_corpus
        );
    }

    #[test_id(tvpkj2v)]
    #[test]
    fn a_no_corpus_run_skips_the_batch_and_writes_corpus_done_rc_0() {
        let fx = fixture();
        let remote = FakeRemote::green();
        let spool = fx.d.path().join("spool");
        fs::create_dir_all(spool.join("req")).unwrap();
        fs::write(spool.join("close"), "").unwrap();
        let a = RunArgs {
            tree_dir: fx.d.path().join("tree"),
            attr_spool: Some(spool.clone()),
            no_corpus: true,
            ..Default::default()
        };
        assert_eq!(go(&fx, &remote, &a), 0);
        assert_eq!(
            *remote.jobs.lock().unwrap(),
            vec!["clear-results".to_string()],
            "no corpus batch ran"
        );
        assert_eq!(
            fs::read_to_string(spool.join("corpus.done")).unwrap(),
            "rc=0\n"
        );
    }

    fn serve_all(jobs: &[(&str, &str)]) -> FakeRemote {
        serve_with(FakeRemote::green(), jobs)
    }

    fn serve_with(remote: FakeRemote, jobs: &[(&str, &str)]) -> FakeRemote {
        serve_in(&TempDir::new(), remote, jobs)
    }

    fn serve_in(d: &TempDir, remote: FakeRemote, jobs: &[(&str, &str)]) -> FakeRemote {
        let spool = Spool {
            dir: d.path().join("spool"),
        };
        fs::create_dir_all(spool.req_dir()).unwrap();
        for (job, branch) in jobs {
            fs::write(
                spool.req_dir().join(format!("{job}.req")),
                format!("branch={branch}\nsuites=test-a.sh\nbuild=artifacts\n"),
            )
            .unwrap();
        }
        fs::write(d.path().join("spool/close"), "").unwrap();
        let (host, in_flight, lock, queue, time) = (
            FakeHost,
            std::sync::atomic::AtomicUsize::new(0),
            Mutex::new(()),
            crate::spool::TreeQueue::default(),
            crate::spool::AttrTime::default(),
        );
        std::thread::scope(|sc| {
            let mut server = Server {
                spool,
                host: &host,
                remote: &remote,
                tree_dir: d.path(),
                addr: "a",
                host_addr: "h",
                mirror_port: 1,
                toolchain: None,
                scratch: d.path().join("scratch"),
                taken: BTreeSet::new(),
                in_flight: &in_flight,
                mirror_lock: &lock,
                tree_queue: &queue,
                attr_time: &time,
            };
            crate::spool::linger(
                &mut server,
                sc,
                Duration::from_secs(10),
                Duration::from_millis(5),
            );
        });
        remote
    }

    #[test_id(t01q2qg)]
    #[test]
    fn a_rerun_that_panics_is_answered_with_rc_2() {
        let d = TempDir::new();
        serve_in(&d, FakeRemote::green(), &[("j-panics", "m1@c1")]);
        let done = fs::read_to_string(d.path().join("spool/res/j-panics.done"));
        assert_eq!(done.unwrap(), "rc=2\n");
    }

    #[test_id(terqtgv)]
    #[test]
    fn attribution_jobs_for_one_tree_run_one_after_another() {
        let remote = serve_all(&[("j1", "m1@c1"), ("j2", "m1@c2"), ("j3", "m1@c3")]);
        assert_eq!(remote.attrs.lock().unwrap().len(), 3);
        assert!(
            !remote
                .attr_overlap
                .load(std::sync::atomic::Ordering::SeqCst),
            "two runs of one tree were live at once"
        );
    }

    #[test_id(t5uipo8)]
    #[test]
    fn attribution_jobs_for_different_trees_still_run_together() {
        let mut paired = FakeRemote::green();
        paired.pair_attrs = true;
        let remote = serve_with(paired, &[("j1", "m1"), ("j2", "m2")]);
        assert!(
            remote
                .attr_overlap
                .load(std::sync::atomic::Ordering::SeqCst),
            "distinct trees were queued behind each other"
        );
    }

    #[test_id(tpzavdl)]
    #[test]
    fn every_attribution_run_of_testenv_carries_a_repeat_reason() {
        let runs: Vec<&str> = crate::spool::REMOTE_ATTR_SCRIPT
            .lines()
            .filter(|l| l.contains("\"$tenv\" --mode"))
            .collect();
        assert_eq!(runs.len(), 3);
        for l in runs {
            assert!(l.contains("--repeat-reason \"$reason\""), "{l}");
        }
        let reason = crate::spool::REMOTE_ATTR_SCRIPT
            .lines()
            .find_map(|l| l.strip_prefix("reason=\""))
            .expect("a reason is set");
        assert!(reason.trim_end_matches('"').chars().count() >= 10);
    }

    #[test_id(t13pnsq)]
    #[test]
    fn an_ssh_that_exits_before_reading_the_script_is_reported_by_its_exit_not_as_a_stdin_error() {
        let child = command("sh")
            .args(["-c", "exit 255"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        assert_eq!(
            feed_and_wait(child, &vec![b'#'; 200_000]).expect("the exit, not a stdin error"),
            255
        );
    }

    #[test_id(twq284f)]
    #[test]
    fn the_lint_phase_writes_the_typed_findings_and_keeps_them_with_a_red_result() {
        assert!(REMOTE_SCRIPT.contains("--findings ~/round-lint.findings.jsonl"));
        assert!(REMOTE_SCRIPT
            .contains("cp ~/round-lint.findings.jsonl \"$early/spira-lint.findings.jsonl\""));
        assert!(!REMOTE_SCRIPT.contains("lint_culprit") && !REMOTE_SCRIPT.contains("member=$("));
    }
}
