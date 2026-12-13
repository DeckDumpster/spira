//! `incident.file`'s requests: the lanes each refused row's repository admits now, and the pass
//! that files the rows.

use std::collections::BTreeMap;
use std::path::Path;

use deciders::incident_file::{Lanes, Look, Passed, BATCH_KEY, MAP_KEY};
use incident::intake::{self, Env};
use incident::ports::Bd as _;
use spira_store::lc_call::LcClient;

fn env_of(config: &BTreeMap<String, String>) -> Result<Env, String> {
    let mut env = Env::load()?;
    env.repo_map = config
        .get(MAP_KEY)
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from);
    env.known_repos = env
        .repo_map
        .as_deref()
        .map(intake::repo_names_in)
        .unwrap_or_default();
    Ok(env)
}

/// `incident.file.observe`: the lanes admitted now for each refused row the decider names.
pub fn observe(input: &str) -> Result<String, String> {
    let Look { config, rows } =
        serde_json::from_str(input).map_err(|e| format!("observe input: {e}"))?;
    let env = env_of(&config)?;
    let listed =
        incident::real::rows_listed(&serde_json::to_string(&rows).map_err(|e| e.to_string())?)?;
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
    let batch = intake::parse_batch(
        config
            .get(BATCH_KEY)
            .map(String::as_str)
            .unwrap_or_default(),
    )?;
    let env = env_of(&config)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tp3c8wz)]
    #[test]
    fn the_batch_key_the_decider_pins_is_the_one_the_pass_reads() {
        assert_eq!(BATCH_KEY, intake::BATCH_KEY);
    }

    #[test_id(tr9d2sk)]
    #[test]
    fn a_row_the_store_serialises_is_one_the_lanes_look_reads_and_keys_as_the_decider_does() {
        let row = spira_store::incident::Row {
            state: spira_store::incident::State::Refused,
            lanes: Some("then".into()),
            ..Default::default()
        };
        let mut printed = serde_json::to_value(&row).unwrap();
        printed["key"] = "row-0".into();
        let look = Look {
            config: BTreeMap::from([(MAP_KEY.to_string(), String::new())]),
            rows: vec![printed],
        };
        let dir = testkit::TempDir::new("incident-file-look");
        let toml = spira_config::process::fixture_toml(dir.path(), &[]);
        let _env = testkit::env(&[("SPIRA_TOML", toml.to_str())]);
        let said = observe(&serde_json::to_string(&look).unwrap()).unwrap();
        let lanes: Lanes = serde_json::from_str(&said).unwrap();
        assert_eq!(lanes.0.keys().collect::<Vec<_>>(), ["row-0"]);
    }

    #[test_id(tt1j5qe)]
    #[test]
    fn a_look_whose_input_is_unreadable_is_refused_by_name() {
        assert!(observe("nope").unwrap_err().contains("observe input"));
        assert!(run(Path::new("no-store.sock"), "nope")
            .unwrap_err()
            .contains("run input"));
    }
}
