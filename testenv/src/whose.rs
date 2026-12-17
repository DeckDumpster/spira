//! Which bead a host object names, and whether anything live still owns it. The session's
//! removal (`session-reap`) and the leftover check read a container through here, so the two
//! agree on whose it is.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use spira_store::lc_call::LcClient;
use spira_store::lc_state::Row;

use crate::container::{DEFAULT_NAME, TESTENV_LABEL, UNIT_TARGET_VOLUME};
use crate::docker::OWNER_LABEL;

/// One container as `container inspect` describes it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Container {
    pub name: String,
    /// The fields that can name a session: mounts, working directory, create command, labels,
    /// command and entrypoint.
    pub text: String,
    /// Epoch seconds; `None` when the backend gave no readable time.
    pub created: Option<i64>,
    /// Whether `testenv` started it.
    pub testenv_made: bool,
}

fn strings(v: &serde_json::Value, out: &mut Vec<String>) {
    match v {
        serde_json::Value::String(s) => out.push(s.clone()),
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(m) => m.iter().for_each(|(k, x)| {
            out.push(k.clone());
            strings(x, out)
        }),
        _ => {}
    }
}

/// `container inspect` output as containers.
pub fn containers_of(inspect: &str) -> Result<Vec<Container>, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(inspect).map_err(|e| format!("unparsed inspect: {e}"))?;
    let marks = [
        TESTENV_LABEL.split('=').next().unwrap_or_default(),
        OWNER_LABEL,
    ];
    Ok(rows
        .iter()
        .map(|r| {
            let name = r["Name"]
                .as_str()
                .or_else(|| r["Id"].as_str())
                .unwrap_or_default()
                .trim_start_matches('/')
                .to_string();
            let mut text = Vec::new();
            for v in [
                &r["Mounts"],
                &r["Config"]["WorkingDir"],
                &r["Config"]["CreateCommand"],
                &r["Config"]["Labels"],
                &r["Config"]["Cmd"],
                &r["Config"]["Entrypoint"],
            ] {
                strings(v, &mut text);
            }
            Container {
                name,
                text: text.join("\n"),
                created: r["Created"]
                    .as_str()
                    .and_then(strand::timefmt::parse_rfc3339),
                testenv_made: r["Config"]["Labels"]
                    .as_object()
                    .is_some_and(|l| marks.iter().any(|m| l.contains_key(*m))),
            }
        })
        .collect())
}

/// The fixture and warm containers the harness keeps across sessions.
pub fn made_by_harness(name: &str) -> bool {
    [DEFAULT_NAME, UNIT_TARGET_VOLUME, crate::warm::PREFIX]
        .iter()
        .any(|p| name.starts_with(p))
}

/// The prefixes a worktree path of this instance starts with, as configured and as resolved.
pub fn worktree_markers(run: &Path) -> Vec<String> {
    let root = run.join("worktree");
    let mut out = vec![format!("{}{}", root.display(), std::path::MAIN_SEPARATOR)];
    if let Ok(real) = std::fs::canonicalize(&root) {
        let real = format!("{}{}", real.display(), std::path::MAIN_SEPARATOR);
        if !out.contains(&real) {
            out.push(real);
        }
    }
    out
}

/// A bead a text names by path, and whether it names the bead's gate tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Naming {
    pub bead: String,
    pub gate_tree: bool,
}

/// What ends a path segment in a mount, a command line or a unit property. Anything else
/// continues the name, so the segment is not the bead's.
fn ends_segment(c: char) -> bool {
    !(c.is_alphanumeric() || "._-~".contains(c))
}

/// The beads `text` names after one of `markers` by a whole path segment: the bead's worktree or
/// its `.gate.<repo>.<repo>-<bead>` tree. An id elsewhere attributes nothing.
pub fn named_under(text: &str, markers: &[String]) -> Vec<Naming> {
    named(text, markers, true)
}

/// The same under any `worktree` directory, for what the harness reads beyond containers.
pub fn named_anywhere(text: &str) -> Vec<Naming> {
    let sep = std::path::MAIN_SEPARATOR;
    named(text, &[format!("{sep}worktree{sep}")], false)
}

fn named(text: &str, markers: &[String], anchored: bool) -> Vec<Naming> {
    let mut found: Vec<Naming> = Vec::new();
    let mut hits: Vec<(usize, usize)> = markers
        .iter()
        .flat_map(|m| text.match_indices(m.as_str()).map(|(at, _)| (at, m.len())))
        .collect();
    hits.sort_unstable();
    for (at, len) in hits {
        // The root starts a path here; inside a longer one it is another directory.
        let inside = anchored
            && text[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c == '/' || !ends_segment(c));
        if inside {
            continue;
        }
        let rest = &text[at + len..];
        let segment = rest.split(ends_segment).next().unwrap_or_default();
        let gate_tree = segment.starts_with(".gate.");
        let id = if gate_tree {
            beads_named(segment).pop()
        } else {
            crate::reap::worktree_id(segment).map(str::to_string)
        };
        let Some(bead) = id else { continue };
        match found.iter_mut().find(|n| n.bead == bead) {
            Some(n) => n.gate_tree |= gate_tree,
            None => found.push(Naming { bead, gate_tree }),
        }
    }
    found
}

/// Every bead id in `text`, in order of first appearance: `sp-` after a non-alphanumeric, then its base-36 run and `.<n>` children.
pub fn beads_named(text: &str) -> Vec<String> {
    let b = text.as_bytes();
    let mut found: Vec<String> = Vec::new();
    let mut from = 0;
    while let Some(i) = text[from..].find("sp-").map(|i| i + from) {
        from = i + 3;
        if i > 0 && b[i - 1].is_ascii_alphanumeric() {
            continue;
        }
        let run = |at: usize, ok: fn(&u8) -> bool| {
            b[at..]
                .iter()
                .position(|c| !ok(c))
                .map_or(b.len(), |n| n + at)
        };
        let mut end = run(from, |c| c.is_ascii_lowercase() || c.is_ascii_digit());
        while b.get(end) == Some(&b'.') && b.get(end + 1).is_some_and(u8::is_ascii_digit) {
            end = run(end + 1, u8::is_ascii_digit);
        }
        let id = &text[i..end];
        if crate::reap::is_bead_id(id) && !found.iter().any(|f| f == id) {
            found.push(id.to_string());
        }
    }
    found
}

/// The beads whose gate tree is locked now: a gate holds `<run>/worktree/.gate.<repo>.<tree key>.lock` for its whole trial.
pub fn gating(run: &Path) -> Result<BTreeSet<String>, String> {
    let dir = run.join("worktree");
    let files = match std::fs::read_dir(&dir) {
        Ok(files) => files,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    };
    let locks: Vec<PathBuf> = files
        .flatten()
        .map(|f| f.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".gate.") && n.ends_with(".lock"))
        })
        .collect();
    Ok(hel::lock_holders::holders(&locks)
        .iter()
        .filter(|h| !h.suspect())
        .flat_map(|h| {
            beads_named(
                &h.lock
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            )
        })
        .collect())
}

/// Whether `batches-of` answers any unfinished round naming the bead.
pub fn rounds_named(answer: &str) -> Result<bool, String> {
    let rows: Vec<serde_json::Value> =
        serde_json::from_str(answer.trim()).map_err(|e| format!("batches-of: {e}"))?;
    Ok(!rows.is_empty())
}

/// Whether a live gate run or a live round of the bead owns what it started. `Err` when that cannot be told.
pub fn run_live(run: &Path, lc: &LcClient, bead: &str) -> Result<bool, String> {
    if gating(run)?.contains(bead) {
        return Ok(true);
    }
    rounds_named(
        &lc.answer(&["batches-of", bead])
            .map_err(|e| e.to_string())?,
    )
}

/// A session that still owns its bead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Live {
    /// When the row entered the holder's claim, epoch seconds.
    pub since: Option<i64>,
    pub manual: bool,
}

/// What a removal asks before it takes a container.
pub trait Liveness {
    /// The live session of `bead`. `ending` is set by a session's own end, naming its holder
    /// (empty when unknown): that session is not live. `Err` when it cannot be told.
    fn session(&self, bead: &str, ending: Option<&str>) -> Result<Option<Live>, String>;
    fn run_live(&self, bead: &str) -> Result<bool, String>;
}

/// `gone` answers whether a holder's process has provably ended; `pidfile` whether a holder
/// pidfile of the bead is alive, which after the row has moved on is only a session winding down.
pub fn live_of(
    row: Option<&Row>,
    ending: Option<&str>,
    gone: &dyn Fn(&str) -> bool,
    pidfile: &dyn Fn() -> bool,
) -> Option<Live> {
    match row {
        // A manual hold is not the session that is ending.
        Some(r) if ending.is_none() && r.manually_held() => Some(Live {
            since: None,
            manual: true,
        }),
        Some(r) if r.working() => {
            let holder = r.holder.as_deref().unwrap_or_default();
            let ended = match ending {
                Some(e) => holder.is_empty() || e == holder || gone(holder),
                None => !holder.is_empty() && gone(holder),
            };
            (!ended).then_some(Live {
                since: r.since,
                manual: false,
            })
        }
        _ => (ending.is_none() && pidfile()).then_some(Live {
            since: None,
            manual: false,
        }),
    }
}

/// The lifecycle store, the gate locks and the holder pidfiles of this host.
pub struct HostLiveness {
    pub run: PathBuf,
    pub lc: Result<LcClient, String>,
}

impl HostLiveness {
    fn lc(&self) -> Result<&LcClient, String> {
        self.lc.as_ref().map_err(Clone::clone)
    }
}

impl Liveness for HostLiveness {
    fn session(&self, bead: &str, ending: Option<&str>) -> Result<Option<Live>, String> {
        let rows = spira_store::lc_state::list_ids_on(self.lc()?, &[bead.to_string()])?;
        let row = rows.iter().find(|r| r.bead_id == bead);
        Ok(live_of(
            row,
            ending,
            &|holder| {
                spira_config::session::session_gone(holder, &spira_config::admission::RealProcs)
            },
            &|| hel::reap::holder_alive(&self.run, bead),
        ))
    }

    fn run_live(&self, bead: &str) -> Result<bool, String> {
        run_live(&self.run, self.lc()?, bead)
    }
}

#[cfg(test)]
pub mod fake {
    use std::collections::{BTreeMap, BTreeSet};

    use super::{Live, Liveness};

    /// Nothing is live but what a test says is.
    #[derive(Default)]
    pub struct Host {
        pub sessions: BTreeMap<String, Live>,
        /// The holder of each live session, which that session's own end excludes.
        pub holders: BTreeMap<String, String>,
        pub runs: BTreeSet<String>,
        pub silent: BTreeSet<String>,
    }

    impl Liveness for Host {
        fn session(&self, bead: &str, ending: Option<&str>) -> Result<Option<Live>, String> {
            if self.silent.contains(bead) {
                return Err("no answer".into());
            }
            if ending.is_some_and(|e| self.holders.get(bead).is_some_and(|h| h == e)) {
                return Ok(None);
            }
            Ok(self.sessions.get(bead).copied())
        }
        fn run_live(&self, bead: &str) -> Result<bool, String> {
            Ok(self.runs.contains(bead))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marks() -> Vec<String> {
        vec!["r/worktree/".to_string()]
    }

    #[test_id(tdixyhm)]
    #[test]
    fn a_bead_is_named_by_a_whole_path_segment_under_the_worktree_root_and_by_nothing_else() {
        let named = |t: &str| {
            named_under(t, &marks())
                .into_iter()
                .map(|n| (n.bead, n.gate_tree))
                .collect::<Vec<_>>()
        };
        let one = |b: &str, g: bool| vec![(b.to_string(), g)];
        assert_eq!(named("r/worktree/sp-a:/src"), one("sp-a", false));
        assert_eq!(named("cd r/worktree/sp-a&&make"), one("sp-a", false));
        assert_eq!(named("tee<r/worktree/sp-a|wc"), one("sp-a", false));
        assert_eq!(named("x r/worktree/concierge-sp-a/t"), one("sp-a", false));
        assert_eq!(named("r/worktree/sp-a.1"), one("sp-a.1", false));
        assert_eq!(
            named("r/worktree/.gate.spira.spira-sp-a/x"),
            one("sp-a", true)
        );
        assert_eq!(
            named("r/worktree/sp-a\nr/worktree/.gate.spira.spira-sp-a"),
            one("sp-a", true)
        );
        for none in [
            "bead=sp-a",
            "r/worktree/sp-a_old/x",
            "r/worktree/sp-a~1",
            "other/worktree/sp-a",
            "x/r/worktree/sp-a",
            "r/worktree/x-sp-a",
        ] {
            assert!(named(none).is_empty(), "{none}");
        }
    }

    fn row(state: &str, holder: &str, holds: &[&str]) -> Row {
        Row {
            bead_id: "sp-a".into(),
            state: state.into(),
            holder: (!holder.is_empty()).then(|| holder.to_string()),
            holds: holds.iter().map(|h| h.to_string()).collect(),
            since: Some(50),
            ..Default::default()
        }
    }

    #[test_id(t8ljlfy)]
    #[test]
    fn the_session_being_ended_and_a_holder_whose_process_is_gone_are_not_live() {
        let gone = |h: &str| h == "dead";
        let live = |r: &Row, ending: Option<&str>, pidfile: bool| {
            live_of(Some(r), ending, &gone, &|| pidfile)
        };
        let working = row("WORKING", "me", &[]);
        let at_50 = Some(Live {
            since: Some(50),
            manual: false,
        });
        assert_eq!(live(&working, None, false), at_50);
        assert_eq!(live(&working, Some("me"), false), None);
        assert_eq!(live(&working, Some("other"), false), at_50);
        assert_eq!(live(&row("WORKING", "dead", &[]), None, false), None);
        let submitted = row("SUBMITTED", "", &[]);
        assert_eq!(live(&submitted, Some("me"), true), None);
        assert!(live(&submitted, None, true).is_some());
        assert_eq!(live(&submitted, None, false), None);
        let held = row("WORKING", "me", &["manual"]);
        assert!(live(&held, None, false).is_some_and(|l| l.manual));
        assert_eq!(live(&held, Some("me"), false), None);
    }

    #[test_id(td6jfk6)]
    #[test]
    fn the_labels_testenv_starts_a_container_with_mark_it_as_testenvs() {
        let args = crate::runtime::podman_run_args(&crate::runtime::RunRequest::default());
        let owner = args.iter().skip_while(|a| *a != "--label").nth(1).unwrap();
        for label in [owner.as_str(), TESTENV_LABEL] {
            let (key, value) = label.split_once('=').unwrap();
            let inspect = serde_json::json!([{"Config": {"Labels": {key: value}}}]);
            assert!(
                containers_of(&inspect.to_string()).unwrap()[0].testenv_made,
                "{label}"
            );
        }
    }
}
