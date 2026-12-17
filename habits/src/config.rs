use std::path::Path;

use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub habit: Vec<Habit>,
    #[serde(default)]
    pub stop: Vec<Stop>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct Checks {
    #[serde(default)]
    pub check: Vec<Check>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub name: String,
    pub run: String,
    #[serde(default = "default_stop_budget")]
    pub budget_ms: u64,
    /// The cargo package of this repository whose same-named binary is the row's program.
    #[serde(default)]
    pub build: Option<String>,
    /// The stage that runs this row's suite again on the merged tree (`"gate"`). Only a row that
    /// names one may be deferred when it is cut at its budget; every other row fails.
    #[serde(default)]
    pub deferred_to: Option<String>,
    /// What the row needs that a confined runner does not give it (`"network"`).
    #[serde(default)]
    pub needs: Vec<String>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Habit {
    pub name: String,
    pub glob: String,
    #[serde(default)]
    pub run: String,
    #[serde(default = "default_budget")]
    pub budget_ms: u64,
    pub threshold: Option<String>,
    pub format: Option<String>,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Stop {
    pub name: String,
    pub run: String,
    #[serde(default = "default_stop_budget")]
    pub budget_ms: u64,
}

fn default_budget() -> u64 {
    2000
}

fn default_stop_budget() -> u64 {
    150_000
}

const DEFAULT_LIMIT: u32 = 20;

impl Habit {
    pub fn format(&self) -> &str {
        match self.format.as_deref() {
            Some(f) => f,
            None if matches!(
                self.name.as_str(),
                "rustfmt" | "complexity" | "traceability"
            ) =>
            {
                &self.name
            }
            None => "gcc",
        }
    }

    /// The first integer after `>` in `threshold = "cognitive > 20 per function"`.
    pub fn limit(&self) -> u32 {
        let Some(t) = self.threshold.as_deref() else {
            return DEFAULT_LIMIT;
        };
        let after = t.split_once('>').map_or("", |(_, r)| r);
        after
            .split(|c: char| !c.is_ascii_digit())
            .find(|d| !d.is_empty())
            .and_then(|d| d.parse().ok())
            .unwrap_or(DEFAULT_LIMIT)
    }
}

/// `Ok(None)`: the repo declares no habits.
pub fn load(root: &Path) -> Result<Option<Config>, String> {
    let path = root.join(".spira").join("habits.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    spira_config::parse_foreign(&text).map(Some)
}

pub fn load_checks(root: &Path) -> Result<Vec<Check>, String> {
    let path = root.join(".spira").join("checks.toml");
    match std::fs::read_to_string(&path) {
        Ok(t) => parse_checks(&t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

/// The rows of a `.spira/checks.toml`'s text.
pub fn parse_checks(text: &str) -> Result<Vec<Check>, String> {
    let rows = spira_config::parse_foreign::<Checks>(text).map(|c| c.check)?;
    for row in &rows {
        let Some(pkg) = &row.build else { continue };
        let prog = argv(&row.run, &[]).into_iter().next().unwrap_or_default();
        if &prog != pkg {
            return Err(format!("check {:?}: build = {pkg:?} but run starts with {prog:?}; the built binary is {pkg}", row.name));
        }
    }
    Ok(rows)
}

/// `run` split on whitespace, `{file}` and `{crate}` substituted; no shell is involved.
pub fn argv(run: &str, subst: &[(&str, &str)]) -> Vec<String> {
    run.split_whitespace()
        .map(|tok| {
            subst.iter().fold(tok.to_string(), |t, (k, v)| {
                t.replace(&format!("{{{k}}}"), v)
            })
        })
        .collect()
}

#[cfg(test)]
mod build_row_tests {
    use super::load_checks;

    fn load(toml: &str) -> Result<Vec<super::Check>, String> {
        let dir = testkit::TempDir::new("habits-build-row");
        std::fs::create_dir_all(dir.join(".spira")).unwrap();
        std::fs::write(dir.join(".spira/checks.toml"), toml).unwrap();
        load_checks(dir.path())
    }

    #[test_id(tp5bnjn)]
    #[test]
    fn a_row_may_declare_the_stage_it_defers_to_and_an_unknown_key_is_refused() {
        let rows =
            load("[[check]]\nname = \"u\"\nrun = \"testenv {branch}\"\ndeferred_to = \"gate\"\n")
                .unwrap();
        assert_eq!(rows[0].deferred_to.as_deref(), Some("gate"));
        assert_eq!(
            load("[[check]]\nname = \"u\"\nrun = \"x\"\n").unwrap()[0].deferred_to,
            None
        );
        assert!(load("[[check]]\nname = \"u\"\nrun = \"x\"\ndefer = \"gate\"\n").is_err());
    }

    #[test_id(thum6gd)]
    #[test]
    fn a_build_row_must_run_the_package_it_builds() {
        let rows = load("[[check]]\nname = \"a\"\nrun = \"x-lint --diff y\"\nbuild = \"x-lint\"\n")
            .unwrap();
        assert_eq!(rows[0].build.as_deref(), Some("x-lint"));
        let err = load("[[check]]\nname = \"a\"\nrun = \"other\"\nbuild = \"x-lint\"\n")
            .err()
            .unwrap();
        assert!(
            err.contains("\"a\"") && err.contains("\"other\"") && err.contains("\"x-lint\""),
            "{err}"
        );
    }
}
