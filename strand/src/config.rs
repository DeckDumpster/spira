//! Configuration (DESIGN.md §2.6). `$SPIRA_TOML` is the one source of config (per Ryan
//! 2026-10-05): every registered key below goes through `spira_config::process::cfg`/
//! `cfg_parse`, resolved once per process, no environment override, no Rust-side default
//! atop a declared value. A handful of fields are NOT registered config at all (test-only
//! knobs, per-invocation seams like `SPIRA_SYSTEMCTL`/`SPIRA_CALL`, or process-identity
//! like `BEADS_ACTOR`) — those still come from `Source::env`, exactly as before.

use std::path::PathBuf;

use crate::classify::Vocab;

#[derive(Debug, Clone)]
pub struct Config {
    pub run: Option<PathBuf>,
    pub home: Option<PathBuf>,
    pub vocab: Vocab,
    pub ci_label: String,
    pub scope_label: String,
    pub no_loop_label: String,
    /// `SPIRA_MAX_DWARVES` — Some(0) is the operator's deliberate "no dwarves" (pool-paused).
    pub max_dwarves: Option<u32>,
    pub max_live_dwarves: u32,
    pub throttle_release_at: String,
    /// The spira-claim program: `spira-claim`, by name on the launcher's PATH (sp-gypjk). A
    /// field only so a unit test can hand in a recorder.
    pub claim_bin: String,
    /// The mail program an escalation is sent with: `mail`, by name on the launcher's PATH
    /// (sp-gypjk). A field only so a unit test can hand in a stub.
    pub mail_bin: String,
    pub instance: Option<String>,
    pub labels: Option<String>,
    pub exclude_labels: Option<String>,
    pub strand_grace: i64,
    /// Seconds a diagnosing session has to give its verdict on a stranded item.
    pub diagnosis_deadline_secs: u64,
    /// Whether the plain alert may stand in for a verdict that did not come.
    pub diagnosis_fallback: bool,
    pub systemctl: String,
    pub call: String,
    pub capacity_pause: Option<PathBuf>,
    pub throttle_stamp: Option<PathBuf>,
    pub beads_actor: String,
    /// `SPIRA_INCIDENT_LABEL` (detect_incident_needs_builder, wave 4.29).
    pub incident_label: String,
    /// `SPIRA_GROOM_ASK_LABEL` (detect_livelocked's unmapped-repo category).
    pub groom_ask_label: String,
    /// `SPIRA_HOME_REPO`: where a harness defect is filed.
    pub home_repo: String,
    /// `SPIRA_WORK_CLOSE_TYPES` (detect_landed_but_open / detect_closed_unlanded_states).
    pub work_close_types: String,
    /// `SPIRA_ID_PREFIX` (detect_invalid_closed's tracking-reference regex).
    pub id_prefix: String,
    /// `SPIRA_RUNES` — the roster override onto the runes
    /// scan. Read here, once, so that pure probe logic never reads the environment itself.
    pub runes_override: Option<String>,
}

/// The remaining, NOT-registered lookups `resolve` still makes: a test-only knob, a seam
/// name (`SPIRA_SYSTEMCTL`/`SPIRA_CALL`), or process identity (`BEADS_ACTOR`) — none of
/// these live in `spira/conf.d`, so none of them go through `spira_config::process::cfg`.
pub trait Source {
    fn env(&self, key: &str) -> Option<String>;
}

pub struct Live;

impl Live {
    pub fn load() -> Live {
        Live
    }
}

impl Source for Live {
    fn env(&self, key: &str) -> Option<String> {
        std::env::var(key).ok()
    }
}

#[cfg(any(test, feature = "integration"))]
impl Config {
    /// A unit test's recorder in place of the spira-claim on PATH.
    pub fn with_claim(mut self, claim: &str) -> Config {
        self.claim_bin = claim.into();
        self
    }

    /// A fully-populated baseline `Config` for a test that needs *some* config to drive
    /// OTHER logic (detectors, probe) — never a route for exercising `resolve`'s own config
    /// read, which `spira_config::process::fixture_toml` + `SPIRA_TOML` covers instead (see
    /// `resolve_reads_every_registered_key_from_the_one_toml` below). Field-update syntax
    /// (`Config { field: x, ..Config::test_fixture() }`) tweaks just what a test cares
    /// about, the same way `Config`'s fields were varied through a fake `Source` before (per
    /// Ryan 2026-10-05: one source of config — a fake env/toml can no longer stand in for a
    /// registered key once `resolve` reads it through the process-wide `cfg` door).
    pub fn test_fixture() -> Config {
        Config {
            run: None,
            home: None,
            vocab: Vocab {
                // literal-ok: a test fixture declaring its own label values
                ask: "needs-operator".into(),
                submitted: "spira-submitted".into(),
                queue_wait: "spira-queue-waiting".into(),
                open_children: "spira-open-children".into(),
                poison: "spira-poison".into(),
            },
            // literal-ok: a test fixture declaring its own label values
            ci_label: "awaiting-ci".into(),
            scope_label: String::new(),
            // literal-ok: a test fixture declaring its own label values
            no_loop_label: "no-loop".into(),
            max_dwarves: Some(4),
            max_live_dwarves: 0,
            throttle_release_at: "8".into(),
            claim_bin: "spira-claim".into(),
            mail_bin: "mail".into(),
            instance: Some("prod".into()),
            labels: None,
            exclude_labels: None,
            strand_grace: 900,
            diagnosis_deadline_secs: 600,
            diagnosis_fallback: true,
            systemctl: "systemctl".into(),
            call: "systemd-run".into(),
            capacity_pause: None,
            throttle_stamp: None,
            beads_actor: "harness".into(),
            incident_label: "incident".into(),
            groom_ask_label: "groom-asked".into(),
            home_repo: "home-repo".into(),
            work_close_types: "task bug feature".into(),
            id_prefix: "sp".into(),
            runes_override: None,
        }
    }
}

/// `SPIRA_HOME`, else `$SPIRA_RELEASE/spira` — what every unit carries.
fn home_of(src: &dyn Source) -> Option<PathBuf> {
    let path = |env: &str| src.env(env).filter(|v| !v.is_empty()).map(PathBuf::from);
    path("SPIRA_HOME").or_else(|| path("SPIRA_RELEASE").map(|r| r.join("spira")))
}

impl Config {
    /// Every REGISTERED key (`spira/conf.d`) goes through `spira_config::process::cfg`/
    /// `cfg_parse` — the declared value in `$SPIRA_TOML`, resolved once per process, no
    /// environment override, no literal Rust-side default standing in for an empty
    /// declaration (per Ryan 2026-10-05: one source of config). `Err` here means the config
    /// itself could not be resolved (or named a key `conf.d` does not register) — a named
    /// refusal, propagated to the caller, never a guessed value.
    pub fn resolve(src: &dyn Source) -> Result<Config, String> {
        use spira_config::process::{cfg, cfg_parse};

        let nonempty = |v: String| if v.is_empty() { None } else { Some(v) };
        let path = |env: &str| src.env(env).filter(|v| !v.is_empty()).map(PathBuf::from);
        let str_env = |env: &str, def: &str| {
            src.env(env)
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| def.to_string())
        };

        let max_dwarves_raw = cfg("SPIRA_MAX_DWARVES")?;
        let max_dwarves = if max_dwarves_raw.trim().is_empty() {
            None
        } else {
            Some(max_dwarves_raw.trim().parse::<u32>().map_err(|e| {
                format!("SPIRA_MAX_DWARVES = {max_dwarves_raw:?} in spira.toml does not parse: {e}")
            })?)
        };
        let max_live_raw = cfg("SPIRA_MAX_LIVE_DWARVES")?;
        let max_live_dwarves = if max_live_raw.trim().is_empty() {
            0
        } else {
            max_live_raw.trim().parse::<u32>().map_err(|e| {
                format!(
                    "SPIRA_MAX_LIVE_DWARVES = {max_live_raw:?} in spira.toml does not parse: {e}"
                )
            })?
        };

        Ok(Config {
            run: nonempty(cfg("SPIRA_RUN")?).map(PathBuf::from),
            home: home_of(src),
            vocab: Vocab {
                ask: cfg("SPIRA_ASK_LABEL")?,
                submitted: cfg("SPIRA_SUBMITTED_LABEL")?,
                queue_wait: cfg("SPIRA_QUEUE_WAIT_LABEL")?,
                open_children: cfg("SPIRA_OPEN_CHILDREN_LABEL")?,
                poison: "spira-poison".into(),
            },
            ci_label: cfg("SPIRA_CI_LABEL")?,
            scope_label: cfg("SPIRA_SCOPE_LABEL")?,
            no_loop_label: cfg("SPIRA_NO_LOOP_LABEL")?,
            max_dwarves,
            max_live_dwarves,
            throttle_release_at: cfg("SPIRA_QUEUE_THROTTLE_RELEASE_AT")?,
            claim_bin: "spira-claim".into(),
            mail_bin: "mail".into(),
            instance: nonempty(cfg("SPIRA_INSTANCE")?),
            labels: src.env("SPIRA_LABELS").filter(|v| !v.is_empty()),
            exclude_labels: src.env("SPIRA_EXCLUDE_LABELS").filter(|v| !v.is_empty()),
            strand_grace: cfg_parse("SPIRA_STRAND_GRACE")?,
            diagnosis_deadline_secs: cfg_parse("SPIRA_HOLD_DIAGNOSIS_DEADLINE_SECS")?,
            diagnosis_fallback: spira_config::process::cfg_bool("SPIRA_HOLD_DIAGNOSIS_FALLBACK")?,
            systemctl: str_env("SPIRA_SYSTEMCTL", "systemctl"),
            call: str_env("SPIRA_CALL", "systemd-run"),
            capacity_pause: path("SPIRA_CAPACITY_PAUSE"),
            throttle_stamp: path("SPIRA_THROTTLE_STAMP"),
            beads_actor: str_env("BEADS_ACTOR", "harness"),
            incident_label: cfg("SPIRA_INCIDENT_LABEL")?,
            groom_ask_label: cfg("SPIRA_GROOM_ASK_LABEL")?,
            home_repo: cfg("SPIRA_HOME_REPO")?,
            work_close_types: cfg("SPIRA_WORK_CLOSE_TYPES")?,
            id_prefix: cfg("SPIRA_ID_PREFIX")?,
            runes_override: nonempty(cfg("SPIRA_RUNES")?),
        })
    }

    /// The exclusions a partition whose rune declares none falls back to.
    pub fn exclude_default(&self) -> String {
        format!("spira-poison,{},{}", self.vocab.ask, self.ci_label)
    }

    /// Labels every "is this claimable" predicate excludes (lib.sh ready_shared_exclude).
    pub fn shared_exclude(&self) -> Vec<String> {
        [
            &self.vocab.queue_wait,
            &self.vocab.submitted,
            &self.vocab.open_children,
        ]
        .into_iter()
        .filter(|s| !s.is_empty())
        .cloned()
        .collect()
    }

    pub fn state_path(&self) -> Option<PathBuf> {
        self.run.as_ref().map(|r| r.join("strands.json"))
    }
    pub fn capacity_pause_path(&self) -> Option<PathBuf> {
        self.capacity_pause
            .clone()
            .or_else(|| self.run.as_ref().map(|r| r.join("capacity-pause")))
    }
    pub fn throttle_stamp_path(&self) -> Option<PathBuf> {
        self.throttle_stamp
            .clone()
            .or_else(|| self.run.as_ref().map(|r| r.join("queue-throttled")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct NoEnv;
    impl Source for NoEnv {
        fn env(&self, _: &str) -> Option<String> {
            None
        }
    }

    #[test_id(thzxgbt)]
    #[test]
    fn home_resolves_from_the_release_when_spira_home_is_absent() {
        struct UnitEnv(Vec<(&'static str, &'static str)>);
        impl Source for UnitEnv {
            fn env(&self, k: &str) -> Option<String> {
                self.0
                    .iter()
                    .find(|(n, _)| *n == k)
                    .map(|(_, v)| v.to_string())
            }
        }
        let rel = UnitEnv(vec![("SPIRA_RELEASE", "rel/abc")]);
        assert_eq!(home_of(&rel), Some(PathBuf::from("rel/abc/spira")));
        let both = UnitEnv(vec![("SPIRA_HOME", "h"), ("SPIRA_RELEASE", "rel/abc")]);
        assert_eq!(home_of(&both), Some(PathBuf::from("h")));
        assert_eq!(home_of(&NoEnv), None);
    }

    #[test_id(tj77f1j)]
    #[test]
    fn strand_grace_is_the_declared_value_and_a_missing_key_is_refused_by_name() {
        let dir = testkit::TempDir::new("strand-grace");
        let missing =
            spira_config::process::fixture_toml_without(dir.path(), &[], "SPIRA_STRAND_GRACE");
        {
            let _env = testkit::env(&[
                ("SPIRA_TOML", missing.to_str()),
                ("SPIRA_STRAND_GRACE", None),
            ]);
            let err = Config::resolve(&NoEnv)
                .map(|c| c.strand_grace)
                .expect_err("a missing key must refuse");
            assert!(err.contains("SPIRA_STRAND_GRACE"), "{err}");
        }
        let set = spira_config::process::fixture_toml(dir.path(), &[("SPIRA_STRAND_GRACE", "7")]);
        let _env = testkit::env(&[("SPIRA_TOML", set.to_str()), ("SPIRA_STRAND_GRACE", None)]);
        let got =
            spira_config::process::with_fresh(|| Config::resolve(&NoEnv).map(|c| c.strand_grace))
                .unwrap();
        assert_eq!(got, Ok(7));
    }
}
