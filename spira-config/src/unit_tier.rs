//! The unit and integration tiers' cargo invocations, defined once: the round runs them with
//! `--workspace`, the gate with `-p <crate>…`, both under `dev` so a gate can take the round's build.
//!
//! Each tier is a literal-producing macro (the round's remote script is a `concat!`) and a
//! `fn` giving the same words for a caller whose profile is optional; a test holds the two equal.

use spira_otel::testresult::Outcome;

/// The unit tier's tests: those of the targets that share nothing with another binary.
pub const UNIT_KINDS: &str = "not kind(test)";

/// The `tests/` targets' tests.
pub const INTEGRATION_KINDS: &str = "kind(test)";

/// `test --no-run`: compile every test harness the tiers name, once, and the examples. `--tests`
/// because `--bins` and `--all-targets` also link an empty harness for each `test = false` target.
#[macro_export]
macro_rules! unit_tier_build {
    ($profile:literal, $sel:literal) => {
        concat!(
            "test --no-run --profile ",
            $profile,
            " --features integration --config profile.",
            $profile,
            ".incremental=false ",
            $sel,
            " --tests --examples"
        )
    };
}

/// `build` of the wrapper nextest runs around every test, into the profile the tier runs in.
#[macro_export]
macro_rules! unit_tier_wrapper_build {
    ($profile:literal) => {
        concat!(
            "build --profile ",
            $profile,
            " --features integration --config profile.",
            $profile,
            ".incremental=false -p spira-config --bin stall-capture"
        )
    };
}

/// One process per test, each under the deadline in `$config`.
#[macro_export]
macro_rules! unit_tier_unit {
    ($config:literal, $profile:literal, $sel:literal) => {
        concat!(
            "nextest run --config-file ",
            $config,
            " --no-fail-fast --cargo-profile ",
            $profile,
            " --features integration --config profile.",
            $profile,
            ".incremental=false ",
            $sel,
            " --tests -E 'not kind(test)'"
        )
    };
}

/// The `tests/` targets, one process per test under the deadline in `$config`, narrowed to
/// `$also`. It is one expression: nextest runs the union of two `-E`.
#[macro_export]
macro_rules! unit_tier_integration {
    ($config:literal, $profile:literal, $sel:literal) => {
        concat!(
            "nextest run --config-file ",
            $config,
            " --no-fail-fast --cargo-profile ",
            $profile,
            " --features integration --config profile.",
            $profile,
            ".incremental=false ",
            $sel,
            " --tests -E 'kind(test)'"
        )
    };
    ($config:literal, $profile:literal, $sel:literal, $also:literal) => {
        concat!(
            "nextest run --config-file ",
            $config,
            " --no-fail-fast --cargo-profile ",
            $profile,
            " --features integration --config profile.",
            $profile,
            ".incremental=false ",
            $sel,
            " --tests -E 'kind(test) & (",
            $also,
            ")'"
        )
    };
}

/// The nextest config as a `printf` format taking the period's seconds and the periods.
#[macro_export]
macro_rules! unit_tier_config_printf {
    () => {
        "experimental = [\"wrapper-scripts\"]\\n[profile.default]\\nslow-timeout = { period = \"%ss\", terminate-after = %s }\\nstatus-level = \"skip\"\\n"
    };
}

/// The module a test marked `#[ignore = "needs nested containers"]` is listed under, between its
/// name and its id (`spira-test-id` puts it there).
#[macro_export]
macro_rules! nested_containers_module {
    () => {
        "needs_nested_containers"
    };
}

/// The name of a marked test: the segment before [`nested_containers_module!`] in a listed `name`.
pub fn nested_containers_name(name: &str) -> Option<&str> {
    let mut segments = name.rsplit("::").skip(1);
    (segments.next()? == nested_containers_module!())
        .then(|| segments.next())
        .flatten()
}

/// How many times the deadline nextest's own wall-clock timer is set past the one `stall-capture`
/// enforces on a test's own time.
#[macro_export]
macro_rules! unit_tier_backstop_factor {
    () => {
        "3"
    };
}

/// The backstop periods nextest's wall-clock timer is given for a deadline of `periods`.
pub const BACKSTOP_FACTOR: u64 = 3;

/// The config's tail: every test runs under the `stall-capture` binary built in the target's
/// profile directory, which ends it at its deadline of its own time (the seconds and periods it is
/// given) and prints what it was blocked on; nextest's slow timeout is the wall-clock backstop.
/// The `tests/` targets (integration and sim) run under their own deadline, whatever the unit one
/// is. A `printf` format taking: the profile directory, the unit deadline's seconds and periods,
/// the profile directory, the `tests/` deadline's seconds and periods, then that seconds and the
/// periods of its backstop; last in the file: a key after it would join the override.
#[macro_export]
macro_rules! unit_tier_config_integration_printf {
    () => {
        "[scripts.wrapper.stall-capture]\\ncommand = { command-line = \"%s/stall-capture %s %s\", relative-to = \"target\" }\\n[scripts.wrapper.stall-capture-tests]\\ncommand = { command-line = \"%s/stall-capture %s %s\", relative-to = \"target\" }\\n[[profile.default.scripts]]\\nfilter = \"not kind(test)\"\\nrun-wrapper = \"stall-capture\"\\n[[profile.default.scripts]]\\nfilter = \"kind(test)\"\\nrun-wrapper = \"stall-capture-tests\"\\n[[profile.default.overrides]]\\nfilter = \"kind(test)\"\\nslow-timeout = { period = \"%ss\", terminate-after = %s }\\n"
    };
}

fn profile_words(profile: Option<&str>, flag: &str) -> String {
    match profile {
        Some(p) => {
            format!("{flag} {p} --features integration --config profile.{p}.incremental=false")
        }
        None => format!(
            "--features integration {}",
            crate::build::one_shot_words("dev")
        ),
    }
}

/// [`unit_tier_build!`], with `profile` of `None` for the default profile.
pub fn build_words(profile: Option<&str>, selection: &str) -> String {
    format!(
        "test --no-run {} {selection} --tests --examples",
        profile_words(profile, "--profile")
    )
}

/// [`unit_tier_wrapper_build!`], with `profile` of `None` for the default profile.
pub fn wrapper_build_words(profile: Option<&str>) -> String {
    format!(
        "build {} -p {WRAPPER_PACKAGE} --bin {WRAPPER_BIN}",
        profile_words(profile, "--profile")
    )
}

/// The build of the binaries a selected crate's tests launch: `selection` is `-p <crate>` words.
pub fn bin_build_words(selection: &str) -> String {
    format!(
        "build {} {selection} --bins",
        profile_words(None, "--profile")
    )
}

/// A nextest run over whatever `selection` names, under `config`.
pub fn nextest_words(config: &str, profile: Option<&str>, selection: &str) -> String {
    format!(
        "nextest run --config-file {config} --no-fail-fast {} {selection}",
        profile_words(profile, "--cargo-profile")
    )
}

fn tier_words(
    config: &str,
    profile: Option<&str>,
    selection: &str,
    kinds: &str,
    also: Option<&str>,
) -> String {
    let filter = match also {
        Some(also) => format!("{kinds} & ({also})"),
        None => kinds.to_string(),
    };
    format!(
        "{} --tests -E '{filter}'",
        nextest_words(config, profile, selection)
    )
}

/// [`unit_tier_unit!`], narrowed to `also`.
pub fn unit_words(
    config: &str,
    profile: Option<&str>,
    selection: &str,
    also: Option<&str>,
) -> String {
    tier_words(config, profile, selection, UNIT_KINDS, also)
}

/// [`unit_tier_integration!`], narrowed to `also`.
pub fn integration_words(
    config: &str,
    profile: Option<&str>,
    selection: &str,
    also: Option<&str>,
) -> String {
    tier_words(config, profile, selection, INTEGRATION_KINDS, also)
}

/// The words that rerun one cargo-named failing target (`rerun` is cargo's own `-p <package> <target>`).
pub fn rerun_words(profile: Option<&str>, rerun: &str) -> String {
    format!(
        "test --no-fail-fast {} {rerun}",
        profile_words(profile, "--profile")
    )
}

/// The environment variable naming the file of a run's deny list, read by testenv.
pub const DENY_LIST_ENV: &str = "SPIRA_TEST_DENY_LIST";

/// What a gate's transcript prints before the [`DenyList::judged_id`] it judged under.
pub const JUDGED_LINE: &str = "gate: deny judged ";

/// The earliest `until` after `now` among a deny list's rows: when the list next changes by itself.
pub fn next_expiry(text: &str, now: u64) -> Option<u64> {
    text.lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').nth(3)?.parse::<u64>().ok())
        .filter(|until| *until > now)
        .min()
}

/// `test-registry deny-list --at <at>`: the list in force at `at`.
pub fn registry_deny_list(at: u64) -> Result<String, String> {
    let bin = crate::release_env::tool("test-registry")?;
    let o = crate::bounded::bounded(&bin)
        .args(["deny-list", "--at", &at.to_string()])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("test-registry: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).into_owned());
    }
    Err(format!(
        "test-registry deny-list exited {}: {}{}",
        o.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    ))
}

/// The tests a caller is handed to leave out of the unit and integration tiers, as
/// `test-registry deny-list` prints them: `<state>\t<test>\t<bead>\t<until>` per row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DenyList {
    rows: Vec<(String, String, String)>,
}

impl DenyList {
    pub fn parse(text: &str) -> Result<DenyList, String> {
        let mut rows = Vec::new();
        for (i, line) in text.lines().enumerate() {
            if line.trim().is_empty() || line.starts_with('#') {
                continue;
            }
            let n = i + 1;
            let f: Vec<&str> = line.split('\t').collect();
            if f.len() != 4 {
                return Err(format!(
                    "deny list line {n}: want 4 tab-separated fields, got {}",
                    f.len()
                ));
            }
            if f[0] != "disabled" && f[0] != "quarantined" {
                return Err(format!(
                    "deny list line {n}: state {:?} is neither disabled nor quarantined",
                    f[0]
                ));
            }
            let word = |w: &str| {
                !w.is_empty()
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "_:.-/".contains(c))
            };
            let well_formed = match f[1].split_once(':') {
                Some(("suite", name)) => word(name),
                Some(("test", id)) => valid_test_id(id),
                _ => false,
            };
            if !well_formed {
                return Err(format!(
                    "deny list line {n}: test {:?} is not suite:<file> or test:<id>",
                    f[1]
                ));
            }
            rows.push((f[0].to_string(), f[1].to_string(), f[2].to_string()));
        }
        Ok(DenyList { rows })
    }

    /// The text [`Self::parse`] reads back: one row per denied test, state and test only.
    pub fn render(&self) -> String {
        self.rows
            .iter()
            .map(|(s, t, _)| format!("{s}\t{t}\t-\t-\n"))
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// The test ids of the rows `bead` owns.
    pub fn owned_by(&self, bead: &str) -> std::collections::BTreeSet<&str> {
        self.test_rows()
            .into_iter()
            .filter(|(_, _, owner)| *owner == bead)
            .map(|(_, id, _)| id)
            .collect()
    }

    /// What a verdict on `bead`'s tree takes from this list: the denied tests, and which rows
    /// `bead` itself owns (it may delete its own). Names the ids, so items that own none agree.
    pub fn judged_input(&self, bead: &str) -> String {
        let own = Vec::from_iter(self.owned_by(bead)).join(",");
        let own = if own.is_empty() {
            own
        } else {
            format!("own={own}\n")
        };
        format!("{}{own}", self.render())
    }

    /// The short name of [`Self::judged_input`], as a gate prints it and a red records it.
    pub fn judged_id(&self, bead: &str) -> String {
        crate::input_hash::sha256_hex(self.judged_input(bead).as_bytes())[..12].to_string()
    }

    /// Each `test:` row's state, id and owning bead.
    pub fn test_rows(&self) -> Vec<(&str, &str, &str)> {
        self.rows
            .iter()
            .filter_map(|(s, t, b)| Some((s.as_str(), t.strip_prefix("test:")?, b.as_str())))
            .collect()
    }

    /// Each `suite:` row's file and state.
    pub fn suites(&self) -> Vec<(&str, &str)> {
        self.rows
            .iter()
            .filter_map(|(s, t, _)| Some((t.strip_prefix("suite:")?, s.as_str())))
            .collect()
    }

    pub fn nextest_filter(&self) -> Option<String> {
        let terms: Vec<String> = self
            .test_rows()
            .into_iter()
            .map(|(_, id, _)| format!("test(/::{id}$/)"))
            .collect();
        (!terms.is_empty()).then(|| format!("not ({})", terms.join(" | ")))
    }

    /// The config line that applies [`Self::nextest_filter`]; empty for none.
    pub fn config_filter_line(&self) -> String {
        match self.nextest_filter() {
            Some(f) => format!(
                "default-filter = \"{}\"\n",
                f.replace('\\', "\\\\").replace('"', "\\\"")
            ),
            None => String::new(),
        }
    }
}

/// The nextest config; `profile_dir` is the cargo profile directory (`debug`, `unittest`) the
/// `stall-capture` binary is built in. Each deadline is (seconds per period, periods before termination): `unit`
/// for the lib and bin tests, `tests` for the `tests/` targets.
pub fn nextest_config(
    unit: (u64, u64),
    tests: (u64, u64),
    deny: &DenyList,
    profile_dir: &str,
) -> String {
    nextest_config_wrapping(unit, tests, deny, Some(profile_dir))
}

/// [`nextest_config`], with `profile_dir` of `None` for a workspace that builds no wrapper: its tests run bare.
pub fn nextest_config_wrapping(
    unit: (u64, u64),
    tests: (u64, u64),
    deny: &DenyList,
    profile_dir: Option<&str>,
) -> String {
    let (secs, periods) = unit;
    let (tail, head_periods) = match profile_dir {
        Some(dir) => {
            let tail = unit_tier_config_integration_printf!().replace("\\n", "\n");
            let args = [
                dir.to_string(),
                secs.to_string(),
                periods.to_string(),
                dir.to_string(),
                tests.0.to_string(),
                tests.1.to_string(),
                tests.0.to_string(),
                (tests.1 * BACKSTOP_FACTOR).to_string(),
            ];
            (
                args.iter().fold(tail, |t, a| t.replacen("%s", a, 1)),
                periods * BACKSTOP_FACTOR,
            )
        }
        None => {
            let tail = "[[profile.default.overrides]]\nfilter = \"kind(test)\"\nslow-timeout = { period = \"%ss\", terminate-after = %s }\n".to_string();
            (
                tail.replacen("%s", &tests.0.to_string(), 1).replacen(
                    "%s",
                    &tests.1.to_string(),
                    1,
                ),
                periods,
            )
        }
    };
    format!(
        "experimental = [\"wrapper-scripts\"]\n[profile.default]\nslow-timeout = {{ period = \"{secs}s\", terminate-after = {head_periods} }}\nstatus-level = \"skip\"\n{}{tail}",
        deny.config_filter_line(),
    )
}

/// What one unit tier's nextest log says of its timings.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitTimings {
    /// The `Summary [` line's test count; the per-test lines seen when the run left no summary.
    pub tests: u64,
    /// Whether the log carried a `Summary [` line: nextest's own report that it ran.
    pub summarized: bool,
    /// The seconds in the `Summary [ <secs>s]` line; 0 when unsummarized.
    pub run_secs: f64,
    /// `<binary> <test>` and seconds, the ten largest, ties in log order.
    pub slowest: Vec<(String, f64)>,
}

/// How many tests `slowest` keeps.
pub const SLOWEST: usize = 10;

/// grep -E pattern for the lines [`timings`] reads: nextest's per-test lines and its summary.
#[macro_export]
macro_rules! unit_tier_timing_lines {
    () => {
        r"^ *([A-Z][A-Z-]+ +(\+ LEAK +)?\[[ >]*[0-9.]+s\] +\( *[0-9]+/[0-9]+\) |Summary \[)"
    };
}

/// One test as a nextest status line reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct TestLine {
    /// Nextest's binary id: the crate, then `::<target>` for any target but its library.
    pub binary: String,
    pub name: String,
    pub outcome: Outcome,
    pub secs: f64,
}

impl TestLine {
    pub fn crate_name(&self) -> &str {
        self.binary.split("::").next().unwrap_or_default()
    }

    /// The name's last `::` segment when it is a test id; empty otherwise.
    pub fn test_id(&self) -> &str {
        test_id_of(&self.name).unwrap_or_default()
    }
}

/// The test id a listed name ends in: its last `::` segment, when that is one.
pub fn test_id_of(name: &str) -> Option<&str> {
    name.rsplit("::").next().filter(|s| valid_test_id(s))
}

/// Whether `id` is a test id: `t` and six lowercase alphanumerics.
pub fn valid_test_id(id: &str) -> bool {
    id.len() == 7
        && id.starts_with('t')
        && id[1..]
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

fn outcome_of_status(status: &str) -> Option<Outcome> {
    match status {
        // `LEAK` is nextest's pass that left a handle open.
        "PASS" | "LEAK" | "TIMEOUT-PASS" => Some(Outcome::Pass),
        "FAIL" | "LEAK-FAIL" | "EXEC-FAIL" | "XFAIL" | "ABORT" => Some(Outcome::Fail),
        "TIMEOUT" => Some(Outcome::Timeout),
        "SKIP" => Some(Outcome::Skipped),
        s if s.starts_with("SIG") => Some(Outcome::Fail),
        _ => None,
    }
}

/// `rest` of a status line without the `+ LEAK` nextest adds to a status whose test also leaked.
fn after_leak(rest: &str) -> &str {
    let rest = rest.trim_start();
    rest.strip_prefix("+ LEAK").map_or(rest, str::trim_start)
}

/// A status or summary line of a log some test printed, not of this run: nextest right-aligns a
/// status so its `[` is at column 13, and prints a test's captured output four columns in.
pub fn quoted(line: &str) -> bool {
    line.find('[')
        .is_some_and(|at| at > 13 && (at - 13) % 4 == 0)
}

/// `<STATUS> [ <secs>s] (<k>/<n>) <binary> <name>`; a skip has a blank time and a ruled counter.
/// The counter is required: a failing test's captured output sits among these lines.
fn test_line(line: &str) -> Option<TestLine> {
    if quoted(line) {
        return None;
    }
    let (status, rest) = line.trim_start().split_once(' ')?;
    let outcome = outcome_of_status(status)?;
    let rest = after_leak(rest);
    let (time, rest) = rest.strip_prefix('[')?.split_once(']')?;
    let secs = match time.trim() {
        "" if outcome == Outcome::Skipped => 0.0,
        t => t.strip_suffix('s')?.trim().parse().ok()?,
    };
    let (_, rest) = rest.trim_start().strip_prefix('(')?.split_once(')')?;
    let (binary, name) = rest.trim().split_once(' ')?;
    Some(TestLine {
        binary: binary.to_string(),
        name: name.trim().to_string(),
        outcome,
        secs,
    })
}

/// The one reader of nextest's per-test lines: those before the first `Summary [` of one run, so
/// the reds the end of the log repeats are not counted twice.
pub fn results(log: &str) -> Vec<TestLine> {
    log.lines()
        .take_while(|l| summary_rest(l).is_none())
        .filter_map(test_line)
        .collect()
}

fn summary_rest(line: &str) -> Option<&str> {
    line.trim_start()
        .strip_prefix("Summary [")
        .filter(|_| !quoted(line))
}

/// The test name of a nextest red status line: `FAIL|TIMEOUT|SIG*|LEAK-FAIL|EXEC-FAIL [ <secs>]
/// (<k>/<n>) <binary> <name>`, the status optionally followed by `+ LEAK`.
pub fn nextest_red(l: &str) -> Option<&str> {
    nextest_red_in(l).map(|(_, name)| name)
}

/// [`nextest_red`] with the binary id ahead of the name.
pub fn nextest_red_in(l: &str) -> Option<(&str, &str)> {
    if quoted(l) {
        return None;
    }
    let (status, rest) = l.trim().split_once(' ')?;
    if !matches!(status, "FAIL" | "TIMEOUT" | "LEAK-FAIL" | "EXEC-FAIL")
        && !status.starts_with("SIG")
    {
        return None;
    }
    let after = after_leak(rest)
        .strip_prefix('[')?
        .split_once(']')?
        .1
        .trim_start();
    let after = match after.strip_prefix('(') {
        Some(counter) => counter.split_once(')')?.1,
        None => after,
    };
    let mut words = after.split_whitespace();
    let (binary, name) = (words.next()?, words.next()?);
    words.next().is_none().then_some((binary, name))
}

/// Whether `l` is one of nextest's per-test status lines, of any status.
pub fn nextest_status(l: &str) -> bool {
    if quoted(l) {
        return false;
    }
    let Some((status, rest)) = l.trim_start().split_once(' ') else {
        return false;
    };
    !status.is_empty()
        && status.chars().all(|c| c.is_ascii_uppercase() || c == '-')
        && after_leak(rest).starts_with('[')
        && rest.contains(']')
}

/// The hang guard on each compile a check runs: testenv's and `work test`'s.
pub const COMPILE_HANG_KEY: &str = "SPIRA_TESTENV_BUILD_HANG_SECS";

/// The longest a mender's whole-crate check holds its mending deadline off.
pub const CHECK_HOLD_KEY: &str = "SPIRA_MENDER_CHECK_HOLD_SECS";

/// The workspace package whose binary nextest runs around every test.
pub const WRAPPER_PACKAGE: &str = "spira-config";

/// The member that declares the dependency features any selection can resolve (`unify/README.md`):
/// a unit cargo call that selects it resolves the same features whatever else it selects.
pub const UNIFIER_PACKAGE: &str = "spira-unify";

/// The wrapper's binary within [`WRAPPER_PACKAGE`].
pub const WRAPPER_BIN: &str = "stall-capture";

/// What the `stall-capture` wrapper starts each line it prints with.
pub const STALL_CAPTURE_TAG: &str = "stall-capture:";

/// The capture lines nextest printed under `test`'s `TIMEOUT` status line, in order and one per
/// line; `None` when `test` has no `TIMEOUT` line or its output carries none.
pub fn stall_capture(log: &str, test: &str) -> Option<String> {
    let mut lines = log
        .lines()
        .skip_while(|l| !(l.trim_start().starts_with("TIMEOUT ") && nextest_red(l) == Some(test)));
    lines.next()?;
    let kept: Vec<&str> = lines
        .take_while(|l| !nextest_status(l))
        .map(str::trim)
        .filter(|l| l.starts_with(STALL_CAPTURE_TAG))
        .collect();
    (!kept.is_empty()).then(|| kept.join("\n"))
}

/// The timings of one run: its [`results`] and its first `Summary [` line.
pub fn timings(log: &str) -> UnitTimings {
    let mut seen: Vec<(String, f64)> = results(log)
        .into_iter()
        .filter(|t| t.outcome != Outcome::Skipped)
        .map(|t| (format!("{} {}", t.binary, t.name), t.secs))
        .collect();
    let summary = log.lines().find_map(summary_rest);
    let summarized = summary.is_some();
    let run_secs = summary
        .and_then(|r| r.split_once("s]")?.0.trim().parse().ok())
        .unwrap_or(0.0);
    let tests: Option<u64> =
        summary.and_then(|r| r.split_once(']')?.1.split_whitespace().next()?.parse().ok());
    let tests = tests.unwrap_or(seen.len() as u64);
    seen.sort_by(|a, b| b.1.total_cmp(&a.1));
    seen.truncate(SLOWEST);
    UnitTimings {
        tests,
        summarized,
        run_secs,
        slowest: seen,
    }
}

impl UnitTimings {
    /// `<binary>/<test>:<secs>,…`, slowest first, one token so a log line stays splittable; `-` when empty.
    pub fn slowest_field(&self) -> String {
        if self.slowest.is_empty() {
            return "-".into();
        }
        let f: Vec<String> = self
            .slowest
            .iter()
            .map(|(n, s)| format!("{}:{s}", n.replace(' ', "/")))
            .collect();
        f.join(",")
    }
}

impl UnitTimings {
    /// The record field: [`Self::slowest_field`], or empty when no test was timed.
    pub fn slowest_record(&self) -> String {
        if self.slowest.is_empty() {
            String::new()
        } else {
            self.slowest_field()
        }
    }
}

/// A tier's file form: the VM's seconds, a `load1 <value>` line, then the log lines [`unit_tier_timing_lines!`] matches.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UnitFile {
    pub build_secs: u64,
    pub run_secs: u64,
    /// The VM's one-minute load at the tier's end, when it wrote one.
    pub load1: Option<f64>,
    pub timings: UnitTimings,
}

pub fn render(build_secs: u64, run_secs: u64, lines: &str) -> String {
    format!("unit_build_secs {build_secs}\nunit_secs {run_secs}\n{lines}")
}

pub fn parse(text: &str) -> Option<UnitFile> {
    let mut it = text.splitn(3, '\n');
    let build_secs = it
        .next()?
        .strip_prefix("unit_build_secs ")?
        .trim()
        .parse()
        .ok()?;
    let run_secs = it.next()?.strip_prefix("unit_secs ")?.trim().parse().ok()?;
    let rest = it.next().unwrap_or("");
    let load1 = rest
        .lines()
        .find_map(|l| l.strip_prefix("load1 ")?.trim().parse().ok());
    Some(UnitFile {
        build_secs,
        run_secs,
        load1,
        timings: timings(rest),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAKED_RED: &str =
        " FAIL + LEAK [   0.293s] ( 1842/13909) cockpit-ops layout::tests::x::tb5r7nd";

    #[test_id(tqzdwx8)]
    #[test]
    fn a_red_that_also_leaked_is_a_red_status_line() {
        assert_eq!(
            nextest_red_in(LEAKED_RED.trim_start()),
            Some(("cockpit-ops", "layout::tests::x::tb5r7nd"))
        );
        assert!(nextest_status(LEAKED_RED));
        assert_eq!(nextest_red_in("LEAK [   0.1s] ( 1/2) a b"), None);
    }

    #[test_id(t600v50)]
    #[test]
    fn the_timing_grep_matches_a_red_that_also_leaked() {
        let log: String = [
            LEAKED_RED,
            "noise",
            "     Summary [  28.690s] 13909 tests run: 1 failed",
        ]
        .join("\n");
        let mut grep = std::process::Command::new("grep")
            .args(["-E", unit_tier_timing_lines!()])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut grep.stdin.take().unwrap(), log.as_bytes()).unwrap();
        let kept = String::from_utf8(grep.wait_with_output().unwrap().stdout).unwrap();
        assert_eq!(kept.lines().count(), 2, "{kept}");
        assert!(timings(&kept)
            .slowest
            .iter()
            .any(|(n, _)| n == "cockpit-ops layout::tests::x::tb5r7nd"));
    }

    const TEST_ROW: &str = "disabled\ttest:t0aaaaa\tsp-x\t-\n";

    #[test_id(tq0hr1m)]
    #[test]
    fn a_test_id_row_parses_and_test_rows_returns_its_bead() {
        let d = DenyList::parse(TEST_ROW).unwrap();
        assert_eq!(d.test_rows(), vec![("disabled", "t0aaaaa", "sp-x")]);
    }

    #[test_id(ty6n2di)]
    #[test]
    fn a_malformed_test_id_row_is_refused_by_line_number() {
        let e = DenyList::parse(&format!("{TEST_ROW}quarantined\ttest:T0\tsp-x\t-\n")).unwrap_err();
        assert!(e.starts_with("deny list line 2:"), "{e}");
    }

    #[test_id(tv80b70)]
    #[test]
    fn a_test_id_row_reaches_the_filter_and_a_unit_row_is_refused() {
        let d = DenyList::parse(TEST_ROW).unwrap();
        assert_eq!(d.nextest_filter().unwrap(), "not (test(/::t0aaaaa$/))");
        let e =
            DenyList::parse(&format!("{TEST_ROW}disabled\tunit:a b::c\tsp-1\t-\n")).unwrap_err();
        assert!(e.starts_with("deny list line 2:"), "{e}");
    }

    #[test_id(t2te7i8)]
    #[test]
    fn each_macro_gives_the_words_of_its_fn() {
        assert_eq!(
            unit_tier_build!("u", "--workspace"),
            build_words(Some("u"), "--workspace")
        );
        assert_eq!(
            unit_tier_unit!("C", "u", "--workspace"),
            unit_words("C", Some("u"), "--workspace", None)
        );
        assert_eq!(
            unit_tier_integration!("C", "u", "--workspace"),
            integration_words("C", Some("u"), "--workspace", None)
        );
    }

    #[test_id(t8ko1oz)]
    #[test]
    fn the_integration_tier_runs_under_nextest_with_the_configured_config() {
        let w = integration_words("C", Some("unittest"), "--workspace", None);
        assert!(w.starts_with("nextest run --config-file C "), "{w}");
        assert!(
            w.ends_with("--tests -E 'kind(test)'") && !w.contains("--skip"),
            "{w}"
        );
    }

    #[test_id(tcgqu2x)]
    #[test]
    fn the_wrapper_build_macro_and_function_give_the_same_words() {
        assert_eq!(
            wrapper_build_words(Some("unittest")),
            unit_tier_wrapper_build!("unittest")
        );
    }

    #[test_id(ts5rb7x)]
    #[test]
    fn the_printf_format_prints_the_config_text() {
        let fmt = unit_tier_config_printf!()
            .replace("\\n", "\n")
            .replacen("%s", "7", 1)
            .replacen("%s", "9", 1);
        let tail = ["unittest", "7", "3", "unittest", "11", "4", "11", "12"]
            .iter()
            .fold(
                unit_tier_config_integration_printf!().replace("\\n", "\n"),
                |t, a| t.replacen("%s", a, 1),
            );
        assert_eq!(
            unit_tier_backstop_factor!(),
            BACKSTOP_FACTOR.to_string(),
            "the round's shell and the gate multiply by the same factor"
        );
        assert_eq!(
            fmt + &tail,
            nextest_config((7, 3), (11, 4), &DenyList::default(), "unittest")
        );
    }

    #[test_id(t0kbn9s)]
    #[test]
    fn a_timed_out_tests_capture_is_the_stall_capture_lines_under_its_own_status_line_alone() {
        let log = "     TIMEOUT [   2.0s] (1/2) tiny t::a\n  stderr ───\n    stall-capture: wchan: thread 7 a: pipe_read\n    stall-capture: io: rchar: 5\n    other output\n        PASS [   0.1s] (2/2) tiny t::b\n    stall-capture: wchan: not b's\n     TIMEOUT [   2.0s] (1/2) tiny t::a\n";
        assert_eq!(
            stall_capture(log, "t::a").as_deref(),
            Some("stall-capture: wchan: thread 7 a: pipe_read\nstall-capture: io: rchar: 5")
        );
        assert_eq!(stall_capture(log, "t::b"), None, "a pass has none");
        assert_eq!(
            stall_capture(
                "     TIMEOUT [   2.0s] (1/1) tiny t::a\n    plain output\n",
                "t::a"
            ),
            None,
            "no capture, no block"
        );
    }

    #[test_id(titdlb1)]
    #[test]
    fn a_log_quoted_in_a_tests_output_gives_no_result_and_ends_no_run() {
        let log = "        FAIL [   0.010s] (1/2) fx t::outer\n         TIMEOUT [   2.000s] (1/1) tiny t::hangs\n         Summary [   2.000s] 1 test run\n        PASS [   0.010s] (2/2) fx t::late\n     Summary [   3.000s] 2 tests run\n";
        assert_eq!(
            results(log).into_iter().map(|t| t.name).collect::<Vec<_>>(),
            ["t::outer", "t::late"]
        );
        assert_eq!(timings(log).tests, 2);
    }

    #[test_id(tew858t)]
    #[test]
    fn a_workspace_with_no_wrapper_gets_a_config_that_names_none() {
        let c = nextest_config_wrapping((7, 3), (11, 4), &DenyList::default(), None);
        assert!(
            !c.contains("run-wrapper") && !c.contains("stall-capture"),
            "{c}"
        );
        assert!(
            c.ends_with("slow-timeout = { period = \"11s\", terminate-after = 4 }\n"),
            "{c}"
        );
    }

    const TWO: &str = "# test-registry deny-list at=1 rows=2\ndisabled\ttest:t0aaaaa\tsp-1\t-\nquarantined\ttest:t0bbbbb\tsp-2\t5\n";

    #[test_id(ty3yp8p)]
    #[test]
    fn an_empty_deny_list_composes_no_filter_and_todays_config() {
        let d = DenyList::default();
        assert_eq!(d.nextest_filter(), None);
        assert_eq!(nextest_config((7, 3), (11, 4), &d, "unittest"), "experimental = [\"wrapper-scripts\"]\n[profile.default]\nslow-timeout = { period = \"7s\", terminate-after = 9 }\nstatus-level = \"skip\"\n[scripts.wrapper.stall-capture]\ncommand = { command-line = \"unittest/stall-capture 7 3\", relative-to = \"target\" }\n[scripts.wrapper.stall-capture-tests]\ncommand = { command-line = \"unittest/stall-capture 11 4\", relative-to = \"target\" }\n[[profile.default.scripts]]\nfilter = \"not kind(test)\"\nrun-wrapper = \"stall-capture\"\n[[profile.default.scripts]]\nfilter = \"kind(test)\"\nrun-wrapper = \"stall-capture-tests\"\n[[profile.default.overrides]]\nfilter = \"kind(test)\"\nslow-timeout = { period = \"11s\", terminate-after = 12 }\n");
        assert_eq!(
            DenyList::parse("# test-registry deny-list at=1 rows=0\n").unwrap(),
            d
        );
    }

    #[test_id(tzb1b4a)]
    #[test]
    fn two_test_rows_of_either_state_give_the_exact_filter_expression() {
        let d = DenyList::parse(TWO).unwrap();
        assert_eq!(
            d.nextest_filter().unwrap(),
            "not (test(/::t0aaaaa$/) | test(/::t0bbbbb$/))"
        );
        assert!(nextest_config((7, 3), (11, 4), &d, "unittest").contains("status-level = \"skip\"\ndefault-filter = \"not (test(/::t0aaaaa$/) | test(/::t0bbbbb$/))\"\n[scripts.wrapper.stall-capture]\n"));
        assert_eq!(
            DenyList::parse(&d.render()).unwrap().render(),
            d.render(),
            "render keeps state and test, not the bead"
        );
    }

    #[test_id(trfvnun)]
    #[test]
    fn suite_rows_do_not_reach_the_filter() {
        let d = DenyList::parse("disabled\ttest:t0ccccc\t-\t-\ndisabled\tsuite:test-a.sh\t-\t-\n")
            .unwrap();
        assert_eq!(d.suites(), [("test-a.sh", "disabled")]);
    }

    #[test_id(tiptmp9)]
    #[test]
    fn a_malformed_deny_list_line_is_refused_by_its_number() {
        for (text, line) in [
            ("disabled\tsuite:a\t-\t-\nbroken\n", "line 2"),
            ("\n\nfrozen\tsuite:a\t-\t-\n", "line 3"),
            ("disabled\tunit:nopath\t-\t-\n", "line 1"),
            ("disabled\ttest:T0\t-\t-\n", "line 1"),
            ("disabled\tfoo:a b\t-\t-\n", "line 1"),
            (
                "disabled\tintegration:p x;touch$IFS/tmp/y\t-\t-\n",
                "line 1",
            ),
            (
                "disabled\ttest:t0aaaaa\t-\t-\nquarantined\tunit:a t::x)|(y\t-\t-\n",
                "line 2",
            ),
            ("disabled\tsuite:a$(id)\t-\t-\n", "line 1"),
        ] {
            let e = DenyList::parse(text).unwrap_err();
            assert!(e.contains(line), "{e}");
        }
    }

    #[test_id(ttooqj0)]
    #[test]
    fn the_default_profile_names_no_profile_and_is_one_shot_under_dev() {
        for w in [
            build_words(None, "-p a"),
            unit_words("C", None, "-p a", None),
            integration_words("C", None, "-p a", None),
        ] {
            assert!(
                !w.contains("--profile") && !w.contains("--cargo-profile"),
                "{w}"
            );
            assert!(
                w.contains("--features integration --config profile.dev.incremental=false -p a"),
                "{w}"
            );
        }
    }

    #[test_id(tafjah0)]
    #[test]
    fn no_word_names_a_thread_count() {
        for w in [
            build_words(None, "-p a"),
            unit_words("C", None, "-p a", None),
            integration_words("C", None, "-p a", None),
        ] {
            assert!(!w.contains("-j") && !w.contains("test-threads"), "{w}");
        }
    }

    fn nextest_log() -> String {
        let mut l = String::from("    Starting 12 tests across 2 binaries\n");
        let rows = [
            ("PASS", 0.007, "a t1"),
            ("PASS", 3.5, "a t2"),
            ("FAIL", 1.25, "a t3"),
            ("PASS", 9.0, "b t4"),
            ("TIMEOUT", 60.0, "b t5"),
            ("PASS", 0.5, "b t6"),
            ("PASS", 2.0, "b t7"),
            ("PASS", 3.5, "b t8"),
            ("PASS", 4.0, "b t9"),
            ("PASS", 5.0, "b t10"),
            ("PASS", 6.0, "b t11"),
            ("PASS", 0.001, "b t12"),
        ];
        for (i, (st, s, n)) in rows.iter().enumerate() {
            l.push_str(&format!("{st:>12} [{s:>8.3}s] ({:>2}/12) {n}\n", i + 1));
        }
        l.push_str("     SLOW [>120.000s] ( 5/12) b t5\n------------\n");
        l.push_str(
            "     Summary [  61.000s] 12 tests run: 10 passed, 1 failed, 1 timed out, 0 skipped\n",
        );
        l.push_str(
            "        FAIL [   1.250s] ( 3/12) a t3\n     TIMEOUT [  60.000s] ( 5/12) b t5\n",
        );
        l
    }

    #[test_id(tdso2vl)]
    #[test]
    fn timings_read_the_count_from_the_summary_and_keep_the_ten_slowest_once() {
        let t = timings(&nextest_log());
        assert_eq!(t.tests, 12);
        let names: Vec<&str> = t.slowest.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            ["b t5", "b t4", "b t11", "b t10", "b t9", "a t2", "b t8", "b t7", "a t3", "b t6"]
        );
        assert_eq!(t.slowest[0].1, 60.0);
    }

    #[test_id(tzxicbs)]
    #[test]
    fn timings_say_whether_nextest_printed_its_summary() {
        assert!(!timings("").summarized);
        assert!(!timings("bwrap: execvp cargo: No such file or directory\n").summarized);
        let t = timings("     Summary [   1.000s] 3 tests run: 3 passed, 0 skipped\n");
        assert_eq!(t.run_secs, 1.0);
        assert!(t.summarized);
        assert_eq!(t.tests, 3);
    }

    #[test_id(t1lgkfk)]
    #[test]
    fn timings_of_a_log_with_no_tests_are_empty() {
        assert_eq!(
            timings("error: could not compile\n"),
            UnitTimings::default()
        );
    }

    #[test_id(t3vj6ui)]
    #[test]
    fn the_file_form_round_trips_and_leaves_the_parse_to_timings() {
        let lines: String = nextest_log()
            .lines()
            .filter(|l| l.contains("] (") || l.contains("Summary ["))
            .map(|l| format!("{l}\n"))
            .collect();
        let text = render(12, 61, &lines);
        let f = parse(&text).unwrap();
        assert_eq!((f.build_secs, f.run_secs), (12, 61));
        assert_eq!(f.timings, timings(&nextest_log()));
        assert_eq!(parse("garbage"), None);
    }

    #[test_id(trp5yq4)]
    #[test]
    fn a_load1_line_is_read_and_leaves_the_seconds_and_timings_as_before() {
        let lines: String = nextest_log()
            .lines()
            .filter(|l| l.contains("] (") || l.contains("Summary ["))
            .map(|l| format!("{l}\n"))
            .collect();
        let plain = parse(&render(12, 61, &lines)).unwrap();
        let loaded = parse(&render(12, 61, &format!("load1 3.25\n{lines}"))).unwrap();
        assert_eq!((plain.load1, loaded.load1), (None, Some(3.25)));
        assert_eq!(
            (loaded.build_secs, loaded.run_secs, loaded.timings),
            (plain.build_secs, plain.run_secs, plain.timings)
        );
    }

    #[test_id(tkrzhxj)]
    #[test]
    fn the_slowest_field_is_name_colon_secs_joined_by_commas() {
        let t = UnitTimings {
            tests: 2,
            summarized: true,
            run_secs: 0.0,
            slowest: vec![("a t1".into(), 1.5), ("b t2".into(), 0.25)],
        };
        assert_eq!(t.slowest_field(), "a/t1:1.5,b/t2:0.25");
        assert_eq!(UnitTimings::default().slowest_field(), "-");
    }

    #[test_id(thvwsyg)]
    #[test]
    fn results_yield_one_line_per_test_with_its_outcome_crate_and_id() {
        use spira_otel::testresult::Outcome;
        let log = "    Starting 5 tests across 3 binaries\n\
        PASS [   0.011s] (    1/5) builder candidates::tests::a_session_is_selected::ttepqi5\n\
        FAIL [   1.250s] (    2/5) gate::spira_scripts a::b::t0aaaaa\n\
     TIMEOUT [  60.000s] (    3/5) queue c::no_id_here\n\
     SIGSEGV [   0.500s] (    4/5) spira-config::bin/spira-config d::tests::T0AAAAA\n\
        SKIP [         ] (───────) queue e::t0bbbbb\n\
        SLOW [> 60.000s] (───────) queue c::no_id_here\n\
     Summary [  61.000s] 5 tests run: 1 passed, 2 failed, 1 timed out, 1 skipped\n\
        FAIL [   1.250s] (    2/5) gate::spira_scripts a::b::t0aaaaa\n\
     SIGSEGV [   0.500s] (    4/5) spira-config::bin/spira-config d::tests::T0AAAAA\n";
        let got: Vec<(String, String, String, Outcome, f64)> = results(log)
            .iter()
            .map(|l| {
                (
                    l.crate_name().to_string(),
                    l.test_id().to_string(),
                    l.name.clone(),
                    l.outcome,
                    l.secs,
                )
            })
            .collect();
        let row =
            |c: &str, id: &str, n: &str, o, s| (c.to_string(), id.to_string(), n.to_string(), o, s);
        assert_eq!(
            got,
            vec![
                row(
                    "builder",
                    "ttepqi5",
                    "candidates::tests::a_session_is_selected::ttepqi5",
                    Outcome::Pass,
                    0.011
                ),
                row("gate", "t0aaaaa", "a::b::t0aaaaa", Outcome::Fail, 1.25),
                row("queue", "", "c::no_id_here", Outcome::Timeout, 60.0),
                row("spira-config", "", "d::tests::T0AAAAA", Outcome::Fail, 0.5),
                row("queue", "t0bbbbb", "e::t0bbbbb", Outcome::Skipped, 0.0),
            ]
        );
        assert_eq!(results(log)[1].binary, "gate::spira_scripts");
        assert_eq!(timings(log).slowest.len(), 4, "a skip is not timed");
    }

    #[test_id(tsvrvc1)]
    #[test]
    fn results_read_every_terminal_status_nextest_prints_and_no_line_without_its_counter() {
        use spira_otel::testresult::Outcome;
        let log = "        LEAK [   0.100s] (1/5) c a\n\
TIMEOUT-PASS [   0.100s] (2/5) c b\n\
       XFAIL [   0.100s] (3/5) c d\n\
 FAIL + LEAK [   0.100s] (4/5) c e\n\
       ABORT [   0.100s] (5/5) c f\n\
        PASS [   0.100s] printed by a failing test\n";
        let got: Vec<(String, Outcome)> = results(log)
            .into_iter()
            .map(|l| (l.name, l.outcome))
            .collect();
        let want = [
            ("a", Outcome::Pass),
            ("b", Outcome::Pass),
            ("d", Outcome::Fail),
            ("e", Outcome::Fail),
            ("f", Outcome::Fail),
        ];
        assert_eq!(got, want.map(|(n, o)| (n.to_string(), o)));
    }
}
