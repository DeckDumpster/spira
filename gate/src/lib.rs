//! gate — the certification gate (DESIGN.md). The branch is judged merged onto its landing
//! ref; a conflict is resolved by the round's rules and judged, and only an unresolvable one is
//! red (FAIL reason=no-rebase), never NO_VERDICT.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
pub mod buildtiming;
pub mod cert;
pub mod cgroup;
pub mod compile_meter;
pub mod check_crates;
pub mod compose;
pub mod def;
pub mod engine;
pub mod fence;
pub mod fixture;
pub mod grafana_log;
pub mod judge;
pub mod flip;
pub mod forced;
pub mod fencecache;
pub mod fences;
pub mod lint_run;
pub mod redcache;
pub mod stall;
pub mod key;
pub mod machine;
pub mod own;
pub mod parse;
pub mod publish;
pub mod stopped;
pub mod section;
pub mod spawn_tally;
pub mod ports;
pub mod real;
pub mod target;
pub mod tier;
pub mod unitrecord;
pub mod telemetry;
pub mod testevents;
pub mod toolkey;
pub mod warm;

pub const USAGE: &str = "usage:
  gate [--home <spira-dir>] [--release-bins] <branch> [repo-name]   judge a branch merged onto its landing ref
  gate [--home <spira-dir>] --definition [--json] [repo-name]     print the landing ref's gate command (--json: land, source, build tier)
  gate fences --tree <dir> [--bin-dir <dir>]                       run a round's fences on a tree
  gate fixture-config --tree <dir> [--base <rev>]
  gate spawn-tally --tree <dir> --base <rev>                       refuse an uncounted program start
  gate grafana-log < log                                           read a started Grafana's log: 0 provisioned, 1 refused, 3 unfinished
  gate check-crates [--repo <path>] < changed-paths                the packages cargo check must cover
  gate lint-run --tree <dir> --base <ref> [--bead <id>]             run the tree's lint step before a submit
  gate fence-run <name> --repo <root> --tip <sha> --base <ref>     run one fence
  gate status <bead>                                               print a gate run's record
  gate cancel <bead> [--why <text>]                                ask a gate run to stop
  gate -h | --help                                                 print this and do nothing else
";

/// Leading position only: after another word, a help flag belongs to that form.
pub fn asks_help(argv: &[String]) -> bool {
    matches!(argv.first().map(String::as_str), Some("-h" | "--help"))
}

#[cfg(test)]
mod tests;
