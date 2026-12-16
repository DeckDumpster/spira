//! The steward's pass on a built change (`spira_config::change_pass`). It advises: the verdict is
//! fits or departs, it is noted on the item, and it moves nothing.

use ::bead::steward::{self, Call, Change, Pass, Said};
use ::bead::{draft_key, DraftMark};
use spira_config::change_pass::{self, Selection};
use spira_config::fact_kind::{STEWARD_DEPARTURE, STEWARD_VERDICT};

use super::{cannot, refused, Counted, World, CHANGE_PASS};
use crate::control::work_requests::OUTPUT_MAX;

/// The longest start of `text` that is at most `room` bytes and ends on a character.
fn start_of(text: &str, room: usize) -> &str {
    let mut end = room.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `lead`, the brief, the diff and `look`, within what a recorded answer keeps: its cut would fall
/// on the item at the head. The diff is shortened first, then the brief; `lead` and `look` never.
fn fitted(lead: &str, brief: &str, diff: &str, look: &str, change: &Change) -> String {
    let Change { base, tip, .. } = change;
    let heading = format!("\n\n# The diff, {base}..{tip}\n\n");
    let whole = format!("{lead}{brief}{heading}{diff}\n{look}");
    if whole.len() <= OUTPUT_MAX {
        return whole;
    }
    let cut = format!(
        "\n[the diff is cut here; read all of it from your worktree with `git diff {base} {tip}`]"
    );
    let room = OUTPUT_MAX.saturating_sub(lead.len() + heading.len() + cut.len() + 1 + look.len());
    if let Some(left) = room.checked_sub(brief.len()) {
        return format!(
            "{lead}{brief}{heading}{}{cut}\n{look}",
            start_of(diff, left)
        );
    }
    let cut_brief = format!(
        "\n[the brief is cut here; read all of it with `git show {tip}:{}`]",
        spira_config::BRIEF_PATH
    );
    let brief = start_of(brief, room.saturating_sub(cut_brief.len()));
    format!("{lead}{brief}{cut_brief}{heading}{cut}\n{look}")
}

fn selection(
    brief: &str,
    repo: &str,
    change: &Change,
    world: &dyn World,
) -> Result<(Option<Selection>, String), (i32, String)> {
    let (paths, diff) = cannot(
        "reading the diff",
        world.changed(repo, &change.base, &change.tip),
    )?;
    Ok((
        change_pass::select(brief, &paths, &world.covered(repo)),
        diff,
    ))
}

/// The item's request, brief, diff and branch. Its notes, the builder's account, are not read.
pub(super) fn show(
    item: &str,
    repo: &str,
    change: &Change,
    world: &dyn World,
) -> Result<String, (i32, String)> {
    let row = cannot(&format!("reading {item}"), world.row(item))?;
    let sources = cannot("reading the brief", world.sources(repo, Some(&change.tip)))?;
    let (selected, diff) = selection(sources.brief(), repo, change, world)?;
    let lead = format!(
        "# The item ({item}): {title}\n\nVerdict title: {title}\nBranch: spira/{item}\nTip: {tip}\n\n{body}\n\n# The product brief of {repo}, at the tip\n\n",
        title = row.title,
        tip = change.tip,
        body = row.description.trim(),
    );
    let mut look = String::new();
    let screens = selected.map(|s| s.screens).unwrap_or_default();
    if !screens.is_empty() {
        let mut names: Vec<&str> = Vec::new();
        for screen in &screens {
            for name in std::iter::once(&screen.name).chain(&screen.siblings) {
                if !names.contains(&name.as_str()) {
                    names.push(name);
                }
            }
        }
        let names = names
            .iter()
            .map(|n| match n.contains(' ') {
                true => format!("\"{n}\""),
                false => n.to_string(),
            })
            .collect::<Vec<_>>()
            .join(" ");
        look = format!(
            "\n# A screen changed\n\nCapture it beside its siblings, in one call, before the verdict:\n\n    steward look {repo} spira/{item}@{tip} {names}\n",
            tip = change.tip
        );
    }
    Ok(fitted(&lead, sources.brief().trim(), &diff, &look, change))
}

pub(super) fn unjudged(
    item: &str,
    change: &Change,
    world: &dyn World,
) -> Result<Vec<String>, (i32, String)> {
    let facts = cannot(&format!("reading {item}'s verdicts"), world.facts(item))?;
    if change_pass::verdict_at(&facts, &change.tip).is_some() {
        return Ok(vec![]);
    }
    // A tip the item has moved off is nobody's to judge.
    if world
        .standing(item)
        .is_ok_and(|s| s.awaits && s.tip != change.tip)
    {
        return Ok(vec![]);
    }
    let row = cannot(&format!("reading {item}"), world.row(item))?;
    Ok(vec![row.title])
}

pub(super) fn verdict(
    item: &str,
    pass: &Pass,
    change: &Change,
    title: &str,
    said: Said,
    world: &mut dyn World,
) -> Result<String, (i32, String)> {
    let tip = change.tip.as_str();
    let row = cannot(&format!("reading {item}"), world.row(item))?;
    if title != row.title.trim() {
        return Err(refused(format!(
            "{item} is titled \"{}\"; give its verdict under that title",
            row.title
        )));
    }
    if !matches!(Call::parse(&said.call), Some(Call::Fits | Call::Departs)) {
        return Err(refused("a built change is fits or departs"));
    }
    let facts = cannot(&format!("reading {item}'s verdicts"), world.facts(item))?;
    if change_pass::verdict_at(&facts, tip).is_some() {
        return Err(refused(format!(
            "{item} at {tip} already has a verdict; a tip takes one"
        )));
    }
    let sources = cannot(
        "reading what citations resolve against",
        world.sources(&pass.repo, Some(tip)),
    )?;
    let (selected, diff) = selection(sources.brief(), &pass.repo, change, world)?;
    let captured = cannot("reading the captures", world.captured(item, tip))?;
    if let Some(missing) = selected
        .as_ref()
        .and_then(|s| change_pass::uncaptured(s, &captured))
    {
        return Err(refused(missing));
    }
    let asks_mechanism = cannot("reading the home repository", world.is_home(&pass.repo))?;
    let verdict = steward::judge(
        &said,
        &steward::Judged {
            draft: &diff,
            asks_mechanism,
        },
        sources.as_ref(),
    )
    .map_err(refused)?;

    let call = verdict.call.as_str();
    let departs = verdict.call == Call::Departs;
    // The departure is recorded first, and the verdict last: a failure before it can be said again.
    if departs {
        cannot(
            "recording the departure; the verdict was not recorded",
            world.record(
                item,
                STEWARD_DEPARTURE,
                &format!("{} {title}", verdict.draft),
            ),
        )?;
        cannot(
            "recording the departure's line; the verdict was not recorded",
            world.set_metadata(
                item,
                &draft_key(DraftMark::Verdict, title),
                &verdict.encode(),
            ),
        )?;
    }
    let mut note = format!("Steward verdict: {call} at {tip}");
    if !captured.is_empty() {
        note.push_str(&format!("\nCaptured: {}", captured.join(", ")));
    }
    if let Some(quote) = said.quote.as_deref().filter(|_| departs) {
        note.push_str(&format!("\n\nThe diff says: \"{}\"", quote.trim()));
    }
    if !verdict.text.is_empty() {
        note.push_str(&format!("\n\n{}", verdict.text));
    }
    cannot("noting the verdict on the item", world.note(item, &note))?;
    cannot(
        "recording the verdict",
        world.record(
            item,
            STEWARD_VERDICT,
            format!("{tip} {call}\n{}", verdict.text).trim_end(),
        ),
    )?;
    let answer = format!("recorded {call} for {item} at {tip}");
    world.count(&Counted {
        product: pass.repo.clone(),
        pass: CHANGE_PASS,
        verdict: call,
        seconds: (world.now() - world.submitted_at(item).unwrap_or(pass.ready)).max(0),
        adds_mechanism: said.adds_mechanism.unwrap_or_default(),
        existing: said.existing.unwrap_or_default(),
    });
    Ok(answer)
}
