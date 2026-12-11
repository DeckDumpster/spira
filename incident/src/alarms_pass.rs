//! `incident alarms-pass`: the alarms component, once a minute on the observability plane. It
//! pages from conditions declared page-on-raise, keeps the floor's one standing ask, then publishes the Alarms section. The reconciler pages no one; every page
//! is sent here (law-a-reconciler-redrives-it-does-not-alarm).
//!
//! Every effect is a port, and every attempt to reach someone is recorded with its outcome, so a
//! silent failure becomes the Alarms section's gap.

use std::path::{Path, PathBuf};

use reconciler_engine::lc::Lc;
use runtime::ports::Clock;
use serde_json::{json, Value};
use spira_desired_state::sections::alarms;
use tsd::alarm::{Attempt, Outcome};

use crate::attempts;
use crate::page::{self, Candidate, Row, Verdict};

pub use incident_pure::alarms_pass::*;

pub const FROM: &str = "Alarms <alarms@spira>";
pub const PROBE: &str = "probe";
pub const CALLER: &str = "alarms";
pub const PROBE_CALLER: &str = "alarms-probe";
pub const PAGES_STATE: &str = "alarms-pages.tsv";
pub const FLOOR_STATE: &str = "alarms-floor.tsv";

/// The primary path: `mail send`, which files a tracking bead for an operator ask.
pub trait Primary {
    /// The id the alarm was delivered as.
    fn send(&self, m: &Message) -> Result<String, String>;
}

/// The fallback: a direct write into the mailbox.
pub trait Fallback {
    fn deliver(&self, m: &Message) -> Result<String, String>;
}

/// `mail_deliver` straight into `<mail_root>/<mailbox>`.
pub struct MaildirFallback {
    pub mail_root: PathBuf,
    pub mute: bool,
}

impl Fallback for MaildirFallback {
    fn deliver(&self, m: &Message) -> Result<String, String> {
        use mail::maildir;
        maildir::mailbox_valid(&m.mailbox)?;
        let dir = self.mail_root.join(&m.mailbox);
        maildir::mail_ensure(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let msgid = maildir::mint_msgid();
        let mut text = String::new();
        for (h, v) in [
            ("From", FROM),
            ("Subject", m.subject.as_str()),
            ("X-Spira-Kind", m.kind.as_str()),
            ("X-Spira-Default", m.default.as_str()),
        ] {
            if !v.is_empty() {
                text.push_str(&mail::message::header(h, v)?);
            }
        }
        text.push_str(&format!(
            "X-Spira-Delivery: fallback\nMessage-ID: <{msgid}@spira>\n\n{}\n",
            m.body
        ));
        let tmp = dir.join("tmp").join(&msgid);
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        maildir::mail_deliver(&dir, &msgid, self.mute).map_err(|e| e.to_string())?;
        Ok(msgid)
    }
}

/// The primary path in-process: the same `send` the `mail` CLI runs.
pub struct MailPrimary {
    pub env: mail::env::Env,
    pub bd: mail::bead::BdCli,
}

impl Primary for MailPrimary {
    fn send(&self, m: &Message) -> Result<String, String> {
        let args = mail::cmds::SendArgs {
            mailbox: &m.mailbox,
            from: Some(FROM),
            subject: &m.subject,
            kind: &m.kind,
            default: &m.default,
            class: m.class.as_deref().unwrap_or(""),
            bead: "",
            urgent: false,
            digest: false,
            dry_run: false,
            requested_by: "",
        };
        let out = mail::cmds::send(&self.bd, &self.env, &args, m.body.clone())?;
        Ok(out.x_bead.unwrap_or_else(|| {
            out.delivered_path
                .file_name()
                .map(|f| f.to_string_lossy().into_owned())
                .unwrap_or_default()
        }))
    }
}

/// One store call over `client`, its answer as JSON: a call with no answer is exit -1 and an
/// answer that is not JSON is a `cannot_tell` naming what it said instead.
pub fn lc_json(client: &spira_store::lc_call::LcClient, args: &[String]) -> (i32, Value) {
    match client.call(args) {
        Ok(r) => {
            let v = serde_json::from_str(r.out.trim()).unwrap_or_else(|_| json!({ "cannot_tell": format!("spira-lc answered non-JSON: {}", r.err.trim()) }));
            (r.code, v)
        }
        Err(e) => (-1, json!({ "cannot_tell": e.to_string() })),
    }
}

pub struct Ports<'a> {
    pub lc: &'a dyn Lc,
    pub primary: &'a dyn Primary,
    pub fallback: &'a dyn Fallback,
    pub clock: &'a dyn Clock,
}

pub struct Config {
    /// Where the attempt records and the page state live.
    pub run_dir: PathBuf,
    pub host: String,
    /// False is the forced mode: the primary path alone, so a failure is seen as one.
    pub fallback: bool,
}

#[derive(Debug, Default)]
pub struct Report {
    /// References of the pages sent, whatever path reached someone.
    pub sent: Vec<String>,
    /// The binding condition a floor ask was filed for.
    pub floor: Option<String>,
    pub undelivered_open: usize,
    pub published: bool,
}

fn argv(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|s| s.to_string()).collect()
}

fn now_secs(p: &Ports) -> u64 {
    p.clock.now_ms() / 1000
}

/// One attempt through the primary path, then — unless the forced mode is on — the fallback;
/// each attempt recorded. The id it was delivered as, or why it reached no one.
#[allow(clippy::too_many_arguments)]
pub fn deliver(
    p: &Ports,
    cfg: &Config,
    caller: &str,
    kind: &str,
    reference: &str,
    m: &Message,
    fallback: bool,
) -> Result<String, String> {
    let record = |outcome: Outcome, message: Option<Message>| {
        let a = Attempt {
            at: now_secs(p),
            caller: caller.into(),
            kind: kind.into(),
            reference: reference.into(),
            outcome,
            message,
        };
        if let Err(e) = a.write(&cfg.run_dir, &cfg.host) {
            eprintln!("incident: alarm attempt not recorded: {e}");
        }
    };
    let reason = match p.primary.send(m) {
        Ok(id) if !id.trim().is_empty() => {
            record(Outcome::Delivered { id: id.clone() }, None);
            return Ok(id);
        }
        Ok(_) => "the primary path returned no id".to_string(),
        Err(e) => e,
    };
    record(
        Outcome::Failed {
            reason: reason.clone(),
        },
        Some(m.clone()),
    );
    if !fallback {
        return Err(reason);
    }
    match p.fallback.deliver(m) {
        Ok(id) => {
            record(Outcome::DeliveredFallback, None);
            Ok(id)
        }
        Err(e) => {
            let reason = format!("{reason}; fallback: {e}");
            record(
                Outcome::Failed {
                    reason: reason.clone(),
                },
                Some(m.clone()),
            );
            Err(reason)
        }
    }
}

fn read_rows(path: &Path) -> Vec<Row> {
    page::parse(&std::fs::read_to_string(path).unwrap_or_default())
}

fn write_rows(path: &Path, rows: &[Row]) {
    if let Err(e) = std::fs::write(path, page::render(rows)) {
        eprintln!("incident: page state not saved at {}: {e}", path.display());
    }
}

fn page_all(p: &Ports, cfg: &Config, cands: &[Candidate], now: u64, report: &mut Report) {
    let path = cfg.run_dir.join(PAGES_STATE);
    let mut rows = read_rows(&path);
    let now_i = now as i64;
    for c in cands {
        if page::decide(&rows, c) == Verdict::Send {
            // A send that reaches no one is still the page: the Alarms section counts it undelivered.
            if deliver(
                p,
                cfg,
                CALLER,
                PAGE,
                &c.reference(),
                &message_of(c),
                cfg.fallback,
            )
            .is_ok()
            {
                report.sent.push(c.reference());
            }
            rows = page::sent(&rows, c, now_i);
        }
    }
    write_rows(&path, &rows);
}

fn floor(p: &Ports, cfg: &Config, seen: &[Seen], now: u64, report: &mut Report) {
    let path = cfg.run_dir.join(FLOOR_STATE);
    let rows = read_rows(&path);
    let Some((binding, m)) = floor_ask(seen) else {
        if !rows.is_empty() {
            write_rows(&path, &[]);
        }
        return;
    };
    if rows.iter().any(|r| r.condition == binding) {
        return;
    }
    // Asked once whether or not it reached anyone, which the attempt record holds.
    let _ = deliver(
        p,
        cfg,
        CALLER,
        FLOOR,
        &format!("floor:{binding}"),
        &m,
        cfg.fallback,
    );
    let row = Row {
        section: FLOOR.into(),
        condition: binding.clone(),
        identity: String::new(),
        sent: now as i64,
    };
    write_rows(&path, &[row]);
    report.floor = Some(binding);
}

/// The attempt record's reading at `now`: what reached no one, and the 24 h counts.
pub fn attempt_reading(all: &[Attempt], now: u64) -> AttemptReading {
    let open = attempts::undelivered(all, now);
    let n = attempts::counts(all, now, PAGE);
    AttemptReading {
        undelivered: open
            .iter()
            .map(|a| Undelivered {
                reference: a.reference.clone(),
                kind: a.kind.clone(),
                at: a.at,
            })
            .collect(),
        attempts: n.attempts,
        delivered: n.delivered,
        failed: n.failed,
        pages: n.pages,
    }
}

/// `section publish-status` of `body` against revision `rev`.
pub fn publish_section(lc: &dyn Lc, body: &Value, rev: &str) -> Result<(), String> {
    let (code, v) = lc.call(&publish_argv(body, rev));
    if code != 0 {
        return Err(format!(
            "publish Alarms/{}: exit {code}: {v}",
            alarms::SECTION
        ));
    }
    Ok(())
}

fn publish(
    p: &Ports,
    cfg: &Config,
    seen: &[Seen],
    report: &mut Report,
    now: u64,
) -> Result<(), String> {
    let reading = attempt_reading(&tsd::alarm::read(&cfg.run_dir), now);
    report.undelivered_open = reading.undelivered.len();
    let prev = previous(seen);
    let (status, unchanged) = status_of(prev, &reading, now);
    if unchanged {
        return Ok(());
    }
    let rev = prev
        .and_then(|s| s.metadata.resource_version.clone())
        .unwrap_or_else(|| "0".into());
    publish_section(p.lc, &section_body(&status, now), &rev)?;
    report.published = true;
    Ok(())
}

/// One alarms pass. `Err` when the snapshot cannot be read or the section cannot be published:
/// a pass that cannot see or say what it saw has not run.
pub fn run(p: &Ports, cfg: &Config) -> Result<Report, String> {
    let (code, snap) = p.lc.call(&argv(&["section", "snapshot"]));
    if code != 0 {
        return Err(format!("section snapshot: exit {code}: {snap}"));
    }
    let now = now_secs(p);
    let seen = seen(&snap);
    let mut report = Report::default();
    let cands = raised(&seen, now);
    page_all(p, cfg, &cands, now, &mut report);
    floor(p, cfg, &seen, now, &mut report);
    publish(p, cfg, &seen, &mut report, now)?;
    Ok(report)
}

/// The probe of the primary path: one note to `mailbox`, never through the fallback.
pub fn probe(p: &Ports, cfg: &Config, mailbox: &str) -> Result<String, String> {
    let m = Message {
        mailbox: mailbox.into(),
        subject: "alarms probe of the primary delivery path".into(),
        kind: "note".into(),
        class: None,
        default: String::new(),
        body: "## Note\nThe alarms component's hourly probe: the primary path delivered this.\n"
            .into(),
    };
    deliver(
        p,
        cfg,
        PROBE_CALLER,
        PROBE,
        &format!("probe:{mailbox}"),
        &m,
        false,
    )
}

/// [`probe`] with only the ports it uses, the primary path and the clock: the scheduler's
/// `incident.probe.send`. Every other port refuses, so a probe that reached for one fails loudly.
pub fn probe_primary(
    primary: &dyn Primary,
    clock: &dyn Clock,
    run_dir: &Path,
    host: &str,
    mailbox: &str,
) -> Result<String, String> {
    struct Unused;
    impl Lc for Unused {
        fn call(&self, _: &[String]) -> (i32, Value) {
            (-1, json!({ "cannot_tell": "the probe reads no store" }))
        }
    }
    impl Fallback for Unused {
        fn deliver(&self, _: &Message) -> Result<String, String> {
            Err("the probe has no fallback".into())
        }
    }
    let ports = Ports {
        lc: &Unused,
        primary,
        fallback: &Unused,
        clock,
    };
    let cfg = Config {
        run_dir: run_dir.into(),
        host: host.into(),
        fallback: false,
    };
    probe(&ports, &cfg, mailbox)
}

/// The latest attempt the probe recorded in `run_dir`, the record [`probe_health`] reads.
pub fn last_probe(run_dir: &Path) -> Option<Attempt> {
    tsd::alarm::read(run_dir)
        .into_iter()
        .rev()
        .find(|a| a.caller == PROBE_CALLER)
}

/// Whether the latest probe in `run_dir` delivered within `max_age_secs` of `now`.
pub fn probe_health(run_dir: &Path, now: u64, max_age_secs: u64) -> Result<(), String> {
    let all = tsd::alarm::read(run_dir);
    let Some(last) = all.iter().rev().find(|a| a.caller == PROBE_CALLER) else {
        return Err("no probe has been recorded".into());
    };
    match &last.outcome {
        Outcome::Failed { reason } => Err(format!("the last probe failed: {reason}")),
        _ if now.saturating_sub(last.at) > max_age_secs => Err(format!(
            "the last probe is {}s old",
            now.saturating_sub(last.at)
        )),
        _ => Ok(()),
    }
}

/// The ports a page delivers through: the store, mail in-process with its mailbox fallback, the
/// wall clock.
pub struct Delivery {
    pub lc: reconciler_engine::lc::Socket,
    pub primary: MailPrimary,
    pub fallback: MaildirFallback,
    pub cfg: Config,
}

impl Delivery {
    /// Delivery through the mail environment `env`, the store behind `lc` and the run directory.
    pub fn of(
        env: mail::env::Env,
        lc: spira_store::lc_call::LcClient,
        run_dir: &Path,
    ) -> Result<Delivery, String> {
        let bd = mail::bead::BdCli::configured(env.bd_conn_retries)?;
        let fallback = MaildirFallback {
            mail_root: env.mail_root.clone(),
            mute: env.mute,
        };
        let cfg = Config {
            run_dir: run_dir.to_path_buf(),
            host: crate::intake::hostname(),
            fallback: true,
        };
        Ok(Delivery {
            lc: reconciler_engine::lc::Socket(lc),
            primary: MailPrimary { env, bd },
            fallback,
            cfg,
        })
    }
}

/// A page or the floor's ask, `deliver`ed (primary, then the fallback), which records each attempt
/// itself. A page answers the ask; a floor ask answers `<binding>\t<ask>`.
pub fn send(d: &Delivery, input: &str) -> Result<String, String> {
    let s: Send = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let ports = Ports {
        lc: &d.lc,
        primary: &d.primary,
        fallback: &d.fallback,
        clock: &runtime::ports::WallClock,
    };
    let ask = deliver(
        &ports,
        &d.cfg,
        CALLER,
        &s.kind,
        &s.reference,
        &s.message,
        d.cfg.fallback,
    )?;
    match s.binding {
        Some(b) => Ok(format!("{b}\t{ask}")),
        None => Ok(ask),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    struct Scripted(
        Result<spira_store::lc_call::Reply, String>,
        std::sync::Mutex<Vec<Vec<String>>>,
    );

    impl spira_store::lc_call::Transport for Scripted {
        fn exchange(
            &self,
            argv: &[String],
            _: Option<&str>,
            _: Duration,
        ) -> Result<spira_store::lc_call::Reply, String> {
            self.1.lock().unwrap().push(argv.to_vec());
            self.0.clone()
        }
    }

    /// sp-ipwlic: the alarms pass reaches the store through the client, with the program's
    /// answer shapes kept: JSON out, non-JSON as cannot_tell, no answer as -1.
    #[test_id(t5006y5)]
    #[test]
    fn lc_json_carries_the_clients_answer_and_its_failures() {
        let reply = |code, out: &str| {
            Ok(spira_store::lc_call::Reply {
                code,
                out: out.into(),
                err: String::new(),
                read_ended: false,
            })
        };
        let t = std::sync::Arc::new(Scripted(reply(0, "{\"rev\":\"4\"}\n"), Default::default()));
        let c = spira_store::lc_call::LcClient::over(t.clone(), true);
        assert_eq!(
            lc_json(&c, &argv(&["section", "snapshot"])),
            (0, json!({"rev": "4"}))
        );
        assert_eq!(*t.1.lock().unwrap(), vec![argv(&["section", "snapshot"])]);
        let bad = spira_store::lc_call::LcClient::over(
            std::sync::Arc::new(Scripted(reply(2, "cannot tell"), Default::default())),
            true,
        );
        assert!(lc_json(&bad, &argv(&["section", "get", "x"])).1["cannot_tell"].is_string());
        let down = spira_store::lc_call::LcClient::over(
            std::sync::Arc::new(Scripted(Err("not answering".into()), Default::default())),
            true,
        );
        let (code, v) = lc_json(&down, &argv(&["lock", "acquire"]));
        assert_eq!(
            (code, v["cannot_tell"].as_str()),
            (-1, Some("not answering"))
        );
    }
}
