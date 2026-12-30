//! Keeping the images the offline checks run on: an offline check never pulls, and a preload held
//! by digest alone is dangling, so the stock image prune would take it. Each is given a tag of the
//! harness's own, which lasts only while a policy names the image.

use std::collections::BTreeSet;

use serde::Deserialize;

use crate::read::{Client, Host};
use crate::steps::Budget;

/// The repository of the tag that holds an image, one tag to an image id.
const KEEP: &str = "localhost/spira-keep:"; // not a path: an image reference

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    id: String,
    repo_tags: Option<Vec<String>>,
    repo_digests: Option<Vec<String>>,
}

fn digest(reference: &str) -> Option<&str> {
    reference.split_once('@').map(|(_, d)| d)
}

/// Tags every image on `client` that an offline policy names, and releases the tag of each that
/// none names any more. Any `Err` means the images are not known to be safe to prune.
pub fn offline_images(host: &dyn Host, client: &Client, budget: &Budget) -> Result<(), String> {
    let named = host
        .offline_images()
        .map_err(|e| format!("no image pruned: reading the check policies: {e}"))?;
    let wanted: BTreeSet<&str> = named.iter().filter_map(|r| digest(r)).collect();
    let ask = |args: &[&str]| {
        let argv = client.argv(args);
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        budget
            .output(&client.program, &argv, client.scrub())
            .map_err(|e| format!("no image pruned: keeping the offline images: {e}"))
    };
    let listed = ask(&["images", "--all", "--quiet", "--no-trunc"])?;
    let ids: BTreeSet<&str> = listed.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(());
    }
    let mut inspect = vec!["image", "inspect"];
    inspect.extend(&ids);
    let images: Vec<Image> = serde_json::from_str(&ask(&inspect)?)
        .map_err(|e| format!("no image pruned: {} image inspect: {e}", client.program))?;
    for image in images {
        let hex = image.id.rsplit(':').next().unwrap_or_default();
        let tag = format!("{KEEP}{hex}");
        let tagged = image.repo_tags.iter().flatten().any(|t| *t == tag);
        let is_wanted = image
            .repo_digests
            .iter()
            .flatten()
            .any(|r| digest(r).is_some_and(|d| wanted.contains(d)));
        match (is_wanted, tagged) {
            (true, false) => ask(&["image", "tag", &image.id, &tag])?,
            (false, true) => ask(&["image", "rm", &tag])?,
            _ => continue,
        };
    }
    Ok(())
}
