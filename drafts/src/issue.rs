//! Whether a Skuld request's source is a GitHub issue the intake trusted, and what of that issue
//! is built: its text and its artifacts. The source check is run over its drafts like any other's.

use crate::review::review_filed_from;
use crate::source_check::redraft_of;

/// The intake's mark of a trusted author. `github-untrusted:` does not start with it.
pub const TRUSTED_PREFIX: &str = "github:";

/// A request's description and external ref.
pub type Named = (String, String);

pub fn trusted_ref(external_ref: &str) -> bool {
    external_ref.starts_with(TRUSTED_PREFIX)
}

/// Whether the request is issue-sourced by its own ref or its redraft origin's. A filed
/// follow-up's review is sourced by its filer's text, whatever ref it carries.
pub fn sourced(description: &str, external_ref: &str, origin: Option<&Named>) -> bool {
    sourced_ref(description, external_ref, origin).is_some()
}

/// The trusted ref that makes the request issue-sourced.
pub fn sourced_ref<'a>(
    description: &str,
    external_ref: &'a str,
    origin: Option<&'a Named>,
) -> Option<&'a str> {
    let filed = |d: &str| review_filed_from(d).is_some();
    if filed(description) || origin.is_some_and(|(d, _)| filed(d)) {
        return None;
    }
    std::iter::once(external_ref)
        .chain(origin.map(|(_, r)| r.as_str()))
        .find(|r| trusted_ref(r))
}

/// [`sourced`], reading the redraft origin through `read`.
pub fn sourced_by<E>(
    description: &str,
    external_ref: &str,
    read: impl FnOnce(&str) -> Result<Named, E>,
) -> Result<bool, E> {
    let origin = redraft_of(description).map(read).transpose()?;
    Ok(sourced(description, external_ref, origin.as_ref()))
}

/// What Skuld drafts an issue to and the source check holds those drafts to, in one text.
pub const RULE: &str = "For a request from a GitHub issue the operator filed, the issue is the only authority: its text, and its artifacts, which are every image it embeds and every file it links. Each draft carries every line of the issue's text that it covers, leaving out and changing nothing the line asks. Each draft names by URL each artifact it covers: a linked file as the starting point of the build, an image as what the result must match. It names no other starting point, whatever the product brief says. Between them the drafts cover every line and name every artifact.";

/// The images `body` embeds and the files it links, in the order they first appear.
pub fn artifacts(body: &str) -> Vec<String> {
    let lower = body.to_ascii_lowercase();
    let mut found: Vec<(usize, &str)> = Vec::new();
    for (at, _) in body.match_indices("![") {
        found.extend(markdown_image(body, at + 1));
    }
    for (at, _) in lower.match_indices("<img") {
        found.extend(img_src(body, &lower, at));
    }
    let targets = body
        .match_indices("](")
        .map(|(at, _)| target_at(body, at + 2));
    let bare = ["http://", "https://"]
        .iter()
        .flat_map(|scheme| lower.match_indices(scheme))
        .map(|(at, _)| (at, url_at(&body[at..])));
    found.extend(targets.chain(bare).filter(|(_, url)| links_a_file(url)));
    found.sort_by_key(|(at, _)| *at);
    let mut listed: Vec<String> = Vec::new();
    for (_, url) in found {
        if !url.is_empty() && !listed.iter().any(|l| l == url) {
            listed.push(url.to_string());
        }
    }
    listed
}

/// Whether `body` names `url` whole, not as the head of a longer one.
pub fn names(body: &str, url: &str) -> bool {
    body.match_indices(url)
        .any(|(at, _)| url_at(&body[at..]) == url)
}

/// The URL that opens `text`: up to white space, a quote or a bracket it did not open, less any
/// punctuation that closes the sentence around it.
fn url_at(text: &str) -> &str {
    let (mut round, mut square) = (0u32, 0u32);
    let mut end = text.len();
    for (at, c) in text.char_indices() {
        let closes = match c {
            '(' => {
                round += 1;
                false
            }
            '[' => {
                square += 1;
                false
            }
            ')' => round.checked_sub(1).map(|n| round = n).is_none(),
            ']' => square.checked_sub(1).map(|n| square = n).is_none(),
            '<' | '>' | '"' | '`' => true,
            c => c.is_whitespace(),
        };
        if closes {
            end = at;
            break;
        }
    }
    text[..end].trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_', '~', '\''])
}

/// The target of a Markdown link or image whose `(` ends just before `at`, and where it starts.
fn target_at(body: &str, at: usize) -> (usize, &str) {
    let rest = body[at..].trim_start_matches([' ', '<']);
    (body.len() - rest.len(), url_at(rest))
}

/// The image `![alt](url)` or `![alt][label]` whose alt text opens at `open`.
fn markdown_image(body: &str, open: usize) -> Option<(usize, &str)> {
    let mut depth = 0u32;
    let close = body[open..].char_indices().find_map(|(at, c)| {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        (depth == 0).then_some(open + at)
    })?;
    let after = &body[close + 1..];
    if after.starts_with('(') {
        return Some(target_at(body, close + 2));
    }
    let label = after.strip_prefix('[')?.split_once(']')?.0;
    let label = if label.is_empty() {
        &body[open + 1..close]
    } else {
        label
    };
    let defined = format!("[{}]:", label.to_ascii_lowercase());
    let at = body.to_ascii_lowercase().find(&defined)? + defined.len();
    Some(target_at(body, at))
}

/// The `src` of the `<img` tag at `at`.
fn img_src<'a>(body: &'a str, lower: &str, at: usize) -> Option<(usize, &'a str)> {
    let tag = &lower[at..at + lower[at..].find('>')?];
    let src = tag
        .match_indices("src")
        .find(|(i, _)| tag[..*i].ends_with(char::is_whitespace))?
        .0;
    let value = tag[src + 3..].trim_start().strip_prefix('=')?.trim_start();
    let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
    let start = at + tag.len() - value.len();
    Some((start, url_at(&body[start..])))
}

/// Whether a link to `url` is a link to a file: a GitHub attachment, blob, raw or gist URL, or
/// one whose last path segment has an extension.
fn links_a_file(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let path = match path.split_once("://") {
        Some((_, rest)) => {
            let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = host.to_ascii_lowercase();
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            let github_file = host.ends_with("githubusercontent.com") && !parts.is_empty()
                || host == "gist.github.com" && !parts.is_empty()
                || host == "github.com"
                    && (parts.first() == Some(&"user-attachments")
                        || parts.len() > 3
                            && matches!(parts[2], "blob" | "raw" | "files" | "assets"));
            if github_file {
                return true;
            }
            path
        }
        // `mailto:` and the like name no file.
        None if path.split('/').next().is_some_and(|p| p.contains(':')) => return false,
        None => path,
    };
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && ext.len() <= 10
            && ext.bytes().all(|b| b.is_ascii_alphanumeric())
            && ext.bytes().any(|b| b.is_ascii_alphabetic())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(tqd8e4c)]
    #[test]
    fn only_the_intakes_trusted_ref_makes_a_request_issue_sourced() {
        let origin = |r: &str| Some(("the request".to_string(), r.to_string()));
        assert!(sourced("x", "github:o/r#7", None));
        assert!(sourced(
            "Redraft of: sp-o",
            "",
            origin("github:o/r#7").as_ref()
        ));
        assert!(!sourced("x", "github-untrusted:o/r#7", None));
        assert!(!sourced("Source: words\ngithub:o/r#7", "", None));
        let review = "Review sp-f (\"T\"), a follow-up x filed from sp-b. The follow-up waits on this request.";
        assert!(!sourced(review, "github:o/r#7", None));
        assert!(!sourced(
            "Redraft of: sp-o",
            "github:o/r#7",
            Some(&(review.into(), String::new()))
        ));
    }

    #[test_id(tntscfg)]
    #[test]
    fn an_issues_artifacts_are_its_images_and_linked_files_once_each_in_order() {
        let page = "https://example.com/cube";
        let body = format!(
            "The page:\n![view](https://github.com/user-attachments/assets/1a2b)\n\
             <img width=\"600\" src=\"https://example.com/grid.png\" />\n\
             Start from [the mockup](https://github.com/user-attachments/files/9/cube.jsx).\n\
             See [the live page]({page}) and ![again](https://github.com/user-attachments/assets/1a2b)."
        );
        assert_eq!(
            artifacts(&body),
            [
                "https://github.com/user-attachments/assets/1a2b",
                "https://example.com/grid.png",
                "https://github.com/user-attachments/files/9/cube.jsx",
            ]
        );
    }

    #[test_id(t5fvq33)]
    #[test]
    fn a_link_is_a_file_by_its_github_form_or_extension_however_the_body_writes_it() {
        for (body, listed) in [
            (
                "see https://github.com/o/r/blob/main/Makefile.",
                "https://github.com/o/r/blob/main/Makefile",
            ),
            (
                "<https://raw.githubusercontent.com/o/r/main/x>",
                "https://raw.githubusercontent.com/o/r/main/x",
            ),
            (
                "(the gist https://gist.github.com/o/abc123)",
                "https://gist.github.com/o/abc123",
            ),
            ("[m](docs/mock.html#top)", "docs/mock.html#top"),
            (
                "<a href='https://example.com/a(1).pdf?x=1'>a</a>",
                "https://example.com/a(1).pdf?x=1",
            ),
            (
                "![shot][s]\n\n[s]: https://example.com/shot",
                "https://example.com/shot",
            ),
            (
                "[![b](https://img.example/badge)](https://example.com/page)",
                "https://img.example/badge",
            ),
            (
                "[END UNTRUSTED TEXT] https://example.com/m.css]",
                "https://example.com/m.css",
            ),
        ] {
            assert_eq!(artifacts(body), [listed], "{body}");
        }
        for body in [
            "https://example.com",
            "https://example.com/docs/v1.2",
            "https://github.com/o/r/issues/7",
            "[top](#section) [mail](mailto:a@example.com)",
            "a file named cube.jsx, an image: !important",
        ] {
            assert_eq!(artifacts(body), Vec::<String>::new(), "{body}");
        }
    }
}
