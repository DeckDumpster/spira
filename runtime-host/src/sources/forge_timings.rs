//! A finished run's per-tier wall times, from the `tiers.jsonl` of its `ci-timings` artifact, as
//! metric samples timed at the run's finish. Only the host pushes them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use serde_json::Value;
use spira_otel::metrics::Series;

use super::forge_runs::RunReader;

pub const TIER_SECONDS: &str = "spira_ci_tier_seconds";
pub const MISSING: &str = "spira_ci_timings_missing";
const ARTIFACT: &str = "ci-timings";
const MEMBER: &str = "tiers.jsonl";
const MEMBER_CAP: usize = 1 << 20;

#[derive(Deserialize)]
struct Tier {
    tier: String,
    outcome: String,
    seconds: f64,
}

/// The samples of the finished `run`: one per tier line, or one of [`MISSING`] when the workflow
/// uploads the artifact and this attempt has no readable tier. None for a workflow that does not.
pub fn samples(
    reader: &dyn RunReader,
    slug: &str,
    repo: &str,
    run: &Value,
) -> Result<Vec<Series>, String> {
    if run["status"] != "completed" {
        return Err("the run is not completed".into());
    }
    let id = run["id"].as_u64().ok_or("the run has no id")?;
    let path = run["path"].as_str().ok_or("the run has no workflow path")?;
    let path = path.split('@').next().unwrap_or_default();
    let workflow = path.rsplit('/').next().unwrap_or_default();
    let at = run["updated_at"]
        .as_str()
        .and_then(reconciler_pure::clock::epoch_of_iso)
        .ok_or("the run's time does not parse")?;
    let at: SystemTime = UNIX_EPOCH + Duration::from_secs(at);
    let sample = |name: &str, value: f64, more: &[(&str, &str)]| Series {
        name: name.into(),
        value,
        labels: [("repo", repo), ("workflow", workflow)]
            .iter()
            .chain(more)
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        at,
    };

    let listed = reader.artifacts(slug, id, ARTIFACT)?;
    let artifact = listed["artifacts"]
        .as_array()
        .ok_or("the artifact list has no artifacts")?
        .iter()
        .filter(|a| a["name"] == ARTIFACT && a["expired"] != true)
        // An earlier attempt's upload is not this attempt's; both times are the forge's ISO form.
        .filter(|a| a["created_at"].as_str() >= run["run_started_at"].as_str())
        .filter_map(|a| a["id"].as_u64())
        .max();
    let tiers = match artifact {
        // Unreadable bytes never become readable: counted as missing, not retried.
        Some(artifact) => tiers(&reader.download(slug, artifact)?).unwrap_or_default(),
        None => {
            let sha = run["head_sha"].as_str().ok_or("the run has no sha")?;
            let uploads = reader
                .file(slug, path, sha)?
                .is_some_and(|w| names_the_artifact(&w));
            if !uploads {
                return Ok(Vec::new());
            }
            Vec::new()
        }
    };
    if tiers.is_empty() {
        return Ok(vec![sample(MISSING, 1.0, &[])]);
    }
    Ok(tiers
        .iter()
        .map(|t| {
            let labels = [("tier", t.tier.as_str()), ("outcome", t.outcome.as_str())];
            sample(TIER_SECONDS, t.seconds, &labels)
        })
        .collect())
}

fn names_the_artifact(workflow: &str) -> bool {
    workflow.lines().any(|l| {
        l.split(" #")
            .next()
            .unwrap_or_default()
            .trim()
            .strip_prefix("name:")
            .is_some_and(|n| n.trim().trim_matches(['"', '\'']) == ARTIFACT)
    })
}

/// The tier lines of the artifact's zip; a line that does not parse is not a tier.
fn tiers(zip: &[u8]) -> Result<Vec<Tier>, String> {
    let Some(text) = member(zip, MEMBER)? else {
        return Ok(Vec::new());
    };
    Ok(String::from_utf8_lossy(&text)
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect())
}

/// The file `name` of a zip, found through its central directory.
fn member(zip: &[u8], name: &str) -> Result<Option<Vec<u8>>, String> {
    let bad = || "the artifact is not a readable zip".to_string();
    let bytes = |at: usize, n: usize| zip.get(at..at + n).ok_or_else(bad);
    let short = |at| bytes(at, 2).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize);
    let long = |at| bytes(at, 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let end = zip
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or_else(bad)?;
    let mut at = long(end + 16)?;
    for _ in 0..short(end + 10)? {
        if bytes(at, 4)? != b"PK\x01\x02" {
            return Err(bad());
        }
        let (name_len, extra, comment) = (short(at + 28)?, short(at + 30)?, short(at + 32)?);
        if bytes(at + 46, name_len)? == name.as_bytes() {
            let local = long(at + 42)?;
            let data = local + 30 + short(local + 26)? + short(local + 28)?;
            let packed = bytes(data, long(at + 20)?)?;
            return match short(at + 10)? {
                0 if packed.len() <= MEMBER_CAP => Ok(Some(packed.to_vec())),
                8 => miniz_oxide::inflate::decompress_to_vec_with_limit(packed, MEMBER_CAP)
                    .map(Some)
                    .map_err(|e| format!("{name}: {e}")),
                _ => Err(format!("{name}: not stored in a form that is read")),
            };
        }
        at += 46 + name_len + extra + comment;
    }
    Ok(None)
}
