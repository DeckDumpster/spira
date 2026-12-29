//! gate — the certification gate (DESIGN.md). The branch is judged merged onto its landing
//! ref; a conflict is resolved by the round's rules and judged, and only an unresolvable one is
//! red (FAIL reason=no-rebase), never NO_VERDICT.

#[cfg(test)]
#[macro_use]
extern crate spira_test_id;
/// The transcript line naming the landing-ref commit the gate merged the branch onto.
pub const BASE_LINE: &str = "gate: BASE=";
/// The line naming when the run that judged the verdict started, epoch seconds.
pub const STARTED_LINE: &str = "gate: STARTED=";

pub mod alert_drill;
pub mod buildtiming;
pub mod cert;
pub mod cgroup;
pub mod check_crates;
pub mod compile_meter;
pub mod compose;
pub mod def;
pub mod engine;
pub mod fence;
pub mod fencecache;
pub mod fences;
pub mod fixture;
pub mod flip;
pub mod forced;
pub mod grafana_log;
pub mod handoff;
pub mod judge;
pub mod key;
#[cfg(test)]
mod lc_fixture;
pub mod lint_run;
pub mod machine;
pub mod own;
pub mod parse;
pub mod ports;
pub mod publish;
pub mod real;
pub mod rebuilt;
pub mod recording;
pub mod redcache;
pub mod run_guard;
pub mod section;
pub mod spawn_tally;
pub mod stall;
pub mod stopped;
pub mod target;
pub mod telemetry;
pub mod test_review;
pub mod testenv_image;
pub mod testevents;
pub mod tier;
pub mod toolkey;
pub mod unitrecord;
pub mod units;
pub mod warm;

pub const USAGE: &str = "usage:
  gate [--home <spira-dir>] [--release-bins] <branch> [repo-name]   judge a branch merged onto its landing ref
  gate [--home <spira-dir>] --definition [--json] [repo-name]     print the landing ref's gate command (--json: land, source, build tier)
  gate [--home <spira-dir>] prebuild [repo-name]                   after a landing: build the landing ref for the next gates
  gate fences --tree <dir> [--bin-dir <dir>]                       run a round's fences on a tree
  gate fixture-config --tree <dir> [--base <rev>]
  gate spawn-tally --tree <dir> (--base <rev> | --all)             refuse an uncounted program start
  gate testenv-image --tree <dir> --base <rev>                      get the testenv image of a tree that changes its inputs
  gate alert-routes --provisioning <dir> --routes <dir> --out <dir>   write the provisioning with its notification policies assembled
  gate alert-drill --tree <dir> (--base <rev> | --force) ... -- <client>   fire each changed alert rule from its drill
  gate run-guard watch|client ...   remove a run's containers when the run's process ends
  gate grafana-log [--follow <copy>] < log                         read a started Grafana's log: 0 provisioned, 1 refused, 3 unfinished
  gate check-crates [--repo <path>] < changed-paths                the packages cargo check must cover
  gate lint-run --tree <dir> --base <ref> [--bead <id>]             run the tree's lint step before a submit
  gate fence-run <name> --repo <root> --tip <sha> --base <ref> [--left-to-gate]   run one fence
  gate test-review <item>...                                       review the tests of each named item; changes nothing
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
