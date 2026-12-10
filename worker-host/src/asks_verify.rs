//! `asks.verify.check`, `.close` and `.withdraw`: an ask's VERIFY command run, the ask closed in
//! the store once it passes, and the ask lifted from the work beads that waited on it.

use deciders::asks_verify::{CheckOutcome, Job};

use crate::env::Env;

fn store(env: &Env) -> spira_store::lc_call::LcClient {
    spira_store::lc_call::LcClient::socket(env.lc_socket.clone())
}

fn job(input: &str) -> Job {
    serde_json::from_str(input).unwrap_or_default()
}

/// The ask closed with its reason; a refusal of a close the store already shows done is a close.
pub fn close(env: &Env, input: &str) -> Result<String, String> {
    let (lc, j) = (store(env), job(input));
    let r = lc
        .call_stdin(
            &[
                "close",
                j.id.as_str(),
                "--reason-file",
                "-",
                "--actor",
                "claude",
            ],
            &j.reason,
        )
        .map_err(|why| format!("{}: {why}", j.id))?;
    if r.code == 0 || shows_closed(&lc, &j.id) {
        Ok(j.id)
    } else {
        Err(format!("{}: close exited {}: {}", j.id, r.code, r.why()))
    }
}

fn shows_closed(lc: &spira_store::lc_call::LcClient, id: &str) -> bool {
    let Ok(text) = lc.answer(&["content", "show", id, "--json"]) else {
        return false;
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&text) else {
        return false;
    };
    let row = doc.as_array().and_then(|a| a.first()).unwrap_or(&doc);
    spira_config::nonwork::row_closed(spira_config::nonwork::Kind::Ask, row)
}

/// The ask lifted from the work bead that named it.
pub fn withdraw(env: &Env, input: &str) -> Result<String, String> {
    let (client, j) = (store(env), job(input));
    let lc = mail::lc::Routed {
        client: Ok(&client),
        unserved: &mail::lc::LcProgram,
    };
    match mail::lc::lift_ask(&lc, &j.work, mail::lc::Lift::Withdraw, "claude") {
        None => Ok(format!("{}/{}", j.id, j.work)),
        Some(w) => Err(format!("{}/{}: {w}", j.id, j.work)),
    }
}

/// The ask's VERIFY command run to its bound: its exit code and what it printed.
pub fn check(env: &Env, input: &str) -> Result<String, String> {
    let j = job(input);
    if j.cmd.trim().is_empty() {
        return Err(format!("{}: an empty VERIFY command is refused", j.id));
    }
    let out = env.proc.run(&runtime::ports::ProcSpec {
        prog: "bash".into(),
        args: vec!["-c".into(), j.cmd.clone()],
        stdin: vec![],
        deadline: std::time::Duration::from_secs(j.timeout_secs.max(1)),
    });
    let (rc, output) = match out {
        Ok(o) => (
            o.code.unwrap_or(124),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(why) => (124, why),
    };
    serde_json::to_string(&CheckOutcome {
        id: j.id,
        rc,
        output,
    })
    .map_err(|e| e.to_string())
}
