//! The review of a submitted tip: starting its one session beside the gate run, and the session itself.

use super::git::Git;
use super::record::{self, Effects, EndedBy, Record, State};
use super::verdict::{self, Verdict};
use super::{pack, settings, Deps, Tree, PROMPT};
use std::path::Path;
use std::time::Duration;

/// Starts an error text that says the session ran past its cutoff.
pub const CUT: &str = "the session ran past its";

#[derive(Debug, PartialEq, Eq)]
pub enum Started {
    Off,
    NoTests,
    Already,
    Started,
    Failed(String),
}

pub struct Call<'a> {
    pub run: &'a Path,
    pub git: &'a Git,
    pub landing: &'a str,
    pub bead: &'a str,
    pub tip: &'a str,
    pub armed: bool,
    pub cutoff_secs: u64,
    pub now: u64,
}

/// Begins the review of a tip (the caller then runs its session): one per tip, when the tip's diff against its merge base with the landing ref adds or changes a test.
pub fn start(c: &Call) -> Started {
    if !c.armed {
        return Started::Off;
    }
    let prior = record::read(c.run, c.bead, c.tip);
    if prior.as_ref().is_some_and(|r| !r.died()) {
        return Started::Already;
    }
    if let Some(old) = prior {
        let Some(next) = old.next_session(c.now) else {
            return Started::Already;
        };
        return match record::restart(c.run, &old, &next) {
            Ok(true) => Started::Started,
            Ok(false) => Started::Already,
            Err(e) => Started::Failed(e.to_string()),
        };
    }
    let tests = match c
        .git
        .merge_base(c.landing, c.tip)
        .and_then(|base| pack::changed_tests(c.git, &base, c.tip))
    {
        Ok(t) if t.is_empty() => return Started::NoTests,
        Ok(t) => t,
        Err(e) => return Started::Failed(e),
    };
    let rec = Record::running(c.bead, c.tip, c.now, c.cutoff_secs, tests);
    match record::begin(c.run, &rec) {
        Ok(true) => {}
        Ok(false) => return Started::Already,
        Err(e) => return Started::Failed(e.to_string()),
    }
    Started::Started
}

/// The session of the review `start` began: the pack, each ask under its own cutoff, the verdict filed.
pub fn run_session(
    deps: &dyn Deps,
    fx: &dyn Effects,
    git: &Git,
    landing: &str,
    bead: &str,
    tip: &str,
    now: &dyn Fn() -> u64,
) -> Result<(), String> {
    let run = deps.run_dir()?;
    let rec = record::read(&run, bead, tip)
        .ok_or_else(|| format!("{bead} at {tip} has no review begun"))?;
    let set = settings(deps)?;
    let base = git.merge_base(landing, tip)?;
    let info = deps.item(bead)?;
    let times = deps.landing_times();
    let text = pack::build(&pack::Input {
        git,
        item: bead,
        acceptance: &pack::acceptance_of(&info.description),
        rev: tip,
        base: &base,
        landed: false,
        landing: &times,
    })?;
    // Another reader may have ended this session, and begun the next, while it was busy.
    let own = || {
        record::read(&run, bead, tip)
            .filter(|r| r.state == State::Running && r.sessions == rec.sessions)
    };
    let finish = |verdict: &Verdict, by: EndedBy| {
        if own().is_none() {
            return;
        }
        record::finish(
            &run,
            fx,
            bead,
            tip,
            &record::Ending {
                verdict,
                by,
                now: now(),
            },
            &|file, line| pack::test_id_at(git, tip, file, line),
        );
    };
    let ask = |input: &str| -> Option<Result<String, String>> {
        let mut cur = own()?;
        cur.begin_ask(now());
        if let Err(e) = record::write(&run, &cur) {
            return Some(Err(format!("the ask could not be noted: {e}")));
        }
        Some(deps.session(
            &set.model,
            PROMPT,
            input,
            Duration::from_secs(cur.cutoff_secs),
            &Tree {
                root: git.root(),
                rev: tip,
            },
        ))
    };
    if own().is_some_and(|r| r.is_stale(now())) {
        let why = Verdict::None("preparing it ran past its limit".into());
        finish(&why, EndedBy::Died);
        return Ok(());
    }
    let Some(mut answered) = ask(&text) else {
        return Ok(());
    };
    if let Ok(Verdict::None(why)) = answered.as_ref().map(|a| verdict::parse(a)) {
        let Some(again) = ask(&format!("{text}\n{}", verdict::reask(&why))) else {
            return Ok(());
        };
        answered = again;
    }
    let (verdict, by) = match answered {
        Ok(answer) => (verdict::parse(&answer), EndedBy::Session),
        Err(why) if why.starts_with(CUT) => (Verdict::None(why), EndedBy::Cut),
        Err(why) => (Verdict::None(why), EndedBy::Died),
    };
    finish(&verdict, by);
    Ok(())
}
