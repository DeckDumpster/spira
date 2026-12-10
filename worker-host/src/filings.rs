//! `intake.filings`'s requests: each host's outbox listed and parsed, the filing made a bead or
//! appended to one, and the acknowledgement that moves a filing on its host.

use std::collections::BTreeMap;

use deciders::intake_filings::{Ack, Apply, Filed, Filing, Host, ObserveInput, Outboxed, Snapshot};
use filings_collect::World;

fn lib_host(h: &Host) -> filings_collect::Host {
    filings_collect::Host {
        name: h.name.clone(),
        ssh: h.ssh.clone(),
        home: h.home.clone(),
    }
}

fn lib_filing(f: &Filing) -> filings_collect::Filing {
    let action = if f.action == "append" {
        filings_collect::Action::Append
    } else {
        filings_collect::Action::Open
    };
    filings_collect::Filing {
        class: f.class.clone(),
        action,
        repo: f.repo.clone(),
        title: f.title.clone(),
        body: f.body.clone(),
    }
}

/// `intake.filings.observe`, which the host program runs: each host's outbox through `w`, the
/// unapplied filings parsed.
pub fn observe(w: &dyn World, input: &str) -> Result<String, String> {
    let input: ObserveInput =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let hosts = filings_collect::parse_hosts(
        input
            .config
            .get("SPIRA_FILINGS_HOSTS")
            .map(String::as_str)
            .unwrap_or(""),
    )?;
    let mut outbox = BTreeMap::new();
    for h in &hosts {
        let listed = w.list(h).map(|names| {
            names
                .into_iter()
                .map(|name| {
                    let at = format!("{}/{name}", h.name);
                    let filing = if !name.ends_with(".json") {
                        Err("not a filing name".to_string())
                    } else if input.skip.contains(&at) {
                        Err("applied; not read again".to_string())
                    } else {
                        w.read(h, &name)
                            .and_then(|t| filings_collect::parse_filing(&t))
                            .map(|f| Filing {
                                class: f.class,
                                action: if f.action == filings_collect::Action::Append {
                                    "append"
                                } else {
                                    "open"
                                }
                                .into(),
                                repo: f.repo,
                                title: f.title,
                                body: f.body,
                            })
                    };
                    Outboxed { name, filing }
                })
                .collect()
        });
        outbox.insert(h.name.clone(), listed);
    }
    let hosts = hosts
        .into_iter()
        .map(|h| Host {
            name: h.name,
            ssh: h.ssh,
            home: h.home,
        })
        .collect();
    serde_json::to_string(&Snapshot { hosts, outbox })
    .map_err(|e| e.to_string())
}

/// `intake.filings.file`: a new builder bead; answers its id under its key.
pub fn file(w: &dyn World, input: &str) -> Result<String, String> {
    let a: Apply = serde_json::from_str(input).map_err(|e| format!("file input: {e}"))?;
    let id = w.file(&lib_filing(&a.filing), &a.body)?;
    serde_json::to_string(&Filed { key: a.key, id }).map_err(|e| e.to_string())
}

/// `intake.filings.append`: the filing appended to its open bead.
pub fn append(w: &dyn World, input: &str) -> Result<String, String> {
    let a: Apply = serde_json::from_str(input).map_err(|e| format!("append input: {e}"))?;
    let id = a.bead.ok_or("an append names no bead")?;
    w.append(
        &id,
        &a.body,
        &format!("filings-collect: {} from {}", a.name, a.host.name),
    )
    .map(|()| id)
}

/// `intake.filings.ack`, which the host program runs: the filing moved through `w` from the
/// host's outbox to its acked directory.
pub fn ack(w: &dyn World, input: &str) -> Result<String, String> {
    let a: Ack = serde_json::from_str(input).map_err(|e| format!("ack input: {e}"))?;
    w.ack(&lib_host(&a.host), &a.name)
        .map(|()| format!("{}/{}", a.host.name, a.name))
}
