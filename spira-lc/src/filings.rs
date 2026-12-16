//! Each bead the content writer files, said on `bead/<id>/filed` as the create commits.

use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::OnceLock;

use serde_json::{json, Value};
use spira_pub::{Class, Publisher};

pub(crate) const PUBLISHER: &str = "lc-filings";

const BACKLOG: usize = 1024;

static OUTBOX: OnceLock<SyncSender<(String, Value)>> = OnceLock::new();

/// The row a listing shows for a bead filed with these fields.
pub(crate) fn row(
    id: &str,
    title: &str,
    issue_type: &str,
    created_at: &str,
    labels: &[String],
    metadata: &[(String, String)],
) -> Value {
    let metadata: serde_json::Map<String, Value> = metadata
        .iter()
        .map(|(k, v)| (k.clone(), Value::String(v.clone())))
        .collect();
    json!({
        "id": id,
        "title": title,
        "issue_type": issue_type,
        "created_at": created_at,
        "labels": labels,
        "metadata": metadata,
    })
}

/// Hands the publishing thread a filing; one that cannot be handed is logged and dropped.
pub(crate) fn filed(row: Value) {
    let Some(outbox) = OUTBOX.get() else { return };
    let Some(id) = row.get("id").and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    if outbox
        .try_send((spira_pub::topics::bead_filed(&id), row))
        .is_err()
    {
        eprintln!("spira-lc serve: publish failed (bead/{id}/filed): the publishing thread has not kept up");
    }
}

/// Publishes what [`filed`] is handed as `publisher`. One that could not be built is logged and
/// filings are not published.
pub(crate) fn serve(publisher: Result<Publisher, String>) {
    let publisher = match publisher {
        Ok(p) => p,
        Err(e) => return eprintln!("spira-lc serve: filings are not published: {e}"),
    };
    let (tx, rx) = sync_channel::<(String, Value)>(BACKLOG);
    let started = std::thread::Builder::new()
        .name("lc-filings".into())
        .spawn(move || {
            publisher.resident();
            let _ = publisher.connect();
            for (topic, row) in rx {
                let _ = publisher.publish(Class::Chatter, &topic, &row);
            }
        });
    match started {
        Ok(_) => {
            let _ = OUTBOX.set(tx);
        }
        Err(e) => eprintln!("spira-lc serve: filings are not published: {e}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tikh95u)]
    #[test]
    fn a_filing_is_the_row_a_listing_shows_for_the_bead() {
        let row = row(
            "sp-a",
            "T",
            "task",
            "2026-12-15T10:00:00Z",
            &["repo:spira".to_string()],
            &[("drafted_by".to_string(), "sp-req".to_string())],
        );
        assert_eq!(row["id"], "sp-a");
        assert_eq!(row["labels"][0], "repo:spira");
        assert_eq!(row["metadata"]["drafted_by"], "sp-req");
        assert_eq!(row["issue_type"], "task");
    }
}
