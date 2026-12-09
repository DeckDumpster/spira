//! What the watcher rows pin at start: the forge client and the reconciler's values every row of
//! the family shares, and each task's own config, read through the task's `config.rs`.

use crate::forge::Forge;
use crate::reconciler_config::Reconciler;
use crate::TaskConfigs;

/// Every watcher row's config: the shared parts, and each task's.
#[derive(Clone, Debug, PartialEq)]
pub struct WatcherConfigs {
    pub forge: Forge,
    pub reconciler: Reconciler,
    pub tasks: TaskConfigs,
}

pub type Get<'a> = &'a dyn Fn(&str) -> Result<String, String>;

/// What a task reads its pinned config through: the host's lookup, and the facts it adds.
pub struct Read<'a> {
    pub get: Get<'a>,
    pub home_repo: String,
    pub run_dir: std::path::PathBuf,
}

impl Read<'_> {
    pub fn positive<T: std::str::FromStr + PartialOrd + Default>(
        &self,
        key: &str,
    ) -> Result<T, String> {
        let raw = (self.get)(key)?;
        raw.trim()
            .parse::<T>()
            .ok()
            .filter(|v| *v > T::default())
            .ok_or_else(|| format!("{key} must be a positive integer, got {raw:?}"))
    }

    pub fn secs(&self, key: &str) -> Result<u64, String> {
        self.positive(key)
    }

    pub fn count<T: std::str::FromStr>(&self, key: &str) -> Result<T, String> {
        (self.get)(key)?
            .trim()
            .parse()
            .map_err(|_| format!("{key} must be a non-negative integer"))
    }

    pub fn hours(&self, key: &str) -> Result<f64, String> {
        (self.get)(key)?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|h| h.is_finite() && *h > 0.0)
            .ok_or_else(|| format!("{key} must be a positive number of hours"))
    }
}

impl WatcherConfigs {
    /// Reads every row's keys through `get`; `home_repo` and `run_dir` are the host's.
    pub fn read(
        get: Get,
        home_repo: &str,
        run_dir: &std::path::Path,
    ) -> Result<WatcherConfigs, String> {
        let r = Read {
            get,
            home_repo: home_repo.to_string(),
            run_dir: run_dir.to_path_buf(),
        };
        let forge = Forge {
            api: get("SPIRA_GH_API")?,
            token: get("SPIRA_BROKER_GH_TOKEN")?,
            gh_config_dir: get("SPIRA_BROKER_GH_CONFIG_DIR")?,
            gh: get("SPIRA_GH")?,
            metrics_endpoint: Some(get("SPIRA_METRICS_ENDPOINT")?).filter(|e| !e.trim().is_empty()),
            ..Forge::default()
        };
        let values: std::collections::BTreeMap<String, String> = reconciler::Config::KEYS
            .iter()
            .chain(&[
                "SPIRA_RUNES",
                "SPIRA_STRANDED_RUNNER_MIN_AGE",
                "SPIRA_LC_PASSWORD_FILE",
            ])
            .map(|k| Ok((k.to_string(), get(k)?)))
            .collect::<Result<_, String>>()?;
        reconciler::Config::from_lookup(
            &|k| values.get(k).cloned().ok_or_else(|| format!("{k} unknown")),
            reconciler::Seams::bare(),
            r.run_dir.clone(),
            String::new(),
            0,
            String::new(),
        )?;
        let reconciler = Reconciler {
            values,
            home: String::new(),
            stranded_min_age_ms: r.secs("SPIRA_STRANDED_RUNNER_MIN_AGE")? * 1000,
        };
        Ok(WatcherConfigs {
            forge,
            reconciler,
            tasks: TaskConfigs::read(&r)?,
        })
    }
}
