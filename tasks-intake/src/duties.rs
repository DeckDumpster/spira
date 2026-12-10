//! `duties`' row: the decision is the `duties` decider's, called on the decider contract with the
//! open duties, the fleet and the item states as declared facts. Here are the disk's release look,
//! the marks' runners and the operator mail's body.

use std::collections::BTreeSet;

use crate::Host;
use decider::{Ask, Decider, Values};
pub use deciders::duties::*;
use runtime::event::*;
use spira_store::lc_call::LcClient;
use task_kernel::decide::{Decides, Wiring};
use task_kernel::Settings;

/// The decider on its own stream, with the open duties, the fleet and the item states it declares
/// read by the scheduler.
pub fn registration(pinned: &std::collections::BTreeMap<String, String>) -> Registration {
    let values = Values::of(pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    let config = Decide::configure(&values).unwrap_or_else(|e| panic!("{NAME}: {e}"));
    let decide = Decide::default();
    let asks: Vec<Ask> = decide.declares().to_vec();
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: "duties.heard",
        source: None,
    };
    Registration::new(NAME, Decides::new(decide, config, wiring))
        .with_facts(&asks)
        .with_rows(crate::trigger_groom::row_codec::<Decide>(wiring))
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("duties/boot", STREAM, EventKind::new(TICK, ""))
}

/// The files the row wakes on: the `current` link.
pub fn files(s: &impl Settings) -> Vec<std::path::PathBuf> {
    s.task_config()
        .get("SPIRA_RELEASES")
        .map(|d| std::path::Path::new(d).join("current"))
        .into_iter()
        .collect()
}

/// The release facts the disk holds; the scheduler's is [`Disk`].
pub trait Releases {
    fn active(&self) -> Option<Active>;
    /// The item ids the commits of `commit` name, the last [`ITEM_WINDOW`] of them.
    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String>;
    /// Whether any commit of `commit`'s whole history names `item`.
    fn names(&self, commit: &str, item: &str) -> Result<bool, String>;
}

pub struct Disk {
    pub releases: std::path::PathBuf,
    pub repo: std::path::PathBuf,
    pub git: GitRead,
}

/// Runs git in a directory and answers stdout on exit 0.
pub type GitRead = fn(&std::path::Path, &[&str]) -> Result<Vec<u8>, String>;

impl Releases for Disk {
    fn active(&self) -> Option<Active> {
        let link = self.releases.join("current");
        let name = std::fs::read_link(&link)
            .ok()?
            .to_string_lossy()
            .trim_end_matches('/')
            .rsplit('/')
            .next()?
            .to_string();
        let commit = release::manifest::Manifest::load(&link).ok()?.commit;
        Some(Active { name, commit })
    }

    fn items(&self, commit: &str) -> Result<BTreeSet<String>, String> {
        let out = (self.git)(
            &self.repo,
            &["log", &format!("-n{ITEM_WINDOW}"), "--format=%s", commit],
        )?;
        Ok(String::from_utf8_lossy(&out)
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .filter(|t| t.contains('-') && !t.starts_with('-'))
            .map(str::to_string)
            .collect())
    }

    fn names(&self, commit: &str, item: &str) -> Result<bool, String> {
        let out = (self.git)(
            &self.repo,
            &[
                "log",
                "-1",
                "--fixed-strings",
                &format!("--grep={item}"),
                "--format=%H",
                commit,
            ],
        )?;
        Ok(!out.is_empty())
    }
}


/// `duties.release`: the release the link names, the items its commits name and the asked items
/// its whole history names, read from the disk and git.
pub fn run_release<E: Host + Needs>(e: &E, _: &str, spec: &EffectSpec) -> Result<String, String> {
    let ask: ReleaseAsk =
        serde_json::from_str(&spec.input).map_err(|e| format!("{RELEASE}: bad input: {e}"))?;
    let repo = e.home_repo_root().unwrap_or_default();
    release(
        &ask,
        &Disk {
            releases: ask.releases.clone().into(),
            repo: repo.into(),
            git: E::git_read,
        },
    )
}

/// [`run_release`] over `rel`.
pub fn release(ask: &ReleaseAsk, rel: &dyn Releases) -> Result<String, String> {
    let mut out = ReleaseLook {
        active: rel.active(),
        ..ReleaseLook::default()
    };
    if let Some(active) = &out.active {
        if ask.window {
            out.items = rel.items(&active.commit)?;
        }
        for item in &ask.named {
            if rel.names(&active.commit, item)? {
                out.named.insert(item.clone());
            }
        }
    }
    serde_json::to_string(&out).map_err(|e| e.to_string())
}

fn lc<E: Host>(e: &E) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(e.lc_socket())
}

/// The runner of [`MARK_DUE`]: the duty as the machine now holds it, and whether this call moved it.
pub fn mark_due(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "due")
}

/// The runner of [`MARK_OVERDUE`].
pub fn mark_overdue(lc: &LcClient, input: &str) -> Result<String, String> {
    mark(lc, input, "overdue")
}

/// The runner of [`MAIL`]: `send` is the operator mail.
pub fn mail(
    input: &str,
    send: &dyn Fn(&str, &str) -> Result<String, String>,
) -> Result<String, String> {
    let d: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let item = d
        .item
        .as_deref()
        .map(|i| format!(" on {i}"))
        .unwrap_or_default();
    send(
        &format!("Duty overdue: {}{item}", d.duty_id),
        &format!(
            "{} owes: {}\nDeadline passed at {}; state {}.\n",
            d.owner,
            d.text,
            duty::instant::utc(d.deadline),
            d.state
        ),
    )
}

fn mark(lc: &LcClient, input: &str, as_: &str) -> Result<String, String> {
    let duty: Duty = serde_json::from_str(input).map_err(|e| format!("bad input: {e}"))?;
    let reply = lc
        .call(&["mark-duty", &duty.duty_id, "--as", as_])
        .map_err(|e| format!("mark-duty {}: {e}", duty.duty_id))?;
    let (moved, row) = match reply.code {
        0 => (
            true,
            serde_json::from_str::<Duty>(&reply.out).map_err(|e| e.to_string())?,
        ),
        spira_store::lc_call::REFUSED => (false, duty),
        _ => return Err(format!("mark-duty {}: {}", duty.duty_id, reply.why())),
    };
    serde_json::to_string(&Marked { moved, duty: row }).map_err(|e| e.to_string())
}

// ---- the task's row ----

/// What this task needs of the host beyond the group's `Host`.
pub trait Needs: 'static {
    /// The checkout of the home repository, from the repo map.
    fn home_repo_root(&self) -> Result<String, String>;
    /// Runs git read-only in a directory and answers stdout on exit 0.
    fn git_read(dir: &std::path::Path, args: &[&str]) -> Result<Vec<u8>, String>;
}

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: crate::Host + Needs> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::Looks {
            wakes: READS,
            looks: LOOKS,
        },
        plane: runtime::Plane::Work,
        signal: &[],
        boot,
        cadence_ms: |_| 1_000,
        files,
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        effects: EFFECTS,
        runners: &[
            (RELEASE, run_release),
            (MARK_DUE, |e, _, s| mark_due(&lc(e), &s.input)),
            (MARK_OVERDUE, |e, _, s| mark_overdue(&lc(e), &s.input)),
        ],
        keys: &[KEYS],
        wake: |_, w| runtime::Wake { keys: true, ..w },
        build: |s| registration(&task_kernel::shape::pin(s, NAME, KEYS)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("duties.release", runtime::pools::EffectClass::Store),
    ("duties.mail", runtime::pools::EffectClass::Host),
    ("duties.mark-due", runtime::pools::EffectClass::Store),
    ("duties.mark-overdue", runtime::pools::EffectClass::Store),
];

#[cfg(test)]
impl Needs for crate::tests::Nowhere {
    fn home_repo_root(&self) -> Result<String, String> {
        unreachable!("no row is run here")
    }
    fn git_read(_: &std::path::Path, _: &[&str]) -> Result<Vec<u8>, String> {
        unreachable!("no row is run here")
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    struct Disked {
        active: Option<Active>,
        history: &'static [&'static str],
    }

    impl Releases for Disked {
        fn active(&self) -> Option<Active> {
            self.active.clone()
        }
        fn items(&self, _: &str) -> Result<BTreeSet<String>, String> {
            Ok(self.history.iter().take(1).map(|s| s.to_string()).collect())
        }
        fn names(&self, _: &str, item: &str) -> Result<bool, String> {
            Ok(self.history.contains(&item))
        }
    }

    #[test_id(t9qyxr1)]
    #[test]
    fn the_release_look_reads_the_window_and_the_named_items_only_for_the_active_release_and_when_asked() {
        let disk = Disked {
            active: Some(Active { name: "r".into(), commit: "c".into() }),
            history: &["a-1", "b-2"],
        };
        let ask = ReleaseAsk {
            window: true,
            named: vec!["b-2".into(), "z-9".into()],
            ..ReleaseAsk::default()
        };
        let look: ReleaseLook = serde_json::from_str(&release(&ask, &disk).unwrap()).unwrap();
        assert_eq!(look.items, ["a-1".to_string()].into());
        assert_eq!(look.named, ["b-2".to_string()].into());
        let bare: ReleaseLook =
            serde_json::from_str(&release(&ReleaseAsk::default(), &disk).unwrap()).unwrap();
        assert_eq!((bare.items.len(), bare.named.len()), (0, 0));
        let none = Disked { active: None, history: &["a-1"] };
        let look: ReleaseLook = serde_json::from_str(&release(&ask, &none).unwrap()).unwrap();
        assert_eq!(look, ReleaseLook::default());
    }
}
