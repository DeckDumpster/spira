//! The top bar, the unit reading the overview draws, and the round page. Everything here is a
//! pure function of the lifecycle snapshot (and, for units, the held units snapshot).

use crate::shell::{shell, Bar};
use crate::stuck::{dur, esc};
use crate::units;
use cockpit_ops::lcview::{BatchRow, Snapshot};

pub fn dwarves(snap: &Snapshot) -> usize {
    snap.live.as_ref().map_or_else(
        || snap.rows.iter().filter(|r| r.state == "WORKING").count(),
        Vec::len,
    )
}

/// The count the ops pane heads WAITING ON YOU with: the same view of the same document.
pub fn waiting(s: &Snapshot) -> Option<usize> {
    let v = cockpit_ops::lcview::view(s);
    v.decide_error.is_none().then_some(v.decide.len())
}

pub fn bar(snap: Option<&Snapshot>, now: i64) -> Bar {
    snap.map_or_else(Bar::default, |s| Bar {
        release: s.release.clone(),
        world: s.world.clone(),
        dwarves: Some((dwarves(s), s.ceiling)),
        waiting: waiting(s),
        age_s: Some(now - s.now),
    })
}

/// What the unit section knows: nothing yet (first read still running), or a snapshot of some age.
pub enum UnitsState<'a> {
    Pending,
    Held {
        snap: &'a units::Snapshot,
        age_s: i64,
        stale: bool,
    },
}

pub fn render_round(snap: &Snapshot, b: &BatchRow) -> String {
    let now = snap.now;
    let members = |ids: &[String]| {
        ids.iter()
            .map(|m| format!("<li>{}</li>", esc(m)))
            .collect::<String>()
    };
    let mut body = format!(
        "<header><h1><a href=/rounds>← rounds</a> <span class=dim>/</span> {}</h1><div class=dim>{} · {} · {}</div></header><main>",
        esc(&b.id),
        esc(&b.repo),
        esc(&b.state),
        if b.phase.is_empty() { String::new() } else { esc(&b.phase) },
    );
    if b.pr > 0 && !snap.forge_base.is_empty() && !b.repo.is_empty() {
        let url = format!("{}/{}/pull/{}", snap.forge_base, b.repo, b.pr);
        body.push_str(&format!(
            "<p>forge batch PR <a href=\"{0}\" style=\"text-decoration:underline\">#{1}</a></p>",
            esc(&url),
            b.pr
        ));
    } else if b.pr > 0 {
        body.push_str(&format!("<p>forge batch PR #{}</p>", b.pr));
    }
    let opened = if b.opened_at > 0 {
        b.opened_at
    } else {
        b.last_at
    };
    body.push_str(&format!(
        "<p class=dim>opened {} ago · last change {} ago</p>",
        dur(now - opened),
        dur(now - b.last_at)
    ));
    if let Some(p) = &b.progress {
        body.push_str(&format!(
            "<p>{} · {}/{} {}{}</p>",
            esc(&p.phase),
            p.done,
            p.total,
            if p.tests { "tests" } else { "suites" },
            if p.red.is_empty() {
                String::new()
            } else {
                format!(" · <span class=red>red: {}</span>", esc(&p.red.join(", ")))
            }
        ));
    }
    if !b.run_url.is_empty() {
        body.push_str(&format!(
            "<p>failing check: <a href=\"{0}\" style=\"text-decoration:underline\">{0}</a></p>",
            esc(&b.run_url)
        ));
    }
    let carried: Vec<String> = b
        .members
        .iter()
        .filter(|m| !b.ejected.contains(m))
        .cloned()
        .collect();
    body.push_str(&format!(
        "<h2>Members <span class=dim>{}</span></h2><ul>{}</ul>",
        carried.len(),
        members(&carried)
    ));
    if !b.ejected.is_empty() {
        let why: String = b
            .ejected
            .iter()
            .map(|m| {
                format!(
                    "<li>{} <span class=dim>{}</span></li>",
                    esc(m),
                    esc(snap
                        .eject_why
                        .get(m)
                        .map(String::as_str)
                        .unwrap_or("no reason recorded"))
                )
            })
            .collect();
        body.push_str(&format!(
            "<h2>Ejected <span class=dim>{}</span></h2><ul>{why}</ul>",
            b.ejected.len()
        ));
    }
    body.push_str("</main>");
    shell("rounds", &b.id, 15, &body)
}
