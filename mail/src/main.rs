//! `mail` — CLI shell. Every subcommand's actual behaviour lives in `cmds` or
//! `sendmail`; this file only parses argv, wires up the real `Bd`, and maps results to
//! stdout/stderr/exit code. Replaces spira/mail.sh (sp-ooh1k).
//!
//!   mail send <mailbox> --from "<s>" --subject "<s>" [--kind K] [--urgent]
//!                       [--default D] [--class permissions|policy|destructive|design] [--bead ID] [--requested-by "<his words>"] [--digest] [--condition KEY] [--dry-run] < body
//!                     stdout: `mail send: sent <msgid> to <mailbox>[; ask <id>][ (rerouted from operator: <why>)]`
//!   mail list <mailbox> [--unread]   (first column is the id `read` and `done` take)
//!   mail read <mailbox> [<message>]
//!   mail count <mailbox>
//!   mail done <mailbox> <message> [<note>]
//!   mail archive <mailbox> <message> --why <text>
//!   mail sendmail [--to <mailbox>] [--from <address>] [--in-reply-to <msgid>] [--check]
//!                     stdin: an RFC 5322 message, or a body alone
//!   mail ensure <mailbox>

use std::io::{self, Read, Write};
use std::process::ExitCode;

use mail::bead::BdCli;
use mail::cmds::{self, SendArgs};
use mail::env::Env;
use mail::sendmail;

fn main() -> ExitCode {
    if spira_config::verbs::answered(spira_config::verbs::names(COMMANDS)) {
        return ExitCode::SUCCESS;
    }
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut it = argv.iter();
    let cmd = it.next().map(String::as_str).unwrap_or("");
    let rest: Vec<String> = it.cloned().collect();

    let op = if spira_config::verbs::find(COMMANDS, cmd).is_some() {
        cmd
    } else {
        "unknown"
    };
    let run = spira_otel::metrics::Run::begin(
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT")
            .ok()
            .as_deref(),
        "mail",
        op,
    );
    let code = dispatch(cmd, &rest);
    run.end(spira_otel::metrics::outcome_of_exit(code));
    code
}

type Verb = fn(&[String]) -> ExitCode;

const COMMANDS: &[(&str, Verb)] = &[
    ("send", run_send),
    ("list", run_list),
    ("read", run_read),
    ("count", run_count),
    ("done", run_done),
    ("archive", run_archive),
    ("sendmail", run_sendmail),
    ("ensure", run_ensure),
];

fn route(cmd: &str) -> Option<Verb> {
    spira_config::verbs::find(COMMANDS, cmd).copied()
}

fn dispatch(cmd: &str, rest: &[String]) -> ExitCode {
    match route(cmd) {
        Some(serve) => serve(rest),
        None => {
            eprintln!("mail: unknown command: {cmd}");
            ExitCode::FAILURE
        }
    }
}

fn bd_cli(env: &Env) -> Result<BdCli, String> {
    BdCli::configured(env.bd_conn_retries)
}

fn fail(msg: impl AsRef<str>) -> ExitCode {
    eprintln!("mail: {}", msg.as_ref());
    ExitCode::FAILURE
}

fn run_send(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let mut from: Option<String> = None;
    let mut subject = String::new();
    let mut kind = String::new();
    let mut default = String::new();
    let mut class = String::new();
    let mut bead = String::new();
    let mut urgent = false;
    let mut digest = false;
    let mut dry_run = false;
    let mut requested_by = String::new();
    let mut condition = String::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--from" => {
                from = args.get(i + 1).cloned();
                i += 2;
            }
            "--subject" => {
                subject = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--kind" => {
                kind = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--default" => {
                default = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--class" => {
                class = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--requested-by" => {
                requested_by = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--bead" => {
                bead = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--condition" => {
                condition = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            "--urgent" => {
                urgent = true;
                i += 1;
            }
            "--digest" => {
                digest = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            other => {
                eprintln!("mail send: unknown option: {other}");
                return ExitCode::FAILURE;
            }
        }
    }

    let mut env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    env.condition = Some(condition).filter(|c| !c.is_empty());
    if let Err(e) = mail::maildir::mailbox_valid(&mailbox) {
        return fail(format!("send: {e}"));
    }

    let budget = env.loom_budget_ms;
    let body = match cmds::read_body_deadline(budget) {
        Ok(b) => b,
        Err(e) => return fail(format!("send: {e}")),
    };

    let bd = match bd_cli(&env) {
        Ok(b) => b,
        Err(e) => return fail(e),
    };
    let send_args = SendArgs {
        mailbox: &mailbox,
        from: from.as_deref(),
        subject: &subject,
        kind: &kind,
        default: &default,
        class: &class,
        bead: &bead,
        urgent,
        digest,
        dry_run,
        requested_by: &requested_by,
    };
    let result = cmds::send_recorded(&bd, &env, &send_args, body);
    match result {
        Ok(out) => match cmds::stdout_lines(&out, dry_run) {
            Ok(lines) => {
                for line in lines {
                    println!("{line}");
                }
                ExitCode::SUCCESS
            }
            Err(e) => fail(format!("send: {e}")),
        },
        Err(e) if mail::repeat::is_refusal(&e) => {
            eprintln!("mail: send: {e}");
            ExitCode::from(mail::repeat::REFUSED_EXIT)
        }
        Err(e) => fail(format!("send: {e}")),
    }
}

fn run_list(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let unread_only = args.get(1).map(String::as_str) == Some("--unread");
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    match cmds::list(&env, &mailbox, unread_only) {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("list: {e}")),
    }
}

fn run_read(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let msg = args.get(1).map(String::as_str);
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    match cmds::read_cmd(&env, &mailbox, msg) {
        Ok(content) => {
            print!("{content}");
            let _ = io::stdout().flush();
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("read: {e}")),
    }
}

fn run_count(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    match cmds::count(&env, &mailbox) {
        Ok(n) => {
            println!("{n}");
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("count: {e}")),
    }
}

fn run_done(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let msgid = args.get(1).cloned().unwrap_or_default();
    let note = if args.len() > 2 {
        Some(args[2..].join(" "))
    } else {
        None
    };
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    match cmds::done(&env, &mailbox, &msgid, note.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("done: {e}")),
    }
}

fn run_archive(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let msgid = args.get(1).cloned().unwrap_or_default();
    let mut why = String::new();
    let mut i = 2;
    while i < args.len() {
        match args[i].as_str() {
            "--why" => {
                why = args.get(i + 1).cloned().unwrap_or_default();
                i += 2;
            }
            other => return fail(format!("archive: unknown option: {other}")),
        }
    }
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    match cmds::archive(&env, &mailbox, &msgid, &why, &cmds::actor(&env)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("archive: {e}")),
    }
}

fn run_sendmail(args: &[String]) -> ExitCode {
    const SERVED: &str = "--to <mailbox>, --from <address>, --in-reply-to <msgid>, --check";
    let (mut to, mut from, mut in_reply_to, mut check) = (None, None, None, false);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        let slot = match arg.as_str() {
            "--check" => {
                check = true;
                continue;
            }
            "--to" => &mut to,
            "--from" => &mut from,
            "--in-reply-to" => &mut in_reply_to,
            other => {
                return fail(format!(
                    "sendmail: unknown argument {other}; nothing was delivered. It serves {SERVED}"
                ))
            }
        };
        let Some(value) = it.next().filter(|v| !v.starts_with("--")) else {
            return fail(format!("sendmail: {arg} needs a value"));
        };
        if slot.replace(value.as_str()).is_some() {
            return fail(format!("sendmail: {arg} is given twice; give it once"));
        }
    }
    if check {
        let env = match Env::load() {
            Ok(e) => e,
            Err(e) => return fail(format!("sendmail --check: config: {e}")),
        };
        return match sendmail::check(&env.mail_root) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => fail(format!("sendmail --check: {e}")),
        };
    }
    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() {
        return fail("sendmail: could not read stdin");
    }
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    if raw.trim().is_empty() {
        return fail("sendmail: empty message — nothing to deliver");
    }
    let raw = match sendmail::compose(&raw, from, in_reply_to) {
        Ok(r) => r,
        Err(e) => return fail(format!("sendmail: {e}; nothing was delivered")),
    };
    match sendmail::deliver(&env.run_dir, &env.home, &env.mail_root, env.mute, &raw, to) {
        Ok(out) => {
            // A closed stdout must not turn a delivered message into a failure the caller retries.
            let _ = writeln!(io::stdout(), "{}", out.summary());
            ExitCode::SUCCESS
        }
        Err(e) => fail(format!("sendmail: {e}")),
    }
}

fn run_ensure(args: &[String]) -> ExitCode {
    let mailbox = args.first().cloned().unwrap_or_default();
    let env = match Env::load() {
        Ok(e) => e,
        Err(e) => return fail(e),
    };
    if let Err(e) = mail::maildir::mailbox_valid(&mailbox) {
        eprintln!("mail ensure: {e}");
        return ExitCode::from(2);
    }
    match cmds::ensure(&env, &mailbox) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(format!("ensure: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spira_test_id::test_id;

    #[test_id(twcde05)]
    #[test]
    fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
        for v in spira_config::verbs::names(COMMANDS) {
            assert!(route(v).is_some(), "{v}");
        }
        assert_eq!(
            format!("{:?}", dispatch("no-such-verb", &[])),
            format!("{:?}", ExitCode::FAILURE)
        );
    }
}
