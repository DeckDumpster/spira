//! The ledger (`$SPIRA_RUN/dwarf-ledger.log`, DESIGN.md §2.4), `spira_trace_mark` (an attempt's
//! head) and `session_result_fields` (what the session spent).

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use saga::{Body, Entry, Refusal, Spent, Told};

use crate::util::{iso_utc, round_half_even};

pub const TRIM_OVER: usize = 20_000;
pub const TRIM_KEEP: usize = 5_000;

pub struct Ledger {
    pub path: PathBuf,
    /// A dry run inspects; it does not call — every write is muzzled.
    pub dry: bool,
}

impl Ledger {
    /// `<ts> <rest>` appended with O_APPEND, one write.
    pub fn write(&self, now: i64, rest: &str) {
        if self.dry {
            return;
        }
        let line = format!("{} {rest}\n", iso_utc(now));
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            let _ = f.write_all(line.as_bytes());
        }
    }

    pub fn born(&self, now: i64, rune: &str, pid: u32) {
        self.write(now, &format!("born {rune} {pid}"));
    }

    pub fn awake(&self, now: i64, rune: &str, what: &str) {
        self.write(now, &format!("awake {rune} {what}"));
    }

    pub fn done(
        &self,
        now: i64,
        rune: &str,
        bead: &str,
        rc: i32,
        status: &str,
        fields: &SessionFields,
    ) {
        self.write(now, &done_rest(rune, bead, rc, status, fields));
    }

    /// Bounded here rather than by logrotate: >20,000 lines keeps the last 5,000.
    pub fn trim(&self) {
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return;
        };
        let n = text.lines().count();
        if n <= TRIM_OVER {
            return;
        }
        let keep: Vec<&str> = text.lines().skip(n - TRIM_KEEP).collect();
        let tmp = self.path.with_extension("log.trim");
        if std::fs::write(&tmp, keep.join("\n") + "\n").is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
}

pub fn done_rest(rune: &str, bead: &str, rc: i32, status: &str, fields: &SessionFields) -> String {
    format!(
        "done {rune} {bead} rc={rc} status={status} {}",
        fields.render()
    )
}

/// What a session spent, from its saga's turn-ended entries. `None` renders `?`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionFields {
    pub wall_s: Option<i64>,
    pub api_s: Option<i64>,
    pub turns: Option<i64>,
    pub in_tok: Option<i64>,
    pub cache_read_tok: Option<i64>,
    pub out_tok: Option<i64>,
    pub think_tok: Option<i64>,
    pub cost_usd: Option<f64>,
    /// The prompt tokens of the first request. Not on the ledger line.
    pub first_request_tok: Option<i64>,
    /// The launch profile and model a profiled run ran on.
    pub launch: Option<(String, String)>,
}

fn q(v: Option<i64>) -> String {
    v.map(|n| n.to_string()).unwrap_or_else(|| "?".into())
}

impl SessionFields {
    /// A session killed before it wrote its result reports no wall time; the harness's own
    /// measure stands in, so a deadline kill never reads as a short call.
    pub fn fill_wall(&mut self, harness_wall_s: Option<i64>) {
        if self.wall_s.is_none() {
            self.wall_s = harness_wall_s;
        }
    }

    pub fn render(&self) -> String {
        let launch = self
            .launch
            .as_ref()
            .map_or(String::new(), |(p, m)| format!(" profile={p} model={m}"));
        format!(
            "wall_s={} api_s={} turns={} in_tok={} cache_read_tok={} out_tok={} think_tok={} cost_usd={}{launch}",
            q(self.wall_s),
            q(self.api_s),
            q(self.turns),
            q(self.in_tok),
            q(self.cache_read_tok),
            q(self.out_tok),
            q(self.think_tok),
            self.cost_usd.map(|c| format!("{c:.4}")).unwrap_or_else(|| "?".into())
        )
    }
}

/// What the session's turns spent: per-turn figures summed, running totals taken from the last.
/// A figure no turn told stays `None`.
pub fn session_fields(saga: &[Entry]) -> SessionFields {
    let turns: Vec<&Spent> = saga
        .iter()
        .filter_map(|e| match &e.body {
            Body::TurnEnded { spent, .. } => spent.as_ref(),
            _ => None,
        })
        .collect();
    let sum = |f: &dyn Fn(&Spent) -> &Told<f64>| -> Option<f64> {
        turns
            .iter()
            .filter_map(|s| f(s).value())
            .fold(None, |t, v| Some(t.unwrap_or(0.0) + v))
    };
    let last = |f: &dyn Fn(&Spent) -> &Told<f64>| -> Option<f64> {
        turns.iter().filter_map(|s| f(s).value().copied()).last()
    };
    let r = |v: Option<f64>, div: f64| v.map(|x| round_half_even(x / div));
    SessionFields {
        wall_s: r(sum(&|s| &s.duration_ms), 1000.0),
        api_s: r(last(&|s| &s.api_ms_total), 1000.0),
        turns: r(sum(&|s| &s.model_turns), 1.0),
        in_tok: r(sum(&|s| &s.input_tokens), 1.0),
        cache_read_tok: r(sum(&|s| &s.cache_read_tokens), 1.0),
        out_tok: r(sum(&|s| &s.output_tokens), 1.0),
        think_tok: r(sum(&|s| &s.thinking_tokens), 1.0),
        cost_usd: last(&|s| &s.cost_usd_total),
        first_request_tok: saga.iter().find_map(|e| match &e.body {
            Body::StillWorking { context_tokens, .. } => context_tokens.value().copied(),
            _ => None,
        }),
        launch: None,
    }
}

/// [`session_fields`] of the current attempt of `saga`: every field `?` for no saga at all.
pub fn session_result_fields(saga: Option<&Path>, mark: &str) -> Result<SessionFields, Refusal> {
    Ok(session(saga, mark)?.map_or_else(SessionFields::default, |e| session_fields(&e)))
}

/// The current attempt's saga. `None` when the path is absent, missing, or not a file —
/// `session_outcome`/`session_yield_headless` read that as "we cannot tell", never as an empty
/// session (law-absence-needs-a-positive-control).
pub fn session(path: Option<&Path>, mark: &str) -> Result<Option<Vec<Entry>>, Refusal> {
    match path.filter(|p| p.is_file()) {
        Some(p) => saga::read_attempt(p, mark),
        None => Ok(None),
    }
}

/// `spira_trace_mark <file> <who>`: `<mark> <n+1> dwarf=<who> at=<ts> kept=<bytes>`.
pub fn trace_mark_line(path: &Path, who: &str, mark: &str, now: i64) -> String {
    let kept = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    let prefix = format!("{mark} ");
    let n = std::fs::read(path)
        .map(|b| {
            String::from_utf8_lossy(&b)
                .lines()
                .filter(|l| l.starts_with(&prefix))
                .count()
        })
        .unwrap_or(0);
    format!(
        "{mark} {} dwarf={who} at={} kept={kept}",
        n + 1,
        iso_utc(now)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> testkit::TempDir {
        testkit::TempDir::new(&format!("dwarf-ledger-{name}"))
    }

    #[test_id(tk1b6g7)]
    #[test]
    fn ledger_formats_are_pinned() {
        let d = tmp("fmt");
        let l = Ledger {
            path: d.join("dwarf-ledger.log"),
            dry: false,
        };
        l.born(0, "builder", 4242);
        l.awake(1, "builder", "sp-a");
        l.awake(2, "builder", "claim-error epic_rank_rows failed rc=2");
        l.done(3, "builder", "sp-a", 0, "closed", &SessionFields::default());
        let f = SessionFields {
            wall_s: Some(12),
            api_s: Some(9),
            turns: Some(3),
            in_tok: Some(10),
            cache_read_tok: Some(20),
            out_tok: Some(30),
            think_tok: Some(0),
            cost_usd: Some(0.12345),
            first_request_tok: None,
            launch: None,
        };
        l.done(4, "ops", "sweep", 1, "sweep", &f);
        let text = std::fs::read_to_string(d.join("dwarf-ledger.log")).unwrap();
        assert_eq!(
            text,
            "1970-01-01T00:00:00Z born builder 4242\n\
             1970-01-01T00:00:01Z awake builder sp-a\n\
             1970-01-01T00:00:02Z awake builder claim-error epic_rank_rows failed rc=2\n\
             1970-01-01T00:00:03Z done builder sp-a rc=0 status=closed wall_s=? api_s=? turns=? in_tok=? cache_read_tok=? out_tok=? think_tok=? cost_usd=?\n\
             1970-01-01T00:00:04Z done ops sweep rc=1 status=sweep wall_s=12 api_s=9 turns=3 in_tok=10 cache_read_tok=20 out_tok=30 think_tok=0 cost_usd=0.1235\n"
        );
        // `cockpit_collect::metrics`'s LEDGER_RE reads every line.
        let re = regex::Regex::new(r"^(\S+) (born|awake|done) (\S+)(?: (.*))?$").unwrap();
        assert!(text.lines().all(|l| re.is_match(l)));
    }

    #[test_id(ttl0yf5)]
    #[test]
    fn dry_run_writes_nothing() {
        let d = tmp("dry");
        let l = Ledger {
            path: d.join("dwarf-ledger.log"),
            dry: true,
        };
        l.born(0, "builder", 1);
        l.awake(0, "builder", "capacity");
        assert!(!d.join("dwarf-ledger.log").exists());
    }

    #[test_id(tst608i)]
    #[test]
    fn trim_keeps_the_last_5000_over_20000() {
        let d = tmp("trim");
        let p = d.join("dwarf-ledger.log");
        let body: String = (0..20_001).map(|i| format!("l{i}\n")).collect();
        std::fs::write(&p, body).unwrap();
        Ledger {
            path: p.clone(),
            dry: false,
        }
        .trim();
        let t = std::fs::read_to_string(&p).unwrap();
        assert_eq!(t.lines().count(), 5000);
        assert_eq!(t.lines().next(), Some("l15001"));
        let small: String = (0..20_000).map(|i| format!("l{i}\n")).collect();
        std::fs::write(&p, &small).unwrap();
        Ledger {
            path: p.clone(),
            dry: false,
        }
        .trim();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), small);
    }

    // test-session-result-fields.sh: per-turn fields sum, cumulative ones take the last,
    // an untold figure is never counted as 0.
    #[test_id(ts28w8z)]
    #[test]
    fn session_fields_sum_and_last() {
        let turn = |spent: Spent| {
            Entry::new(
                0,
                Body::TurnEnded {
                    outcome: saga::Outcome::Done,
                    why: saga::Why::Finished,
                    label: Told::Not,
                    detail: Told::Not,
                    spent: Some(spent),
                },
            )
        };
        let f = session_fields(&[
            turn(Spent {
                duration_ms: Told::Full(1500.0),
                api_ms_total: Told::Full(1000.0),
                model_turns: Told::Full(2.0),
                input_tokens: Told::Full(5.0),
                thinking_tokens: Told::Full(7.0),
                cost_usd_total: Told::Full(0.1),
                ..Default::default()
            }),
            turn(Spent {
                duration_ms: Told::Full(1000.0),
                api_ms_total: Told::Full(2500.0),
                model_turns: Told::Full(1.0),
                input_tokens: Told::Full(5.0),
                cost_usd_total: Told::Full(0.25),
                ..Default::default()
            }),
        ]);
        assert_eq!(f.wall_s, Some(2), "2.5 s rounds half-to-even");
        assert_eq!(f.api_s, Some(2), "last cumulative value, 2.5 → 2");
        assert_eq!(f.turns, Some(3));
        assert_eq!(f.in_tok, Some(10));
        assert_eq!(f.out_tok, None, "untold is unknown, not 0");
        assert_eq!(f.cache_read_tok, None, "untold is unknown, not 0");
        assert_eq!(f.think_tok, Some(7));
        assert_eq!(f.cost_usd, Some(0.25));
        assert_eq!(
            session_fields(&[]).render(),
            SessionFields::default().render()
        );
        let asked = |n: i64| {
            Entry::new(
                0,
                Body::StillWorking {
                    busy: saga::Busy::Model,
                    moved: true,
                    request: Told::Not,
                    context_tokens: Told::of(Some(n)),
                },
            )
        };
        let f = session_fields(&[asked(31_000), asked(52_000)]);
        assert_eq!(f.first_request_tok, Some(31_000));
    }

    #[test_id(ttekxpk)]
    #[test]
    fn a_missing_or_absent_saga_is_no_session_and_a_foreign_one_is_refused() {
        let d = tmp("seg2");
        let mark = "=== spira attempt";
        assert_eq!(session(None, mark), Ok(None));
        assert_eq!(session(Some(&d.join("missing")), mark), Ok(None));
        let p = d.join("a.saga");
        std::fs::write(&p, "hi\n").unwrap();
        assert!(session(Some(&p), mark).is_err());
    }

    #[test_id(tohpgm0)]
    #[test]
    fn trace_mark_counts_prior_attempts() {
        let d = tmp("mark");
        let p = d.join("sp-a.log");
        assert_eq!(
            trace_mark_line(&p, "eitri", "=== spira attempt", 0),
            "=== spira attempt 1 dwarf=eitri at=1970-01-01T00:00:00Z kept=0"
        );
        std::fs::write(&p, "=== spira attempt 1 dwarf=x at=t kept=0\nbody\n").unwrap();
        let l = trace_mark_line(&p, "andvari", "=== spira attempt", 0);
        assert!(
            l.starts_with("=== spira attempt 2 dwarf=andvari at=1970-01-01T00:00:00Z kept="),
            "{l}"
        );
    }

    #[test_id(tl9ledg)]
    #[test]
    fn a_profiled_runs_ledger_line_names_its_profile_and_model_and_an_unprofiled_ones_does_not() {
        let plain = SessionFields::default().render();
        assert!(!plain.contains("profile="), "{plain}");
        let profiled = SessionFields {
            launch: Some(("A".into(), "model-a".into())),
            ..Default::default()
        }
        .render();
        assert_eq!(profiled, format!("{plain} profile=A model=model-a"));
    }
}
