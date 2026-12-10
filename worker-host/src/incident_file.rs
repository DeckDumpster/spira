//! `incident.file`'s requests: the lanes each refused row's repository admits now, and the pass
//! that files the rows.

use std::collections::BTreeMap;
use std::path::Path;

use deciders::incident_file::{Lanes, Look, Passed, BATCH_KEY, MAP_KEY};
use incident::intake::{self, Env};
use incident::ports::Bd as _;
use spira_store::lc_call::LcClient;

fn env_of(config: &BTreeMap<String, String>) -> Env {
    let mut env = Env::load();
    env.repo_map = config
        .get(MAP_KEY)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    env.known_repos = env
        .repo_map
        .as_deref()
        .map(intake::repo_names_in)
        .unwrap_or_default();
    env
}

/// `incident.file.observe`: the lanes admitted now for each refused row the decider names.
pub fn observe(input: &str) -> Result<String, String> {
    let Look { config, rows } =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let env = env_of(&config);
    let listed = incident::real::rows_listed(&serde_json::to_string(&rows).map_err(|e| e.to_string())?)?;
    let lanes = listed
        .into_iter()
        .map(|(key, row)| (key, env.lanes_of(&intake::route_repo(&env, &row.payload))))
        .collect();
    serde_json::to_string(&Lanes(lanes)).map_err(|e| e.to_string())
}

/// `incident.file.run`: one pass over the rows.
pub fn run(lc_socket: &Path, input: &str) -> Result<String, String> {
    let config: BTreeMap<String, String> =
        serde_json::from_str(input).map_err(|e| format!("run input: {e}"))?;
    let batch = intake::parse_batch(config.get(BATCH_KEY).map(String::as_str).unwrap_or_default())?;
    let env = env_of(&config);
    if env.db.is_none() {
        return Err("no SPIRA_DB: the incident rows cannot be filed".into());
    }
    let bd = incident::real::RealBd {
        lc: Some(LcClient::socket(lc_socket)),
    };
    let rows = bd.incident_rows();
    let report = intake::file_pending(
        &env,
        &*rows,
        &bd,
        &incident::real::RealMailer,
        &incident::real::RealClock,
        &|repo| env.lanes_of(repo),
        intake::now_epoch(),
        batch,
    );
    if let Some(why) = &report.unreadable {
        return Err(format!("the incident rows cannot be read: {why}"));
    }
    serde_json::to_string(&Passed {
        line: report.line(),
        claimed: report.claimed,
        failed: report.failed.len(),
    })
    .map_err(|e| e.to_string())
}
