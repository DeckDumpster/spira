//! A home repository `spira` whose incident lane a test raises into: a real content and control
//! store, a real broker, and the environment a filing program or an in-process filer reads. The
//! test crate lists `bead`, `incident`, `spira-config`, `spira-lc` and `testenv` among its
//! `test-bins`.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::broker::Broker;
use crate::filing_store::FilingStore;
use crate::lc_store::home;

pub struct HeldLane {
    pub store: FilingStore,
    pub broker: Broker,
}

impl HeldLane {
    pub fn serving(tag: &str) -> HeldLane {
        let broker = Broker::up();
        let store = FilingStore::serving(
            tag,
            &[
                ("SPIRA_BROKER_SOCKET", broker.socket().to_str().unwrap()),
                ("SPIRA_HOME_REPO", "spira"),
                ("SPIRA_PUB_CONNECT_DEADLINE_MS", "60000"),
            ],
        );
        let repos = store.dir().join("repos");
        let mut map = std::fs::read_to_string(&repos).unwrap();
        map.push_str(&format!(
            "spira|{}|push|local/main||true|self\n",
            store.dir().join("repo").display()
        ));
        std::fs::write(&repos, map).unwrap();
        HeldLane { store, broker }
    }

    /// `program` in the fixture's environment.
    pub fn command(&self, program: &Path) -> Command {
        self.store.command(program)
    }

    /// The environment an in-process caller needs, for [`crate::env`].
    pub fn env(&self) -> Vec<(&'static str, String)> {
        let dir = self.store.dir();
        let path = |p: PathBuf| p.display().to_string();
        let toml = dir.join("config.toml");
        let bins = crate::bin_exe("bead");
        vec![
            ("HOME", path(dir.join("home"))),
            ("SPIRA_TOML", path(toml)),
            ("SPIRA_HOME", path(home())),
            ("SPIRA_RELEASE", path(dir.join("release"))),
            ("SPIRA_REPO_MAP", path(dir.join("repos"))),
            ("SPIRA_LC_BIN", path(crate::bin_exe("spira-lc"))),
            (
                "PATH",
                format!(
                    "{}:{}",
                    bins.parent().expect("a bin dir").display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            ),
        ]
    }

    /// The beads the store holds, as `content list` prints them.
    pub fn beads(&self) -> String {
        self.store
            .ok(&["content", "list", "--all", "--limit", "0", "--json"])
    }

    /// The labels of the item `id`.
    pub fn labels(&self, id: &str) -> Vec<String> {
        let items: Vec<serde_json::Value> = serde_json::from_str(&self.beads()).unwrap();
        let item = items.iter().find(|i| i["id"] == id).expect("the item");
        item["labels"]
            .as_array()
            .expect("labels")
            .iter()
            .filter_map(|l| l.as_str().map(str::to_string))
            .collect()
    }

    /// The retained alarms as (topic, value).
    pub fn alarms(&self) -> Vec<(String, String)> {
        self.broker.retained("alarm/#")
    }
}
