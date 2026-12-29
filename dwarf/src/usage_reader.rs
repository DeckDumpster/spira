//! `dwarf usage-reader <tool>:<sign-in>`: starts a box on the sign-in that only reads its usage.
//! The box keeps the reading under the run directory, where the picker and the pane read it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::conf::{self, Conf};
use crate::seam;

pub const VERB: &str = "usage-reader";

/// The reader box's own folder. Its mounts cannot hold a colon, and every sign-in's key does.
pub(crate) fn state_dir(run: &Path, entry: &spira_config::SignInEntry) -> PathBuf {
    let key = spira_config::tool_usage::key(entry).replace(':', "%");
    run.join(format!("{key}.usage-box"))
}

fn start(args: &[String]) -> Result<(), String> {
    let [entry] = args else {
        return Err(format!("usage: dwarf {VERB} <tool>:<sign-in>"));
    };
    let entry = spira_config::SignInEntry::parse(entry).ok_or("not a <tool>:<sign-in> entry")?;
    let original: BTreeMap<String, String> = std::env::vars().collect();
    let home = conf::resolve_home(None, &original)?;
    let mut snap = seam::Snapshot::default();
    conf::merge_resolved_config(&mut snap, &home, &original)
        .map_err(|e| format!("config resolution: {e}"))?;
    let conf = Conf::new(&snap, &home);
    let spec = conf.s(spira_config::process::TOML_ENV);
    let doc = spira_config::load(Path::new(&spec))?;
    let tool = doc
        .tool
        .get(&entry.tool)
        .filter(|t| !t.usage_command.is_empty())
        .ok_or_else(|| format!("tool {:?} declares no usage_command", entry.tool))?;
    let ask = crate::acp::declared(tool, &entry.path)?;
    crate::boxed::read_usage(&crate::boxed::UsageRead {
        tool: ask,
        usage: crate::boxed::UsageCheck {
            dir: conf.run.join(spira_config::tool_usage::DIR),
            source: crate::restrict::usage_source(&entry.tool, tool, &entry.path),
        },
        state: state_dir(&conf.run, &entry),
        init: std::env::current_exe().map_err(|e| e.to_string())?,
        id_prefix: conf.s("SPIRA_ID_PREFIX"),
    })
}

pub fn main(args: &[String]) -> i32 {
    match start(args) {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("dwarf {VERB}: {why}");
            1
        }
    }
}
