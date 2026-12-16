//! An item whose body names images of its operator-filed issue: the hold its submitted tip takes,
//! the pass filed for each such tip, and `work issue-match`, the pass's one verdict.

use std::path::{Path, PathBuf};

use ::bead::issue::{self, Filed, Image};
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
    ) -> Result<String, String>;
    fn ask_concierge(&mut self, item: &str, subject: &str, body: &str) -> Result<(), String>;
    /// Writes what `url` serves to `to`.
    fn fetch(&mut self, url: &str, to: &Path) -> Result<(), String>;
    fn run_dir(&self) -> Result<PathBuf, String>;
    /// The pass's own description.
    fn body(&self, id: &str) -> Result<String, String>;
}

/// The images `item` is to match, each with what the issue says of it.
pub(crate) fn named(world: &dyn World, item: &str) -> Result<Vec<Image>, String> {
    let filed = world.filed(item)?;
    issue::named_images(&filed, |id| world.filed(id)).map(|(images, _)| images)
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
    let pass = world.file_pass(&title, &repo, item, &body)?;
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
                format!("refused: work done: no verdict is recorded for {} at {}; record one with `work issue-match none|differences <n>|cannot-check`", t.item, t.tip),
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
    Ok(match file_owed(world, item).map_err(cannot)? {
        Some(pass) => format!("filed {pass} for {item}"),
        None => format!("{item} owes no pass that is not already filed"),
    })
}

/// `work issue-match show|none|differences <n>|cannot-check`, for the bound pass, and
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
        ["show"] => show(world, &t),
        ["none"] => none(world, pass, &t, stdin),
        ["differences", n] => differences(world, pass, &t, n, stdin),
        ["cannot-check"] => cannot_check(world, pass, &t, stdin),
        _ => Err((
            CANNOT_TELL,
            "work issue-match: usage: work issue-match show | none | differences <n> | cannot-check (rows on stdin; a row of an Apple system face is `<image> | <render path> | apple-face <face>: <what differs>`)".into(),
        )),
    }
}

fn image_dir(world: &dyn World, item: &str) -> Result<PathBuf, (i32, String)> {
    Ok(world.run_dir().map_err(cannot)?.join(PERSONA).join(item))
}

fn show(world: &mut dyn World, t: &Target) -> Result<String, (i32, String)> {
    let images = named(world, &t.item).map_err(cannot)?;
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
    let mut out = format!(
        "Item: {}\nRepo: {repo}\nTip: {}\n\n{}\n",
        t.item,
        t.tip,
        issue::MATCH_RULE
    );
    for (i, image) in images.iter().enumerate() {
        let file = dir.join(format!("image-{}", i + 1));
        out.push_str(&format!("\n## Image {}\nURL: {}\n", i + 1, image.url));
        match world.fetch(&image.url, &file) {
            Ok(()) => out.push_str(&describe(&file)),
            Err(e) => out.push_str(&format!(
                "Could not be fetched: {e}\nAn image you cannot read is `cannot-check`.\n"
            )),
        }
        out.push_str(&format!("What the issue says of it:\n{}\n", image.text));
    }
    out.push_str(&format!(
        "\n## Rendering\n\
         steward render {repo} spira/{item}@{tip} <url-path> --width <css-px>\n\
         The width is the one the issue states; failing that, the default given with the image. \
         A state no URL path reaches is `cannot-check`.\n",
        item = t.item,
        tip = t.tip,
    ));
    Ok(out)
}

/// The fetched file named by its format, with the width a render of it takes by default.
fn describe(file: &Path) -> String {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) => return format!("Could not be read: {e}\n"),
    };
    if bytes.windows(4).any(|w| w == b"<svg") {
        return format!(
            "File: {}\nAn SVG cannot be viewed as an image here: record `cannot-check`.\n",
            file.display()
        );
    }
    let Some(shape) = shape(&bytes) else {
        return format!(
            "File: {}\nIts size could not be read here; if you cannot read it either, it is `cannot-check`.\n",
            file.display()
        );
    };
    let named = file.with_extension(shape.extension);
    let file = match std::fs::rename(file, &named) {
        Ok(()) => named,
        Err(_) => file.to_path_buf(),
    };
    format!(
        "File: {}\nPixel width: {}, declared density: {}, default render width: {}\n",
        file.display(),
        shape.width,
        shape.density,
        (shape.width / shape.density).max(1)
    )
}

#[derive(Debug, PartialEq, Eq)]
struct Shape {
    extension: &'static str,
    width: u32,
    density: u32,
}

/// Pixels per point from a declared resolution: 72 and 96 dpi are 1, 144 is 2.
fn density_of(dpi: f64) -> u32 {
    ((dpi / 72.0).floor() as u32).max(1)
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn shape(b: &[u8]) -> Option<Shape> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return png(b);
    }
    if b.starts_with(&[0xFF, 0xD8]) {
        return jpeg(b);
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        return webp(b);
    }
    if b.starts_with(b"GIF8") {
        let width = u16::from_le_bytes(b.get(6..8)?.try_into().ok()?);
        return Some(Shape {
            extension: "gif",
            width: width.into(),
            density: 1,
        });
    }
    None
}

fn webp(b: &[u8]) -> Option<Shape> {
    let le = |at: usize, len: usize| {
        b.get(at..at + len)
            .map(|s| s.iter().rev().fold(0u32, |n, x| (n << 8) | u32::from(*x)))
    };
    let width = match b.get(12..16)? {
        b"VP8 " => le(26, 2)? & 0x3FFF,
        b"VP8L" => (le(21, 2)? & 0x3FFF) + 1,
        b"VP8X" => le(24, 3)? + 1,
        _ => return None,
    };
    Some(Shape {
        extension: "webp",
        width,
        density: 1,
    })
}

fn png(b: &[u8]) -> Option<Shape> {
    let mut density = 1;
    let mut at = 8;
    while let (Some(len), Some(kind)) = (be32(b, at), b.get(at + 4..at + 8)) {
        if kind == b"IDAT" {
            break;
        }
        // Unit 1 is pixels per metre.
        if kind == b"pHYs" && b.get(at + 16) == Some(&1) {
            density = density_of(f64::from(be32(b, at + 8)?) * 0.0254 + 0.5);
        }
        at = at.checked_add(12 + len as usize)?;
    }
    Some(Shape {
        extension: "png",
        width: be32(b, 16)?,
        density,
    })
}

/// The density a JFIF segment at `at` declares: unit 1 is dots per inch, 2 per centimetre.
fn jfif_density(b: &[u8], at: usize) -> Option<u32> {
    let x = f64::from(be16(b, at + 12)?);
    match b.get(at + 11)? {
        1 => Some(density_of(x)),
        2 => Some(density_of(x * 2.54)),
        _ => None,
    }
}

fn jpeg(b: &[u8]) -> Option<Shape> {
    let (mut at, mut density) = (2, 1);
    while b.get(at) == Some(&0xFF) {
        let marker = *b.get(at + 1)?;
        if marker == 0xE0 && b.get(at + 4..at + 9) == Some(b"JFIF\0") {
            density = jfif_density(b, at).unwrap_or(density);
        }
        if matches!(marker, 0xC0..=0xC3) {
            return Some(Shape {
                extension: "jpg",
                width: be16(b, at + 7)?.into(),
                density,
            });
        }
        at += 2 + usize::from(be16(b, at + 2)?);
    }
    None
}

/// The non-empty lines of the verdict's body, each cut at `|`.
fn rows(stdin: Option<&str>) -> Vec<Vec<String>> {
    stdin
        .unwrap_or_default()
        .lines()
        .map(|l| l.trim().trim_start_matches("- "))
        .filter(|l| !l.is_empty())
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
    let dir = image_dir(world, &t.item)?.join(&t.tip);
    let name = given.file_name().unwrap_or_default().to_string_lossy();
    let kept = dir.join(format!("{n}-{name}"));
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::copy(given, &kept))
        .map_err(|e| cannot(format!("keeping {path}: {e}")))?;
    Ok(kept)
}

/// The URL of the image a row names: its own, or `image <k>`.
fn image_of<'a>(images: &'a [Image], cell: &str) -> Result<&'a str, (i32, String)> {
    images
        .iter()
        .enumerate()
        .find(|(i, image)| {
            image.url == cell || cell.eq_ignore_ascii_case(&format!("image {}", i + 1))
        })
        .map(|(_, image)| image.url.as_str())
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

fn found(third: &str) -> Result<Found, (i32, String)> {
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

fn is_marked(cells: &[String]) -> bool {
    matches!(cells, [_, _, third] if third.starts_with(APPLE_MARK))
}

fn judged(
    world: &dyn World,
    t: &Target,
    images: &[Image],
    n: usize,
    cells: &[String],
    shape: &str,
) -> Result<Judged, (i32, String)> {
    let (image, render, third) = match cells {
        [image, render] => (image, render, None),
        [image, render, third] => (image, render, Some(third)),
        _ => return Err(refused(shape)),
    };
    let url = image_of(images, image)?.to_string();
    let render = kept_render(world, t, n, render)?;
    let found = third.map_or(Ok(Found::Nothing), |third| found(third))?;
    Ok(Judged { url, render, found })
}

/// The marked rows as the item's note lists them, under their heading; empty when there are none.
fn apple_section(rows: &[Judged]) -> String {
    let listed: String = rows
        .iter()
        .filter_map(|r| match &r.found {
            Found::AppleFace { face, what } => Some(format!(
                "\n- {} | {} | {face}: {what}",
                r.url,
                r.render.display()
            )),
            _ => None,
        })
        .collect();
    match listed.is_empty() {
        true => listed,
        false => format!("\n\n{APPLE_HEADING}{listed}"),
    }
}

fn none(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    const SHAPE: &str = "each row of a `none` is `<image> | <render path>`, or that and `| apple-face <face>: <what differs>`";
    let (row, moves) = waiting(world, t)?;
    let images = named(world, &t.item).map_err(cannot)?;
    let mut judgements = Vec::new();
    for (n, cells) in rows(stdin).iter().enumerate() {
        if cells.len() == 3 && !is_marked(cells) {
            return Err(refused(SHAPE));
        }
        judgements.push(judged(world, t, &images, n + 1, cells, SHAPE)?);
    }
    if let Some(missing) = images
        .iter()
        .find(|i| !judgements.iter().any(|j| j.url == i.url))
    {
        return Err(refused(format!("no render is given for {}", missing.url)));
    }
    if moves {
        world
            .event(&row, BeadEventKind::Matched { tip: t.tip.clone() })
            .map_err(cannot)?;
    }
    let renders: String = judgements
        .iter()
        .filter(|j| matches!(j.found, Found::Nothing))
        .map(|j| format!("\n- {} | {}", j.url, j.render.display()))
        .collect();
    world
        .note(
            &t.item,
            &format!(
                "Issue match at {}: no difference.{renders}{}",
                t.tip,
                apple_section(&judgements)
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
    let images = named(world, &t.item).map_err(cannot)?;
    let listed = rows(stdin);
    let counted = listed.iter().filter(|cells| !is_marked(cells)).count();
    let not_a_count = || refused(format!("{n:?} is not a count of differences"));
    let n: usize = n.parse().map_err(|_| not_a_count())?;
    if counted != n {
        return Err(refused(format!(
            "differences {n} over a list of {counted}: the count is the unmarked rows'"
        )));
    }
    if n == 0 {
        return match listed.is_empty() {
            true => Err(not_a_count()),
            false => none(world, pass, t, stdin),
        };
    }
    let mut judgements = Vec::new();
    for (i, cells) in listed.iter().enumerate() {
        if cells.len() != 3 {
            return Err(refused(SHAPE));
        }
        judgements.push(judged(world, t, &images, i + 1, cells, SHAPE)?);
    }
    if moves {
        world.event(&row, sent_back(&row, &t.tip)).map_err(cannot)?;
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
                "Issue match at {}: {n} difference(s) from the issue's images. Each is fixed before the item lands.{differing}{}",
                t.tip,
                apple_section(&judgements)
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
fn sent_back(row: &LifecycleRow, tip: &str) -> BeadEventKind {
    if row.state == BeadState::InDelivery {
        return BeadEventKind::Returned {
            reason: ReturnedReason::PrChangesRequested,
        };
    }
    BeadEventKind::Reopened {
        tip: tip.into(),
        cause: "issue-match-differences".into(),
        bars_tip: true,
    }
}

fn cannot_check(
    world: &mut dyn World,
    pass: &str,
    t: &Target,
    stdin: Option<&str>,
) -> Result<String, (i32, String)> {
    waiting(world, t)?;
    let why = stdin.unwrap_or_default().trim();
    if why.is_empty() {
        return Err(refused(
            "cannot-check names the image or state and why, on stdin",
        ));
    }
    world
        .note(
            &t.item,
            &format!("Issue match at {}: cannot check.\n{why}", t.tip),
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
                "The issue-match pass could not check {item} at {}, so it does not land.\n\n{why}\n\nOnce what stopped it is put right, run the pass again: `spira-lc work {item} issue-match file --again --actor concierge`.",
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
    ) -> Result<String, String> {
        let priority = crate::bd::priority(item)?.to_string();
        crate::bd::file_child(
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
