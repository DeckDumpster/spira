//! The `spira-sub` command line.

pub const HELP: &str = "\
spira-sub — one subscriber's connection to the harness's MQTT broker.

usage: spira-sub run --as <name>
       spira-sub add <filter> [--note <text>] [--once | --batch <interval>] [--as <name>]
       spira-sub set <id> (--now | --batch <interval>) [--as <name>]
       spira-sub drop <id> [--as <name>]
       spira-sub list [--as <name>]
       spira-sub follow [--as <name>]
       spira-sub channel [--as <name>] [--resumed <version>]
       spira-sub hello [--as <name>]
       spira-sub adopt --as <name> <session-id>
        },
       spira-sub session-start --run <dir>

verbs
  run      holds the broker connection and serves the control socket, until killed. The unit
           spira-sub-<name>-<instance>.service runs it; subscriber/<name> reads gone once it ends.
           subscriber/<name>/reading says whether the session takes what it is sent: reading,
           unconfirmed (a delivery to an acking reader unacked for 15 minutes) or gone (no
           acking reader). Once subscriber/<name> reads gone, so has the reader. No
           subscription of this run is delivered its own reading topic.
           An acked delivery of mail/<mailbox>/<id>, for a mailbox in SPIRA_MAIL_READERS,
           marks that message seen in its maildir.
  add      subscribes, and prints the new subscription's id. The current value of every
           matching state topic is delivered at once, or in the first batch.
  set      changes whether one subscription is delivered at once or batched; its id stays.
  drop     removes one subscription.
  list     each subscription, when it last fired, and whether each publisher is connected.
           Subscriptions are told a publisher went only once it has stayed gone for
           SPIRA_SUB_GONE_GRACE_SECS; list shows it gone at once.
  follow   an observer, for debugging: prints every delivery line it is sent until killed,
           first what no ack has said arrived, and spends nothing. While no acking reader is
           attached it is sent what one would be. It waits out a `run` that is down or
           restarting.
  channel  an MCP server on stdin and stdout for the Concierge session, until stdin closes.
           Each delivery is one channel event, acked once the session's transcript holds its
           row: the channel prompt, or the queued-command attachment of a delivery that
           arrived mid-turn. Without SPIRA_CONCIERGE=1 it declares no channel and takes no
           delivery. A channel for a new session is first sent the current value of every
           state topic it subscribes to. When the `spira-sub` its own command names becomes
           another binary while `run` is down, it execs that one with --resumed, keeping the
           client's session.
  adopt    counts the values `run` has delivered as given to <session-id>, which the Concierge's
           session record must name. It takes back no digest, replays nothing and saves the
           id, so the next channel of that session is replayed nothing for a changed
           reader. It prints the old and new ids; a session that already is <session-id>
           is said so and nothing is written.
  hello    sends the attached channel a channel-attached delivery, to be acked like any
           other; fails when no acking reader is attached.
  session-start
           reads a SessionStart hook payload on stdin and says whether it is the session
           recorded in <dir>/concierge-session: a first line of nothing, own, own-hello
           or refused (then the refused id, source, directory and the recorded id, or -). It
           writes nothing.

arguments
  <filter>, --filter <filter>
                     any MQTT topic filter (`+` one level, a final `#` the rest); one that no
                     published topic has matched is subscribed with a warning
  <id>, --id <id>    the id `add` printed, such as s12
  --as <name>        the subscriber's name: one topic segment (default: concierge; run
                     requires it)
  --note <text>      said after each line this subscription delivers
  --resumed <version>
                     (channel; one channel passes it to the binary taking its place) the
                     client is already initialized, at this MCP protocol revision
  --once             drop the subscription after its first delivery
  --batch <interval> deliver in batches, one per interval (10m, 90s, 2h); not with --once

  <session-id>       (adopt) the session the record names
  --now              (set) deliver at once, starting with what the pending batch holds
  -h, --help         this text

A delivery is one line: [sub:<id>] <topic> <fields> — <note>
A batched subscription's changes arrive as one delivery at the next multiple of its interval:
a header, [batch] n=<k> since <instant>, then <k> such lines, each changed topic's latest value
once. Subscriptions due together share one batch.
A resident publisher going is said at once, as one line for every subscription that depends on
it, and so is its return: [publisher] <topic> <fields> — blinds <id> <id>
Only an acknowledging reader (`spira-sub channel`) spends a delivery: until one has acked it, a
--once subscription stays and a state value stays unseen.

The broker is the one SPIRA_BROKER_SOCKET names; the control socket and the subscription set
are in the directory SPIRA_SUB_CONTROL_DIR names.

exit codes:
  0  done
  1  failed: `run` is not up, or could not keep running
  2  refused, nothing changed: usage, a malformed filter, an unknown id or
     configuration
";

const AT_REMOVED: &str =
    "--at is gone: record a promise with `duty add --text \"<what>\" --by <instant>`";

pub const DEFAULT_NAME: &str = "concierge";

/// A channel looks for this in another binary's help before handing over to it.
pub const RESUMED: &str = "--resumed";

#[derive(Debug, PartialEq)]
pub enum Command {
    Run,
    Add {
        filter: String,
        note: String,
        once: bool,
        batch_s: Option<u64>,
    },
    Drop {
        id: String,
    },
    Set {
        id: String,
        batch_s: Option<u64>,
    },
    List,
    Follow,
    Channel {
        resumed: Option<String>,
    },
    Hello,
    Adopt {
        session: String,
    },
    SessionStart {
        run: String,
    },
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Help,
    Command { name: String, command: Command },
}

/// Every top-level verb `spira-sub` dispatches.
pub const VERBS: [&str; 10] = [
    "run",
    "add",
    "set",
    "drop",
    "list",
    "follow",
    "channel",
    "hello",
    "adopt",
    "session-start",
];

fn interval(text: &str) -> Result<u64, String> {
    spira_config::amendment::parse_duration(text)
        .and_then(|secs| u64::try_from(secs).ok())
        .ok_or_else(|| format!("--batch {text:?} is not an interval such as 10m, 90s or 2h"))
}

fn segment(name: &str) -> Result<String, String> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '+', '#', '\0']) {
        return Err(format!("--as {name:?} is not one topic segment"));
    }
    Ok(name.to_string())
}

pub fn parse(argv: &[String]) -> Result<Parsed, String> {
    if argv.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Parsed::Help);
    }
    let (verb, rest) = argv
        .split_first()
        .ok_or_else(|| format!("a verb is required: {}", VERBS.join(", ")))?;
    if !VERBS.contains(&verb.as_str()) {
        return Err(format!(
            "unknown verb {verb:?}: it is one of {}",
            VERBS.join(", ")
        ));
    }
    // The one operand a verb takes, and the flag that also names it.
    let operand_flag = match verb.as_str() {
        "add" => Some("--filter"),
        "set" | "drop" => Some("--id"),
        "adopt" => Some("--session"),
        _ => None,
    };
    let (mut name, mut note, mut at, mut operand, mut once) = (None, None, None, None, false);
    let (mut batch, mut now, mut resumed, mut run) = (None, false, None, None);
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        let slot = match word.as_str() {
            "--once" if verb == "add" => {
                once = true;
                continue;
            }
            "--now" if verb == "set" => {
                now = true;
                continue;
            }
            "--as" => &mut name,
            "--run" if verb == "session-start" => &mut run,
            RESUMED if verb == "channel" => &mut resumed,
            "--batch" if verb == "add" || verb == "set" => &mut batch,
            "--note" if verb == "add" => &mut note,
            "--at" if verb == "add" => &mut at,
            flag if Some(flag) == operand_flag => &mut operand,
            other if other.starts_with('-') => {
                return Err(format!("{verb} takes no {other:?}; see -h"))
            }
            bare => match operand_flag {
                Some(_) if operand.is_none() => {
                    operand = Some(bare.to_string());
                    continue;
                }
                _ => {
                    let meant = if verb == "add" {
                        "should it follow --note?"
                    } else {
                        "should it follow --as?"
                    };
                    return Err(format!("unexpected bare argument {bare:?}: {meant}"));
                }
            },
        };
        let value = words
            .next()
            .ok_or_else(|| format!("{word} needs a value"))?;
        if slot.replace(value.clone()).is_some() {
            return Err(format!("{word} was given twice"));
        }
    }
    let batch_s = batch.as_deref().map(interval).transpose()?;
    let command = match verb.as_str() {
        "run" if name.is_none() => return Err("run requires --as <name>".to_string()),
        "run" => Command::Run,
        "add" if at.is_some() => return Err(AT_REMOVED.to_string()),
        "add" => match operand {
            Some(_) if once && batch_s.is_some() => {
                return Err("--batch conflicts with --once: give one".to_string())
            }
            Some(filter) => Command::Add {
                filter,
                note: note.unwrap_or_default(),
                once,
                batch_s,
            },
            None => return Err("add needs a <filter>".to_string()),
        },
        "set" => {
            let id = operand.ok_or("set needs an <id>")?;
            if now == batch_s.is_some() {
                return Err("set needs exactly one of --now and --batch <interval>".to_string());
            }
            Command::Set { id, batch_s }
        }
        "drop" => Command::Drop {
            id: operand.ok_or("drop needs an <id>")?,
        },
        "list" => Command::List,
        "channel" => Command::Channel { resumed },
        "hello" => Command::Hello,
        "adopt" if name.is_none() => return Err("adopt requires --as <name>".to_string()),
        "adopt" => Command::Adopt {
            session: operand.ok_or("adopt needs a <session-id>")?,
        },
        "session-start" => Command::SessionStart {
            run: run.ok_or("session-start needs --run <dir>")?,
        },
        _ => Command::Follow,
    };
    let name = segment(name.as_deref().unwrap_or(DEFAULT_NAME))?;
    Ok(Parsed::Command { name, command })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(words: &[&str]) -> Result<Parsed, String> {
        parse(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test_id(tlhmre0)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        let accepts = |verb: &str| !of(&[verb]).is_err_and(|e| e.contains("unknown verb"));
        for v in VERBS {
            assert!(accepts(v), "{v}");
        }
        assert!(!accepts("no-such-verb"));
    }

    #[test_id(tj5ow00)]
    #[test]
    fn the_commands_of_the_user_path_parse_with_the_concierge_as_the_default_name() {
        let got = of(&[
            "add",
            "session/+/age/+",
            "--note",
            "read this builder's approach",
        ])
        .unwrap();
        let command = Command::Add {
            filter: "session/+/age/+".into(),
            note: "read this builder's approach".into(),
            once: false,
            batch_s: None,
        };
        assert_eq!(
            got,
            Parsed::Command {
                name: "concierge".into(),
                command
            }
        );
        assert_eq!(
            of(&["drop", "s12", "--as", "pane"]).unwrap(),
            Parsed::Command {
                name: "pane".into(),
                command: Command::Drop { id: "s12".into() }
            }
        );
        assert_eq!(of(&["drop", "--id", "s1"]), of(&["drop", "s1"]));
        assert_eq!(of(&["add", "--filter", "round/#"]), of(&["add", "round/#"]));
        assert_eq!(
            of(&["channel", "--as", "pane"]).unwrap(),
            Parsed::Command {
                name: "pane".into(),
                command: Command::Channel { resumed: None }
            }
        );
        assert_eq!(
            of(&["hello"]).unwrap(),
            Parsed::Command {
                name: "concierge".into(),
                command: Command::Hello
            }
        );
        assert_eq!(of(&["list", "-h"]).unwrap(), Parsed::Help);
    }

    #[test_id(toizntq)]
    #[test]
    fn only_a_channel_takes_the_revision_it_resumes_at() {
        let resumed = Command::Channel {
            resumed: Some("2025-06-18".into()),
        };
        assert_eq!(
            of(&["channel", "--resumed", "2025-06-18"]),
            Ok(Parsed::Command {
                name: "concierge".into(),
                command: resumed
            })
        );
        assert!(of(&["follow", "--resumed", "2025-06-18"])
            .unwrap_err()
            .contains("--resumed"));
        assert!(of(&["channel", "--resumed"])
            .unwrap_err()
            .contains("needs a value"));
        assert!(HELP.contains(RESUMED));
    }

    #[test_id(tcxh23f)]
    #[test]
    fn set_names_one_subscription_and_the_class_it_takes() {
        let set = |id: &str, batch_s| {
            Ok(Parsed::Command {
                name: "concierge".into(),
                command: Command::Set {
                    id: id.into(),
                    batch_s,
                },
            })
        };
        assert_eq!(of(&["set", "s1", "--now"]), set("s1", None));
        assert_eq!(
            of(&["set", "--id", "s2", "--batch", "10m"]),
            set("s2", Some(600))
        );
        assert_eq!(of(&["set", "s3", "--batch", "90s"]), set("s3", Some(90)));
        let added = Command::Add {
            filter: "round/#".into(),
            note: String::new(),
            once: false,
            batch_s: Some(7200),
        };
        assert_eq!(
            of(&["add", "round/#", "--batch", "2h"]),
            Ok(Parsed::Command {
                name: "concierge".into(),
                command: added
            })
        );
        for want in ["spira-sub set <id>", "--batch <interval>", "--now"] {
            assert!(HELP.contains(want), "{want}");
        }
    }

    #[test_id(t66dl6n)]
    #[test]
    fn a_set_or_batch_line_that_names_no_one_class_is_refused() {
        for (words, want) in [
            (&["set", "s1"][..], "exactly one"),
            (&["set", "s1", "--now", "--batch", "10m"][..], "exactly one"),
            (&["set", "--now"][..], "<id>"),
            (&["set", "s1", "--batch", "soon"][..], "interval"),
            (&["set", "s1", "--batch", "0m"][..], "interval"),
            (&["set", "s1", "--batch"][..], "needs a value"),
            (&["set", "s1", "--once"][..], "--once"),
            (&["add", "round/#", "--now"][..], "--now"),
            (
                &["add", "round/#", "--batch", "10m", "--once"][..],
                "--once",
            ),
        ] {
            let why = of(words).unwrap_err();
            assert!(why.contains(want), "{words:?}: {why}");
        }
    }

    #[test_id(tsxtwls)]
    #[test]
    fn add_at_is_refused_naming_the_duty_that_replaces_it() {
        for words in [
            &["add", "--at", "2026-11-26T09:45:00Z", "--note", "n"][..],
            &["add", "x", "--at", "2026-11-26T09:45:00Z"][..],
        ] {
            let why = of(words).unwrap_err();
            assert!(
                why.contains("duty add --text \"<what>\" --by <instant>"),
                "{words:?}: {why}"
            );
        }
    }

    #[test_id(t7c01oe)]
    #[test]
    fn adopt_names_the_subscriber_and_the_session() {
        assert_eq!(
            of(&["adopt", "--as", "concierge", "abc-1"]),
            Ok(Parsed::Command {
                name: "concierge".into(),
                command: Command::Adopt {
                    session: "abc-1".into()
                }
            })
        );
        assert!(of(&["adopt", "--as", "concierge"])
            .unwrap_err()
            .contains("<session-id>"));
        assert!(of(&["adopt", "abc-1"]).unwrap_err().contains("--as"));
    }

    #[test_id(tze2yvs)]
    #[test]
    fn a_wrong_line_is_refused_naming_what_was_wrong() {
        for (words, want) in [
            (&["add", "round/#", "look"][..], "--note"),
            (&["list", "pane"][..], "--as"),
            (&["run"][..], "--as"),
            (&["add"][..], "<filter>"),
            (&["follow", "--once"][..], "--once"),
            (&["list", "--as", "a/b"][..], "segment"),
            (&["watch"][..], "unknown verb"),
        ] {
            let why = of(words).unwrap_err();
            assert!(why.contains(want), "{words:?}: {why}");
        }
        assert!(HELP.contains("exit codes") && VERBS.iter().all(|v| HELP.contains(v)));
    }
}
