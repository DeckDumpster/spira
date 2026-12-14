//! The first line of a follow-up's or split piece's review request, which names its filer's item.

/// How the request's first line names the item and says that it waits.
pub const FOLLOWUP_WORDS: (&str, &str) =
    (", a follow-up ", ". The follow-up waits on this request.");
pub const SPLIT_WORDS: (&str, &str) = (
    ", a split piece ",
    ". The split piece waits on this request.",
);

/// The (filer, bound bead) a `review_request_body` names; `None` for any other request.
pub fn review_filed_from(description: &str) -> Option<(String, String)> {
    let (of, line) = description
        .lines()
        .filter(|l| l.starts_with("Review "))
        .find_map(|l| {
            [FOLLOWUP_WORDS, SPLIT_WORDS]
                .into_iter()
                .find_map(|(of, waits)| Some((of, l.strip_suffix(waits)?)))
        })?;
    let (filer, bound) = line.rsplit_once(of)?.1.split_once(" filed from ")?;
    Some((filer.to_string(), bound.to_string()))
}
