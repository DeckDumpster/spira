//! `mail.wake`'s two requests: the look at a mailbox's unread mail and the reader's own wake
//! command. The command is the operator's program; nothing here types into a pane.

use std::path::Path;
use std::time::{Duration, SystemTime};

use deciders::mail_wake::{Look, Unread, Wake, OBSERVE, WAKE, WAKE_DEADLINE_MS};
use runtime::ports::{Proc, ProcSpec};

/// The unread count and the oldest unread message's age at `now`, unread by
/// `mail::maildir::is_unread` over `new/` and `cur/`. A missing mailbox is nothing unread.
pub fn observe(input: &str, now: SystemTime) -> Result<String, String> {
    let look: Look =
        serde_json::from_str(input).map_err(|e| format!("{OBSERVE}: bad input: {e}"))?;
    serde_json::to_string(&unread(Path::new(&look.mailbox_dir), now)).map_err(|e| e.to_string())
}

pub fn unread(mailbox_dir: &Path, now: SystemTime) -> Unread {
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

/// The reader's wake command under its deadline; its stderr is the reason a refusal gives.
pub fn wake(proc: &dyn Proc, input: &str) -> Result<String, String> {
    let w: Wake = serde_json::from_str(input).map_err(|e| format!("{WAKE}: bad input: {e}"))?;
    let (prog, args) = w
        .argv
        .split_first()
        .ok_or_else(|| format!("{WAKE}: {} has no wake command — refused", w.mailbox))?;
    let out = proc.run(&ProcSpec {
        prog: prog.clone(),
        args: args.to_vec(),
        stdin: vec![],
        deadline: Duration::from_millis(WAKE_DEADLINE_MS),
    })?;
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

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use runtime::ports::ProcOutput;

    use super::*;

    struct Reader(Option<i32>, &'static str, Mutex<Vec<ProcSpec>>);

    impl Proc for Reader {
        fn run(&self, spec: &ProcSpec) -> Result<ProcOutput, String> {
            self.2.lock().unwrap().push(spec.clone());
            Ok(ProcOutput {
                code: self.0,
                stdout: vec![],
                stderr: self.1.as_bytes().to_vec(),
            })
        }
    }

    fn wake_input(argv: &[&str]) -> String {
        serde_json::to_string(&Wake {
            mailbox: "operator".into(),
            attempt: 2,
            argv: argv.iter().map(|a| a.to_string()).collect(),
        })
        .unwrap()
    }

    #[test_id(t6bq1nd)]
    #[test]
    fn a_reader_that_exits_nonzero_fails_the_wake_with_its_stderr_or_a_guess() {
        let input = wake_input(&["wake-me", "2 unread"]);
        let why = wake(&Reader(Some(3), " no seat \n", Default::default()), &input).unwrap_err();
        assert!(
            why.contains("exit 3") && why.contains("attempt 3") && why.contains("no seat"),
            "{why}"
        );
        let why = wake(&Reader(None, "", Default::default()), &input).unwrap_err();
        assert!(
            why.contains("signal") && why.contains("reader not running?"),
            "{why}"
        );
    }

    #[test_id(tg4m8vz)]
    #[test]
    fn a_wake_with_no_command_or_a_broken_input_is_refused_before_anything_runs() {
        let proc = Reader(Some(0), "", Default::default());
        assert!(wake(&proc, &wake_input(&[]))
            .unwrap_err()
            .contains("no wake command"));
        assert!(wake(&proc, "x").unwrap_err().contains("bad input"));
        assert!(proc.2.lock().unwrap().is_empty());
    }

    #[test_id(tw0c5ea)]
    #[test]
    fn a_wake_runs_the_command_with_its_arguments_under_the_wake_deadline() {
        let proc = Reader(Some(0), "", Default::default());
        let said = wake(&proc, &wake_input(&["wake-me", "--now", "2 unread"])).unwrap();
        assert_eq!(said, "operator: wake sent (attempt 3)");
        let ran = proc.2.lock().unwrap();
        assert_eq!(
            (ran[0].prog.as_str(), ran[0].args.as_slice()),
            (
                "wake-me",
                ["--now".to_string(), "2 unread".to_string()].as_slice()
            )
        );
        assert_eq!(ran[0].deadline.as_millis() as u64, WAKE_DEADLINE_MS);
    }

    #[test_id(tf9r3yh)]
    #[test]
    fn the_unread_count_and_oldest_age_are_read_from_the_maildir_and_a_missing_mailbox_has_none() {
        let dir = testkit::TempDir::new("surfaces-unread");
        std::fs::create_dir_all(dir.path().join("new")).unwrap();
        std::fs::write(dir.path().join("new/a"), "x").unwrap();
        let later = SystemTime::now() + Duration::from_secs(90);
        let u = unread(dir.path(), later);
        assert_eq!(u.count, 1);
        assert!((89..=91).contains(&u.oldest_age_s), "{u:?}");
        assert_eq!(unread(&dir.path().join("nobody"), later), Unread::default());
        let look = serde_json::to_string(&Look {
            mailbox: "operator".into(),
            attempt: 0,
            mailbox_dir: dir.path().display().to_string(),
        })
        .unwrap();
        let answered: Unread = serde_json::from_str(&observe(&look, later).unwrap()).unwrap();
        assert_eq!(answered.count, 1);
        assert!(observe("x", later).unwrap_err().contains("bad input"));
    }

    #[test_id(trs9b78)]
    #[test]
    fn the_decider_reads_reader_lines_as_the_mail_crate_does_and_keeps_only_those_with_a_command() {
        let text = "# c\n\na = x y\na = z\nb =\nc\n = q\nd=w\n\te\t=\tcmd  # not a comment\n  # indented comment\nf=g=h\n";
        let theirs: std::collections::BTreeMap<String, String> =
            mail::maildir::reader_entries(text)
                .into_iter()
                .filter(|(_, cmd)| !cmd.is_empty())
                .collect();
        assert_eq!(deciders::mail_wake::readers(text), theirs);
    }
}
