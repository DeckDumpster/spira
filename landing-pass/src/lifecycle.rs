//! The lifecycle machine is the only record: spira-lc is authoritative, and one that cannot
//! be reached is a loud refusal of the step that needed it. Every call is in-process over
//! [`LcClient`] (the lifecycle socket), never a `spira-lc` child.

use spira_config::fact_kind::FactKind;
use spira_store::lc_call::LcClient;

/// A SUBMITTED or CERTIFIED row, as far as the pass needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiting {
    pub repo: String,
    pub id: String,
    pub tip: String,
}

/// A SUBMITTED or REWORK row, as far as back-off pruning needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Returnable {
    pub id: String,
    pub state: String,
    /// Holds a red at a tip, judged under a named deny list.
    pub judged_red: bool,
}

/// A red gate verdict as the machine records it. `deny` names the deny list it was judged under.
#[derive(Clone, Copy, Debug)]
pub struct Red<'a> {
    pub reason: &'a str,
    pub step: &'a str,
    pub message: &'a str,
    pub deny: &'a str,
}

/// The lifecycle machine, as far as this pass needs it: is it there?
pub trait Lc {
    /// `spira-lc certify <id> <tip> <pass|red|infra|nothing|rejudged> <detail>`: the gate outcome as an event.
    fn certify(&self, id: &str, tip: &str, outcome: &str, detail: &str) -> Result<String, String>;
    /// A red `certify` that also names the step it failed at, that step's last output line and
    /// the deny list it was judged under.
    fn certify_red(&self, id: &str, tip: &str, red: &Red) -> Result<String, String> {
        self.certify(id, tip, "red", red.reason)
    }
    /// A second red on a REWORK row's red tip, judged under another deny list.
    fn rejudge_red(&self, id: &str, tip: &str, red: &Red) -> Result<String, String>;
    /// `spira-lc resubmit-submitted <id> <tip>`: make a SUBMITTED row hold the branch tip the gate judged.
    fn resubmit_submitted(&self, id: &str, tip: &str) -> Result<String, String>;
    /// `spira-lc resubmit <id> <tip>`: move a CERTIFIED row to a new tip, voiding its certification.
    fn resubmit(&self, id: &str, tip: &str) -> Result<String, String>;
    /// `spira-lc unhold <id> <kind> landing-pass`: lift one hold.
    fn unhold(&self, id: &str, kind: &str) -> Result<String, String>;
    /// `spira-lc list --state SUBMITTED,CERTIFIED`: each waiting row's `(repo, id, tip)`, every repo's in one read; a row with no tip is omitted. The pass's only `list`: its answer is also the proof the store is reachable.
    fn waiting(&self) -> Result<Vec<Waiting>, String>;
    /// `spira-lc list --state SUBMITTED,REWORK`, every repo's in one read.
    fn submitted_or_rework(&self) -> Result<Vec<Returnable>, String>;
    /// `spira-lc fact list`: the steward's facts of `id`, oldest first.
    fn steward_facts(&self, id: &str) -> Result<spira_config::change_pass::Facts, String>;
    /// `spira-lc fact add`.
    fn fact(&self, id: &str, kind: FactKind, cause: &str) -> Result<(), String>;
    /// What the operator answered the ask titled `subject`: Some(true) retire, Some(false) keep, None while it is unanswered or no ask has that title.
    fn answer_to(&self, _subject: &str) -> Option<bool> {
        None
    }
}

/// His answer in his words: `retire` or `keep`, and not both.
pub fn retire_or_keep(quote: &str) -> Option<bool> {
    let q = quote.to_ascii_lowercase();
    match (q.contains("retire"), q.contains("keep")) {
        (true, false) => Some(true),
        (false, true) => Some(false),
        _ => None,
    }
}

/// The store's client: `pinned` (a test's scripted one) when given, else the route the
/// configuration declares for `bin` — the socket, in-process, in production.
pub fn client(
    pinned: Option<&LcClient>,
    bin: Option<&std::path::Path>,
) -> Result<LcClient, String> {
    if let Some(c) = pinned {
        return Ok(c.clone());
    }
    let bin = bin.ok_or_else(|| "no spira-lc program".to_string())?;
    LcClient::for_bin(&bin.to_string_lossy())
}

/// One store call as `(exit, stdout, stderr)`; a call with no answer is exit 2 ("cannot
/// tell"), its reason on stderr. The socket has one stream, so a refusal's reason (its
/// stdout there) stands in for the stderr a CLI child would have printed.
pub fn run(c: &LcClient, argv: &[&str]) -> (i32, String, String) {
    match c.call(argv) {
        Ok(r) if r.code != 0 && r.err.trim().is_empty() => (r.code, r.out.clone(), r.out),
        Ok(r) => (r.code, r.out, r.err),
        Err(e) => (
            spira_store::lc_call::CANNOT_TELL,
            String::new(),
            e.to_string(),
        ),
    }
}

pub struct RealLc {
    pub bin: Option<std::path::PathBuf>,
    /// A pinned client (tests); `None` resolves one from `bin`.
    pub client: Option<LcClient>,
}

impl RealLc {
    fn certify_at(&self, id: &str, tip: &str, outcome: &str, red: &Red) -> Result<String, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, so, se) = run(
            &c,
            &[
                "certify",
                id,
                tip,
                outcome,
                red.reason,
                "landing-pass",
                red.step,
                red.message,
                red.deny,
            ],
        );
        let out = so.trim().to_string();
        if rc != 0 {
            return Err(format!(
                "spira-lc certify exited {rc}: {out} {}",
                se.lines().next().unwrap_or("")
            ));
        }
        Ok(out)
    }
}

impl Lc for RealLc {
    fn certify(&self, id: &str, tip: &str, outcome: &str, detail: &str) -> Result<String, String> {
        self.certify_at(
            id,
            tip,
            outcome,
            &Red {
                reason: detail,
                step: "",
                message: "",
                deny: "",
            },
        )
    }

    fn certify_red(&self, id: &str, tip: &str, red: &Red) -> Result<String, String> {
        self.certify_at(id, tip, "red", red)
    }

    fn rejudge_red(&self, id: &str, tip: &str, red: &Red) -> Result<String, String> {
        self.certify_at(id, tip, "rejudge-red", red)
    }

    fn waiting(&self) -> Result<Vec<Waiting>, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, so, se) = run(&c, &["list", "--state", "SUBMITTED,CERTIFIED"]);
        if rc != 0 {
            return Err(format!(
                "spira-lc list exited {rc}: {}",
                se.lines().next().unwrap_or("")
            ));
        }
        let rows: Vec<serde_json::Value> =
            serde_json::from_str(&so).map_err(|e| format!("spira-lc list: {e}"))?;
        Ok(rows
            .iter()
            .filter_map(|r| {
                let tip = r["tip"].as_str().filter(|t| !t.is_empty())?;
                Some(Waiting {
                    repo: r["repo"].as_str().unwrap_or_default().to_string(),
                    id: r["bead_id"].as_str()?.to_string(),
                    tip: tip.to_string(),
                })
            })
            .collect())
    }

    fn submitted_or_rework(&self) -> Result<Vec<Returnable>, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        Ok(
            spira_store::lc_state::list_state_on(&c, "SUBMITTED,REWORK")?
                .into_iter()
                .map(|r| Returnable {
                    judged_red: r.state == "REWORK" && r.tip.is_some() && r.red_deny.is_some(),
                    id: r.bead_id,
                    state: r.state,
                })
                .collect(),
        )
    }

    fn steward_facts(&self, id: &str) -> Result<spira_config::change_pass::Facts, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let kinds = spira_config::change_pass::KINDS
            .map(FactKind::as_str)
            .join(",");
        let (rc, so, se) = run(&c, &["fact", "list", "--ids", id, "--kinds", &kinds]);
        if rc != 0 {
            return Err(format!(
                "spira-lc fact list exited {rc}: {}",
                se.lines().next().unwrap_or("")
            ));
        }
        spira_config::change_pass::facts_from_list(&so)
    }

    fn fact(&self, id: &str, kind: FactKind, cause: &str) -> Result<(), String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, _, se) = run(
            &c,
            &[
                "fact",
                "add",
                id,
                "--kind",
                kind.as_str(),
                "--actor",
                "landing-pass",
                "--cause",
                cause,
            ],
        );
        match rc {
            0 => Ok(()),
            _ => Err(format!(
                "spira-lc fact add exited {rc}: {}",
                se.lines().next().unwrap_or("")
            )),
        }
    }

    fn answer_to(&self, subject: &str) -> Option<bool> {
        let c = client(self.client.as_ref(), self.bin.as_deref()).ok()?;
        let (rc, so, _) = run(&c, &["list-asks", "--state", "ANSWERED"]);
        if rc != 0 {
            return None;
        }
        let asks: Vec<serde_json::Value> = serde_json::from_str(so.trim()).ok()?;
        asks.iter()
            .find(|a| a["title"].as_str() == Some(subject))
            .and_then(|a| retire_or_keep(a["quote"].as_str()?))
    }

    fn unhold(&self, id: &str, kind: &str) -> Result<String, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, so, se) = run(&c, &["unhold", id, kind, "landing-pass"]);
        let out = so.trim().to_string();
        if rc != 0 {
            return Err(format!(
                "spira-lc unhold exited {rc}: {out} {}",
                se.lines().next().unwrap_or("")
            ));
        }
        Ok(out)
    }

    fn resubmit(&self, id: &str, tip: &str) -> Result<String, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, so, se) = run(&c, &["resubmit", id, tip, "landing-pass"]);
        let out = so.trim().to_string();
        if rc != 0 {
            return Err(format!(
                "spira-lc resubmit exited {rc}: {out} {}",
                se.lines().next().unwrap_or("")
            ));
        }
        Ok(out)
    }

    fn resubmit_submitted(&self, id: &str, tip: &str) -> Result<String, String> {
        let c = client(self.client.as_ref(), self.bin.as_deref())?;
        let (rc, so, se) = run(&c, &["resubmit-submitted", id, tip, "landing-pass"]);
        let out = so.trim().to_string();
        if rc != 0 {
            return Err(format!(
                "spira-lc resubmit-submitted exited {rc}: {out} {}",
                se.lines().next().unwrap_or("")
            ));
        }
        Ok(out)
    }
}

pub fn unreachable_line(why: &str, what: &str) -> String {
    format!("landing: spira-lc is unreachable ({why}) — {what}; fix the lifecycle machine (it is the only record of a delivery)")
}
