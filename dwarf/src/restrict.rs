//! The model's restricted environment (design §3.5;
//! replaces `spira/work-env.sh`, sp-zpaq0). This bead's own acceptance criterion carries
//! over unchanged: "in the provided dwarf environment, `command -v bd` fails and no
//! credential is readable."
//!
//! `env -i` with an explicit allow-list, not `unset` on a deny-list, for the reason
//! work-env.sh's own header gave and this crate keeps: a deny-list is only as complete as
//! whoever last remembered to update it, and a new credential-bearing var added anywhere
//! else in this harness would leak through it by default. An allow-list leaks nothing new
//! by construction.
//!
//! RETIRED RATHER THAN PORTED AS A WRAPPER PROCESS: nothing invoked work-env.sh standalone,
//! so its `<bead-id> [-- cmd args...]` CLI shape is dropped. What is kept is the one property a test
//! can hold it to: the exact set of variables the model's process sees.

use crate::ports::{s, Exec};
use spira_config::{SignInEntry, CLAUDE_TOOL};
use spira_provider_sdk::env_names;
use std::collections::BTreeMap;
use std::path::Path;

/// `dirname "$(command -v work)"` — the directory to add to the restricted PATH so `work`
/// is reachable and nothing else installed beside it changes that. `exists` is injected so
/// tests do not need real files on a real PATH.
pub fn work_bin_dir(path: &str, exists: impl Fn(&Path) -> bool) -> Option<String> {
    for dir in path.split(':').filter(|d| !d.is_empty()) {
        if exists(&Path::new(dir).join("work")) {
            return Some(dir.to_string());
        }
    }
    None
}

/// The model's release PATH entry (sp-zf4q3): `<release>/model-bin`, which holds only the
/// binaries a model may run — NEVER the release `bin/` that [`work_bin_dir`] finds, which
/// also holds ~40 tools that call bd themselves (bdq, mail, spira-claim, bead, sentinel,
/// queue, ...). The release root is `SPIRA_RELEASE` from the dwarf's own environment when
/// set, else the parent of the directory holding `work` on `path`. FAIL-CLOSED: a release
/// with no executable `model-bin/work` is an error naming the one exit,
/// `SPIRA_MODEL_BIN_CONSIDERED=<dir>` (an operator-chosen directory, used as given and
/// held to the same "holds an executable `work`" check) — never a fallback to `bin/`.
pub fn model_bin_dir(
    base: &BTreeMap<String, String>,
    path: &str,
    is_exe: impl Fn(&Path) -> bool,
) -> Result<String, String> {
    use spira_config::release_env::{MODEL_BIN_DIR, MODEL_BIN_OVERRIDE_ENV};
    if let Some(dir) = base.get(MODEL_BIN_OVERRIDE_ENV).filter(|v| !v.is_empty()) {
        if is_exe(&Path::new(dir).join("work")) {
            return Ok(dir.clone());
        }
        return Err(format!(
            "{MODEL_BIN_OVERRIDE_ENV}={dir} holds no executable work — refusing to start the model"
        ));
    }
    let release = match base
        .get(spira_config::RELEASE_ENV)
        .filter(|v| !v.is_empty())
    {
        Some(r) => r.clone(),
        None => {
            let Some(work_dir) = work_bin_dir(path, &is_exe) else {
                return Err(format!(
                    "work is not on PATH and {} is unset — the launcher sets PATH to a release; or set {MODEL_BIN_OVERRIDE_ENV}=<dir holding only work>",
                    spira_config::RELEASE_ENV
                ));
            };
            match Path::new(&work_dir).parent() {
                Some(p) => p.display().to_string(),
                None => return Err(format!("{work_dir} has no parent release directory; set {MODEL_BIN_OVERRIDE_ENV}=<dir holding only work>")),
            }
        }
    };
    let dir = format!("{}/{MODEL_BIN_DIR}", release.trim_end_matches('/'));
    if is_exe(&Path::new(&dir).join("work")) {
        Ok(dir)
    } else {
        Err(format!(
            "release {release} has no {MODEL_BIN_DIR}/work — refusing to start the model with the full bin/ on PATH (it holds tools that call bd); activate a release built with {MODEL_BIN_DIR}/, or set {MODEL_BIN_OVERRIDE_ENV}=<dir holding only work>"
        ))
    }
}

/// Links each of `rune`'s `RUNE_BINS` into `dir`, from the release `bin/` beside `model_bin`
/// or else the pinned `env_bin`, so that rune's session alone finds them by name. Refuses a
/// name that is a path, or a binary neither holds.
pub fn link_rune_bins(
    rune: &str,
    bins: &[String],
    model_bin: &str,
    env_bin: &Path,
    dir: &Path,
    is_exe: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    let refuse = |why: String| format!("{rune}: RUNE_BINS: {why} — refusing to start the model");
    let release = Path::new(model_bin)
        .parent()
        .ok_or_else(|| refuse(format!("{model_bin} has no release directory")))?;
    if dir.exists() {
        std::fs::remove_dir_all(dir)
            .map_err(|e| refuse(format!("cannot clear {}: {e}", dir.display())))?;
    }
    std::fs::create_dir_all(dir)
        .map_err(|e| refuse(format!("cannot create {}: {e}", dir.display())))?;
    for name in bins {
        let mut target = release.join("bin").join(name);
        if !name.contains('/') && !is_exe(&target) {
            target = env_bin.join(name);
        }
        if name.contains('/') || !is_exe(&target) {
            return Err(refuse(format!(
                "{name} is neither shipped by this release nor in the pinned {}",
                env_bin.display()
            )));
        }
        std::os::unix::fs::symlink(&target, dir.join(name))
            .map_err(|e| refuse(format!("cannot link {name}: {e}")))?;
    }
    Ok(())
}

/// The allow-listed vars carried through unconditionally, always present (empty when the
/// source is), exactly work-env.sh's `"KEY=$VAR"` tokens (no `${VAR:+…}` guard).
const UNCONDITIONAL: &[&str] = &["HOME", env_names::LC_SOCKET];

/// The operator's incident bypass of the session fences; environment only.
pub const FENCE_OVERRIDE: &str = "SPIRA_DWARF_OVERRIDE";

/// The allow-listed vars carried through only when set and non-empty, exactly
/// work-env.sh's `${VAR:+"KEY=$VAR"}` tokens.
const CONDITIONAL: &[&str] = &[
    env_names::RUNE,
    "TERM",
    "LANG",
    // Claude Code keeps its sign-in in the login keychain on a Mac, filed under this name:
    // without it a session is signed out. Elsewhere the sign-in is a file under `HOME`.
    #[cfg(target_os = "macos")]
    "USER",
    "GIT_AUTHOR_NAME",
    "GIT_AUTHOR_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_COMMITTER_EMAIL",
    env_names::DWARF,
    // Names only the session's own worktree scratch directory, which the model can already write.
    "TMPDIR",
    // Names only the session's own worktree, which the model already writes (as TMPDIR).
    env_names::WORK,
    FENCE_OVERRIDE,
    // The user bus `systemd-run --user` connects to; the session runs as the same uid and
    // already reaches both paths, so carrying them adds no reach.
    "XDG_RUNTIME_DIR",
    "DBUS_SESSION_BUS_ADDRESS",
    // `work` (the one tool on the model's PATH) resolves its lifecycle socket from the one
    // source of config: it needs the spec and the release that locates its key registry.
    // Both only name files the model's HOME can already reach — no new exposure.
    env_names::TOML,
    env_names::RELEASE,
    env_names::BEAD_ID,
    "BEADS_ACTOR",
    env_names::MAIL,
    "CARGO_TARGET_DIR",
    "CARGO_HOME",
    "CARGO_BUILD_JOBS",
    "RUST_TEST_THREADS",
    "NEXTEST_TEST_THREADS",
    spira_config::shares::TESTS_ENV,
    "TF_PLUGIN_CACHE_DIR",
    "RUSTC_WRAPPER",
    "RUSTC",
    "SCCACHE_IGNORE_SERVER_IO_ERROR",
    "SCCACHE_WEBDAV_ENDPOINT",
    "SCCACHE_WEBDAV_KEY_PREFIX",
    spira_config::build::BASEDIRS_ENV,
    spira_config::build::VERBATIM_KEY,
    // Fences, not credentials: each value only refuses.
    "GH_CONFIG_DIR",
    "GIT_SSH_COMMAND",
    "GIT_ASKPASS",
    "GIT_TERMINAL_PROMPT",
];

/// The cargo toolchain directory: `$CARGO_HOME/bin`, else `$HOME/.cargo/bin`, from the dwarf's
/// own environment. None when neither is set. A `CARGO_HOME` that is the configured cargo
/// home (`SPIRA_CARGO_HOME`) moves cargo's state, not the rustup proxies, so it is skipped.
fn cargo_bin(base: &BTreeMap<String, String>) -> Option<String> {
    let configured = base.get(spira_config::build::CARGO_HOME_KEY);
    if let Some(c) = base
        .get("CARGO_HOME")
        .filter(|v| !v.is_empty() && Some(*v) != configured)
    {
        return Some(format!("{c}/bin"));
    }
    base.get("HOME")
        .filter(|v| !v.is_empty())
        .map(|h| format!("{h}/.cargo/bin"))
}

/// The directory podman's own program sits in, found from the dwarf's own PATH. On a Mac podman is
/// no system program, and the link it is reached by may sit beside bd, so the link is followed and
/// a directory that holds bd is never given.
#[cfg(target_os = "macos")]
fn podman_bin(base: &BTreeMap<String, String>) -> Option<String> {
    let linked = spira_config::deps::which(base.get("PATH")?, "podman")?;
    let dir = linked.canonicalize().ok()?.parent()?.display().to_string();
    let holds = |name| spira_config::deps::which(&dir, name).is_some();
    (holds("podman") && !holds("bd")).then_some(dir)
}

/// The child environment the model runs under, given the bead it is bound to, the
/// dwarf's own (unrestricted) child environment, and the model's release PATH entry
/// ([`model_bin_dir`] — never the release `bin/`). Its PATH is `$HOME`'s spira-env, the
/// system directories, that entry, the cargo toolchain and, on a Mac, podman's own directory.
pub fn restricted_env(
    bead_id: &str,
    base: &BTreeMap<String, String>,
    work_dir: &str,
) -> BTreeMap<String, String> {
    let mut env = unbound_env(base, work_dir);
    env.insert(
        spira_config::resolve_alarm::BEAD_ENV.to_string(),
        bead_id.to_string(),
    );
    env
}

/// The variables a rune may declare in `RUNE_ENV`. `SPIRA_PROD` and `SPIRA_DB` are absent
/// on purpose: they locate the release `bin/` and the database.
const DECLARABLE: &[&str] = &["SPIRA_RUN"];

/// The variables `rune` declares, each taken from `base`. Refuses, naming the variable and the
/// rune, when one is not declarable, unset or empty.
pub fn declared_env(
    rune: &str,
    declared: &[String],
    base: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for k in declared {
        if !DECLARABLE.contains(&k.as_str()) {
            return Err(format!("{rune}: {rune}.rune declares RUNE_ENV={k}, which may not reach a model — remove it from RUNE_ENV (declarable: {})", DECLARABLE.join(", ")));
        }
        match base.get(k).filter(|v| !v.is_empty()) {
            Some(v) => {
                out.insert(k.clone(), v.clone());
            }
            None => return Err(format!("{rune}: {k} is unset or empty and {rune}.rune declares it in RUNE_ENV — refusing to start the model; start the dwarf from an install whose conf.sh resolves {k}, or export {k}=<the run directory>")),
        }
    }
    Ok(out)
}

/// The one variable that puts a rune's sessions on its own Claude sign-in.
pub const SIGN_IN_VAR: &str = "CLAUDE_CONFIG_DIR";

/// The sign-in a session runs on, and the one line saying why when it was picked from a list.
#[derive(Debug, Clone)]
pub struct SignIn {
    /// A Claude config directory, or the host directory or podman volume of another tool's sign-in.
    pub dir: std::path::PathBuf,
    /// `None` for a Claude sign-in; else the declared tool the session runs on.
    pub tool: Option<(String, spira_config::ToolSection)>,
    pub pick_line: Option<String>,
}

impl SignIn {
    pub fn claude_dir(&self) -> Option<&std::path::Path> {
        self.tool.is_none().then_some(self.dir.as_path())
    }
}

/// The Claude config directory `rune`'s own Claude call signs in on, for a caller that is not a
/// session: `None` when the rune lists no sign-in. A list with none for Claude Code refuses.
pub fn sign_in_dir(
    rune: &str,
    spec: &str,
    run: &std::path::Path,
    default_pause: &std::path::Path,
    now: i64,
) -> Result<Option<SignIn>, String> {
    let all = crate::conf::persona_sign_ins(rune, spec)?;
    let claude: Vec<_> = all.iter().filter(|e| e.is_claude()).cloned().collect();
    if claude.is_empty() && !all.is_empty() {
        return Err(format!(
            "{rune}: persona.{rune}.sign_ins lists no {CLAUDE_TOOL}:<dir> sign-in, and this call runs on Claude Code alone"
        ));
    }
    sign_in_taking(
        rune,
        spec,
        &claude,
        run,
        default_pause,
        now,
        None,
        true,
        &NoReaders,
        &crate::account_pick::Params::read(&spira_config::process::cfg)?,
        None,
    )
    .map_err(|e| e.text)
}

/// Why a rune has no sign-in to start on: the line, and for a missing Claude sign-in the typed
/// refusal the scheduler reads.
pub struct SignInRefused {
    pub text: String,
    pub refusal: Option<spira_config::start_refusal::Refusal>,
}

/// Whether nothing stops a session on `entry` now: only a Claude sign-in is ever paused.
pub fn sign_in_open(
    rune: &str,
    entry: &SignInEntry,
    default_pause: &std::path::Path,
    now: i64,
) -> bool {
    !crate::signed_out::is_out(default_pause, entry)
        && (!entry.is_claude()
            || matches!(
                crate::capacity::pause_state_in(
                    &crate::capacity::pause_path(default_pause, rune, Some(&entry.path)),
                    Some(&entry.path),
                    now
                ),
                crate::capacity::PauseState::Open
            ))
}

/// The sign-ins among `entries` whose account's usage is read, each with its call. The call is
/// made in the box on the sign-in; the host only reads what the box kept.
pub fn usage_sources(
    entries: &[SignInEntry],
    spec: &str,
) -> BTreeMap<String, spira_config::tool_usage::Source> {
    let mut out = BTreeMap::new();
    if entries.iter().all(SignInEntry::is_claude) {
        return out;
    }
    let Ok(doc) = spira_config::load(std::path::Path::new(spec)) else {
        return out;
    };
    for e in entries.iter().filter(|e| !e.is_claude()) {
        if let Some(section) = doc
            .tool
            .get(&e.tool)
            .filter(|t| !t.usage_command.is_empty())
        {
            out.insert(
                spira_config::tool_usage::key(e),
                usage_source(&e.tool, section, &e.path),
            );
        }
    }
    out
}

/// `sign_in` is the entry's own path, as listed.
pub fn usage_source(
    tool: &str,
    section: &spira_config::ToolSection,
    sign_in: &std::path::Path,
) -> spira_config::tool_usage::Source {
    spira_config::tool_usage::Source {
        key: spira_config::tool_usage::key(&SignInEntry {
            tool: tool.to_string(),
            path: sign_in.to_path_buf(),
        }),
        command: section.usage_command.clone(),
        env: BTreeMap::new(),
        home: system_paths::boxed::SIGNIN.into(),
        window_secs: section
            .usage_window_secs
            .map_or(spira_config::tool_usage::DEFAULT_WINDOW_SECS, |s| s as i64),
    }
}

/// Starts the box that only reads one sign-in's usage. It is never waited for.
pub trait UsageReaders {
    fn start(&self, entry: &SignInEntry);
}

pub struct NoReaders;

impl UsageReaders for NoReaders {
    fn start(&self, _: &SignInEntry) {}
}

/// Runs `dwarf usage-reader <entry>` in a process of its own.
pub struct SpawnReaders {
    pub exe: std::path::PathBuf,
}

impl UsageReaders for SpawnReaders {
    fn start(&self, entry: &SignInEntry) {
        use std::os::unix::process::CommandExt;
        use std::process::Stdio;
        let spawned = std::process::Command::new(&self.exe)
            .args([crate::usage_reader::VERB, &entry.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn();
        if let Ok(mut child) = spawned {
            std::thread::spawn(move || child.wait());
        }
    }
}

/// The sources of `entries`' usage, starting the reader of each that owes a reading.
fn read_usage(
    entries: &[SignInEntry],
    spec: &str,
    run: &std::path::Path,
    now: i64,
    readers: &dyn UsageReaders,
) -> BTreeMap<String, spira_config::tool_usage::Source> {
    let usage = usage_sources(entries, spec);
    for e in entries {
        let owed = usage
            .get(&spira_config::tool_usage::key(e))
            .is_some_and(|src| {
                spira_config::tool_usage::owed(run, src, now)
                    && spira_config::tool_usage::claim_reader(run, src, now)
            });
        if owed {
            readers.start(e);
        }
    }
    usage
}

/// The pick as `entries` stand, each with `more` sessions on top of those running on it, turns
/// as `turns` has them for the process `me`.
#[allow(clippy::too_many_arguments)]
fn pick_among(
    rune: &str,
    entries: &[SignInEntry],
    usage: &BTreeMap<String, spira_config::tool_usage::Source>,
    run: &std::path::Path,
    default_pause: &std::path::Path,
    now: i64,
    params: &crate::account_pick::Params,
    more: &[usize],
    turns: &crate::account_turns::Turns,
    me: Option<u32>,
) -> crate::account_pick::Pick {
    let paths: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
    let open = |d: &std::path::Path| {
        entries
            .iter()
            .filter(|e| e.path == d)
            .all(|e| sign_in_open(rune, e, default_pause, now))
    };
    let by_path = |d: &std::path::Path| entries.iter().find(|e| e.path == d).cloned();
    crate::account_pick::pick_with(
        &paths,
        &crate::account_pick::Basis {
            reading: &|d| match by_path(d) {
                Some(e) if usage.contains_key(&spira_config::tool_usage::key(&e)) => {
                    spira_config::tool_usage::read(run, &spira_config::tool_usage::key(&e))
                        .filter(|t| t.failed.is_none())
                        .map(|t| t.reading)
                }
                _ => spira_config::claude_usage::read(run, d),
            },
            open: &open,
            lasting: &|_| true,
            first_by_session: &|d| by_path(d).is_some_and(|e| e.is_claude()),
            why_unknown: &|d| match by_path(d) {
                Some(e) if !usage.contains_key(&spira_config::tool_usage::key(&e)) => {
                    "no usage_command configured"
                }
                _ => "no usage reading: the call failed, was unreadable, or has not answered yet",
            },
            running: &|d| {
                by_path(d).map_or(0, |e| {
                    let entry = e.to_string();
                    // A holder is counted as running from its pick, before it registers.
                    let mut pids: std::collections::BTreeSet<String> =
                        crate::builder_load::live_pids(run, &entry)
                            .into_iter()
                            .collect();
                    pids.extend(turns.holders(&entry, me).map(|p| p.to_string()));
                    pids.len()
                }) + paths
                    .iter()
                    .position(|p| p == d)
                    .and_then(|i| more.get(i))
                    .map_or(0, |n| *n)
            },
            costs: &|d| {
                by_path(d).map_or_else(Default::default, |e| {
                    crate::builder_load::costs(run, &e.to_string())
                })
            },
            last: &|d| by_path(d).and_then(|e| turns.last(&e.to_string(), me)),
            params: *params,
        },
        now,
    )
}

/// How many further sessions `entries` can carry, by the rule a starting session asks; `None` when
/// no session is refused for room, as with fewer than two sign-ins.
#[allow(clippy::too_many_arguments)]
pub fn sessions_room(
    rune: &str,
    spec: &str,
    entries: &[SignInEntry],
    run: &std::path::Path,
    default_pause: &std::path::Path,
    now: i64,
    readers: &dyn UsageReaders,
    params: &crate::account_pick::Params,
) -> Option<u32> {
    // More than any pool asks for.
    const ENOUGH: u32 = 1000;
    if entries.len() < 2 {
        return None;
    }
    let usage = read_usage(entries, spec, run, now, readers);
    let mut more = vec![0; entries.len()];
    let mut room = 0;
    while room < ENOUGH {
        let picked = pick_among(
            rune,
            entries,
            &usage,
            run,
            default_pause,
            now,
            params,
            &more,
            // Which account takes a session changes no count, so room asks no turns.
            &Default::default(),
            None,
        );
        let Some(i) = picked.index else {
            break;
        };
        more[i] += 1;
        room += 1;
    }
    Some(room)
}

/// The sign-in a session takes of `entries`: `None` when there are none (the default Claude
/// sign-in); [`crate::account_pick::pick_with`] chooses among the open ones; with none able to
/// carry a session it is an `Err`. The chosen one is held for this process until
/// [`crate::account_turns::give`]. With `check`, the chosen one must hold its
/// tool's sign-in, else an `Err` refusal: it never moves on to the next. `tools` asks a podman
/// volume; it is not needed for a directory. Never read from the dwarf's own environment.
#[allow(clippy::too_many_arguments)]
pub fn sign_in_checked(
    rune: &str,
    spec: &str,
    entries: &[SignInEntry],
    run: &std::path::Path,
    default_pause: &std::path::Path,
    now: i64,
    tools: Option<&dyn Exec>,
    check: bool,
    readers: &dyn UsageReaders,
    params: &crate::account_pick::Params,
) -> Result<Option<SignIn>, SignInRefused> {
    sign_in_taking(
        rune,
        spec,
        entries,
        run,
        default_pause,
        now,
        tools,
        check,
        readers,
        params,
        Some(std::process::id()),
    )
}

/// [`sign_in_checked`] for the process `me`; `None` starts no session and holds no turn.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sign_in_taking(
    rune: &str,
    spec: &str,
    entries: &[SignInEntry],
    run: &std::path::Path,
    default_pause: &std::path::Path,
    now: i64,
    tools: Option<&dyn Exec>,
    check: bool,
    readers: &dyn UsageReaders,
    params: &crate::account_pick::Params,
    me: Option<u32>,
) -> Result<Option<SignIn>, SignInRefused> {
    let untyped = |text: String| SignInRefused {
        text,
        refusal: None,
    };
    if entries.is_empty() {
        return Ok(None);
    }
    let usage = read_usage(entries, spec, run, now, readers);
    let pick = |turns: &crate::account_turns::Turns| {
        pick_among(
            rune,
            entries,
            &usage,
            run,
            default_pause,
            now,
            params,
            &[],
            turns,
            me,
        )
    };
    let picked = match me {
        Some(me) if entries.len() > 1 => crate::account_turns::locked(run, rune, |turns| {
            let picked = pick(turns);
            if let Some(i) = picked.index {
                turns.hold(me, &entries[i].to_string());
            }
            picked
        }),
        _ => pick(&crate::account_turns::read(run, rune)),
    };
    let no_room = || {
        let labels: Vec<std::path::PathBuf> =
            entries.iter().map(|e| e.to_string().into()).collect();
        untyped(format!(
            "{rune}: no sign-in can carry a builder now — not starting a session. {}",
            picked.describe(&labels)
        ))
    };
    // A sole entry is checked for its sign-in first: that refusal says what to do.
    let index = match (picked.index, entries.len()) {
        (Some(i), _) => i,
        (None, 1) => 0,
        (None, _) => return Err(no_room()),
    };
    let entry = &entries[index];
    if crate::signed_out::is_out(default_pause, entry) {
        return Err(untyped(format!(
            "{rune}: {entry} is out of rotation, its sign-in failed — not starting a session. Sign in again, then: dwarf capacity {} {entry}",
            crate::signed_out::CLEAR_VERB
        )));
    }
    let labels: Vec<std::path::PathBuf> = entries
        .iter()
        .map(|e| match e.is_claude() {
            true => e.path.clone(),
            false => e.to_string().into(),
        })
        .collect();
    let pick_line = (entries.len() > 1).then(|| picked.describe(&labels));
    let dir = entry.path.clone();
    let d = dir.display();
    let off = format!("or take the entry off: spira-config set persona.{rune}.sign_ins '<the rest of the list>' \"$SPIRA_TOML\"; or go back to the default sign-in: spira-config unset persona.{rune}.sign_ins \"$SPIRA_TOML\"");
    if entry.is_claude() {
        if check {
            spira_config::claude_signin::check(&dir).map_err(|why| {
                let text = format!("{rune}: persona.{rune}.sign_ins names {entry}, which holds no Claude Code sign-in ({why}) — not starting a session. Sign in once: {SIGN_IN_VAR}={d} claude, then /login; {off}");
                SignInRefused {
                    refusal: Some(spira_config::start_refusal::Refusal {
                        kind: spira_config::start_refusal::Kind::SignIn,
                        rune: rune.to_string(),
                        input: d.to_string(),
                        text: text.clone(),
                    }),
                    text,
                }
            })?;
        }
        if picked.index.is_none() {
            return Err(no_room());
        }
        return Ok(Some(SignIn {
            dir,
            tool: None,
            pick_line,
        }));
    }
    let name = entry.tool.clone();
    let section = spira_config::load(std::path::Path::new(spec))
        .map_err(untyped)?
        .tool
        .get(&name)
        .cloned()
        .ok_or_else(|| {
            untyped(format!(
                "{rune}: persona.{rune}.sign_ins names tool {name:?}, which is not declared in {spec}"
            ))
        })?;
    if check {
        tool_signed_in(&dir, section.signed_in.as_deref(), tools).map_err(|why| {
            let program = section.command.first().map(String::as_str).unwrap_or_default();
            let home = match dir.is_absolute() {
                true => d.to_string(),
                false => format!("$(podman volume inspect -f '{{{{.Mountpoint}}}}' {d})"),
            };
            let program = match program.strip_prefix("~/") {
                Some(rest) => format!("{home}/{rest}"),
                None => program.to_string(),
            };
            untyped(format!("{rune}: persona.{rune}.sign_ins names {entry}, which holds no {name} sign-in ({why}) — not starting a session. Sign in once, with {name}'s own login: HOME={home} {program}; {off}"))
        })?;
    }
    if picked.index.is_none() {
        return Err(no_room());
    }
    Ok(Some(SignIn {
        dir,
        tool: Some((name, section)),
        pick_line,
    }))
}

/// Whether the host directory or podman volume `at` holds a sign-in: the file the tool's login
/// writes when it declares one, else anything at all.
fn tool_signed_in(
    at: &std::path::Path,
    marker: Option<&str>,
    tools: Option<&dyn Exec>,
) -> Result<(), String> {
    if at.is_absolute() {
        return match marker {
            Some(file) => at
                .join(file)
                .is_file()
                .then_some(())
                .ok_or_else(|| format!("no {file} in it")),
            None => std::fs::read_dir(at)
                .map_err(|e| e.to_string())?
                .next()
                .map(drop)
                .ok_or_else(|| "it is empty".to_string()),
        };
    }
    let tools = tools.ok_or("a podman volume cannot be asked here")?;
    let volume = at.display().to_string();
    let found = tools.exec(
        "podman",
        &s(&["volume", "inspect", "--format", "{{.Mountpoint}}", &volume]),
        None,
        None,
    );
    let mountpoint = found.stdout.trim();
    if !found.success() || mountpoint.is_empty() {
        return Err(format!("no podman volume {volume}"));
    }
    // A volume's files may belong to the box's users, so they are read in podman's own namespace.
    match marker {
        Some(file) => {
            let path = format!("{mountpoint}/{file}");
            tools
                .exec("podman", &s(&["unshare", "test", "-f", &path]), None, None)
                .success()
                .then_some(())
                .ok_or_else(|| format!("no {file} in it"))
        }
        None => {
            let listed = tools.exec(
                "podman",
                &s(&["unshare", "ls", "-A", mountpoint]),
                None,
                None,
            );
            (listed.success() && !listed.stdout.trim().is_empty())
                .then_some(())
                .ok_or_else(|| "it is empty".to_string())
        }
    }
}

/// The env pair that puts a session on the directory [`sign_in_dir`] found.
pub fn sign_in_pair(dir: &std::path::Path) -> (String, String) {
    (SIGN_IN_VAR.to_string(), dir.display().to_string())
}

/// [`restricted_env`] without a bead: `SPIRA_WORK_BEAD_ID` is absent, so `work`'s bound verbs
/// refuse with `NotBound`.
pub fn unbound_env(base: &BTreeMap<String, String>, work_dir: &str) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for k in UNCONDITIONAL {
        env.insert(k.to_string(), base.get(*k).cloned().unwrap_or_default());
    }
    // spira-env leads so host programs resolve to the pinned ones; it carries no bd. The cargo
    // toolchain, and podman where no system directory holds it, are the only other additions:
    // without them the model cannot build or verify.
    // ~/.local/bin stays out: it holds bd.
    let env_bin = spira_config::spira_env_bin(base.get("HOME").map_or("", String::as_str));
    let mut path = format!("{env_bin}:{}:{work_dir}", system_paths::SYSTEM_PATH_MIN);
    if let Some(c) = cargo_bin(base) {
        path = format!("{path}:{c}");
    }
    #[cfg(target_os = "macos")]
    if let Some(p) = podman_bin(base) {
        path = format!("{path}:{p}");
    }
    env.insert("PATH".to_string(), path);
    for k in CONDITIONAL {
        if let Some(v) = base.get(*k).filter(|v| !v.is_empty()) {
            env.insert(k.to_string(), v.clone());
        }
    }
    env.extend(spira_config::build::carried_no_server(base));
    env
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test_id(t0qmric)]
    #[test]
    fn work_bin_dir_finds_the_first_hit() {
        let found = |p: &Path| p == Path::new("rel/bin/work");
        assert_eq!(
            work_bin_dir("usr/bin:rel/bin:rel/spira", found),
            Some("rel/bin".to_string())
        );
    }

    #[test_id(tywiaw9)]
    #[test]
    fn work_bin_dir_none_when_not_on_path() {
        assert_eq!(work_bin_dir("usr/bin:bin", |_| false), None);
    }

    #[test_id(tu32fdb)]
    #[test]
    fn work_bin_dir_skips_empty_path_segments() {
        let found = |p: &Path| p == Path::new("bin/work");
        assert_eq!(work_bin_dir("::bin:", found), Some("bin".to_string()));
    }

    /// Every variable that locates bd, its database, or dolt — none may reach the model.
    const DB_LOCATORS: &[&str] = &[
        "SPIRA_DB",
        "BEADS_DIR",
        "BEADS_DB",
        "BD_DB",
        "SPIRA_DOLT",
        "SPIRA_DOLT_PORT",
        "SPIRA_DOLT_HOST",
        "DOLT_ROOT_PATH",
        "DOLT_CLI_PASSWORD",
        "SPIRA_LC_PASSWORD_FILE",
        "SPIRA_MODEL_BIN_CONSIDERED",
    ];

    #[test_id(t80avrh)]
    #[test]
    fn bd_and_db_never_appear() {
        let mut b = base(&[("HOME", "home/dwarf")]);
        for k in DB_LOCATORS {
            b.insert(k.to_string(), "somewhere/db".to_string());
        }
        let e = restricted_env("sp-x", &b, "rel/model-bin");
        for k in DB_LOCATORS {
            assert!(
                !e.contains_key(*k),
                "{k} must never leak into the restricted env"
            );
        }
        for k in e.keys() {
            assert!(
                !k.contains("DOLT")
                    && !k.starts_with("BEADS_D")
                    && !k.ends_with("_DB")
                    && !k.ends_with("_BD"),
                "{k} looks like a db locator"
            );
        }
    }

    #[test_id(t5slfj6)]
    #[test]
    fn the_forge_fences_reach_the_model_and_the_tokens_do_not() {
        let b = base(&[
            ("GH_CONFIG_DIR", "run/dwarf-empty-gh"),
            ("GIT_SSH_COMMAND", "exit 1"),
            ("GIT_ASKPASS", "false"),
            ("GIT_TERMINAL_PROMPT", "0"),
            ("GH_TOKEN", "t"),
            ("GITHUB_TOKEN", "t"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/model-bin");
        for (k, v) in [
            ("GH_CONFIG_DIR", "run/dwarf-empty-gh"),
            ("GIT_SSH_COMMAND", "exit 1"),
            ("GIT_ASKPASS", "false"),
            ("GIT_TERMINAL_PROMPT", "0"),
        ] {
            assert_eq!(e.get(k).map(String::as_str), Some(v), "{k}");
        }
        assert!(!e.contains_key("GH_TOKEN") && !e.contains_key("GITHUB_TOKEN"));
    }

    fn exe_at(paths: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |p: &Path| paths.iter().any(|q| p == Path::new(q))
    }

    #[test_id(t5z8d9m)]
    #[test]
    fn model_bin_is_the_release_sibling_of_bin_never_bin_itself() {
        let is = exe_at(&["rel/bin/work", "rel/model-bin/work"]);
        let d = model_bin_dir(&BTreeMap::new(), "usr/bin:rel/bin", is).unwrap();
        assert_eq!(d, "rel/model-bin");
        let e = restricted_env("sp-x", &BTreeMap::new(), &d);
        let path = e.get("PATH").unwrap();
        assert!(path.split(':').any(|x| x == "rel/model-bin"), "{path}");
        assert!(
            !path.split(':').any(|x| x == "rel/bin"),
            "the full bin dir must never be on the model's PATH: {path}"
        );
    }

    #[test_id(tjeyl91)]
    #[test]
    fn model_bin_prefers_spira_release() {
        let is = exe_at(&["other/bin/work", "rel/model-bin/work"]);
        let b = base(&[("SPIRA_RELEASE", "rel/")]);
        assert_eq!(model_bin_dir(&b, "other/bin", is).unwrap(), "rel/model-bin");
    }

    #[test_id(ta8w2gt)]
    #[test]
    fn a_missing_model_bin_refuses_and_names_the_override() {
        let is = exe_at(&["rel/bin/work"]);
        let err = model_bin_dir(&BTreeMap::new(), "rel/bin", is).unwrap_err();
        assert!(err.contains("SPIRA_MODEL_BIN_CONSIDERED"), "{err}");
        let err = model_bin_dir(&BTreeMap::new(), "usr/bin", exe_at(&[])).unwrap_err();
        assert!(err.contains("SPIRA_MODEL_BIN_CONSIDERED"), "{err}");
    }

    #[test_id(t5h2faq)]
    #[test]
    fn the_override_is_used_as_given_and_still_needs_work() {
        let b = base(&[("SPIRA_MODEL_BIN_CONSIDERED", "opt/model")]);
        assert_eq!(
            model_bin_dir(&b, "rel/bin", exe_at(&["opt/model/work"])).unwrap(),
            "opt/model"
        );
        let err = model_bin_dir(&b, "rel/bin", exe_at(&["rel/model-bin/work"])).unwrap_err();
        assert!(err.contains("no executable work"), "{err}");
    }

    fn path_for(home: &str, rest: &str) -> String {
        format!(
            "{home}/.local/lib/spira-env/bin:{}:{rest}",
            system_paths::SYSTEM_PATH_MIN
        )
    }

    #[test_id(tebc4kk)]
    #[test]
    fn path_is_exactly_spira_env_the_two_system_dirs_and_work() {
        let e = restricted_env("sp-x", &base(&[("HOME", "")]), "rel/bin");
        assert_eq!(e.get("PATH").unwrap(), &path_for("", "rel/bin"));
    }

    #[test_id(tvjbgu4)]
    #[test]
    fn path_adds_the_cargo_toolchain_and_never_the_inherited_path() {
        let b = base(&[("HOME", "h"), ("PATH", "h/.local/bin:elsewhere")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert_eq!(
            e.get("PATH").unwrap(),
            &path_for("h", "rel/bin:h/.cargo/bin")
        );
        let c = base(&[("HOME", "h"), ("CARGO_HOME", "opt/cargo")]);
        assert_eq!(
            restricted_env("sp-x", &c, "rel/bin").get("PATH").unwrap(),
            &path_for("h", "rel/bin:opt/cargo/bin")
        );
        assert!(
            !e.get("PATH").unwrap().contains(".local/bin"),
            "bd lives in ~/.local/bin; it must stay out"
        );
    }

    #[cfg(target_os = "macos")]
    #[test_id(txy8atk)]
    #[test]
    fn a_mac_session_finds_podman_and_never_the_directory_that_holds_bd() {
        let dir = testkit::TempDir::new("restrict-podman");
        let [package, links] = ["package", "links"].map(|d| dir.join(d));
        for d in [&package, &links] {
            std::fs::create_dir_all(d).unwrap();
        }
        testkit::write_exe(&package.join("podman"), "#!/bin/sh\n");
        testkit::write_exe(&links.join("bd"), "#!/bin/sh\n");
        std::os::unix::fs::symlink(package.join("podman"), links.join("podman")).unwrap();
        let session = || {
            let b = base(&[("HOME", "h"), ("PATH", &links.display().to_string())]);
            restricted_env("sp-x", &b, "rel/bin")["PATH"].clone()
        };
        let own = package.canonicalize().unwrap();
        assert_eq!(
            session(),
            path_for("h", &format!("rel/bin:h/.cargo/bin:{}", own.display()))
        );

        testkit::write_exe(&package.join("bd"), "#!/bin/sh\n");
        assert_eq!(session(), path_for("h", "rel/bin:h/.cargo/bin"));
    }

    #[test_id(t0z5yr3)]
    #[test]
    fn the_model_resolves_host_programs_from_spira_env() {
        let b = base(&[("HOME", "h"), ("PATH", "h/.local/bin:elsewhere")]);
        let path = restricted_env("sp-x", &b, "rel/model-bin")
            .get("PATH")
            .unwrap()
            .clone();
        assert!(path.starts_with("h/.local/lib/spira-env/bin:"), "{path}");
        assert!(!path.contains(".local/bin"), "{path}");
    }

    #[test_id(tn78fur)]
    #[test]
    fn a_configured_cargo_home_reaches_the_model_and_leaves_path_on_the_rustup_proxies() {
        let b = base(&[
            ("HOME", "h"),
            ("CARGO_HOME", "vol/cargo"),
            ("SPIRA_CARGO_HOME", "vol/cargo"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert_eq!(e.get("CARGO_HOME").unwrap(), "vol/cargo");
        assert_eq!(
            e.get("PATH").unwrap(),
            &path_for("h", "rel/bin:h/.cargo/bin")
        );
        assert!(!e.contains_key("SPIRA_CARGO_HOME"));
    }

    #[test_id(tnfgmf7)]
    #[test]
    fn bead_id_is_always_the_bound_one() {
        let e = restricted_env("sp-bound1", &BTreeMap::new(), "rel/bin");
        assert_eq!(e.get("SPIRA_WORK_BEAD_ID").unwrap(), "sp-bound1");
    }

    #[test_id(twujh5e)]
    #[test]
    fn the_retired_lifecycle_switch_never_reaches_the_model() {
        let b = base(&[("SPIRA_LIFECYCLE_ENFORCE", "1")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert!(!e.contains_key("SPIRA_LIFECYCLE_ENFORCE"));
    }

    #[test_id(tfu8kel)]
    #[test]
    fn home_is_unconditional_even_when_absent() {
        let e = restricted_env("sp-x", &BTreeMap::new(), "rel/bin");
        assert_eq!(e.get("HOME").unwrap(), "");
    }

    #[test_id(t65kdhr)]
    #[test]
    fn the_session_tmpdir_reaches_the_model() {
        let b = base(&[("TMPDIR", "w/.runtime/session-tmp-1")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert_eq!(
            e.get("TMPDIR").map(String::as_str),
            Some("w/.runtime/session-tmp-1")
        );
    }

    #[test_id(tz887me)]
    #[test]
    fn the_session_worktree_reaches_the_model_only_when_set() {
        let b = base(&[("SPIRA_WORK", "run/worktree/sp-x")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert_eq!(
            e.get("SPIRA_WORK").map(String::as_str),
            Some("run/worktree/sp-x")
        );
        for b in [base(&[]), base(&[("SPIRA_WORK", "")])] {
            assert!(!restricted_env("sp-x", &b, "rel/bin").contains_key("SPIRA_WORK"));
        }
    }

    #[test_id(tlgv62v)]
    #[test]
    fn conditional_vars_are_absent_when_unset() {
        let e = restricted_env("sp-x", &BTreeMap::new(), "rel/bin");
        for k in CONDITIONAL {
            assert!(
                !e.contains_key(*k),
                "{k} must be absent when unset, not present-and-empty"
            );
        }
    }

    #[test_id(to7tuno)]
    #[test]
    fn conditional_vars_are_absent_when_set_but_empty() {
        let b = base(&[("TERM", ""), ("SPIRA_MAIL", "")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert!(!e.contains_key("TERM"));
        assert!(!e.contains_key("SPIRA_MAIL"));
    }

    #[test_id(tdbzx32)]
    #[test]
    fn conditional_vars_carry_through_when_non_empty() {
        let b = base(&[
            ("SPIRA_RUNE", "builder"),
            ("TERM", "xterm"),
            ("LANG", "C.UTF-8"),
            ("GIT_AUTHOR_NAME", "dwarf-eitri"),
            ("GIT_AUTHOR_EMAIL", "dwarf-eitri@spira.local"),
            ("GIT_COMMITTER_NAME", "dwarf-eitri"),
            ("GIT_COMMITTER_EMAIL", "dwarf-eitri@spira.local"),
            ("SPIRA_DWARF", "eitri"),
            ("SPIRA_DWARF_OVERRIDE", "andvari"),
            ("BEAD_ID", "sp-x"),
            ("BEADS_ACTOR", "dwarf-eitri"),
            ("SPIRA_MAIL", "run/spira/mail"),
            ("CARGO_TARGET_DIR", "srv/ssd-b/dwarf-build/dir.1"),
            ("RUSTC_WRAPPER", "usr/bin/sccache"),
            ("SCCACHE_IGNORE_SERVER_IO_ERROR", "1"),
            ("SCCACHE_WEBDAV_ENDPOINT", "http://box:9431"),
            ("SCCACHE_WEBDAV_KEY_PREFIX", "/"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        for k in CONDITIONAL {
            assert_eq!(e.get(*k), b.get(*k), "{k} did not carry through unchanged");
        }
    }

    #[test_id(tq7c3nv)]
    #[test]
    fn a_session_keeps_the_guard_against_starting_a_cache_server_and_no_other_chain() {
        let (k, v) = spira_config::build::NO_SERVER;
        let e = restricted_env("sp-x", &base(&[(k, v)]), "rel/bin");
        assert_eq!(e.get(k).map(String::as_str), Some(v));
        let own = restricted_env("sp-x", &base(&[(k, "disk,s3")]), "rel/bin");
        assert!(!own.contains_key(k));
    }

    #[test_id(tpd3au9)]
    #[test]
    fn the_user_bus_reaches_the_session_when_the_dwarf_has_it() {
        let b = base(&[
            ("XDG_RUNTIME_DIR", "run/user"),
            ("DBUS_SESSION_BUS_ADDRESS", "unix:path=run/user/bus"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        assert_eq!(
            e.get("XDG_RUNTIME_DIR").map(String::as_str),
            Some("run/user")
        );
        assert_eq!(
            e.get("DBUS_SESSION_BUS_ADDRESS").map(String::as_str),
            Some("unix:path=run/user/bus")
        );
        let empty = base(&[("XDG_RUNTIME_DIR", ""), ("DBUS_SESSION_BUS_ADDRESS", "")]);
        for env in [
            restricted_env("sp-x", &empty, "rel/bin"),
            restricted_env("sp-x", &BTreeMap::new(), "rel/bin"),
        ] {
            assert!(
                !env.contains_key("XDG_RUNTIME_DIR")
                    && !env.contains_key("DBUS_SESSION_BUS_ADDRESS")
            );
        }
    }

    #[test_id(tpth8vg)]
    #[test]
    fn prod_and_run_roots_never_reach_a_model_that_declares_nothing() {
        let b = base(&[
            ("HOME", "h"),
            ("SPIRA_PROD", "prod/spira"),
            ("SPIRA_RUN", "run/spira"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/model-bin");
        for k in ["SPIRA_PROD", "SPIRA_RUN"] {
            assert!(
                !e.contains_key(k),
                "{k} locates the release bin/ and must not reach the model"
            );
        }
        assert!(!CONDITIONAL.contains(&"SPIRA_PROD") && !CONDITIONAL.contains(&"SPIRA_RUN"));
    }

    #[test_id(tglecr0)]
    #[test]
    fn an_ops_session_gets_the_run_root_it_declares() {
        let b = base(&[
            ("HOME", "h"),
            ("SPIRA_PROD", "prod/spira"),
            ("SPIRA_RUN", "run/spira"),
        ]);
        let mut e = restricted_env("sp-x", &b, "rel/model-bin");
        e.extend(declared_env("ops", &["SPIRA_RUN".to_string()], &b).unwrap());
        assert_eq!(e.get("SPIRA_RUN").map(String::as_str), Some("run/spira"));
        assert!(!e.contains_key("SPIRA_PROD"));
    }

    #[test_id(tkl4nx2)]
    #[test]
    fn a_builder_session_gets_neither_root_from_the_same_base() {
        let b = base(&[
            ("HOME", "h"),
            ("SPIRA_PROD", "prod/spira"),
            ("SPIRA_RUN", "run/spira"),
        ]);
        let mut e = restricted_env("sp-x", &b, "rel/model-bin");
        e.extend(declared_env("builder", &[], &b).unwrap());
        assert!(
            !e.contains_key("SPIRA_RUN") && !e.contains_key("SPIRA_PROD"),
            "{e:?}"
        );
    }

    #[test_id(tm7qzp3)]
    #[test]
    fn a_declared_variable_that_is_missing_or_empty_refuses_naming_it_and_the_rune() {
        let d = ["SPIRA_RUN".to_string()];
        for b in [base(&[]), base(&[("SPIRA_RUN", "")])] {
            let err = declared_env("ops", &d, &b).unwrap_err();
            assert!(
                err.contains("SPIRA_RUN")
                    && err.contains("ops")
                    && err.contains("export SPIRA_RUN="),
                "{err}"
            );
        }
    }

    #[test_id(tw2vb6e)]
    #[test]
    fn a_rune_cannot_declare_the_release_or_database_locators() {
        let b = base(&[("SPIRA_PROD", "p"), ("SPIRA_DB", "d")]);
        for k in ["SPIRA_PROD", "SPIRA_DB", "GH_TOKEN"] {
            assert!(declared_env("ops", &[k.to_string()], &b).is_err(), "{k}");
        }
    }

    #[test_id(tncl40m)]
    #[test]
    fn a_session_is_told_the_user_name_only_where_its_sign_in_is_filed_under_it() {
        let b = base(&[("HOME", "h"), ("USER", "someone")]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        let told = cfg!(target_os = "macos").then_some("someone");
        assert_eq!(e.get("USER").map(String::as_str), told);
    }

    #[test_id(to0x9s0)]
    #[test]
    fn nothing_outside_the_allowlist_survives() {
        let b = base(&[
            ("HOME", "h"),
            ("PATH", "whatever"),
            ("SHELL", "bin/zsh"),
            ("SSH_AUTH_SOCK", "tmp/sock"),
            ("AWS_SECRET_ACCESS_KEY", "leak"),
        ]);
        let e = restricted_env("sp-x", &b, "rel/bin");
        let mut allowed: Vec<&str> = UNCONDITIONAL.to_vec();
        allowed.extend(["PATH", "SPIRA_WORK_BEAD_ID"]);
        allowed.extend(CONDITIONAL);
        for k in e.keys() {
            assert!(
                allowed.contains(&k.as_str()),
                "{k} is not on the allow-list"
            );
        }
        assert!(!e.contains_key("SHELL"));
        assert!(!e.contains_key("SSH_AUTH_SOCK"));
        assert!(!e.contains_key("AWS_SECRET_ACCESS_KEY"));
    }
}
