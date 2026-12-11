use spira_runtime::Settings;
use testkit::lc_store::LcStore;

#[allow(dead_code)] // each test target compiles this module and uses one of the two
pub fn settings_over(store: &LcStore, run: &std::path::Path) -> Settings {
    settings_at(store.socket(), run)
}

#[allow(dead_code)]
pub fn settings_at(socket: &std::path::Path, run: &std::path::Path) -> Settings {
    let fixture: toml::Table = spira_config::process::complete_fixture_text()
        .parse()
        .expect("complete.toml parses");
    Settings::from_lookup(&|k| {
        Ok(match k {
            "SPIRA_TASK_MODE_OVERRIDES" => String::new(),
            "SPIRA_POOL_CAP_CONTAINER" => "2".into(),
            "SPIRA_LC_LIFECYCLE_ON_STORE" => "0".into(),
            "SPIRA_RUNTIME_HEARTBEAT_URL" => String::new(),
            "SPIRA_RUNTIME_HEARTBEAT_SECS" => "60".into(),
            "SPIRA_RUNTIME_SWEEP_SECS" => "60".into(),
            "SPIRA_LC_SOCKET" => socket.to_string_lossy().into_owned(),
            "SPIRA_RUN" => run.to_string_lossy().into_owned(),
            k if k.ends_with("_CALENDAR") => fixture["spira"][spira_config::registry::field_of(k)]
                .as_str()
                .ok_or_else(|| format!("{k} has no value in the complete fixture"))?
                .to_string(),
            _ => "300".into(),
        })
    })
    .expect("the settings resolve")
}
