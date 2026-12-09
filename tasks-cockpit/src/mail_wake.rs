//! Task `mail.wake`: a registered reader is woken while its mailbox has unread mail. Replaces
//! the wake half of `spira/spira-mail-deliver.sh` (`_settle_wait`, `_kick`, `_wake_loop`); the
//! watch half is the `mail.arrived` source. Pattern P3: no timer of its own.
//!
//! # Tick
//!
//! A [`mail_arrived::ARRIVED`] on `mail/<mailbox>` for a mailbox `SPIRA_MAIL_READERS` gives a
//! wake command (one with an empty command is read, not woken) arms one [`DUE`] timer on that stream after the settle window — `SPIRA_MAIL_SETTLE` seconds,
//! `SPIRA_MAIL_SETTLE_EVENT` when the newest mail is a machine `--kind event` — so a burst is one
//! wake: arming the timer again replaces the one waiting.
//!
//! Its own [`BOOT`] tick, once at boot, is the sweep: it sends a [`DUE`] at the last attempt to
//! every registered mailbox, so a retry chain a restart forgot (timers live in memory) resumes at
//! the slowest step. One chain per mailbox survives: the in-flight check, and the timer an
//! outcome arms replacing the one waiting. The row also runs when a registered mailbox's `new` or
//! `cur` changes, and then looks at every mailbox as a first attempt; it never runs because time
//! passed.
//!
//! # Observe
//!
//! On [`DUE`], the memory-only probe [`OBSERVE`] reads `<SPIRA_MAIL>/<mailbox>`: how many
//! messages are unread (`mail::maildir::is_unread`, over `new/` and `cur/`) and how old the
//! oldest is. Nothing else; reading is the ack.
//!
//! # Decide
//!
//! [`decide`]: nothing unread is silence and ends the retries (a mailbox with nothing unread is
//! never woken); unread mail is one [`WAKE`] with the script's line. A wake already in flight on
//! the stream is not doubled. The wake's outcome, success or not, arms the next [`DUE`] after
//! `SPIRA_MAIL_WAKE_BACKOFF`'s step for that attempt, the last step repeating, for as long as mail
//! stays unread.
//!
//! # Act
//!
//! [`WAKE`] runs the reader's operator-declared wake command (the `SPIRA_MAIL_READERS` value,
//! split on whitespace, as the script's unquoted `$wake_cmd`) with the line as its last
//! argument, through `runtime::ports::Proc` under [`WAKE_DEADLINE_MS`], class host. The command is
//! the operator's program; nothing here types into a pane. The wake is a Signal effect: it runs through a halt.
//!
//! # Replaces
//!
//! `spira-mail-deliver-<instance>.service` (with the source), its `flock` per mailbox (the
//! in-flight check), `sleep` backoff (timers), the oldest-unread and unread-count probes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runtime::event::*;
use serde::{Deserialize, Serialize};

use super::mail_arrived::{self, Arrived};
use task_kernel::{Reads, Settings, Task};

pub const NAME: &str = "mail.wake";
/// The task's own stream: its boot tick lands here; the work happens on `mail/<mailbox>`.
pub const STREAM: &str = "task.mail.wake";
pub const BOOT: EventKindTag = "mail.wake.boot";
/// The body of the boot tick; the ticks a change of a mailbox's files wakes the row with carry [`CHANGED`].
const FIRST: &str = "boot";
const CHANGED: &str = "changed";
/// A wake attempt is due for one mailbox: body [`Due`].
pub const DUE: EventKindTag = "mail.wake.due";
pub const OBSERVE: &str = "mail.wake.observe";
pub const WAKE: &str = "mail.wake.wake";
pub const EFFECTS: &[&str] = &[OBSERVE, WAKE];
pub const KEYS: &[&str] = &[
    "SPIRA_MAIL_READERS",
    "SPIRA_MAIL",
    "SPIRA_MAIL_SETTLE",
    "SPIRA_MAIL_SETTLE_EVENT",
    "SPIRA_MAIL_WAKE_BACKOFF",
];

const OBSERVE_DEADLINE_MS: u64 = 5_000;
/// A reader's wake is one try (`concierge.sh wake`): it delivers or refuses at once.
pub const WAKE_DEADLINE_MS: u64 = 30_000;

/// The body of [`DUE`]: which mailbox, and which attempt this is (0 is the first).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due {
    pub mailbox: String,
    pub attempt: usize,
}

/// The probe's input.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    pub mailbox: String,
    pub attempt: usize,
    pub mailbox_dir: PathBuf,
}

/// The probe's answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub count: usize,
    pub oldest_age_s: u64,
}

/// The wake's input: the argv to run, and for which attempt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wake {
    pub mailbox: String,
    pub attempt: usize,
    pub argv: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MailWake {
    /// Mailbox → its reader's wake command, from `SPIRA_MAIL_READERS`.
    pub readers: BTreeMap<String, String>,
    pub mail_root: PathBuf,
    pub settle_ms: u64,
    pub settle_event_ms: u64,
    /// `SPIRA_MAIL_WAKE_BACKOFF`, in milliseconds; never empty.
    pub backoff_ms: Vec<u64>,
}

/// Each mailbox with a wake command to run, by the line rules of
/// [`mail::maildir::reader_entries`]; an empty command registers no wake.
pub fn readers(text: &str) -> BTreeMap<String, String> {
    mail::maildir::reader_entries(text)
        .into_iter()
        .filter(|(_, cmd)| !cmd.is_empty())
        .collect()
}

fn secs(key: &str, v: &str) -> Result<u64, String> {
    v.trim()
        .parse::<u64>()
        .map(|s| s * 1000)
        .map_err(|_| format!("{key}={v:?} is not a whole number of seconds — refusing"))
}

/// The line the script's wake carried, word for word.
pub fn line(mailbox: &str, u: Unread) -> String {
    format!(
        "You have {} unread messages in {mailbox}, oldest {}s old — mail list {mailbox} --unread",
        u.count, u.oldest_age_s
    )
}

/// What one look at a mailbox calls for: a wake (the argv to run), or nothing when the mailbox
/// is unregistered or has nothing unread.
pub fn decide(cfg: &MailWake, look: &Look, u: Unread) -> Option<Wake> {
    if u.count == 0 {
        return None;
    }
    let cmd = cfg.readers.get(&look.mailbox)?;
    let mut argv: Vec<String> = cmd.split_whitespace().map(str::to_string).collect();
    argv.push(line(&look.mailbox, u));
    Some(Wake {
        mailbox: look.mailbox.clone(),
        attempt: look.attempt,
        argv,
    })
}

impl MailWake {
    pub fn from_settings(settings: &impl task_kernel::Settings) -> Result<Self, String> {
        let p = task_kernel::flow::pinned(settings, KEYS)?;
        let get = |k: &str| p.get(k).cloned().unwrap_or_default();
        let backoff_ms = get("SPIRA_MAIL_WAKE_BACKOFF")
            .split_whitespace()
            .map(|s| secs("SPIRA_MAIL_WAKE_BACKOFF", s))
            .collect::<Result<Vec<_>, _>>()?;
        if backoff_ms.is_empty() {
            return Err(
                "SPIRA_MAIL_WAKE_BACKOFF is empty — a wake needs at least one retry step; refusing"
                    .into(),
            );
        }
        Ok(MailWake {
            readers: readers(&get("SPIRA_MAIL_READERS")),
            mail_root: PathBuf::from(get("SPIRA_MAIL")),
            settle_ms: secs("SPIRA_MAIL_SETTLE", &get("SPIRA_MAIL_SETTLE"))?,
            settle_event_ms: secs("SPIRA_MAIL_SETTLE_EVENT", &get("SPIRA_MAIL_SETTLE_EVENT"))?,
            backoff_ms,
        })
    }

    pub fn registration(self) -> Registration {
        Registration::new(NAME, self)
    }

    pub fn boot() -> (&'static str, &'static str, EventKind) {
        ("mail.wake/boot", STREAM, EventKind::new(BOOT, FIRST))
    }

    /// The shortest time between two runs of the row: the settle window, at least a second.
    pub fn cadence_ms(&self) -> u64 {
        self.settle_ms.max(1_000)
    }

    /// Each registered mailbox's `new` and `cur`.
    pub fn watched(&self) -> Vec<PathBuf> {
        self.readers
            .keys()
            .flat_map(|m| ["new", "cur"].map(|d| self.mail_root.join(m).join(d)))
            .collect()
    }

    /// The wait before attempt `attempt + 1`, the last step repeating.
    pub fn backoff(&self, attempt: usize) -> u64 {
        self.backoff_ms[attempt.min(self.backoff_ms.len() - 1)]
    }

    fn due(mailbox: &str, attempt: usize) -> EventKind {
        EventKind::new(
            DUE,
            &serde_json::to_string(&Due {
                mailbox: mailbox.into(),
                attempt,
            })
            .unwrap_or_default(),
        )
    }

    /// The request event `ev` answers, when it is one of this task's: its effect name and input.
    fn answered(view: &Projection, ev: &Event) -> Option<(String, String)> {
        let cause = ev.cause.as_ref()?;
        let req = view
            .events(&ev.stream)
            .iter()
            .rev()
            .find(|e| &e.id == cause && e.kind.tag == EFFECT_REQUESTED)?;
        let body: serde_json::Value = serde_json::from_str(&req.kind.body).ok()?;
        Some((
            body["spec"]["name"].as_str()?.to_string(),
            body["spec"]["input"].as_str()?.to_string(),
        ))
    }

    /// Whether a [`WAKE`] requested on `stream` has no outcome yet.
    fn wake_in_flight(view: &Projection, stream: &StreamKey) -> bool {
        let events = view.events(stream);
        events
            .iter()
            .filter(|e| {
                e.kind.tag == EFFECT_REQUESTED
                    && serde_json::from_str::<serde_json::Value>(&e.kind.body)
                        .ok()
                        .is_some_and(|b| b["spec"]["name"] == WAKE)
            })
            .any(|req| {
                !events.iter().any(|o| {
                    [EFFECT_SUCCEEDED, EFFECT_FAILED, EFFECT_TIMED_OUT]
                        .contains(&o.kind.tag.as_str())
                        && o.cause.as_ref() == Some(&req.id)
                })
            })
    }
}

impl Handler for MailWake {
    fn interests(&self) -> &[EventKindTag] {
        &[
            BOOT,
            mail_arrived::ARRIVED,
            DUE,
            EFFECT_SUCCEEDED,
            EFFECT_FAILED,
            EFFECT_TIMED_OUT,
        ]
    }

    fn handle(&self, _ctx: &Ctx, view: &Projection, ev: &Event) -> Vec<Command> {
        match ev.kind.tag.as_str() {
            BOOT if ev.stream.0 == STREAM => {
                let boot = ev.kind.body == FIRST;
                let attempt = if boot { self.backoff_ms.len() - 1 } else { 0 };
                let mut cmds: Vec<Command> = self
                    .readers
                    .keys()
                    .map(|m| Command::EmitTo {
                        stream: StreamKey(mail_arrived::stream(m)),
                        kind: Self::due(m, attempt),
                    })
                    .collect();
                cmds.extend(boot.then(|| Command::Timer {
                    at: ev.at + self.cadence_ms(),
                    kind: EventKind::new(BOOT, CHANGED),
                }));
                cmds
            }
            mail_arrived::ARRIVED => {
                let Some(a) = Arrived::from_event_kind(&ev.kind) else {
                    return vec![];
                };
                if ev.stream.0 != mail_arrived::stream(&a.mailbox)
                    || !self.readers.contains_key(&a.mailbox)
                {
                    return vec![];
                }
                let settle = if a.kind_event {
                    self.settle_event_ms
                } else {
                    self.settle_ms
                };
                vec![Command::Timer {
                    at: ev.at + settle,
                    kind: Self::due(&a.mailbox, 0),
                }]
            }
            DUE => {
                let Ok(d) = serde_json::from_str::<Due>(&ev.kind.body) else {
                    return vec![];
                };
                if ev.stream.0 != mail_arrived::stream(&d.mailbox)
                    || !self.readers.contains_key(&d.mailbox)
                    || Self::wake_in_flight(view, &ev.stream)
                {
                    return vec![];
                }
                let look = Look {
                    mailbox_dir: self.mail_root.join(&d.mailbox),
                    mailbox: d.mailbox,
                    attempt: d.attempt,
                };
                vec![Command::Probe(EffectSpec::probe(
                    OBSERVE,
                    serde_json::to_string(&look).unwrap_or_default(),
                    OBSERVE_DEADLINE_MS,
                ))]
            }
            _ => match Self::answered(view, ev) {
                Some((name, input)) if name == OBSERVE && ev.kind.tag == EFFECT_SUCCEEDED => {
                    let (Ok(look), Ok(u)) = (
                        serde_json::from_str::<Look>(&input),
                        serde_json::from_str::<Unread>(&ev.kind.body),
                    ) else {
                        return vec![];
                    };
                    decide(self, &look, u)
                        .map(|w| {
                            vec![Command::Effect(EffectSpec::keyed(
                                WAKE,
                                format!("mail.wake/{}/{}", w.mailbox, w.attempt),
                                serde_json::to_string(&w).unwrap_or_default(),
                                WAKE_DEADLINE_MS,
                            ))]
                        })
                        .unwrap_or_default()
                }
                Some((name, input)) if name == WAKE => {
                    let Ok(w) = serde_json::from_str::<Wake>(&input) else {
                        return vec![];
                    };
                    vec![Command::Timer {
                        at: ev.at + self.backoff(w.attempt),
                        kind: Self::due(&w.mailbox, w.attempt + 1),
                    }]
                }
                _ => vec![],
            },
        }
    }
}

/// [`OBSERVE`]: the unread count and the oldest unread message's age, unread by
/// `mail::maildir::is_unread` over `new/` and `cur/`. A missing mailbox is nothing unread.
pub fn observe(input: &str) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    let u = unread(&look.mailbox_dir, std::time::SystemTime::now());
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

/// The row that registers this task: [`crate::Cockpit::TASKS`] lists it.
pub const fn row<S: Settings + 'static, E: 'static>() -> Task<S, E> {
    Task {
    name: NAME,
    reads: Reads::None,
    plane: runtime::Plane::Signal,
    signal: &[],
    boot: MailWake::boot,
    cadence_ms: |s| task_kernel::flow::refuse(NAME, MailWake::from_settings(s)).cadence_ms(),
    files: |s| task_kernel::flow::refuse(NAME, MailWake::from_settings(s)).watched(),
    units: |_| vec![],
    forge: &[],
    topics: &[],
    period: None,
    wake: task_kernel::wake::keep,
    effects: EFFECTS,
    runners: &[
        (OBSERVE, |_, _, s| observe(&s.input)),
        (WAKE, |_, _, s| wake(&runtime::ports::SysProc, &s.input)),
    ],
    keys: &[KEYS],
    build: |s| task_kernel::flow::refuse(NAME, MailWake::from_settings(s)).registration(),
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> MailWake {
        MailWake {
            readers: readers("operator=wake-me --now\nquiet=\n"),
            mail_root: PathBuf::from("mail"),
            settle_ms: 1,
            settle_event_ms: 1,
            backoff_ms: vec![1],
        }
    }

    fn look(mailbox: &str) -> Look {
        Look {
            mailbox: mailbox.into(),
            attempt: 2,
            mailbox_dir: PathBuf::from("mail/x"),
        }
    }

    #[test_id(t3v2a1u)]
    #[test]
    fn a_registered_mailbox_with_unread_mail_is_woken_with_the_count_in_the_last_word() {
        let u = Unread {
            count: 3,
            oldest_age_s: 90,
        };
        let w = decide(&cfg(), &look("operator"), u).expect("a wake");
        assert_eq!(w.attempt, 2);
        assert_eq!(&w.argv[..2], ["wake-me", "--now"]);
        assert_eq!(w.argv[2], line("operator", u));
        assert!(w.argv[2].contains("3 unread messages in operator, oldest 90s"));
    }

    #[test_id(twp37vd)]
    #[test]
    fn nothing_is_woken_for_an_empty_mailbox_an_unregistered_one_or_a_reader_with_no_command() {
        let some = Unread {
            count: 1,
            oldest_age_s: 0,
        };
        assert!(decide(&cfg(), &look("operator"), Unread::default()).is_none());
        assert!(decide(&cfg(), &look("stranger"), some).is_none());
        assert!(decide(&cfg(), &look("quiet"), some).is_none());
    }
}
