//! A saved round (`replay`'s fixture) judged by the production attribution with no process: the
//! pass it followed answers from its results folder, its menders from `mending.json`, and an eject
//! is written down instead of made.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use batcher::core::Member;
use batcher::drive::{FilterRed, MainKind, MainPoll, RoundOps, RoundRunner};
use serde::Deserialize;

use crate::judge::Edge;
use crate::replay::RoundFixture;
use crate::vm;

/// What a replayed round must end as; `expect.json` in the fixture.
#[derive(Debug, Clone, Deserialize)]
pub struct Expect {
    /// The members the attribution ejects, in the order it ejects them.
    pub ejected: Vec<String>,
    /// The members left to certify.
    pub survivors: Vec<String>,
}

/// A saved round on disk: `round.json`, `results/`, `expect.json` and the mending rows.
#[derive(Debug)]
pub struct Fixture {
    results: PathBuf,
    pub round: RoundFixture,
    pub expect: Expect,
    mending: Option<String>,
}

impl Fixture {
    /// The fixture at `dir`, its results copied under `scratch` (a `.jsonl.txt` file there is
    /// the `.jsonl` the round wrote: the repository tracks no `.jsonl`).
    pub fn load(dir: &Path, scratch: &Path) -> Result<Fixture, String> {
        let read = |f: &str| {
            std::fs::read_to_string(dir.join(f))
                .map_err(|e| format!("{}: {e}", dir.join(f).display()))
        };
        let round =
            serde_json::from_str(&read("round.json")?).map_err(|e| format!("round.json: {e}"))?;
        let expect =
            serde_json::from_str(&read("expect.json")?).map_err(|e| format!("expect.json: {e}"))?;
        let mending = read("mending.json").ok();
        let results = scratch.join("results");
        stage_results(&dir.join("results"), &results)?;
        Ok(Fixture {
            results,
            round,
            expect,
            mending,
        })
    }

    /// The followed pass's results folder.
    pub fn results(&self) -> PathBuf {
        self.results.clone()
    }

    /// `id:tip` of every member, as `--members` takes them.
    pub fn members(&self) -> Vec<(String, String)> {
        self.round
            .members
            .iter()
            .map(|m| (m.id.clone(), m.tip.clone()))
            .collect()
    }
}

fn stage_results(from: &Path, to: &Path) -> Result<(), String> {
    let fail = |e: std::io::Error| format!("{}: {e}", from.display());
    std::fs::create_dir_all(to).map_err(fail)?;
    for e in std::fs::read_dir(from).map_err(fail)?.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let name = name
            .strip_suffix(".jsonl.txt")
            .map_or(name.clone(), |stem| format!("{stem}.jsonl"));
        std::fs::copy(e.path(), to.join(name)).map_err(fail)?;
    }
    Ok(())
}

/// What the replay did, for the caller to read after the judgement.
#[derive(Debug, Default)]
pub struct Done {
    pub ejected: Vec<String>,
    /// Each ejection that carried its own evidence, as `(member, line)`.
    pub evidence: Vec<(String, String)>,
    /// The suites of each incident the round would have filed.
    pub incidents: Vec<Vec<String>>,
    pub head: String,
}

pub struct ReplayEdge<'a> {
    pub fixture: &'a Fixture,
    pub done: Rc<RefCell<Done>>,
}

impl<'a> ReplayEdge<'a> {
    pub fn new(fixture: &'a Fixture) -> ReplayEdge<'a> {
        let done = Done {
            head: fixture.round.head.clone(),
            ..Done::default()
        };
        ReplayEdge {
            fixture,
            done: Rc::new(RefCell::new(done)),
        }
    }
}

/// The members `--members` names, as an attribution of a pool that holds none of them.
pub fn bare_members(given: &[(String, String)]) -> Vec<Member> {
    given
        .iter()
        .map(|(id, tip)| crate::judge::bare_member(id, tip))
        .collect()
}

impl Edge for ReplayEdge<'_> {
    type Runner = ReplayRunner;
    type Ops = ReplayOps;

    fn changed(&self, members: &[Member]) -> BTreeMap<String, Vec<String>> {
        let saved: BTreeMap<&str, &Vec<String>> = self
            .fixture
            .round
            .members
            .iter()
            .map(|m| (m.id.as_str(), &m.changed))
            .collect();
        members
            .iter()
            .map(|m| {
                (
                    m.id.clone(),
                    saved
                        .get(m.id.as_str())
                        .map(|c| (*c).clone())
                        .unwrap_or_default(),
                )
            })
            .collect()
    }

    fn current(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(self.fixture.round.current.clone().unwrap_or_else(|| {
            self.fixture
                .round
                .members
                .iter()
                .map(|m| m.id.clone())
                .collect()
        }))
    }

    fn current_deny(&self) -> Result<vm::DenySnapshot, String> {
        Err("replay: a round with no followed pass has no deny list to read".into())
    }

    fn open(
        &mut self,
        _suites: &[String],
        _: BTreeMap<String, Vec<String>>,
        _deny: &vm::DenySnapshot,
        _: vm::RoundCommits,
    ) -> Result<(ReplayRunner, ReplayOps), String> {
        let runner = ReplayRunner {
            prior: self.fixture.results(),
        };
        let rows = match &self.fixture.mending {
            Some(rows) => crate::endpass::parse_rows(rows)?,
            None => vec![],
        };
        let ops = ReplayOps {
            done: self.done.clone(),
            rebuilds: 0,
            rows,
        };
        Ok((runner, ops))
    }

    fn settle(
        &mut self,
        _: &mut ReplayRunner,
        _: &mut ReplayOps,
        end: Result<batcher::drive::RoundEnd, String>,
    ) -> Result<batcher::drive::RoundEnd, String> {
        end
    }

    fn mended(&self, _: &ReplayOps) -> bool {
        false
    }

    fn head(&self) -> String {
        self.done.borrow().head.clone()
    }
}

pub struct ReplayRunner {
    prior: PathBuf,
}

impl ReplayRunner {
    fn unrecorded(what: &str) -> String {
        format!("replay: {what} would run a suite, and a replay runs none")
    }
}

impl RoundRunner for ReplayRunner {
    fn set_members(&mut self, _: &[Member]) {}
    fn set_base(&mut self, _: &str) {}
    fn start_main(&mut self, kind: MainKind, _: &[String]) -> Result<(), String> {
        Err(Self::unrecorded(&format!("a {kind:?} main run")))
    }
    fn poll_main(&mut self) -> Result<MainPoll, String> {
        Err(Self::unrecorded("polling a main run"))
    }
    fn stop_main(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn now(&self) -> u64 {
        0
    }
    fn wait(&mut self) {}

    fn prior_reds(&mut self) -> Vec<FilterRed> {
        vm::prior_reds_in(&self.prior)
    }
    fn prior_red_suites(&mut self) -> Vec<String> {
        vm::prior_red_suites_in(&self.prior)
    }
    fn prior_setup_fault(&mut self) -> Option<String> {
        vm::prior_setup_fault_in(&self.prior)
    }
    fn prior_build_output(&mut self) -> Option<String> {
        vm::prior_build_output_in(&self.prior)
    }
}

pub struct ReplayOps {
    done: Rc<RefCell<Done>>,
    rebuilds: usize,
    rows: Vec<crate::endpass::Row>,
}

impl RoundOps for ReplayOps {
    fn eject(&mut self, member: &Member, _: &[String], _: bool) -> Result<(), String> {
        let mut done = self.done.borrow_mut();
        if !done.ejected.contains(&member.id) {
            done.ejected.push(member.id.clone());
            done.head = format!("without-{}", done.ejected.join("+"));
        }
        Ok(())
    }
    fn record_failing(&mut self, _: &Member, _: &str, _: &[String]) {}
    fn eject_returned(
        &mut self,
        member: &Member,
        filters: &[String],
        why: &str,
    ) -> Result<(), String> {
        self.done
            .borrow_mut()
            .evidence
            .push((member.id.clone(), why.to_string()));
        self.eject(member, filters, true)
    }
    fn rebuild(&mut self, survivors: &[Member]) -> Result<Vec<Member>, String> {
        self.rebuilds += 1;
        self.done.borrow_mut().head = format!(
            "rebuilt-{}-{}",
            self.rebuilds,
            survivors
                .iter()
                .map(|m| m.id.as_str())
                .collect::<Vec<_>>()
                .join("+")
        );
        Ok(survivors.to_vec())
    }
    fn base_moved(&mut self, _: &[Member]) -> Result<Option<(String, Vec<Member>)>, String> {
        Ok(None)
    }
    fn incident(&mut self, _: &str, suites: &[String], _: &str) {
        self.done.borrow_mut().incidents.push(suites.to_vec());
    }
    fn disable_flips(&mut self, tests: &[(String, String)]) -> Result<(), String> {
        let ids: Vec<&str> = tests.iter().map(|(t, _)| t.as_str()).collect();
        Err(format!(
            "replay: a flip of {} would write a registry row, and a replay writes none",
            ids.join(",")
        ))
    }
    fn flip_judgements(&self) -> Vec<Vec<String>> {
        vec![]
    }
    fn await_red_mender(
        &mut self,
        red: &str,
        _: &[Member],
        _: &mut dyn FnMut(),
    ) -> Result<batcher::mender::Failure, String> {
        let newest = self
            .rows
            .iter()
            .filter(|r| r.suite == red)
            .map(|r| r.pass)
            .max();
        let rows = self
            .rows
            .iter()
            .filter(|r| r.suite == red && Some(r.pass) == newest)
            .cloned()
            .collect();
        crate::endpass::answer(&mut Saved(rows), red, 0, 0)
    }
    fn mender_returns(&self) -> Vec<batcher::mender::Failure> {
        crate::endpass::returns(self.rows.clone())
    }
}

/// The rows a round saved: a clock that stands still and nothing left to sweep.
struct Saved(Vec<crate::endpass::Row>);

impl crate::endpass::Menders for Saved {
    fn now(&self) -> i64 {
        0
    }
    fn sleep(&mut self, _: i64) {}
    fn rows(&mut self) -> Result<Vec<crate::endpass::Row>, String> {
        Ok(self.0.clone())
    }
    fn sweep(&mut self) -> Result<(), String> {
        Ok(())
    }
    fn uncalled(&mut self, _: &str) -> Result<Option<String>, String> {
        Err("a replay reads no scheduler".into())
    }
}
