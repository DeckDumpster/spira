//! `batcher.forge`'s row: its decision is the `batcher-forge` decider's, called on the decider
//! contract; here are the runners that read the pool, git and files for it and make the forge,
//! git and container actions and the writes it asks for.

use std::collections::BTreeMap;

use decider::Decider;
use runtime::event::*;
use task_kernel::decide::{Decides, Wiring};

pub use deciders::batcher_forge::*;

/// The decider on its own stream, with the store reads it declares made by the scheduler.
pub fn registration(pinned: BTreeMap<String, String>) -> Registration {
    let decide = Decide::default();
    let asks = decide.declares().to_vec();
    let config = Decide::configure(&decider::Values::of(
        pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
    .unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "batcher.forge.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(runtime::row_codec!(STREAM, STATE, ROW_PARTS))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("batcher.forge/boot", STREAM, EventKind::new(TICK, ""))
}

const ROW_PARTS: &[runtime::rows::Part] = &[
    runtime::rows::Part::Map {
        name: "repos",
        drop: &[],
    },
    runtime::rows::Part::Map {
        name: "asked",
        drop: &[],
    },
];

/// The runners. The cut, the corpus and the withdrawals are [`crate::batcher_local`]'s seam; the
/// forge's own are the queue's arming, the shots and the PR.
pub mod edge {
    use batcher_cut::io;

    use super::{ObserveIn, Opened, Repo, Snapshot};
    use crate::batcher_local::{
        edge::{leg, Ports},
        Leg,
    };

    fn json<T: serde::Serialize>(v: &T) -> Result<String, String> {
        serde_json::to_string(v).map_err(|e| e.to_string())
    }

    /// One repo's pool read, as the probe puts it in the snapshot.
    pub fn pool_snapshot(env: &io::Env, repo: &io::Repo) -> Result<Repo, String> {
        let (certified, left_out) = io::certified_pool_left_out(env, repo)?;
        Ok(Repo {
            conditions_over: io::conditions_over(env, repo),
            ..super::observed_repo(certified, left_out, None, io::resolve_base_sha(repo)?)
        })
    }

    /// The probe: every `queue` repo's certified pool, read from the rows the store listed for the
    /// decider; the open batches are the decider's own facts.
    pub fn observe(p: &Ports, input: &str) -> Result<String, String> {
        let asked: ObserveIn =
            serde_json::from_str(input).map_err(|e| format!("observe: bad input: {e}"))?;
        let env = (p.env)()?;
        io::lc_forget(&env);
        if let Some(rows) = asked
            .pool
            .and_then(|p| serde_json::from_str::<Vec<serde_json::Value>>(&p).ok())
        {
            *env.lc_handed.lock().unwrap_or_else(|e| e.into_inner()) = Some(rows);
        }
        let reg = io::registry(&env);
        let mut snap = Snapshot {
            now_ms: asked.now_ms,
            ..Snapshot::default()
        };
        for name in reg.names().into_iter().filter(|n| reg.land(n) == "queue") {
            let repo = (p.repo)(&env, &name)?;
            snap.repos.insert(name, pool_snapshot(&env, &repo)?);
        }
        json(&snap)
    }

    pub fn note_left_out(p: &Ports, input: &str) -> Result<String, String> {
        crate::batcher_local::edge::note_left_out(p, input)
    }

    /// `forge pr-arm-queue`: the repo's merge queue is armed before a batch settles.
    pub fn arm(p: &Ports, input: &str) -> Result<String, String> {
        let (env, leg) = ((p.env)()?, leg(super::ARM, input)?);
        io::forge_arm_queue(&(p.repo)(&env, &leg.repo)?)?;
        Ok("{}".into())
    }

    pub fn fetch(p: &Ports, input: &str) -> Result<String, String> {
        crate::batcher_local::edge::fetch(p, input)
    }

    pub fn assemble(p: &Ports, input: &str) -> Result<String, String> {
        crate::batcher_local::edge::assemble(p, input)
    }

    pub fn withdraw(p: &Ports, input: &str) -> Result<String, String> {
        crate::batcher_local::edge::withdraw(p, input)
    }

    /// `testenv shots` for the opened PR's head, posted on the PR as a comment; best effort.
    pub fn shots(p: &Ports, input: &str) -> Result<String, String> {
        let (env, leg) = ((p.env)()?, leg(super::SHOTS, input)?);
        let loom = spira_config::process::cfg("SPIRA_LOOM_ADDR").ok();
        post_shots(&env, &(p.repo)(&env, &leg.repo)?, &leg, loom.as_deref())
    }

    /// [`shots`] on a resolved repo.
    pub fn post_shots(
        env: &io::Env,
        repo: &io::Repo,
        leg: &Leg,
        loom: Option<&str>,
    ) -> Result<String, String> {
        let section = io::batch_shots_section(
            &env.testenv_bin,
            &env.run,
            loom,
            &repo.name,
            &leg.base,
            &leg.head,
        );
        if !section.is_empty() {
            io::forge_pr_comment(repo, &leg.pr, &section)?;
        }
        Ok(section)
    }

    /// The batch PR (`open_round_pr`) for the round the decider asks to open; nothing is opened
    /// while a member moved since the round was built, and the answer names them.
    pub fn batch_open(p: &Ports, input: &str) -> Result<String, String> {
        let (env, leg) = ((p.env)()?, leg(super::BATCH_OPEN, input)?);
        let repo = (p.repo)(&env, &leg.repo)?;
        json(&open_pr(&env, &repo, &leg)?)
    }

    /// [`batch_open`] on a resolved repo.
    pub fn open_pr(env: &io::Env, repo: &io::Repo, leg: &Leg) -> Result<Opened, String> {
        let members: Vec<batcher::core::Member> = leg
            .members
            .iter()
            .map(|(id, tip)| batcher::core::Member {
                id: id.clone(),
                tip: tip.clone(),
                title: String::new(),
                priority: None,
                express: false,
                base_fix: false,
                certified_at: 0,
                stack: Default::default(),
                blocked_by: vec![],
                provisional: false,
                entangled: vec![],
            })
            .collect();
        let moved = io::moved_members(repo, &leg.base, &members);
        if !moved.is_empty() {
            return Ok(Opened {
                moved,
                ..Opened::default()
            });
        }
        let head = io::head_of(std::path::Path::new(&leg.wt))?;
        // No shots here: a capture outlives this effect's deadline; `shots` comments them later.
        let (pr, armed) = batcher_cut::open_round_pr(
            env,
            repo,
            &members,
            &head,
            "",
            spira_config::vtime::now_epoch(),
            None,
            None,
            None,
        )?;
        if let Err(e) = armed {
            eprintln!("batcher.forge {}: PR {pr} opened, auto-merge not armed ({e}) — the reconciler arms it", leg.repo);
        }
        Ok(Opened {
            pr,
            head,
            ..Opened::default()
        })
    }

    /// The judgement a twice-red round files against its members.
    pub fn file(p: &Ports, input: &str) -> Result<String, String> {
        let (env, leg) = ((p.env)()?, leg(super::FILE, input)?);
        let repo = (p.repo)(&env, &leg.repo)?;
        let j = batcher::core::Judgement {
            source: batcher::core::RedSource::Local,
            suites: vec![],
        };
        let ids: Vec<String> = leg.members.iter().map(|(id, _)| id.clone()).collect();
        io::file_judgement(&env, &repo, &j, &ids, &leg.why, None)
    }

    pub fn verdict_write(p: &Ports, input: &str) -> Result<String, String> {
        let (env, leg) = ((p.env)()?, leg(super::VERDICT_WRITE, input)?);
        io::write_local_verdict(&env, &leg.repo, &leg.bead, &leg.why);
        Ok("{}".into())
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: &[
                "lifecycle/",
                "planning/",
                "batches/",
                "readiness/",
                "deliveries/",
            ],
            looks: &["locks/lifecycle/"],
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| CADENCE_MS,
        files: task_kernel::dirs::repo_map_files,
        units: |_| vec![],
        forge: &[runtime::ForgeKind::PullRequest],
        topics: &[task_kernel::topics::ALL_REF_TOPICS],
        period: None,
        effects: EFFECTS,
        runners: &[],
        keys: &[KEYS],
        wake: task_kernel::wake::keep,
        build: |s| registration(task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = {
    use runtime::pools::EffectClass::*;
    &[
        ("batcher.forge.arm", Forge),
        ("batcher.forge.assemble", Git),
        ("batcher.forge.batch_open", Forge),
        ("batcher.forge.fetch", Git),
        ("batcher.forge.file", Store),
        ("batcher.forge.note_left_out", Store),
        ("batcher.forge.observe", Store),
        ("batcher.forge.shots", Container),
        ("batcher.forge.verdict_write", Store),
        ("batcher.forge.withdraw", Store),
    ]
};
