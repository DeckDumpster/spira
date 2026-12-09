use crate::asks;
use crate::world::{frontmatter, Watched};
use cockpit_ops::resolve::work_beads;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// (ask id, fact) for each ask in `rows` the store already settles: `states` is the lifecycle
/// state of each `work-bead:` item, `read` the text of a design page named relative to the wiki.
fn moot_facts(
    rows: &[Value],
    states: &BTreeMap<String, String>,
    read: &dyn Fn(&Path) -> Option<String>,
) -> Vec<(String, String)> {
    let mut facts = vec![];
    for row in rows {
        let Some(ask) = row["id"].as_str() else {
            continue;
        };
        // `asks_snapshot` has already failed the probe on a row this cannot read.
        for item in work_beads(ask, &row.to_string()).unwrap_or_default() {
            if let Some(state) = states
                .get(&item)
                .filter(|s| spira_store::lc_state::is_terminal(s))
            {
                facts.push((ask.to_string(), format!("its item {item} is {state}")));
            }
        }
        for page in design_pages(row["description"].as_str().unwrap_or_default()) {
            if read(Path::new(page)).is_some_and(|text| frontmatter(&text, "status") == "approved")
            {
                facts.push((
                    ask.to_string(),
                    format!("its design {page} is status approved"),
                ));
            }
        }
    }
    facts
}

/// Each `wiki/projects/<project>/designs/<page>.md` that `text` names, once.
fn design_pages(text: &str) -> BTreeSet<&str> {
    text.match_indices("wiki/projects/")
        .filter_map(|(at, _)| {
            let tail = &text[at..];
            let end = tail.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))).unwrap_or(tail.len());
            let path = tail[..end].trim_end_matches('.');
            let parts: Vec<&str> = path.split('/').collect();
            matches!(parts[..], ["wiki", "projects", project, "designs", page] if project != ".." && page.ends_with(".md")).then_some(path)
        })
        .collect()
}

impl Watched<'_> {
    /// Every open ask, and each fact in the store or the wiki that already settles one. States
    /// that cannot be read fail the probe: "no facts" would end nothing and say nothing.
    pub fn asks_snapshot(&self) -> Result<String, String> {
        let rows: Vec<Value> = serde_json::from_str(&self.open_asks_json()?)
            .map_err(|e| format!("open asks unparsed: {e}"))?;
        let mut items = BTreeSet::new();
        for row in &rows {
            items.extend(work_beads(
                row["id"].as_str().unwrap_or_default(),
                &row.to_string(),
            )?);
        }
        let states: BTreeMap<String, String> = if items.is_empty() {
            BTreeMap::new()
        } else {
            let client = spira_store::lc_call::LcClient::socket(&self.lc_socket);
            let ids: Vec<String> = items.into_iter().collect();
            store_view::rows_by_ids(&client, &ids)?
                .into_iter()
                .map(|r| (r.bead_id, r.state))
                .collect()
        };
        let read = |page: &Path| {
            (!self.wiki.as_os_str().is_empty())
                .then(|| fs::read_to_string(self.wiki.join(page)).ok())
                .flatten()
        };
        let open = rows
            .iter()
            .filter_map(|r| r["id"].as_str().map(str::to_string))
            .collect();
        serde_json::to_string(&asks::Snapshot {
            open,
            moot: moot_facts(&rows, &states, &read),
        })
        .map_err(|e| e.to_string())
    }
}
