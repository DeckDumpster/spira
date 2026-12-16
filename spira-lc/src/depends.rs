//! The live side of `drafts::depends`: the reads that say what a draft's `Depends:` line names,
//! and `skuld-depends <request>`, which prints that for the programs that cannot read the store.

use drafts::depends::{self, Link, Row, Store};
use drafts::source_check::redraft_line;

use crate::content_sql;
use crate::{CANNOT_TELL, REFUSED};

pub const VERB: &str = "skuld-depends";

pub struct Live;

/// One content read, as the content door answers it.
pub(crate) fn answered(args: &[&str]) -> Result<serde_json::Value, String> {
    let argv: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let printed = crate::bd::store(|sql, db| content_sql::answer(sql, db, &argv))?;
    serde_json::from_str(&printed).map_err(|e| format!("the content read: {e}"))
}

/// Every row the filters in `args` select, closed ones included.
pub(crate) fn listed(args: &[&str]) -> Result<Vec<serde_json::Value>, String> {
    let argv = [&["list", "--all", "--limit", "0"], args].concat();
    serde_json::from_value(answered(&argv)?).map_err(|e| format!("the content listing: {e}"))
}

fn text(row: &serde_json::Value, key: &str) -> String {
    row[key].as_str().unwrap_or("").to_string()
}

impl Store for Live {
    fn redrafts(&self, origin: &str) -> Result<Vec<Link>, String> {
        let line = redraft_line(origin);
        let rows = listed(&["--desc-contains", &line, "--descriptions", "--json"])?;
        Ok(rows
            .iter()
            .map(|r| Link::of(&text(r, "id"), &text(r, "description")))
            .filter(|l| l.origin.as_deref() == Some(origin))
            .collect())
    }

    fn carrying(&self, issue: &str) -> Result<Vec<String>, String> {
        let rows = listed(&["--external-ref", issue, "--json"])?;
        Ok(rows.iter().map(|r| text(r, "id")).collect())
    }

    fn row(&self, id: &str) -> Result<Option<Row>, String> {
        let Some(found) = crate::bd::store(|sql, db| content_sql::bead(sql, db, id))? else {
            return Ok(None);
        };
        let row = crate::plane::bead(id).map_err(|e| format!("{e:?}"))?;
        let held = |k: &str| found.text.get(k).cloned().unwrap_or_default();
        let label = spira_config::process::cfg("SPIRA_SKULD_LABEL")?;
        Ok(Some(Row {
            repo: found
                .labels
                .iter()
                .find_map(|l| l.strip_prefix("repo:"))
                .map(str::to_string),
            external_ref: found.external_ref.clone().unwrap_or_default(),
            description: held("description"),
            notes: held("notes"),
            metadata: found
                .metadata
                .clone()
                .and_then(|m| m.as_object().cloned())
                .unwrap_or_default(),
            state: row.map_or(String::new(), |r| r.state.as_str().to_string()),
            request: found.labels.contains(&label),
        }))
    }
}

/// `skuld-depends <request>`: the [`depends::Report`] of the request's unfiled drafts, as JSON.
pub fn verb(args: &[String]) -> (i32, String) {
    let [_, request] = args else {
        return (REFUSED, format!("usage: spira-lc {VERB} <request>"));
    };
    let report = depends::evaluate(request, &Live)
        .and_then(|r| serde_json::to_string(&r).map_err(|e| e.to_string()));
    match report {
        Ok(json) => (0, json),
        Err(e) => (CANNOT_TELL, format!("cannot tell: {VERB} {request}: {e}")),
    }
}
