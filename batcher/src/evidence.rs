//! Matchers the batcher's attribution and the mender's `attribution` verb share, so the two
//! cannot read one input two ways.

/// Whether `changed` holds `path`: the path itself or a file under it.
pub fn holds_path(changed: &[String], path: &str) -> bool {
    !path.is_empty()
        && changed
            .iter()
            .any(|c| c == path || c.strip_prefix(path).is_some_and(|r| r.starts_with('/')))
}

/// The paths the evidence names, split into those the resolution wrote and those only the
/// member's own commits changed.
pub fn resolution_split(
    evidence: &str,
    resolution: &[String],
    member: &[String],
) -> (Vec<String>, Vec<String>) {
    let own: Vec<String> = member
        .iter()
        .filter(|p| !resolution.contains(p))
        .cloned()
        .collect();
    let named = |paths: &[String]| {
        crate::pathattr::named_among(evidence, paths)
            .into_iter()
            .cloned()
            .collect()
    };
    (named(resolution), named(&own))
}

/// The members, in round order, whose changed paths hold `path`, and those holding one of the
/// rule's own files; a lint finding is the first of the first list, else the first of the second.
pub fn lint_holders<'a, I: Clone>(
    members: &'a [(I, Vec<String>)],
    path: &str,
    rule_files: &[&str],
) -> (Vec<&'a I>, Vec<&'a I>) {
    let by_path = members
        .iter()
        .filter(|(_, c)| holds_path(c, path))
        .map(|(id, _)| id)
        .collect();
    let by_rule = members
        .iter()
        .filter(|(_, c)| rule_files.iter().any(|f| holds_path(c, f)))
        .map(|(id, _)| id)
        .collect();
    (by_path, by_rule)
}

/// The git arguments that list the paths a resolution commit wrote itself, where it differs from both parents.
pub fn resolution_paths_args(sha: &str) -> [&str; 5] {
    ["show", "--cc", "--name-only", "--format=", sha]
}
