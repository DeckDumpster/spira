//! Why a kept build directory compiled anyway: cargo's own `Dirty <package>: <reason>` lines,
//! which it prints only when verbose, grouped by reason.

use crate::compose::SUBSTEP_MARK;
use std::collections::{BTreeMap, BTreeSet};

/// Set on a compile phase so cargo says why it rebuilds.
pub const VERBOSE: (&str, &str) = ("CARGO_TERM_VERBOSE", "true");

/// [`VERBOSE`] for a test command: a flag of nextest's, since the sandbox hands `CARGO_*`
/// variables on to the tests themselves.
pub const VERBOSE_TESTS: &str = " --cargo-verbose";

/// The line a fence step that compiles prints: `gate-compile <step> secs=<n> units=<groups>`.
pub const MARK: &str = "gate-compile";

/// Cargo prints no reason for a unit it has no earlier build of, which is what another feature
/// set or other flags make.
const NO_REASON: &str = "cargo_named_no_reason";

const NO_UNITS: &str = "cargo_named_no_unit";

/// The rebuild explanations of one trial. Off until `over` is set, which only a kept build
/// directory does.
#[derive(Debug, Default)]
pub struct Rebuilt {
    /// A compile longer than this many seconds is explained.
    pub over: Option<u64>,
    /// (phase, `<secs>s;<groups>`), in the order they ran.
    found: Vec<(String, String)>,
}

impl Rebuilt {
    pub fn on(&self) -> bool {
        self.over.is_some()
    }

    fn add(&mut self, phase: String, secs: u64, groups: &str) {
        if self.over.is_some_and(|o| secs > o) {
            self.found.push((phase, format!("{secs}s;{groups}")));
        }
    }

    /// Reads one verbose cargo phase and answers its output as a quiet one would print it.
    pub fn phase(&mut self, phase: String, secs: u64, output: &str) -> String {
        self.add(phase, secs, &groups(output));
        quiet(output)
    }

    /// A test phase already judged a recompile, so `over` does not apply to it.
    pub fn test(&mut self, secs: u64, compile: &str) {
        self.found
            .push(("test".into(), format!("{secs}s;{}", groups(compile))));
    }

    /// Reads the [`MARK`] lines of the fence steps in `output`.
    pub fn fences(&mut self, prefix: &str, output: &str) {
        for line in output.lines() {
            let mut w = line.split_whitespace();
            if w.next() != Some(MARK) {
                continue;
            }
            let step = w.next();
            let secs = w.next().and_then(|s| s.strip_prefix("secs=")?.parse().ok());
            let units = w.next().and_then(|u| u.strip_prefix("units="));
            if let (Some(step), Some(secs), Some(units)) = (step, secs, units) {
                self.add(format!("{prefix}{step}"), secs, units);
            }
        }
    }

    /// ` rebuilt_<phase>=<secs>s;<reason>=<package>,…;…`, one token per phase, a phase that ran
    /// again numbered.
    pub fn suffix(&self) -> String {
        let mut seen: BTreeMap<&str, u64> = BTreeMap::new();
        let mut out = String::new();
        for (phase, value) in &self.found {
            let n = seen.entry(phase).or_default();
            *n += 1;
            let nth = match *n {
                1 => String::new(),
                n => format!("_{n}"),
            };
            out.push_str(&format!(" rebuilt_{phase}{nth}={value}"));
        }
        out
    }
}

/// `Dirty <name> v<version>[ (<source>)]: <reason>` as (name, reason).
fn dirty(line: &str) -> Option<(&str, String)> {
    let rest = line.trim_start().strip_prefix("Dirty ")?;
    let (name, rest) = rest.split_once(' ')?;
    let (version, rest) = rest.split_once(' ')?;
    // A registry package has no source, and its reason may hold parentheses of its own.
    let reason = match version.ends_with(':') {
        true => rest,
        false => rest.split_once("): ")?.1,
    };
    // Cargo's timestamps differ per unit, which would keep one reason from grouping.
    let reason = [" has changed", " was rebuilt"]
        .iter()
        .find_map(|said| {
            let (what, _) = reason.split_once(&format!("{said} ("))?;
            Some(format!("{what}{said}"))
        })
        .unwrap_or_else(|| reason.to_string());
    let token = reason
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .replace([';', '='], ":");
    Some((name, token))
}

fn compiling(line: &str) -> Option<&str> {
    let l = line.trim_start();
    let rest = l
        .strip_prefix("Compiling ")
        .or_else(|| l.strip_prefix("Checking "))?;
    let mut w = rest.split_whitespace();
    let name = w.next()?;
    w.next()?.starts_with('v').then_some(name)
}

/// `<reason>=<package>,…;…` of every package a verbose cargo run said it rebuilt.
pub fn groups(output: &str) -> String {
    let mut by_reason: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    let mut explained = BTreeSet::new();
    for (name, reason) in output.lines().filter_map(dirty) {
        explained.insert(name);
        by_reason.entry(reason).or_default().insert(name);
    }
    for name in output.lines().filter_map(compiling) {
        if !explained.contains(name) {
            by_reason
                .entry(NO_REASON.to_string())
                .or_default()
                .insert(name);
        }
    }
    if by_reason.is_empty() {
        return NO_UNITS.to_string();
    }
    by_reason
        .into_iter()
        .map(|(r, p)| format!("{r}={}", p.into_iter().collect::<Vec<_>>().join(",")))
        .collect::<Vec<_>>()
        .join(";")
}

/// Drops the lines only a verbose cargo prints: a command line per unit would bury a red.
pub fn quiet(output: &str) -> String {
    output
        .split_inclusive('\n')
        .filter(|l| !verbose_only(l))
        .collect()
}

fn verbose_only(line: &str) -> bool {
    let l = line.trim_start();
    ["Running `", "Fresh ", "Dirty "]
        .iter()
        .any(|p| l.starts_with(p))
}

/// A verbose test phase as (cargo's compile lines of every tier, the output a quiet one would
/// print). A tier's compile ends at cargo's `Finished` line; what follows is the tests' own
/// words, which are neither read for reasons nor dropped.
pub fn test_output(output: &str) -> (String, String) {
    let (mut cargo, mut kept) = (String::new(), String::new());
    let mut compiles = true;
    for l in output.split_inclusive('\n') {
        if compiles {
            cargo.push_str(l);
        }
        if !(compiles && verbose_only(l)) {
            kept.push_str(l);
        }
        if l.starts_with(SUBSTEP_MARK) {
            compiles = true;
        } else if l.trim_start().starts_with("Finished `") {
            compiles = false;
        }
    }
    (cargo, kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VERBOSE_RUN: &str = "       Fresh serde v1.0.0
       Dirty a v0.1.0 (/t/a): the file `a/src/lib.rs` has changed (1796.4s, 1s after last build at 1795.0s)
   Compiling a v0.1.0 (/t/a)
     Running `rustc --crate-name a`
       Dirty b v0.1.0 (/t/b): the dependency `a` was rebuilt
    Checking b v0.1.0 (/t/b)
       Dirty libc v0.2.0: the environment variable CC changed
       Dirty serde v1.0.0: the dependency `a` was rebuilt (1796.4s, 1s after last build at 1795.0s)
   Compiling c v0.1.0 (/t/c)
   Compiling d v0.1.0 (/t/d)
    Finished `dev` profile in 70s
";

    #[test_id(tcjfpy6)]
    #[test]
    fn packages_are_grouped_under_cargos_own_reason_for_each() {
        assert_eq!(
            groups(VERBOSE_RUN),
            "cargo_named_no_reason=c,d;the_dependency_`a`_was_rebuilt=b,serde;\
             the_environment_variable_CC_changed=libc;the_file_`a/src/lib.rs`_has_changed=a"
        );
        assert_eq!(groups("    Finished\n"), "cargo_named_no_unit");
    }

    #[test_id(tpiy76j)]
    #[test]
    fn the_output_loses_only_what_verbosity_added() {
        let q = quiet(VERBOSE_RUN);
        assert!(!q.contains("Running") && !q.contains("Dirty") && !q.contains("Fresh"));
        assert!(
            q.starts_with("   Compiling a ") && q.ends_with("in 70s\n"),
            "{q}"
        );
    }

    #[test_id(tj2wyxu)]
    #[test]
    fn only_a_compile_past_the_threshold_is_explained_and_a_repeated_phase_is_numbered() {
        let mut r = Rebuilt {
            over: Some(60),
            ..Default::default()
        };
        r.phase("build".into(), 60, VERBOSE_RUN);
        assert_eq!(r.suffix(), "");
        r.phase("build".into(), 61, "");
        r.phase("build".into(), 62, "");
        r.fences(
            "",
            "gate-compile spawn-tally secs=75 units=x=a\ngate-compile q secs=5 units=y=b\n",
        );
        assert_eq!(
            r.suffix(),
            " rebuilt_build=61s;cargo_named_no_unit rebuilt_build_2=62s;cargo_named_no_unit rebuilt_spawn-tally=75s;x=a"
        );
    }

    #[test_id(ta29rj0)]
    #[test]
    fn only_cargos_compile_of_each_tier_is_read_and_quieted() {
        let tier = "       Dirty a v0.1.0 (/t/a): stale\n     Running `rustc`\n    Finished `test` profile\n     Running `said by a test`\n       Dirty t v1.0.0: said by a test\n";
        let second = tier.replace("Dirty a", "Dirty b");
        let out = format!("{tier}gate-substep unit secs=1\n{second}");
        let (cargo, kept) = test_output(&out);
        assert_eq!(groups(&cargo), "stale=a,b");
        assert_eq!(kept.matches("said by a test").count(), 4, "{kept}");
        assert!(
            !kept.contains("`rustc`") && !kept.contains("stale"),
            "{kept}"
        );
    }
}
