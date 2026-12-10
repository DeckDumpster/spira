//! `mail.wake`'s row: its decision is the `mail-wake` decider's, called on the decider contract
//! with `mail.arrived` heard as an event; here are the observe that counts a mailbox's unread
//! mail and the runner that runs the reader's wake command. The row runs when a registered
//! mailbox's `new` or `cur` changes, never because time passed, and its wake runs through a halt.
//! The command is the operator's program; nothing here types into a pane.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use decider::{Decider, Values};
pub use deciders::mail_wake::*;
use runtime::event::{EventKind, Registration, RowCodec};
use task_kernel::decide::{Decides, Wiring};

pub const EFFECTS: &[&str] = &[OBSERVE, WAKE];
pub const KEYS: &[&str] = &[
    READERS_KEY,
    MAIL_KEY,
    SETTLE_KEY,
    SETTLE_EVENT_KEY,
    BACKOFF_KEY,
];

/// The config the decider is built with, from the keys pinned in `pinned`.
pub fn config(pinned: &BTreeMap<String, String>) -> Result<Config, String> {
    Decide::configure(&Values::of(
        pinned.iter().map(|(k, v)| (k.as_str(), v.as_str())),
    ))
}

/// [`config`] of the settings' keys, refused naming the task.
fn settled(settings: &impl task_kernel::Settings) -> Config {
    task_kernel::flow::refuse(
        NAME,
        task_kernel::flow::pinned(settings, KEYS).and_then(|p| config(&p)),
    )
}

/// The decider on its own stream.
pub fn registration(config: Config) -> Registration {
    let wiring = Wiring {
        stream: STREAM,
        wake: TICK,
        state: STATE,
        heard: HEARD,
        source: None,
    };
    Registration::new(NAME, Decides::new(Decide, config, wiring)).with_rows(RowCodec {
        stream: STREAM,
        also: &[],
        tag: STATE,
        split: runtime::rows::split_whole,
        join: runtime::rows::join_whole,
    })
}

pub fn boot() -> (&'static str, &'static str, EventKind) {
    ("mail.wake/boot", STREAM, EventKind::new(TICK, ""))
}

/// Each registered mailbox's `new` and `cur`.
pub fn watched(config: &Config) -> Vec<PathBuf> {
    config
        .readers
        .keys()
        .flat_map(|m| ["new", "cur"].map(|d| Path::new(&config.mail_root).join(m).join(d)))
        .collect()
}

/// [`OBSERVE`]: the unread count and the oldest unread message's age at `now`, unread by
/// `mail::maildir::is_unread` over `new/` and `cur/`. A missing mailbox is nothing unread.
pub fn observe(input: &str, now: std::time::SystemTime) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let u = unread(Path::new(&look.mailbox_dir), now);
    serde_json::to_string(&u).map_err(|e| e.to_string())
}

/// [`observe`]'s reading of `mailbox_dir` against `now`.
pub fn unread(mailbox_dir: &Path, now: std::time::SystemTime) -> Unread {
    let mut u = Unread::default();
    for path in mail::maildir::unread_entries(mailbox_dir) {
        let Ok(md) = path.metadata() else { continue };
        u.count += 1;
        let age = md
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .map_or(0, |d| d.as_secs());
        u.oldest_age_s = u.oldest_age_s.max(age);
    }
    u
}

/// [`WAKE`]: the reader's own wake command, run through the process port under its deadline.
/// Its stderr is the reason a refusal gives (the script's `wake failed: <why>`).
pub fn wake(proc: &dyn runtime::ports::Proc, input: &str) -> Result<String, String> {
    let w: Wake = serde_json::from_str(input).map_err(|e| format!("{WAKE}: bad input: {e}"))?;
    let (prog, args) = w
        .argv
        .split_first()
        .ok_or_else(|| format!("{WAKE}: {} has no wake command — refused", w.mailbox))?;
    let spec = runtime::ports::ProcSpec {
        prog: prog.clone(),
        args: args.to_vec(),
        stdin: vec![],
        deadline: std::time::Duration::from_millis(WAKE_DEADLINE_MS),
    };
    let out = proc.run(&spec)?;
    match out.code {
        Some(0) => Ok(format!(
            "{}: wake sent (attempt {})",
            w.mailbox,
            w.attempt + 1
        )),
        code => {
            let why = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(format!(
                "{}: wake failed (attempt {}, exit {}): {}",
                w.mailbox,
                w.attempt + 1,
                code.map_or("signal".into(), |c| c.to_string()),
                if why.is_empty() {
                    "reader not running?"
                } else {
                    &why
                }
            ))
        }
    }
}

// ---- the task's row ----

/// This task's row for a host whose settings are `S` and whose effects are `E`.
pub struct Row<S, E>(std::marker::PhantomData<(S, E)>);

impl<S: task_kernel::Settings + 'static, E: 'static> Row<S, E> {
    pub const TASK: task_kernel::Task<S, E> = task_kernel::Task {
        name: NAME,
        reads: task_kernel::Reads::None,
        plane: runtime::Plane::Signal,
        signal: &[],
        boot,
        cadence_ms: |s| Decide::min_gap_ms(&settled(s)),
        files: |s| watched(&settled(s)),
        units: |_| vec![],
        forge: &[],
        topics: &[],
        period: None,
        wake: task_kernel::wake::keep,
        effects: EFFECTS,
        runners: &[],
        keys: &[KEYS],
        build: |s| registration(settled(s)),
    };
}

/// The class each of this task's effects runs under.
pub const CLASSES: &[(&str, runtime::pools::EffectClass)] = &[
    ("mail.wake.observe", runtime::pools::EffectClass::Host),
    ("mail.wake.wake", runtime::pools::EffectClass::Host),
];

#[cfg(test)]
mod tests {
    use runtime::taskrig::{Requested, TaskRig};

    use super::*;

    fn pinned(set: &[(&str, &str)]) -> BTreeMap<String, String> {
        let mut m: BTreeMap<String, String> = [
            (READERS_KEY, "operator=wake-me --now\nquiet=\n"),
            (MAIL_KEY, "mail"),
            (SETTLE_KEY, "50"),
            (SETTLE_EVENT_KEY, "1"),
            (BACKOFF_KEY, "10 30"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        m.extend(set.iter().map(|(k, v)| (k.to_string(), v.to_string())));
        m
    }

    fn cfg() -> Config {
        config(&pinned(&[])).expect("config")
    }

    #[test_id(t948ks0)]
    #[test]
    fn the_decider_reads_reader_lines_as_the_mail_crate_does_and_keeps_only_those_with_a_command() {
        let text = "# c\n\na = x y\na = z\nb =\nc\n = q\nd=w\n\te\t=\tcmd  # not a comment\n  # indented comment\nf=g=h\n";
        let theirs: BTreeMap<String, String> = mail::maildir::reader_entries(text)
            .into_iter()
            .filter(|(_, cmd)| !cmd.is_empty())
            .collect();
        assert_eq!(readers(text), theirs);
    }

    #[test_id(txfs2xf)]
    #[test]
    fn the_row_runs_no_oftener_than_a_second_and_watches_each_readers_new_and_cur() {
        let fast = config(&pinned(&[(SETTLE_KEY, "0")])).expect("config");
        assert_eq!(Decide::min_gap_ms(&fast), 1_000);
        assert_eq!(Decide::min_gap_ms(&cfg()), 50_000);
        assert_eq!(
            watched(&cfg()),
            [PathBuf::from("mail/operator/new"), PathBuf::from("mail/operator/cur")]
        );
    }

    #[test_id(te9461j)]
    #[test]
    fn the_decider_names_the_wire_the_observe_and_the_wake_runner_read() {
        let look = Look {
            mailbox: "operator".into(),
            attempt: 2,
            mailbox_dir: "mail/operator".into(),
        };
        let u = Unread { count: 2, oldest_age_s: 5 };
        let w = wake_for(&cfg(), &look, u).expect("wake");
        let proc = Reader(Some(0), "", Default::default());
        let said = wake(&proc, &serde_json::to_string(&w).expect("json")).expect("sent");
        assert_eq!(said, "operator: wake sent (attempt 3)");
        let ran = proc.2.lock().expect("lock");
        assert_eq!(ran[0].prog, "wake-me");
        assert_eq!(ran[0].args[0], "--now");
        assert!(ran[0].args[1].contains("2 unread messages in operator"));
        assert_eq!(ran[0].deadline.as_millis() as u64, WAKE_DEADLINE_MS);
    }

    struct Reader(Option<i32>, &'static str, std::sync::Mutex<Vec<runtime::ports::ProcSpec>>);

    impl runtime::ports::Proc for Reader {
        fn run(&self, spec: &runtime::ports::ProcSpec) -> Result<runtime::ports::ProcOutput, String> {
            self.2.lock().expect("lock").push(spec.clone());
            Ok(runtime::ports::ProcOutput {
                code: self.0,
                stdout: vec![],
                stderr: self.1.as_bytes().to_vec(),
            })
        }
    }

    fn wake_input() -> String {
        let look = Look {
            mailbox: "operator".into(),
            attempt: 2,
            mailbox_dir: "mail/operator".into(),
        };
        let u = Unread { count: 2, oldest_age_s: 5 };
        serde_json::to_string(&wake_for(&cfg(), &look, u).expect("wake")).expect("json")
    }

    #[test_id(tie8a15)]
    #[test]
    fn a_reader_that_exits_nonzero_fails_the_wake_with_its_stderr_or_a_guess() {
        let e = wake(&Reader(Some(3), " no seat \n", Default::default()), &wake_input()).expect_err("failed");
        assert!(e.contains("exit 3") && e.contains("no seat"), "{e}");
        let e = wake(&Reader(None, "", Default::default()), &wake_input()).expect_err("failed");
        assert!(e.contains("signal") && e.contains("reader not running?"), "{e}");
    }

    #[test_id(tm7h9bg)]
    #[test]
    fn a_wake_with_no_command_or_a_broken_input_is_refused_before_anything_runs() {
        let proc = Reader(Some(0), "", Default::default());
        let empty = serde_json::to_string(&Wake { mailbox: "q".into(), attempt: 0, argv: vec![] }).expect("json");
        assert!(wake(&proc, &empty).expect_err("refused").contains("no wake command"));
        assert!(wake(&proc, "x").expect_err("refused").contains("bad input"));
        assert!(proc.2.lock().expect("lock").is_empty());
    }

    #[test_id(tyk1e5k)]
    #[test]
    fn the_unread_count_and_oldest_age_are_read_from_the_maildir_and_a_missing_mailbox_has_none() {
        let dir = testkit::TempDir::new("mail-wake-unread");
        std::fs::create_dir_all(dir.path().join("new")).expect("new");
        std::fs::write(dir.path().join("new/a"), "x").expect("mail");
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(90);
        let u = unread(dir.path(), later);
        assert_eq!(u.count, 1);
        assert!((89..=91).contains(&u.oldest_age_s), "{u:?}");
        assert_eq!(unread(&dir.path().join("nobody"), later), Unread::default());
    }

    fn rig(unread: Unread, wake_ok: bool) -> TaskRig {
        let body = serde_json::to_string(&unread).expect("json");
        let mut r = TaskRig::new(1, registration(cfg()))
            .expect("rig")
            .double(OBSERVE, move |_| Ok(body.clone()))
            .double(WAKE, move |_| if wake_ok { Ok(String::new()) } else { Err("down".into()) });
        let (_, stream, kind) = boot();
        r.tick(stream, kind).expect("boot");
        r
    }

    fn named<'a>(r: &'a TaskRig, name: &str) -> Vec<&'a Requested> {
        r.requested().iter().filter(|q| q.name == name).collect()
    }

    fn pending() -> Unread {
        Unread { count: 1, oldest_age_s: 30 }
    }

    #[test_id(tqdbxpi)]
    #[test]
    fn a_boot_looks_at_each_registered_mailbox_and_wakes_what_is_unread_and_nothing_else() {
        let r = rig(pending(), true);
        assert_eq!(named(&r, OBSERVE).len(), 1);
        let look: Look = serde_json::from_str(&named(&r, OBSERVE)[0].input).expect("look");
        assert_eq!((look.mailbox.as_str(), look.attempt), ("operator", 0));
        assert_eq!(look.mailbox_dir, "mail/operator");
        assert_eq!(named(&r, WAKE).len(), 1);
        assert!(named(&rig(Unread::default(), true), WAKE).is_empty());
    }

    #[test_id(ttnsdje)]
    #[test]
    fn a_wake_is_asked_again_after_its_backoff_step_whether_it_sent_or_failed() {
        for ok in [true, false] {
            let mut r = rig(pending(), ok);
            assert_eq!(named(&r, WAKE).len(), 1);
            r.advance(9_999).expect("advance");
            assert_eq!(named(&r, WAKE).len(), 1);
            r.advance(1).expect("advance");
            assert_eq!(named(&r, WAKE).len(), 2);
            assert_eq!(named(&r, WAKE)[1].key, "mail.wake/operator/1");
        }
    }

    #[test_id(thtctfv)]
    #[test]
    fn an_arrival_of_an_event_kind_settles_for_the_event_window_and_any_other_for_the_settle_window() {
        let mut r = rig(pending(), true);
        let seen = named(&r, OBSERVE).len();
        let arrival = |kind_event| {
            let a = Arrived { mailbox: "operator".into(), kind_event };
            EventKind::new(ARRIVED, &serde_json::to_string(&a).expect("json"))
        };
        r.deliver("mail/operator", arrival(true)).expect("deliver");
        r.advance(999).expect("advance");
        assert_eq!(named(&r, OBSERVE).len(), seen);
        r.advance(1).expect("advance");
        assert_eq!(named(&r, OBSERVE).len(), seen + 1, "the event window is SPIRA_MAIL_SETTLE_EVENT");
        r.deliver("mail/operator", arrival(false)).expect("deliver");
        r.advance(49_999).expect("advance");
        assert_eq!(named(&r, OBSERVE).len(), seen + 1);
        r.advance(1).expect("advance");
        assert_eq!(named(&r, OBSERVE).len(), seen + 2, "the settle window is SPIRA_MAIL_SETTLE");
    }

    #[test_id(t9jvxrc)]
    #[test]
    fn an_arrival_for_an_unregistered_mailbox_arms_nothing() {
        let mut r = rig(Unread::default(), true);
        let seen = named(&r, OBSERVE).len();
        let k = Arrived { mailbox: "stranger".into(), kind_event: false };
        r.deliver(
            "mail/stranger",
            EventKind::new(ARRIVED, &serde_json::to_string(&k).expect("json")),
        )
        .expect("deliver");
        r.advance(60_000).expect("advance");
        assert_eq!(named(&r, OBSERVE).len(), seen);
    }
}
