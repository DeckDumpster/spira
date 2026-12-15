//! The batch key and the verdict cache (DESIGN.md §3.3). Checked before anything is built.

use crate::record::{Mode, Producer};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub fn sha256_hex(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    d.iter().fold(String::new(), |mut acc, b| {
        use std::fmt::Write as _;
        let _ = write!(acc, "{b:02x}");
        acc
    })
}

/// Everything that makes two runs the same claim. Any change makes a new key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInputs {
    pub repo_name: String,
    pub tree: String,
    pub image_tag: String,
    pub suites: Vec<String>,
    /// sha256 of the runner executable.
    pub harness_hash: String,
    pub mode: Mode,
    pub producer: Producer,
    pub profile: String,
    /// `--artifacts` only: the prebuilt set's content hash (DESIGN.md D8). None leaves the
    /// key line exactly as it was before the flag existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts_id: Option<String>,
    /// `--tests` only: the unit-tests filter, comma-joined. A filtered pass covers only the
    /// tests it names, so it must never answer for an unfiltered run; None leaves the key line
    /// exactly as it was before the flag existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tests: Option<String>,
    /// The unit-tests tier only: the commit its crate list was diffed from and that list,
    /// sorted. One tree selects different crates over different bases, and a pass over some
    /// crates says nothing about the others; None leaves every other key line as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<UnitSelection>,
    /// sp-7p5la8: `sandbox` when the run executes in the unit sandbox, so a sandbox verdict
    /// never answers for a container run of the same tree, or the reverse; None (the
    /// container) leaves every existing key line as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
    /// The unit tier only: the test paths the registry's deny list leaves out, so a run that
    /// leaves tests out never answers for one that does not; None leaves every other key as it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deny: Option<String>,
    #[serde(default)]
    pub execution: Execution,
}

/// What a run executes under besides its tree and image, and what a resume record is also bound
/// to; none of it is in the batch key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Execution {
    /// The fixture network profile.
    pub network: String,
    /// The fixture security arguments, as the config file spells them.
    pub security: Vec<String>,
    /// The container daemon the fixtures run on.
    pub backend: String,
    /// A round pass builds its executables itself from the tree: the compiler's own version
    /// report. Set, the tree and this stand for the executables and the runner; None leaves
    /// them identified by their bytes.
    pub built_with: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitSelection {
    pub base: String,
    pub crates: Vec<String>,
}

impl KeyInputs {
    pub fn selection_hash(&self) -> String {
        let mut s = self.suites.clone();
        s.sort();
        let mut text = s.join("\n");
        text.push('\n');
        sha256_hex(text.as_bytes())
    }

    /// The test environment a suite's pass is reusable under: the key without the repo, the
    /// tree and the selection, and with what the batch key leaves out.
    pub fn resume_env_key(&self) -> String {
        let x = &self.execution;
        let built = match &x.built_with {
            Some(toolchain) => format!("built-with={}", sha256_hex(toolchain.as_bytes())),
            None => format!(
                "{} prebuilt={}",
                self.harness_hash,
                self.artifacts_id.as_deref().unwrap_or("")
            ),
        };
        let line = format!(
            "resume-v3 {} {built} {} {} {} network={} security={} backend={}{}\n",
            self.image_tag,
            self.mode.as_str(),
            self.producer.as_str(),
            self.profile,
            x.network,
            sha256_hex(x.security.join("\n").as_bytes()),
            x.backend,
            self.tests_suffix()
        );
        sha256_hex(line.as_bytes())
    }

    fn tests_suffix(&self) -> String {
        let tests = self
            .tests
            .as_deref()
            .map(|t| format!(" tests={t}"))
            .unwrap_or_default();
        let unit = self
            .unit
            .as_ref()
            .map(|u| {
                let mut c = u.crates.clone();
                c.sort();
                format!(" unit-base={} unit-crates={}", u.base, c.join(","))
            })
            .unwrap_or_default();
        let runner = self
            .runner
            .as_deref()
            .map(|r| format!(" runner={r}"))
            .unwrap_or_default();
        let deny = self
            .deny
            .as_deref()
            .map(|d| format!(" deny={d}"))
            .unwrap_or_default();
        format!("{tests}{unit}{runner}{deny}")
    }

    pub fn key(&self) -> String {
        let prebuilt = self
            .artifacts_id
            .as_deref()
            .map(|id| format!(" prebuilt={id}"))
            .unwrap_or_default();
        let tests = self.tests_suffix();
        let line = format!(
            "{} {} {} {} {} {} {} {}{prebuilt}{tests}\n",
            self.repo_name,
            self.tree,
            self.image_tag,
            self.selection_hash(),
            self.harness_hash,
            self.mode.as_str(),
            self.producer.as_str(),
            self.profile
        );
        sha256_hex(line.as_bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Green,
    Red,
    /// A green cut short by `--deadline` (DESIGN.md D7): recorded, never a cache hit.
    Partial,
}

/// `$SPIRA_VERDICTS/batch-<key>`: `key=value` lines.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictFile {
    /// Absent means an old green-only file: green.
    pub verdict: Option<Verdict>,
    pub when: Option<String>,
    pub by: Option<String>,
    pub at: Option<u64>,
    pub red_suites: Option<String>,
    pub override_reason: Option<String>,
    pub concierge_notified: Option<u64>,
    /// Suites the deadline deferred (partial only).
    pub deferred_suites: Option<String>,
}

impl VerdictFile {
    pub fn parse(text: &str) -> Self {
        let mut v = VerdictFile::default();
        for line in text.lines() {
            let Some((k, val)) = line.split_once('=') else {
                continue;
            };
            let val = val.to_string();
            match k {
                "verdict" => {
                    v.verdict = match val.as_str() {
                        "green" => Some(Verdict::Green),
                        "red" => Some(Verdict::Red),
                        "partial" => Some(Verdict::Partial),
                        _ => None,
                    }
                }
                "when" => v.when = Some(val),
                "by" => v.by = Some(val),
                "at" => v.at = val.parse().ok(),
                "red_suites" => v.red_suites = Some(val),
                "override_reason" => v.override_reason = Some(val),
                "concierge_notified" => v.concierge_notified = val.parse().ok(),
                "deferred_suites" => v.deferred_suites = Some(val),
                _ => {}
            }
        }
        v
    }

    pub fn render(&self) -> String {
        let mut s = String::new();
        let verdict = match self.verdict.unwrap_or(Verdict::Green) {
            Verdict::Green => "green",
            Verdict::Red => "red",
            Verdict::Partial => "partial",
        };
        s.push_str(&format!("verdict={verdict}\n"));
        s.push_str(&format!("when={}\n", self.when.clone().unwrap_or_default()));
        s.push_str(&format!(
            "by={}\n",
            self.by.clone().unwrap_or_else(|| "testenv-batch".into())
        ));
        s.push_str(&format!("at={}\n", self.at.unwrap_or(0)));
        if let Some(r) = &self.red_suites {
            s.push_str(&format!("red_suites={r}\n"));
        }
        if let Some(r) = &self.override_reason {
            s.push_str(&format!("override_reason={r}\n"));
        }
        if let Some(n) = self.concierge_notified {
            s.push_str(&format!("concierge_notified={n}\n"));
        }
        if let Some(d) = &self.deferred_suites {
            s.push_str(&format!("deferred_suites={d}\n"));
        }
        s
    }

    pub fn new(
        verdict: Verdict,
        when: String,
        at: u64,
        red_suites: Option<String>,
        override_reason: Option<String>,
    ) -> Self {
        VerdictFile {
            verdict: Some(verdict),
            when: Some(when),
            by: Some("testenv-batch".into()),
            at: Some(at),
            red_suites,
            override_reason,
            concierge_notified: None,
            deferred_suites: None,
        }
    }
}

/// What the cache says about this key before anything is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheDecision {
    /// No usable prior verdict: build and run.
    Miss,
    /// This tree already passed within the TTL: exit 0 now.
    Green { when: String },
    /// A prior red within the TTL and no acceptable reason to repeat it: exit 2.
    RepeatRefused {
        when: String,
        red_suites: String,
        short_reason: bool,
        already_notified: bool,
        prior_override: Option<String>,
    },
    /// A prior red, repeated deliberately; the reason goes into the new verdict.
    RepeatAllowed { reason: String },
}

pub const MIN_REPEAT_REASON: usize = 10;

/// `rerun` is an explicit `--repeat-reason`: the caller doubts the prior verdict, so a cached
/// green is run again too, where the ambient variable only lifts a refused red.
pub fn decide(
    file: Option<&VerdictFile>,
    now: u64,
    ttl: u64,
    repeat_reason: Option<&str>,
    rerun: bool,
) -> CacheDecision {
    if ttl == 0 {
        return CacheDecision::Miss;
    }
    let Some(f) = file else {
        return CacheDecision::Miss;
    };
    let Some(at) = f.at else {
        return CacheDecision::Miss;
    };
    if at > now || now - at >= ttl {
        return CacheDecision::Miss;
    }
    let when = f.when.clone().unwrap_or_else(|| "unknown".into());
    match f.verdict.unwrap_or(Verdict::Green) {
        Verdict::Green if rerun => CacheDecision::RepeatAllowed {
            reason: repeat_reason.unwrap_or_default().to_string(),
        },
        Verdict::Green => CacheDecision::Green { when },
        // A deadline-cut green proves only the suites that finished: run the key again.
        Verdict::Partial => CacheDecision::Miss,
        Verdict::Red => {
            let reason = repeat_reason.unwrap_or("");
            if reason.chars().count() >= MIN_REPEAT_REASON {
                CacheDecision::RepeatAllowed {
                    reason: reason.to_string(),
                }
            } else {
                CacheDecision::RepeatRefused {
                    when,
                    red_suites: f.red_suites.clone().unwrap_or_else(|| "(unknown)".into()),
                    short_reason: !reason.is_empty(),
                    already_notified: f.concierge_notified.is_some(),
                    prior_override: f.override_reason.clone(),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> KeyInputs {
        KeyInputs {
            repo_name: "spira".into(),
            tree: "abc".into(),
            image_tag: "t1".into(),
            suites: vec!["test-b.sh".into(), "test-a.sh".into()],
            harness_hash: "h".into(),
            mode: Mode::Parallel,
            producer: Producer::Explicit,
            profile: "dev".into(),
            artifacts_id: None,
            tests: None,
            unit: None,
            runner: None,
            deny: None,
            execution: Execution::default(),
        }
    }

    #[test_id(tfmdm8c)]
    #[test]
    fn a_sandbox_run_has_its_own_key_and_a_container_run_keeps_the_old_one() {
        let container = inputs();
        let sandbox = KeyInputs {
            runner: Some("sandbox".into()),
            ..inputs()
        };
        assert_ne!(
            container.key(),
            sandbox.key(),
            "a sandbox verdict must never answer for a container run"
        );
        assert!(
            !format!("{:?}", container.tests_suffix()).contains("runner"),
            "the container's key line is unchanged"
        );
    }

    #[test_id(tfixef7)]
    #[test]
    fn a_run_that_leaves_tests_out_has_its_own_key() {
        let denied = KeyInputs {
            deny: Some("a::t".into()),
            ..inputs()
        };
        assert_ne!(inputs().key(), denied.key());
        assert_ne!(
            denied.key(),
            KeyInputs {
                deny: Some("a::u".into()),
                ..inputs()
            }
            .key()
        );
    }

    #[test_id(tgxomef)]
    #[test]
    fn a_unit_tier_pass_is_not_reused_for_another_selection_runner_or_left_out_tests() {
        let unit = |base: &str, crates: &[&str]| KeyInputs {
            unit: Some(UnitSelection {
                base: base.into(),
                crates: crates.iter().map(|c| c.to_string()).collect(),
            }),
            ..inputs()
        };
        let own = unit("b1", &["a", "b"]).resume_env_key();
        assert_eq!(own, unit("b1", &["b", "a"]).resume_env_key());
        assert_ne!(own, unit("b2", &["a", "b"]).resume_env_key());
        assert_ne!(own, unit("b1", &["a"]).resume_env_key());
        let other = |f: fn(&mut KeyInputs)| {
            let mut k = unit("b1", &["a", "b"]);
            f(&mut k);
            k.resume_env_key()
        };
        assert_ne!(own, other(|k| k.runner = Some("sandbox".into())));
        assert_ne!(own, other(|k| k.deny = Some("a::t".into())));
    }

    #[test_id(tkcas8k)]
    #[test]
    fn a_resume_key_moves_with_the_profile_the_daemon_and_the_executables_identity() {
        let moved = |f: fn(&mut KeyInputs)| {
            let mut k = inputs();
            f(&mut k);
            k.resume_env_key()
        };
        let own = inputs().resume_env_key();
        assert_ne!(own, moved(|k| k.execution.network = "offline".into()));
        assert_ne!(own, moved(|k| k.execution.security = vec!["--x".into()]));
        assert_ne!(own, moved(|k| k.execution.backend = "podman".into()));
        let round = |hash: &str, tool: &str| KeyInputs {
            harness_hash: hash.into(),
            artifacts_id: Some(hash.into()),
            execution: Execution {
                built_with: Some(tool.into()),
                ..Execution::default()
            },
            ..inputs()
        };
        assert_eq!(
            round("a", "t").resume_env_key(),
            round("b", "t").resume_env_key()
        );
        assert_ne!(
            round("a", "t").resume_env_key(),
            round("a", "u").resume_env_key()
        );
        assert_eq!(
            inputs().key(),
            KeyInputs {
                execution: Execution {
                    network: "x".into(),
                    ..Execution::default()
                },
                ..inputs()
            }
            .key()
        );
    }

    #[test_id(tp03ru5)]
    #[test]
    fn a_test_filter_makes_a_new_key() {
        let full = inputs();
        let filtered = KeyInputs {
            tests: Some("one_name".into()),
            ..inputs()
        };
        assert_ne!(full.key(), filtered.key());
        let other = KeyInputs {
            tests: Some("two_name".into()),
            ..inputs()
        };
        assert_ne!(filtered.key(), other.key());
    }

    #[test_id(th6oqcs)]
    #[test]
    fn key_is_stable_and_order_insensitive_in_selection() {
        let a = inputs();
        let mut b = inputs();
        b.suites.reverse();
        assert_eq!(a.key(), b.key());
        assert_eq!(a.key().len(), 64);
    }

    #[test_id(t7q28ox)]
    #[test]
    fn every_component_moves_the_key() {
        let base = inputs().key();
        let mut v = inputs();
        v.tree = "abd".into();
        assert_ne!(base, v.key());
        let mut v = inputs();
        v.profile = "release".into();
        assert_ne!(base, v.key());
        let mut v = inputs();
        v.mode = Mode::Serial;
        assert_ne!(base, v.key());
        let mut v = inputs();
        v.image_tag = "t2".into();
        assert_ne!(base, v.key());
    }

    #[test_id(tq733p1)]
    #[test]
    fn a_prebuilt_set_moves_the_key_and_its_absence_does_not() {
        // the default key is the pre-D8 line, byte for byte
        let v = inputs();
        let line = format!(
            "spira abc t1 {} h parallel explicit dev\n",
            v.selection_hash()
        );
        assert_eq!(v.key(), sha256_hex(line.as_bytes()));
        let mut p = inputs();
        p.artifacts_id = Some("id1".into());
        assert_ne!(v.key(), p.key());
        let mut q = inputs();
        q.artifacts_id = Some("id2".into());
        assert_ne!(p.key(), q.key());
    }

    #[test_id(tk2f65i)]
    #[test]
    fn a_unit_selection_moves_the_key_by_base_and_crate_set_and_not_by_crate_order() {
        let v = inputs();
        let unit = |base: &str, crates: &[&str]| KeyInputs {
            unit: Some(UnitSelection {
                base: base.into(),
                crates: crates.iter().map(|c| c.to_string()).collect(),
            }),
            ..inputs()
        };
        assert_ne!(v.key(), unit("b1", &["a"]).key());
        assert_ne!(unit("b1", &["a"]).key(), unit("b1", &["a", "b"]).key());
        assert_ne!(unit("b1", &["a"]).key(), unit("b2", &["a"]).key());
        assert_ne!(unit("b1", &["a"]).key(), unit("b1", &[]).key());
        assert_eq!(unit("b1", &["a", "b"]).key(), unit("b1", &["b", "a"]).key());
    }

    #[test_id(t3uz3aw)]
    #[test]
    fn a_rerun_runs_a_cached_green_again_and_carries_its_reason() {
        let f = VerdictFile::parse(
            "verdict=green
when=w
at=100
",
        );
        assert_eq!(
            decide(Some(&f), 150, 86400, Some("doubt it"), true),
            CacheDecision::RepeatAllowed {
                reason: "doubt it".into()
            }
        );
        // the ambient variable alone still serves the green
        assert_eq!(
            decide(Some(&f), 150, 86400, Some("a long enough reason"), false),
            CacheDecision::Green { when: "w".into() }
        );
    }

    #[test_id(tnb3lmo)]
    #[test]
    fn selection_hash_matches_sha256sum_of_sorted_lines() {
        // printf 'test-a.sh\ntest-b.sh\n' | sha256sum
        assert_eq!(
            sha256_hex(b"test-a.sh\ntest-b.sh\n"),
            inputs().selection_hash()
        );
    }

    #[test_id(tmmif07)]
    #[test]
    fn verdict_file_round_trips() {
        let f = VerdictFile::new(
            Verdict::Red,
            "2026-09-28T00:00:00Z".into(),
            100,
            Some("test-a.sh test-b.sh".into()),
            Some("runner destroyed mid-run".into()),
        );
        let text = f.render();
        assert!(text.starts_with("verdict=red\nwhen=2026-09-28T00:00:00Z\nby=testenv-batch\nat=100\nred_suites=test-a.sh test-b.sh\n"));
        assert_eq!(VerdictFile::parse(&text), f);
    }

    #[test_id(t7yn0n3)]
    #[test]
    fn a_partial_green_round_trips_and_is_never_a_cache_hit() {
        let mut f = VerdictFile::new(Verdict::Partial, "w".into(), 100, None, None);
        f.deferred_suites = Some("test-p.sh test-z.sh".into());
        let text = f.render();
        assert!(text.starts_with("verdict=partial\n"));
        assert!(text.contains("deferred_suites=test-p.sh test-z.sh\n"));
        assert_eq!(VerdictFile::parse(&text), f);
        assert_eq!(
            decide(Some(&f), 150, 86400, None, false),
            CacheDecision::Miss
        );
        assert_eq!(
            decide(Some(&f), 150, 86400, Some("a long enough reason"), false),
            CacheDecision::Miss
        );
    }

    #[test_id(tlqtiyy)]
    #[test]
    fn old_green_only_files_read_green() {
        let f = VerdictFile::parse("when=x\nat=100\n");
        assert_eq!(
            decide(Some(&f), 150, 86400, None, false),
            CacheDecision::Green { when: "x".into() }
        );
    }

    #[test_id(tq138k2)]
    #[test]
    fn ttl_zero_or_expired_or_missing_is_a_miss() {
        let f = VerdictFile::parse("verdict=green\nat=100\n");
        assert_eq!(decide(Some(&f), 150, 0, None, false), CacheDecision::Miss);
        assert_eq!(
            decide(Some(&f), 100 + 86400, 86400, None, false),
            CacheDecision::Miss
        );
        assert_eq!(decide(None, 150, 86400, None, false), CacheDecision::Miss);
        assert_eq!(
            decide(
                Some(&VerdictFile::parse("verdict=green\n")),
                150,
                86400,
                None,
                false
            ),
            CacheDecision::Miss
        );
    }

    #[test_id(tg3iqlc)]
    #[test]
    fn red_is_refused_without_a_sentence_and_allowed_with_one() {
        let f = VerdictFile::parse(
            "verdict=red\nwhen=w\nat=100\nred_suites=test-a.sh\nconcierge_notified=120\n",
        );
        match decide(Some(&f), 150, 86400, Some("short"), false) {
            CacheDecision::RepeatRefused {
                short_reason,
                already_notified,
                red_suites,
                ..
            } => {
                assert!(short_reason);
                assert!(already_notified);
                assert_eq!(red_suites, "test-a.sh");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            decide(Some(&f), 150, 86400, Some("runner was destroyed"), false),
            CacheDecision::RepeatAllowed {
                reason: "runner was destroyed".into()
            }
        );
    }

    #[test_id(tjzss4k)]
    #[test]
    fn an_attribution_rerun_of_a_red_key_is_allowed_every_time_and_refused_without_its_reason() {
        let f = VerdictFile::parse("verdict=red\nwhen=w\nat=100\nred_suites=test-a.sh\n");
        for job in ["v0j3", "v0j5", "v0j9"] {
            let reason = format!("attribution re-run {job} of the round's red");
            assert_eq!(
                decide(Some(&f), 150, 86400, Some(&reason), true),
                CacheDecision::RepeatAllowed { reason }
            );
        }
        assert!(matches!(
            decide(Some(&f), 150, 86400, None, false),
            CacheDecision::RepeatRefused { .. }
        ));
    }
}
