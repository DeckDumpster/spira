//! An item whose body names images of its operator-filed issue: the hold its submitted tip takes,
//! the pass filed for each such tip, and `work issue-match`, the pass's one verdict.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use ::bead::issue::source::{self, Link, Record, StandIn};
use ::bead::issue::{self, Filed, Image};
use ::bead::shape::shape;
use lifecycle::bead::{BeadEventKind, BeadState, LifecycleRow};
use lifecycle::reason::ReturnedReason;

use crate::{CANNOT_TELL, REFUSED};

/// The persona, and the actor its events carry.
pub(crate) const PERSONA: &str = "issue-match";
/// On the item: the tip a pass was last filed for.
pub(crate) const FILED_KEY: &str = "issue_match_pass";
/// On the pass: the verdict it recorded and the tip.
pub(crate) const VERDICT_KEY: &str = "issue_match_verdict";
/// On the item's note, above the rows that are recorded and not counted.
const APPLE_HEADING: &str = "Each row below comes from an Apple system face no Linux capture can carry, and is not the item's to fix.";
/// Opens the third cell of such a row.
const APPLE_MARK: &str = "apple-face";
/// On the item's note, above the differences the host makes.
const HOST_HEADING: &str = "Each row below differs from the image in the built page's render and in the linked source's render on this host alike: it is the host's, and not the item's to fix.";
const HOST_MARK: &str = "host-drawn";
/// Opens the third cell of a row quoting the words that say its difference is only in the mock.
const MOCK_MARK: &str = "mock-only";
/// Under the pass's directory, the stand-in files its last `show` printed.
const STAND_INS_DIR: &str = "stand-ins";
/// On the item's note, above the differences its issue says are only in the mock.
const MOCK_HEADING: &str = "Each row below is a difference the issue's text, or a stand-in list beside its linked source, says exists only in the mock, in the words quoted: it is not the item's to fix.";
/// Opens the third cell of a row naming the source render an image was compared with.
const SOURCE_MARK: &str = "source-render";
/// Opens the third cell of a row saying no linked page shows its image.
const NO_SOURCE_MARK: &str = "no-source";
/// Either opens the third cell of an `unreachable` row.
const GAP_MARKS: [&str; 2] = ["no-path:", "no-content:"];
const UNREACHABLE_ROW: &str = "`<image> | <the state it shows> | no-path: <what is missing>` or `<image> | <the state it shows> | no-content: <what is missing>`";
const CANNOT_CHECK_ROW: &str = "`<image or source page> | <why> | grant: <what to grant>`";
/// On the pass: the source pages `show` listed, `page <url>` or `failed <url>` a line.
const SOURCES_KEY: &str = "issue_match_sources";

pub(crate) trait World {
    fn filed(&self, id: &str) -> Result<Filed, String>;
    fn row(&self, id: &str) -> Result<LifecycleRow, String>;
    fn repo(&self, id: &str) -> Result<String, String>;
    fn event(&mut self, row: &LifecycleRow, kind: BeadEventKind) -> Result<(), String>;
    fn metadata(&self, id: &str, key: &str) -> Result<Option<String>, String>;
    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String>;
    fn note(&mut self, id: &str, text: &str) -> Result<(), String>;
    fn file_pass(
        &mut self,
        title: &str,
        repo: &str,
        item: &str,
        body: &str,
        anew: bool,
    ) -> Result<String, String>;
    fn ask_concierge(&mut self, item: &str, subject: &str, body: &str) -> Result<(), String>;
    /// Writes what `url` serves to `to`.
    fn fetch(&mut self, url: &str, to: &Path) -> Result<(), String>;
    fn run_dir(&self) -> Result<PathBuf, String>;
    /// The pass's own description.
    fn body(&self, id: &str) -> Result<String, String>;
    /// Git in `repo`'s checkout: its trimmed stdout.
    fn git(&mut self, repo: &str, args: &[&str]) -> Result<String, String>;
}

/// The images `item` is to match, each with what the issue says of it.
pub(crate) fn named(world: &dyn World, item: &str) -> Result<Vec<Image>, String> {
    named_with_issue(world, item).map(|(images, _)| images)
}

/// The images `item` is to match and the text of the issue that shows them.
fn named_with_issue(world: &dyn World, item: &str) -> Result<(Vec<Image>, String), String> {
    let filed = world.filed(item)?;
    issue::named_images(&filed, |id| world.filed(id))
}

/// Records on `item`'s row whether its tips are held for a match, as its body now reads.
pub(crate) fn bind(world: &mut dyn World, item: &str) -> Result<bool, String> {
    let required = !named(world, item)?.is_empty();
    record(world, item, required)?;
    Ok(required)
}

/// [`bind`], holding the tip where the body cannot be read: the pass is what finds out.
pub(crate) fn bind_or_hold(world: &mut dyn World, item: &str) -> Result<(), String> {
    let required = named(world, item).map_or(true, |images| !images.is_empty());
    record(world, item, required)
}

fn record(world: &mut dyn World, item: &str, required: bool) -> Result<(), String> {
    let row = world.row(item)?;
    if row.issue_match.is_some() == required || row.state.is_terminal() {
        return Ok(());
    }
    world.event(&row, BeadEventKind::AwaitMatch { required })
}

/// The verbs that give a row a tip it may land.
const MOVES_TIP: [&str; 4] = ["certify", "resubmit", "resubmit-submitted", "retip"];

/// Run before a served caller verb: the row of an item naming images says so before it takes a
/// tip. A refusal when that could not be recorded.
pub(crate) fn before_move(argv: &[String]) -> Option<crate::callers::Answer> {
    let [verb, id, ..] = argv else { return None };
    // A bead with no row takes no tip, and the verb says so itself.
    if !MOVES_TIP.contains(&verb.as_str()) || !matches!(crate::plane::bead(id), Ok(Some(_))) {
        return None;
    }
    let held = bind_or_hold(&mut Live, id);
    held.err().map(|e| crate::callers::Answer {
        code: crate::callers::CANNOT_TELL,
        stderr: format!("spira-lc: cannot tell whether {id} is held for its issue's images: {e} — nothing changed\n"),
        ..Default::default()
    })
}

/// Files the pass for `item`'s tip, once. `None` when the tip owes no match or has its pass.
pub(crate) fn file_owed(world: &mut dyn World, item: &str) -> Result<Option<String>, String> {
    owed(world, item, false)
}

/// [`file_owed`]; `anew` files a pass of its own whatever was filed for the tip before.
fn owed(world: &mut dyn World, item: &str, anew: bool) -> Result<Option<String>, String> {
    bind(world, item)?;
    let row = world.row(item)?;
    let Some(tip) = row.tip.as_deref().filter(|t| row.match_owed(t)) else {
        return Ok(None);
    };
    if !matches!(
        row.state,
        BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
    ) || world.metadata(item, FILED_KEY)?.as_deref() == Some(tip)
    {
        return Ok(None);
    }
    let repo = world.repo(item)?;
    let title = format!("Issue match: {item} at {}", short(tip));
    let body = format!("Item: {item}\nRepo: {repo}\nTip: {tip}\n");
    let pass = world.file_pass(&title, &repo, item, &body, anew)?;
    world.set_metadata(item, FILED_KEY, tip)?;
    Ok(Some(pass))
}

fn short(tip: &str) -> &str {
    tip.get(..10).unwrap_or(tip)
}

/// The item and tip a pass was filed for.
struct Target {
    item: String,
    tip: String,
}

fn field(body: &str, name: &str) -> Option<String> {
    body.lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(':'))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn target(world: &dyn World, pass: &str) -> Result<Target, (i32, String)> {
    let body = world.body(pass).map_err(cannot)?;
    match (field(&body, "Item"), field(&body, "Tip")) {
        (Some(item), Some(tip)) => Ok(Target { item, tip }),
        _ => Err((
            REFUSED,
            format!("refused: work issue-match: {pass} names no Item: and Tip:, so it is not an issue-match pass"),
        )),
    }
}

fn cannot(e: String) -> (i32, String) {
    (CANNOT_TELL, format!("cannot tell: work issue-match: {e}"))
}

fn refused(why: impl std::fmt::Display) -> (i32, String) {
    (REFUSED, format!("refused: work issue-match: {why}"))
}

/// The row, with whether a verdict moves it. A landed item takes one that moves nothing, which is
/// how a pass is run by hand on a change already on the landing ref.
fn waiting(world: &dyn World, t: &Target) -> Result<(LifecycleRow, bool), (i32, String)> {
    let row = world.row(&t.item).map_err(cannot)?;
    if row.state == BeadState::Landed {
        return Ok((row, false));
    }
    let awaits = matches!(
        row.state,
        BeadState::Submitted | BeadState::Certified | BeadState::InDelivery
    );
    if !awaits || row.tip.as_deref() != Some(t.tip.as_str()) {
        return Err(refused(format!(
            "{} is {} at {}, not waiting at {} — this pass is moot; finish with `work done`",
            t.item,
            row.state.as_str(),
            row.tip.as_deref().unwrap_or("no tip"),
            t.tip
        )));
    }
    Ok((row, true))
}

/// Why this pass may not finish yet.
pub(crate) fn done_refusal(world: &dyn World, pass: &str) -> Option<(i32, String)> {
    let t = match target(world, pass) {
        Ok(t) => t,
        Err(e) => return Some(e),
    };
    match world.metadata(pass, VERDICT_KEY) {
        Ok(Some(v)) if v.ends_with(&t.tip) => None,
        Ok(_) => match waiting(world, &t) {
            Ok(_) => Some((
                REFUSED,
                format!("refused: work done: no verdict is recorded for {} at {}; record one with `work issue-match none|differences <n>|unreachable|cannot-check`", t.item, t.tip),
            )),
            // A moot pass owes nothing; a row that cannot be read is not known to be moot.
            Err((REFUSED, _)) => None,
            Err(unread) => Some(unread),
        },
        Err(e) => Some(cannot(e)),
    }
}

/// Files the pass `item`'s tip owes; `again` forgets the one filed and its verdict first.
pub(crate) fn file(
    world: &mut dyn World,
    item: &str,
    again: bool,
) -> Result<String, (i32, String)> {
    if again {
        for key in [FILED_KEY, VERDICT_KEY] {
            world.set_metadata(item, key, "").map_err(cannot)?;
        }
    }
    Ok(match owed(world, item, again).map_err(cannot)? {
        Some(pass) => format!("filed {pass} for {item}"),
        None => format!("{item} owes no pass that is not already filed"),
    })
}

/// `work issue-match show|none|differences <n>|unreachable|cannot-check`, for the bound pass, and
/// `file [--again]`, bound to the item itself.
pub(crate) fn verb(
    world: &mut dyn World,
    pass: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    let words: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|a| *a != "-")
        .collect();
    match words.as_slice() {
        ["file"] => return file(world, pass, false),
        ["file", "--again"] => return file(world, pass, true),
        _ => {}
    }
    let t = target(world, pass)?;
    match words.as_slice() {
        ["show"] => show(world, pass, &t),
        ["none"] => none(world, pass, &t, stdin),
        ["differences", n] => differences(world, pass, &t, n, stdin),
        ["unreachable"] => unreachable(world, pass, &t, stdin),
        ["cannot-check"] => cannot_check(world, pass, &t, stdin),
        _ => Err((
            CANNOT_TELL,
            "work issue-match: usage: work issue-match show | none | differences <n> | unreachable | cannot-check (rows on stdin; a third cell of `source-render <path>`, `no-source: <why>`, `host-drawn <path>: <what differs>`, `apple-face <face>: <what differs>` or `mock-only \"<quoted words>\": at <css-width>x<css-height>: <what differs>` is not counted)".into(),
        )),
    }
}

fn image_dir(world: &dyn World, item: &str) -> Result<PathBuf, (i32, String)> {
    Ok(world.run_dir().map_err(cannot)?.join(PERSONA).join(item))
}

fn show(world: &mut dyn World, pass: &str, t: &Target) -> Result<String, (i32, String)> {
    let (images, issue) = named_with_issue(world, &t.item).map_err(cannot)?;
    let links = source::links(&issue);
    if images.is_empty() {
        bind(world, &t.item).map_err(cannot)?;
        return Ok(format!(
            "{} names no image of its issue now; its tip is not held. Finish with `work done`.",
            t.item
        ));
    }
    let repo = world.repo(&t.item).map_err(cannot)?;
    let dir = image_dir(world, &t.item)?;
    std::fs::create_dir_all(&dir).map_err(|e| cannot(format!("{}: {e}", dir.display())))?;
    let render = format!("steward render {repo} spira/{}@{}", t.item, t.tip);
    let mut out = format!(
        "Item: {}\nRepo: {repo}\nTip: {}\n\n{}\n\n## The issue's text\n{issue}\n",
        t.item,
        t.tip,
        issue::MATCH_RULE
    );
    let mut files = Vec::new();
    for (i, image) in images.iter().enumerate() {
        let file = dir.join(format!("image-{}", i + 1));
        out.push_str(&format!("\n## Image {}\nURL: {}\n", i + 1, image.url));
        match world.fetch(&image.url, &file) {
            Ok(()) => {
                let (said, sized) = describe(&file, &render);
                out.push_str(&said);
                files.extend(sized.map(|file| (i + 1, file)));
            }
            Err(e) => out.push_str(&format!(
                "Could not be fetched: {e}\nAn image you cannot read is `cannot-check`: \
                 `image {} | could not be fetched | grant: access to {}; the fetch said: {}`\n",
                i + 1,
                image.url,
                words(&e)
            )),
        }
        out.push_str(&format!("What the issue says of it:\n{}\n", image.text));
    }
    // Cleared whole: an earlier print's files, and an earlier pass's, are quotable by nobody.
    let every = dir.join(STAND_INS_DIR);
    match std::fs::remove_dir_all(&every) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(cannot(format!("{}: {e}", every.display())))
        }
        _ => {}
    }
    let kept = stand_ins_dir(&dir, pass);
    if !links.is_empty() {
        let (section, listed, stand_ins) = sources(world, &repo, &dir, &links, &render, &files);
        out.push_str(&section);
        out.push_str(&stand_in_section(&kept, &stand_ins)?);
        world
            .set_metadata(pass, SOURCES_KEY, &listed)
            .map_err(cannot)?;
    }
    out.push_str(
        "\n## Rendering\n\
         Each image's render command keeps a render of the image's own pixel size. Choose its CSS \
         viewport width in this order, and compare at that one viewport only:\n\
         1. the width the issue's text states;\n\
         2. failing that, the width at which the scaled render's columns, margins and panel widths \
         line up with the image's;\n\
         3. failing that, the image's default render width.\n\
         A state reached by clicking, hovering, scrolling or typing on the page is rendered with \
         steps. In place of `[<step>]...`, give in the order they happen any of \
         `--click '<locator>'`, `--hover '<locator>'`, `--scroll '<locator>'` and \
         `--type '<locator>' '<text>'`; a state a URL alone reaches takes none. A locator is \
         Playwright's: CSS, `role=<role>[name=\"<accessible name>\"]` or `text=<text>`, chained \
         with `>>`, and `>> nth=<k>` picks one of several.\n\
         A step that fails is tried again with another locator for the same element before \
         anything else is recorded.\n\
         A state you cannot compare takes one of two verdicts.\n\
         `unreachable`: only when you have read the tip's repository and its rendered page and \
         found no URL and no element that any render step reaches the state through, or the page \
         renders without the content the state needs. Each row is \
         `<image> | <the state it shows> | no-path: <what you looked for and did not find>` or \
         `| no-content: <what the page lacks>`.\n\
         `cannot-check`: an image that cannot be read, a linked source page that cannot be \
         fetched or rendered, a render that fails after other locators were tried, or a state \
         reached only by a gesture the render steps cannot perform (a drag, a file chosen, a \
         timed change). Each row is `<image or source page> | <why> | grant: <what to grant>`.\n\
         Where both apply, record `unreachable`: the builder's next tip gets a pass of its own.\n",
    );
    Ok(out)
}

fn stand_ins_dir(dir: &Path, pass: &str) -> PathBuf {
    dir.join(STAND_INS_DIR).join(pass)
}

/// The stand-in files as `show` prints them, each one it read kept under `kept` for the verdict to
/// quote from.
fn stand_in_section(kept: &Path, stand_ins: &[StandIn]) -> Result<String, (i32, String)> {
    if stand_ins.is_empty() {
        return Ok(String::new());
    }
    let unkept = |e: std::io::Error| cannot(format!("{}: {e}", kept.display()));
    std::fs::create_dir_all(kept).map_err(unkept)?;
    let mut out = String::from(
        "\n## Stand-in files\nMarkdown held beside the linked source. Read each whole before you list a difference.\n",
    );
    for (n, file) in stand_ins.iter().enumerate() {
        out.push_str(&format!("\n### {}\n", file.url));
        match &file.text {
            Ok(text) => {
                std::fs::write(kept.join(n.to_string()), text).map_err(unkept)?;
                out.push_str(text);
                out.push('\n');
            }
            Err(e) => out.push_str(&format!("Could not be read: {e}\n")),
        }
    }
    Ok(out)
}

/// The linked source pages as `show` lists them, each with its render command for every image,
/// the record of what was listed, and the stand-in files beside them.
fn sources(
    world: &mut dyn World,
    repo: &str,
    dir: &Path,
    links: &[Link],
    render: &str,
    files: &[(usize, PathBuf)],
) -> (String, String, Vec<StandIn>) {
    let mut stand_ins: Vec<StandIn> = Vec::new();
    let mut pages: Vec<(String, Option<PathBuf>)> = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for link in links {
        let listing = source::listing(&mut |args| world.git(repo, args), link);
        let found = listing.and_then(|listing| {
            let beside = listing.stand_ins.unwrap_or_else(|e| {
                vec![StandIn {
                    url: link.url(),
                    text: Err(format!("the files beside it could not be listed: {e}")),
                }]
            });
            for file in beside {
                if !stand_ins.iter().any(|held| held.url == file.url) {
                    stand_ins.push(file);
                }
            }
            listing
                .pages
                .into_iter()
                .map(|url| {
                    let attached = matches!(link, Link::Attached { .. });
                    let held = dir.join(format!("source-{}.html", pages.len() + 1));
                    match attached {
                        true => world.fetch(&url, &held).map(|()| (url, Some(held))),
                        false => Ok((url, None)),
                    }
                })
                .collect::<Result<Vec<_>, _>>()
        });
        match found {
            Ok(found) => {
                for page in found {
                    if !pages.iter().any(|(url, _)| *url == page.0) {
                        pages.push(page);
                    }
                }
            }
            Err(e) => failed.push((link.url(), e)),
        }
    }
    if pages.is_empty() && failed.is_empty() {
        return (String::new(), String::new(), stand_ins);
    }
    let mut out = String::from(
        "\n## Linked source pages\nThe issue links the working source of its pages. For each image, \
         render the page that shows its state at the width you render the tip, and compare render \
         with render. A command prints the source render's path. A state a page's URL query selects is \
         rendered by adding the query to its `--source` URL.\n",
    );
    let mut listed = String::new();
    for (url, held) in &pages {
        listed.push_str(&format!("page {url}\n"));
        out.push_str(&format!("\n### {url}\n"));
        let held = held
            .as_ref()
            .map_or(String::new(), |f| format!(" --file {}", f.display()));
        for (k, file) in files {
            out.push_str(&format!(
                "Against image {k}: {render} --source {url}{held} --width <css-px> --image {} [<step>]...\n",
                file.display()
            ));
        }
    }
    for (url, e) in &failed {
        listed.push_str(&format!("failed {url}\n"));
        out.push_str(&format!(
            "\n### {url}\nCould not be fetched: {e}\nAn image this page shows is `cannot-check`: \
             `{url} | could not be fetched | grant: access to {url}; the fetch said: {}`\n",
            words(e)
        ));
    }
    (out, listed, stand_ins)
}

/// What to grant for an image no render can be compared with.
const RASTER: &str = "the image in a raster format whose size can be read";

/// The fetched file named by its format, with the width a render of it takes by default and the
/// command, begun by `render`, that makes one; and that file, where a render can be taken of it.
fn describe(file: &Path, render: &str) -> (String, Option<PathBuf>) {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => {
            let said = format!(
                "Could not be read: {e}\nRecord `cannot-check`, grant: read access to {}.\n",
                file.display()
            );
            return (said, None);
        }
    };
    if bytes.windows(4).any(|w| w == b"<svg") {
        let said = format!(
            "File: {}\nAn SVG cannot be viewed as an image here: record `cannot-check`, grant: {RASTER}.\n",
            file.display()
        );
        return (said, None);
    }
    let Some(shape) = shape(&bytes) else {
        let said = format!(
            "File: {}\nIts size could not be read, so no render can be compared with it: record `cannot-check`, grant: {RASTER}.\n",
            file.display()
        );
        return (said, None);
    };
    let named = file.with_extension(shape.extension);
    let file = match std::fs::rename(file, &named) {
        Ok(()) => named,
        Err(_) => file.to_path_buf(),
    };
    let said = format!(
        "File: {path}\nPixel width: {}, declared density: {}, default render width: {}\n\
         Pixel height: {}\nRender: {render} <url-path> --width <css-px> --image {path} [<step>]...\n",
        shape.width,
        shape.density,
        (shape.width / shape.density).max(1),
        shape.height,
        path = file.display(),
    );
    (said, Some(file))
}

/// The non-empty lines of the verdict's body.
fn lines(stdin: Option<&str>) -> impl Iterator<Item = &str> {
    stdin
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().trim_start_matches("- "))
        .filter(|l| !l.is_empty())
}

/// [`lines`], each cut at `|`.
fn rows(stdin: Option<&str>) -> Vec<Vec<String>> {
    lines(stdin)
        .map(|l| l.splitn(3, '|').map(|c| c.trim().to_string()).collect())
        .collect()
}

/// The render `path` names, kept beside the images: it must be a capture of this item at this tip.
fn kept_render(
    world: &dyn World,
    t: &Target,
    n: usize,
    path: &str,
) -> Result<PathBuf, (i32, String)> {
    let run = world.run_dir().map_err(cannot)?;
    let given = Path::new(path);
    let ours = given
        .strip_prefix(run.join("shots"))
        .ok()
        .map(|p| {
            p.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        })
        .is_some_and(|parts| {
            matches!(parts.as_slice(), [key, tip, _file]
                if key.starts_with(&format!("match.{}.", t.item)) && *tip == t.tip)
        });
    if !ours || !given.is_file() {
        return Err(refused(format!(
            "{path} is not a render of {} at {}; make one with `steward render`",
            t.item, t.tip
        )));
    }
    keep(world, t, given, &n.to_string())
}

/// Copies the render `given` beside the images, under `prefix`.
fn keep(
    world: &dyn World,
    t: &Target,
    given: &Path,
    prefix: &str,
) -> Result<PathBuf, (i32, String)> {
    let dir = image_dir(world, &t.item)?.join(&t.tip);
    let name = given.file_name().unwrap_or_default().to_string_lossy();
    let kept = dir.join(format!("{prefix}-{name}"));
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::copy(given, &kept))
        .map_err(|e| cannot(format!("keeping {}: {e}", given.display())))?;
    Ok(kept)
}

/// The store key a render is kept under.
fn key_of(render: &Path) -> Option<&str> {
    render.parent()?.parent()?.file_name()?.to_str()
}

/// The viewport and image size a render's store key ends in.
fn taken_at(key: &str) -> Option<&str> {
    Some(key.rsplit_once('-')?.1)
}

/// The source render `path` names, taken against image `k` of a page `show` listed at the shape of
/// the tip's render `built`, kept with its record beside that render.
fn kept_source(
    world: &dyn World,
    t: &Target,
    listed: &Listed,
    (n, k): (usize, usize),
    built: &Path,
    path: &str,
) -> Result<SourceRender, (i32, String)> {
    let not = |why: &str| {
        refused(format!(
            "{path:?} is not a source render for image {k}: {why}; make one with the command `show` gives"
        ))
    };
    let run = world.run_dir().map_err(cannot)?;
    let given = Path::new(path);
    let ours = given.strip_prefix(run.join("shots")).ok().is_some_and(|p| {
        let parts: Vec<_> = p
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        matches!(parts.as_slice(), [key, tip, _file]
            if key.starts_with(&format!("{}{}.", source::KEY_PREFIX, t.item)) && *tip == t.tip)
    });
    if !ours || !given.is_file() {
        return Err(not("no source render of this item at this tip"));
    }
    let record = std::fs::read_to_string(format!("{path}.{}", source::RECORD_EXTENSION))
        .ok()
        .and_then(|text| Record::parse(&text))
        .ok_or_else(|| not("it records no source"))?;
    // `show` lists a page without the query or fragment a pass adds to reach a state.
    let page = record.url.split(['?', '#']).next().unwrap_or_default();
    if !listed.pages.iter().any(|listed| listed == page) {
        return Err(not("the issue links no such page"));
    }
    let taken = Path::new(&record.image).file_stem();
    if taken.and_then(|s| s.to_str()) != Some(format!("image-{k}").as_str()) {
        return Err(not("it was taken against another image"));
    }
    let shape = key_of(given)
        .and_then(|key| key.strip_suffix(&format!(".image-{k}")))
        .and_then(taken_at);
    if shape.is_none() || shape != key_of(built).and_then(taken_at) {
        return Err(not(
            "it was not taken at the viewport and size of the tip's render on this row",
        ));
    }
    let prefix = format!("source-{n}");
    let file = keep(world, t, given, &prefix)?;
    let kept_record = format!("{}.{}", file.display(), source::RECORD_EXTENSION);
    std::fs::write(&kept_record, record.text())
        .map_err(|e| cannot(format!("keeping {kept_record}: {e}")))?;
    Ok(SourceRender {
        url: record.url,
        commit: record.commit,
        file,
    })
}

/// The number and URL of the image a row names: its own URL, or `image <k>`.
fn image_of<'a>(images: &'a [Image], cell: &str) -> Result<(usize, &'a str), (i32, String)> {
    images
        .iter()
        .enumerate()
        .find(|(i, image)| {
            image.url == cell || cell.eq_ignore_ascii_case(&format!("image {}", i + 1))
        })
        .map(|(i, image)| (i + 1, image.url.as_str()))
        .ok_or_else(|| refused(format!("{cell:?} is not one of the item's images")))
}

fn settle(
    world: &mut dyn World,
    pass: &str,
    verdict: &str,
    t: &Target,
) -> Result<(), (i32, String)> {
    world
        .set_metadata(pass, VERDICT_KEY, &format!("{verdict} {}", t.tip))
        .map_err(cannot)
}

/// A verdict row whose image and render are good.
struct Judged {
    url: String,
    render: PathBuf,
    found: Found,
}

enum Found {
    /// The render alone: nothing differs.
    Nothing,
    Difference(String),
    AppleFace {
        face: String,
        what: String,
    },
    Compared(SourceRender),
    NoSource(String),
    Host {
        source: SourceRender,
        what: String,
    },
    MockOnly {
        quote: String,
        what: String,
    },
}

struct SourceRender {
    url: String,
    commit: String,
    file: PathBuf,
}

/// What `show` listed for this pass.
#[derive(Default)]
struct Listed {
    pages: Vec<String>,
    failed: Vec<String>,
    /// The issue's text and each stand-in file `show` printed, as [`words`].
    said: Vec<String>,
}

/// `text` as its words alone, so a quote matches however its lines wrap.
fn words(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Listed {
    fn linked(&self) -> bool {
        !self.pages.is_empty() || !self.failed.is_empty()
    }
}

/// Refused where the issue links source that `show` never listed, so no verdict passes it over.
fn listed(world: &dyn World, pass: &str, t: &Target, issue: &str) -> Result<Listed, (i32, String)> {
    let mut said = vec![words(issue)];
    let kept = stand_ins_dir(&image_dir(world, &t.item)?, pass);
    let unread = |e: std::io::Error| cannot(format!("{}: {e}", kept.display()));
    match std::fs::read_dir(&kept) {
        Ok(files) => {
            for file in files {
                let text = std::fs::read_to_string(file.map_err(unread)?.path()).map_err(unread)?;
                said.push(words(&text));
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(unread(e)),
    }
    if source::links(issue).is_empty() {
        return Ok(Listed {
            said,
            ..Listed::default()
        });
    }
    let text = world
        .metadata(pass, SOURCES_KEY)
        .map_err(cannot)?
        .ok_or_else(|| {
            refused("the issue links source pages; run `work issue-match show` first")
        })?;
    let of = |kind: &str| {
        text.lines()
            .filter_map(|l| l.strip_prefix(kind)?.strip_prefix(' '))
            .map(str::to_string)
            .collect()
    };
    Ok(Listed {
        pages: of("page"),
        failed: of("failed"),
        said,
    })
}

/// Where the issue links source, every image says which source render it was compared with, or
/// why no linked page shows it.
fn covered(images: &[Image], listed: &Listed, rows: &[Judged]) -> Result<(), (i32, String)> {
    for image in images {
        let of = || rows.iter().filter(|r| r.url == image.url);
        let compared = of().any(|r| matches!(r.found, Found::Compared(_) | Found::Host { .. }));
        let none = of().any(|r| matches!(r.found, Found::NoSource(_)));
        let apple = of().any(|r| matches!(r.found, Found::AppleFace { .. }));
        let url = &image.url;
        if compared && (none || apple) {
            return Err(refused(format!(
                "{url} was compared with a source render, so it takes no `{NO_SOURCE_MARK}` or `{APPLE_MARK}` row"
            )));
        }
        if listed.linked() && !compared && !none {
            return Err(refused(format!(
                "{url} names neither its source render (`{SOURCE_MARK} <path>`) nor why no linked page shows it (`{NO_SOURCE_MARK}: <why>`)"
            )));
        }
    }
    Ok(())
}

/// Whether `face` names one of the faces `MATCH_RULE` excuses, however a font stack spells it.
fn is_apple_face(face: &str) -> bool {
    let name: String = face
        .chars()
        .filter(|c| !matches!(c, '.' | ' ' | '-' | '_'))
        .collect::<String>()
        .to_ascii_lowercase();
    if ["applesystem", "blinkmacsystemfont", "systemui"].contains(&name.as_str()) {
        return true;
    }
    // A cut or weight must follow the family, so a face that only starts alike is not one.
    const CUTS: [&str; 11] = [
        "text", "display", "rounded", "mono", "regular", "medium", "semibold", "bold", "light",
        "italic", "compact",
    ];
    [
        "sanfrancisco",
        "sfpro",
        "sfcompact",
        "sfmono",
        "sfui",
        "sfns",
    ]
    .iter()
    .filter_map(|family| name.strip_prefix(family))
    .any(|rest| rest.is_empty() || CUTS.iter().any(|cut| rest.starts_with(cut)))
}

fn found(
    world: &dyn World,
    t: &Target,
    listed: &Listed,
    at: (usize, usize),
    built: &Path,
    third: &str,
) -> Result<Found, (i32, String)> {
    if let Some(path) = third.strip_prefix(SOURCE_MARK) {
        return kept_source(world, t, listed, at, built, path.trim()).map(Found::Compared);
    }
    if let Some(why) = third.strip_prefix(NO_SOURCE_MARK) {
        return match why.trim_start_matches(':').trim() {
            "" => Err(refused("a row says why no linked page shows its image")),
            why => Ok(Found::NoSource(why.into())),
        };
    }
    if let Some(marked) = third.strip_prefix(MOCK_MARK) {
        return mock_only(listed, marked.trim());
    }
    if let Some(marked) = third.strip_prefix(HOST_MARK) {
        let (path, what) = marked.split_once(": ").unwrap_or((marked, ""));
        let source = kept_source(world, t, listed, at, built, path.trim())?;
        return match what.trim() {
            "" => Err(refused("a row says what differs")),
            what => Ok(Found::Host {
                source,
                what: what.into(),
            }),
        };
    }
    let Some(marked) = third.strip_prefix(APPLE_MARK) else {
        return match third {
            "" => Err(refused("a row says what differs")),
            what => Ok(Found::Difference(what.into())),
        };
    };
    let (face, what) = marked.split_once(':').unwrap_or((marked, ""));
    let face = face.trim().trim_matches(['"', '\'', '`']);
    if !is_apple_face(face) {
        return Err(refused(format!(
            "`{APPLE_MARK} {face}` names no Apple system face; a difference of any other face is counted, unmarked"
        )));
    }
    match what.trim() {
        "" => Err(refused("a row says what differs")),
        what => Ok(Found::AppleFace {
            face: face.into(),
            what: what.into(),
        }),
    }
}

/// The rest of a [`MOCK_MARK`] cell: a quote `show` printed, the viewport, and what differs.
fn mock_only(listed: &Listed, cell: &str) -> Result<Found, (i32, String)> {
    let shape = || {
        refused(format!(
            "a `{MOCK_MARK}` row is `{MOCK_MARK} \"<quoted words>\": at <css-width>x<css-height>: <what differs>`"
        ))
    };
    let (quote, at) = cell
        .strip_prefix('"')
        .and_then(|rest| rest.split_once("\": at "))
        .ok_or_else(shape)?;
    at.split_once(": ")
        .filter(|(_, what)| !what.trim().is_empty())
        .ok_or_else(shape)?;
    let wanted = words(quote);
    if wanted.is_empty() {
        return Err(refused(format!("`{MOCK_MARK}` quotes no words")));
    }
    if !listed.said.iter().any(|text| quoted_in(text, &wanted)) {
        return Err(refused(format!(
            "\"{quote}\" does not appear word for word in the issue's text or in a stand-in file `show` printed; a difference no text explains is counted, unmarked"
        )));
    }
    Ok(Found::MockOnly {
        quote: quote.into(),
        what: format!("at {at}"),
    })
}

/// Whether `text` holds `quote` as whole words: neither end of it falls inside a word.
fn quoted_in(text: &str, quote: &str) -> bool {
    let inside = |a: Option<char>, b: Option<char>| {
        a.is_some_and(char::is_alphanumeric) && b.is_some_and(char::is_alphanumeric)
    };
    text.char_indices().any(|(at, _)| {
        text[at..].strip_prefix(quote).is_some_and(|after| {
            !inside(text[..at].chars().next_back(), quote.chars().next())
                && !inside(quote.chars().next_back(), after.chars().next())
        })
    })
}

/// Whether the row is one that no count of differences takes.
fn is_marked(cells: &[String]) -> bool {
    matches!(cells, [_, _, third] if [APPLE_MARK, HOST_MARK, MOCK_MARK, SOURCE_MARK, NO_SOURCE_MARK]
        .iter()
        .any(|mark| third.starts_with(mark)))
}

fn judged(
    world: &dyn World,
    t: &Target,
    images: &[Image],
    listed: &Listed,
    n: usize,
    cells: &[String],
    shape: &str,
) -> Result<Judged, (i32, String)> {
    let (image, render, third) = match cells {
        [image, render] => (image, render, None),
        [image, render, third] => (image, render, Some(third)),
        _ => return Err(refused(shape)),
    };
    let (k, url) = image_of(images, image)?;
    let url = url.to_string();
    let built = Path::new(render);
    let render = kept_render(world, t, n, render)?;
    let found = third.map_or(Ok(Found::Nothing), |third| {
        found(world, t, listed, (n, k), built, third)
    })?;
    Ok(Judged { url, render, found })
}

/// The rows `line` names as the item's note lists them, under `heading`; empty when there are none.
fn section(heading: &str, rows: &[Judged], line: impl Fn(&Judged) -> Option<String>) -> String {
    let listed: String = rows
        .iter()
        .filter_map(line)
        .map(|l| format!("\n- {l}"))
        .collect();
    match listed.is_empty() {
        true => listed,
        false => format!("\n\n{heading}{listed}"),
    }
}

/// A row that records no difference: what was looked at.
fn looked(r: &Judged) -> Option<String> {
    let (url, render) = (&r.url, r.render.display());
    match &r.found {
        Found::Nothing => Some(format!("{url} | {render}")),
        Found::Compared(s) => Some(format!(
            "{url} | {render} | {SOURCE_MARK} {} of {} at {}",
            s.file.display(),
            s.url,
            s.commit
        )),
        Found::NoSource(why) => Some(format!("{url} | {render} | no linked page shows it: {why}")),
        _ => None,
    }
}

/// The linked pages no render could be taken of, so the item's reader sees what was not compared.
fn unread(listed: &Listed) -> String {
    match listed.failed.is_empty() {
        true => String::new(),
        false => format!(
            "\n\nLinked pages that could not be fetched: {}",
            listed.failed.join(", ")
        ),
    }
}

/// The rows recorded and not counted: the host's, the Apple system faces' and the mock's.
fn set_aside(rows: &[Judged]) -> String {
    let host = section(HOST_HEADING, rows, |r| match &r.found {
        Found::Host { source, what } => Some(format!(
            "{} | {} | {SOURCE_MARK} {} of {} at {} | {what}",
            r.url,
            r.render.display(),
            source.file.display(),
            source.url,
            source.commit
        )),
        _ => None,
    });
    let apple = section(APPLE_HEADING, rows, |r| match &r.found {
        Found::AppleFace { face, what } => Some(format!(
            "{} | {} | {face}: {what}",
            r.url,
            r.render.display()
        )),
        _ => None,
    });
    let mock = section(MOCK_HEADING, rows, |r| match &r.found {
        Found::MockOnly { quote, what } => Some(format!(
            "{} | {} | \"{quote}\": {what}",
            r.url,
            r.render.display()
        )),
        _ => None,
    });
    host + &apple + &mock
}

fn none(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    const SHAPE: &str = "each row of a `none` is `<image> | <render path>`, or that and `| source-render <path>`, `| no-source: <why>`, `| host-drawn <source render path>: <what differs>`, `| apple-face <face>: <what differs>` or `| mock-only \"<quoted words>\": at <css-width>x<css-height>: <what differs>`";
    let (row, moves) = waiting(world, t)?;
    let (images, issue) = named_with_issue(world, &t.item).map_err(cannot)?;
    let listed = listed(world, pass, t, &issue)?;
    let mut judgements = Vec::new();
    for (n, cells) in rows(stdin).iter().enumerate() {
        if cells.len() == 3 && !is_marked(cells) {
            return Err(refused(SHAPE));
        }
        judgements.push(judged(world, t, &images, &listed, n + 1, cells, SHAPE)?);
    }
    let rendered = |url: &str| {
        judgements
            .iter()
            .any(|j| j.url == url && !matches!(j.found, Found::MockOnly { .. }))
    };
    if let Some(missing) = images.iter().find(|i| !rendered(&i.url)) {
        return Err(refused(format!("no render is given for {}", missing.url)));
    }
    covered(&images, &listed, &judgements)?;
    if moves {
        world
            .event(&row, BeadEventKind::Matched { tip: t.tip.clone() })
            .map_err(cannot)?;
    }
    let renders: String = judgements
        .iter()
        .filter_map(looked)
        .map(|l| format!("\n- {l}"))
        .collect();
    world
        .note(
            &t.item,
            &format!(
                "Issue match at {}: no difference.{renders}{}{}",
                t.tip,
                set_aside(&judgements),
                unread(&listed)
            ),
        )
        .map_err(cannot)?;
    settle(world, pass, "none", t)?;
    Ok(format!("recorded: {} at {} may land", t.item, t.tip))
}

fn differences(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    n: &str,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    const SHAPE: &str = "each row of a `differences` is `<image> | <render path> | <what differs>`";
    let (row, moves) = waiting(world, t)?;
    let (images, issue) = named_with_issue(world, &t.item).map_err(cannot)?;
    let given = rows(stdin);
    let counted = given.iter().filter(|cells| !is_marked(cells)).count();
    let not_a_count = || refused(format!("{n:?} is not a count of differences"));
    let n: usize = n.parse().map_err(|_| not_a_count())?;
    if counted != n {
        return Err(refused(format!(
            "differences {n} over a list of {counted}: the count is the unmarked rows'"
        )));
    }
    if n == 0 {
        return match given.is_empty() {
            true => Err(not_a_count()),
            false => none(world, pass, t, stdin),
        };
    }
    let listed = listed(world, pass, t, &issue)?;
    let mut judgements = Vec::new();
    for (i, cells) in given.iter().enumerate() {
        if cells.len() != 3 {
            return Err(refused(SHAPE));
        }
        judgements.push(judged(world, t, &images, &listed, i + 1, cells, SHAPE)?);
    }
    if listed.linked() {
        covered(&images, &listed, &judgements)?;
    }
    if moves {
        let back = sent_back(&row, &t.tip, "issue-match-differences");
        world.event(&row, back).map_err(cannot)?;
    }
    let differing: String = judgements
        .iter()
        .filter_map(|j| match &j.found {
            Found::Difference(what) => {
                Some(format!("\n- {} | {} | {what}", j.url, j.render.display()))
            }
            _ => None,
        })
        .collect();
    world
        .note(
            &t.item,
            &format!(
                "Issue match at {}: {n} difference(s) from the issue's images. Each is fixed before the item lands.{differing}{}{}{}",
                t.tip,
                section("Compared with:", &judgements, |r| match r.found {
                    Found::Nothing => None,
                    _ => looked(r),
                }),
                set_aside(&judgements),
                unread(&listed)
            ),
        )
        .map_err(cannot)?;
    settle(world, pass, "differences", t)?;
    Ok(match moves {
        true => format!("recorded: {} returns to REWORK", t.item),
        false => format!("recorded on {}, which has landed", t.item),
    })
}

/// The move to REWORK the row's state allows.
fn sent_back(row: &LifecycleRow, tip: &str, cause: &str) -> BeadEventKind {
    if row.state == BeadState::InDelivery {
        return BeadEventKind::Returned {
            reason: ReturnedReason::PrChangesRequested,
        };
    }
    BeadEventKind::Reopened {
        tip: tip.into(),
        cause: cause.into(),
        bars_tip: true,
    }
}

/// One `unreachable` row as the item's note carries it, with the image it names.
fn gap<'a>(images: &'a [Image], cells: &[String]) -> Result<(&'a str, String), (i32, String)> {
    let image = cells.first().map_or("", String::as_str);
    let (_, url) = image_of(images, image)?;
    fn marked(cell: &str) -> Option<&str> {
        GAP_MARKS.iter().find_map(|m| cell.strip_prefix(m))
    }
    let lacks = |what: &str| {
        refused(format!(
            "the row for {image} lacks {what}; a row is {UNREACHABLE_ROW}"
        ))
    };
    let state = cells
        .get(1)
        .filter(|state| !state.is_empty() && marked(state).is_none())
        .ok_or_else(|| lacks("the state it shows"))?;
    let missing = cells
        .get(2)
        .filter(|cell| marked(cell).is_some_and(|what| !what.trim().is_empty()))
        .ok_or_else(|| lacks("a `no-path:` or `no-content:` cell naming what is missing"))?;
    Ok((url, format!("{url} | {state} | {missing}")))
}

fn unreachable(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    let (row, moves) = waiting(world, t)?;
    let images = named(world, &t.item).map_err(cannot)?;
    let gaps = rows(stdin)
        .iter()
        .map(|cells| gap(&images, cells))
        .collect::<Result<Vec<_>, _>>()?;
    if gaps.is_empty() {
        return Err(refused(format!(
            "unreachable has no rows; a row is {UNREACHABLE_ROW}"
        )));
    }
    let n = gaps
        .iter()
        .map(|(url, _)| url)
        .collect::<BTreeSet<_>>()
        .len();
    let listed: String = gaps.iter().map(|(_, line)| format!("\n- {line}")).collect();
    if moves {
        let back = sent_back(&row, &t.tip, "issue-match-unreachable");
        world.event(&row, back).map_err(cannot)?;
    }
    world
        .note(
            &t.item,
            &format!(
                "Issue match at {}: {n} image(s) the built page gives no way to check.{listed}",
                t.tip
            ),
        )
        .map_err(cannot)?;
    world
        .set_metadata(&t.item, VERDICT_KEY, &format!("unreachable {}", t.tip))
        .map_err(cannot)?;
    settle(world, pass, "unreachable", t)?;
    Ok(match moves {
        true => format!("recorded: {} returns to REWORK", t.item),
        false => format!("recorded on {}, which has landed", t.item),
    })
}

/// Refused unless the row says what could not be checked, why, and what to grant. The why may
/// itself hold a `|`.
fn grantable(row: &str) -> Result<(), (i32, String)> {
    let not = |lacks: &str| {
        refused(format!(
            "{row:?} {lacks}; a row is {CANNOT_CHECK_ROW}, and every row names what to grant"
        ))
    };
    let (before, grant) = row
        .match_indices('|')
        .find_map(|(at, _)| {
            let grant = row[at + 1..].trim_start().strip_prefix("grant:")?;
            Some((&row[..at], grant))
        })
        .ok_or_else(|| not("has no `grant:` cell"))?;
    let (what, why) = before.split_once('|').unwrap_or((before, ""));
    for (cell, lacks) in [
        (what, "lacks the image or source page"),
        (why, "lacks why"),
        (grant, "has an empty `grant:` cell"),
    ] {
        if cell.trim().is_empty() {
            return Err(not(lacks));
        }
    }
    Ok(())
}

fn cannot_check(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    waiting(world, t)?;
    let mut why = String::new();
    for row in lines(stdin) {
        grantable(row)?;
        why.push_str(&format!("\n- {row}"));
    }
    if why.is_empty() {
        return Err(refused(format!(
            "cannot-check has no rows; a row is {CANNOT_CHECK_ROW}, and every row names what to grant"
        )));
    }
    world
        .note(
            &t.item,
            &format!("Issue match at {}: cannot check.{why}", t.tip),
        )
        .map_err(cannot)?;
    world
        .set_metadata(&t.item, VERDICT_KEY, &format!("cannot-check {}", t.tip))
        .map_err(cannot)?;
    world
        .ask_concierge(
            &t.item,
            &format!("{} cannot be checked against its issue's images", t.item),
            &format!(
                "The issue-match pass could not check {item} at {}, so it does not land.\n{why}\n\nOnce what stopped it is put right, run the pass again: `spira-lc work {item} issue-match file --again --actor concierge`.",
                t.tip,
                item = t.item
            ),
        )
        .map_err(cannot)?;
    settle(world, pass, "cannot-check", t)?;
    Ok(format!(
        "recorded: {} stays unlanded and the Concierge is told",
        t.item
    ))
}

pub(crate) struct Live;

impl World for Live {
    fn filed(&self, id: &str) -> Result<Filed, String> {
        Ok(Filed {
            description: crate::bd::description(id)?,
            external_ref: crate::bd::external_ref_of(id)?.unwrap_or_default(),
            drafted_by: crate::bd::metadata(id)?
                .get(::bead::DRAFTED_BY_KEY)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .filter(|v| !v.is_empty()),
        })
    }

    fn row(&self, id: &str) -> Result<LifecycleRow, String> {
        crate::plane::bead(id)
            .map_err(|e| format!("{e:?}"))?
            .ok_or_else(|| format!("no lifecycle row for {id}"))
    }

    fn repo(&self, id: &str) -> Result<String, String> {
        match crate::plane::repo(id).map_err(|e| format!("{e:?}"))? {
            Some(r) => Ok(r),
            None => crate::bd::repo_label(id)?.ok_or_else(|| format!("{id} names no repository")),
        }
    }

    fn event(&mut self, row: &LifecycleRow, kind: BeadEventKind) -> Result<(), String> {
        let kind = serde_json::to_string(&kind).map_err(|e| e.to_string())?;
        let (code, out) = crate::plane::call(&[
            "event".into(),
            "bead".into(),
            row.bead_id.clone(),
            "--expect".into(),
            row.state.as_str().into(),
            "--version".into(),
            row.version.to_string(),
            "--actor".into(),
            PERSONA.into(),
            "--kind".into(),
            kind,
        ]);
        match code {
            0 => Ok(()),
            _ => Err(format!("{} refused the event: {}", row.bead_id, out.trim())),
        }
    }

    fn metadata(&self, id: &str, key: &str) -> Result<Option<String>, String> {
        Ok(crate::bd::metadata(id)?
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_string))
    }

    fn set_metadata(&mut self, id: &str, key: &str, value: &str) -> Result<(), String> {
        crate::bd::request_metadata(id, key, value)
    }

    fn note(&mut self, id: &str, text: &str) -> Result<(), String> {
        crate::bd::note(id, text).map(|_| ())
    }

    fn file_pass(
        &mut self,
        title: &str,
        repo: &str,
        item: &str,
        body: &str,
        anew: bool,
    ) -> Result<String, String> {
        let priority = crate::bd::priority(item)?.to_string();
        let file = match anew {
            true => crate::bd::file_anew,
            false => crate::bd::file_child,
        };
        file(
            title,
            PERSONA,
            repo,
            None,
            Some(body),
            None,
            Some(&priority),
            crate::bd::Issue::Unstated,
            None,
            false,
        )
    }

    fn ask_concierge(&mut self, item: &str, subject: &str, body: &str) -> Result<(), String> {
        crate::bd::ask_concierge(
            PERSONA,
            subject,
            "leave it held until a pass can check it",
            item,
            body,
        )
        .map(|_| ())
    }

    fn fetch(&mut self, url: &str, to: &Path) -> Result<(), String> {
        fetch(url, to)
    }

    fn run_dir(&self) -> Result<PathBuf, String> {
        spira_config::process::cfg("SPIRA_RUN")
            .ok()
            .filter(|r| !r.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| "SPIRA_RUN is not set".into())
    }

    fn body(&self, id: &str) -> Result<String, String> {
        crate::bd::description(id)
    }

    fn git(&mut self, repo: &str, args: &[&str]) -> Result<String, String> {
        let dir = crate::repo_config::registered_root(repo)?;
        let mut git = crate::git_evidence::git_in(&dir).map_err(|e| format!("git: {e}"))?;
        git.args(args);
        for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            git.env_remove(var);
        }
        let out =
            state_store::phases::child("git", || git.output()).map_err(|e| format!("git: {e}"))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr);
            return Err(format!("git {}: {}", args[0], said.trim()));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    }
}

/// Whether the forge's credential may go with a request for `url`.
fn on_the_forge(url: &str) -> bool {
    let host = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .unwrap_or_default();
    host == "github.com" || host.ends_with(".githubusercontent.com")
}

fn fetch(url: &str, to: &Path) -> Result<(), String> {
    use std::io::Write;
    if !url.starts_with("https://") || url.contains(['"', '\\', '\n']) {
        return Err(format!("{url} is not a plain https URL"));
    }
    let mut config = format!("url = \"{url}\"\n");
    if on_the_forge(url) {
        // Given on stdin so the token is never in a process listing.
        let mut ask = crate::proc::bounded("gh")?;
        let token = state_store::phases::child("gh", || ask.args(["auth", "token"]).output())
            .map_err(|e| format!("gh auth token: {e}"))?;
        let token = String::from_utf8_lossy(&token.stdout).trim().to_string();
        if !token.is_empty() {
            config.push_str(&format!("header = \"Authorization: token {token}\"\n"));
        }
    }
    let mut curl = crate::proc::bounded("curl")?;
    curl.args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--proto", "=https", "--max-time", "60"])
        .args(["--max-filesize", "20000000", "--config", "-", "--output"])
        .arg(to)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let out = state_store::phases::child("curl", || {
        let mut child = curl.spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(config.as_bytes())?;
        }
        child.wait_with_output()
    })
    .map_err(|e| format!("curl: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
