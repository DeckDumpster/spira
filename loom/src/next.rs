//! The web-native site (brain design `loom-web-native-2026-10-26`, approved 2026-10-26): one
//! header, each fact once per screen, nothing the lifecycle page showed left without a home.
//! Served at the root since the switch (per Ryan 2026-10-28).
//!
//! Everything here is a pure function of the lifecycle view, the in-flight read and the held
//! units snapshot; the routes do the reading.

use crate::now::UnitsState;
use crate::stuck::{dur, esc};
use crate::units;
use cockpit_ops::health::inflight::Flight;
use cockpit_ops::lctui::{full_in_text, pacific_clock, pct_left, stale_age_mins, tightest_account};
use cockpit_ops::lcview::{
    self, AccountUsage, FullAt, Item, RepoRound, Snapshot, UsageWindow, View,
};

pub const BASE: &str = "";

/// Every top-level field of `View`, and where the site draws it. The coverage test fails when
/// `View` grows a field that is not listed here, so nothing the model knows goes undrawn.
pub const VIEW_HOMES: &[(&str, &str)] = &[
    ("clock", "header (age, gather ms) and the More list (clock)"),
    ("release", "header"),
    ("world", "header"),
    ("world_running", "header"),
    ("working", "dwarves heading (working beads)"),
    ("ceiling", "header and dwarves heading"),
    ("errors", "more › sources failing"),
    (
        "gather_ms",
        "header (age, gather ms) and the More list (clock)",
    ),
    ("collect_cpu_ms_s", "header (collect ms/s)"),
    ("failures", "header chip"),
    ("flow", "states › flow"),
    ("ready", "states › flow"),
    ("ready_held", "states › flow"),
    ("held_pct", "states › flow"),
    ("rework", "states › flow"),
    ("dropped_24h", "states › flow"),
    ("superseded_24h", "states › flow"),
    ("landed_total", "states › flow"),
    ("holds", "more › holds"),
    ("base", "more › drift"),
    ("drift", "more › drift"),
    ("now_items", "dwarves"),
    ("pipe", "states › flow"),
    ("rework_items", "states › flow"),
    ("next_count", "states › flow"),
    ("next_unknown", "states › flow"),
    ("cannot_tell", "states › flow"),
    ("next", "states › flow"),
    ("blocked", "more › blocked"),
    ("recent", "more › recent"),
    ("machine", "states"),
    ("terminal", "states › flow"),
    ("refused", "more › refused"),
    ("batch", "rounds › batches"),
    ("round", "rounds (when no repo round is live)"),
    ("rounds", "rounds"),
    ("vm_runs", "rounds › VM pool"),
    ("progress", "rounds (the one progress bar)"),
    ("now", "header age"),
    ("decide", "more › questions for you"),
    ("decide_error", "more › questions for you"),
    (
        "programs",
        "more › programs (a line each stopped one, none when all run)",
    ),
    ("menders", "rounds › menders"),
    ("epics", "more › epics"),
    ("inflight", "rounds › in flight"),
    ("repos", "repositories"),
    ("narrowed", "header (the chip that returns to all)"),
    ("accounts", "capacity"),
];

pub struct Page<'a> {
    pub snap: &'a Snapshot,
    pub view: &'a View,
    pub flight: &'a Flight,
    pub units: &'a UnitsState<'a>,
    pub now: i64,
    /// Seconds since the pane wrote the snapshot.
    pub age_s: i64,
}

const CSS: &str = ":root{--bg:#0f1318;--row:#151a21;--line:#232a33;--fg:#d8dee9;--dim:#7d8896;--red:#ff6b6d;--redbg:#3a1a1c;--amber:#e0a43a;--green:#4cc38a;--acc:#5aa2e6;--bar:#2a313b}\
*{box-sizing:border-box}html{-webkit-text-size-adjust:100%}body{margin:0;background:var(--bg);color:var(--fg);font:14px/1.3 system-ui,-apple-system,sans-serif;overflow-wrap:anywhere}\
a{color:inherit;text-decoration:none}.id{font-weight:600;font-variant-numeric:tabular-nums;color:var(--acc)}\
header.top{position:sticky;top:0;z-index:5;display:flex;flex-wrap:wrap;gap:.1rem .6rem;align-items:center;padding:.35rem .75rem;background:var(--row);border-bottom:1px solid var(--line);font-size:.82rem}\
nav.tabs{display:flex;gap:.9rem;padding:.3rem .75rem;font-size:.8rem;color:var(--dim);border-bottom:1px solid var(--line)}nav.tabs a.on{color:var(--fg);font-weight:600}\
.chip{display:inline-block;padding:0 .4rem;border-radius:999px;font-size:.75rem;font-weight:600;background:var(--bar)}\
.chip.ok{color:var(--green)}.chip.warn{color:var(--amber)}.chip.bad{color:var(--red);background:var(--redbg)}\
main{padding:0}\
h2{margin:0;padding:.45rem .75rem .2rem;font-size:.72rem;letter-spacing:.06em;text-transform:uppercase;color:var(--dim);font-weight:600}\
details>summary{list-style:none;cursor:pointer}details>summary::-webkit-details-marker{display:none}\
.line{display:flex;flex-wrap:wrap;gap:.1rem .5rem;align-items:baseline;padding:.4rem .75rem;border-bottom:1px solid var(--line)}\
summary.line{flex-wrap:nowrap}summary.line>*{flex:0 0 auto}summary.line>.small,summary.line>.t{flex:1 1 auto;min-width:0;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
details>summary.line:after{content:'›';margin-left:auto;padding-left:.3rem;color:var(--dim)}details[open]>summary.line:after{content:'⌄'}\
.line .n{font-weight:700;font-variant-numeric:tabular-nums;min-width:2.2ch;text-align:right}.line .k{font-weight:600;min-width:7.5em}\
.body{background:var(--row);border-bottom:1px solid var(--line)}\
.row{display:flex;flex-wrap:wrap;gap:0 .5rem;align-items:baseline;padding:.35rem .75rem .35rem 1.25rem;border-top:1px solid var(--line)}.row:first-child{border-top:0}\
.row .t{flex:1 1 100%;min-width:0}.dim{color:var(--dim)}.red{color:var(--red)}.amber{color:var(--amber)}.green{color:var(--green)}.small{font-size:.8rem}.s{font-size:.8rem;color:var(--dim)}\
.bar{display:inline-block;width:5.5rem;height:6px;border-radius:3px;background:var(--bar);overflow:hidden;vertical-align:middle}.bar i{display:block;height:100%;background:var(--acc)}.bar i.red{background:var(--red)}\
pre{white-space:pre-wrap;font-size:.75rem;margin:.2rem 0;color:var(--dim)}\
summary.line>.totals{display:flex;flex-wrap:wrap;gap:0 .6rem;flex:1 1 0;min-width:0;font-size:.8rem;color:var(--dim)}.totals>span{white-space:nowrap}.totals b{color:var(--fg)}\
table.repos{width:100%;table-layout:fixed;border-collapse:collapse;font-size:.8rem}table.repos th,table.repos td{width:2.9rem;padding:.25rem .1rem;text-align:right;overflow-wrap:normal;border-bottom:1px solid var(--line);font-variant-numeric:tabular-nums}table.repos th{font-size:.68rem}table.repos tr>th:first-child{width:auto;text-align:left;padding-left:.5rem;font-size:.8rem;overflow-wrap:anywhere}table.repos tr>:last-child{padding-right:.5rem}table.repos tr.on{background:var(--bar)}\
.badge{display:inline-block;font-size:.72rem;padding:0 .35rem;border-radius:4px;background:var(--bar)}.badge.red{background:var(--redbg);color:var(--red)}\
.cap-kind{padding-left:1rem;border-bottom:0;border-top:1px solid var(--line)}.body>details:first-child>.cap-kind{border-top:0}\
.cap-head,.cap-row{display:grid;grid-template-columns:minmax(0,1fr) 5.4rem 4.6rem 4.6rem;gap:0 .3rem;align-items:baseline;padding:.3rem .75rem .3rem 1.5rem;border-top:1px solid var(--line);font-size:.8rem;font-variant-numeric:tabular-nums}\
.cap-flat .cap-head,.cap-flat .cap-row{padding-left:1.25rem}.cap-flat>:first-child{border-top:0}\
.cap-head{font-size:.68rem;color:var(--dim);padding-top:.2rem;padding-bottom:.2rem}\
.cap-head>:not(:first-child),.cap-row>:not(:first-child){text-align:right;white-space:nowrap}\
.cap-name{font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
.cap-span{grid-column:2/-1;text-align:right;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}\
.cap-sub{border-top:0;padding-top:.05rem}";

/// Fragment refresh plus remembered open/closed state. Storage can be blocked; every access is
/// guarded so the page still renders with each disclosure in its default state.
const JS: &str = "(function(){var K='loom-next-open';function load(){try{return JSON.parse(localStorage.getItem(K)||'{}')}catch(e){return{}}}\
function save(m){try{localStorage.setItem(K,JSON.stringify(m))}catch(e){}}\
function apply(){var m=load();document.querySelectorAll('details[data-k]').forEach(function(d){var k=d.getAttribute('data-k');if(k in m)d.open=m[k];d.addEventListener('toggle',function(){var n=load();n[k]=d.open;save(n)})})}\
function tick(){fetch(location.pathname+(location.search?location.search+'&':'?')+'fragment=1',{cache:'no-store'}).then(function(r){return r.json()}).then(function(f){document.getElementById('head').outerHTML=f.head;document.getElementById('main').innerHTML=f.main;apply()}).catch(function(){var h=document.getElementById('head');if(h&&!h.querySelector('.offline'))h.insertAdjacentHTML('beforeend',\"<span class='chip bad offline'>offline</span>\")})}\
apply();setInterval(tick,5000)})();";

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

fn bead(id: &str) -> String {
    format!("<a class=id href=\"/beads/{}\">{}</a>", esc(id), esc(id))
}

/// Bead ids in free text become links; everything else is escaped.
fn linked(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find("sp-") {
        out.push_str(&esc(&rest[..i]));
        let tail = &rest[i..];
        let end = tail[3..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '.'))
            .map_or(tail.len(), |e| e + 3);
        let id = tail[..end].trim_end_matches('.');
        if id.len() > 3 {
            out.push_str(&bead(id));
            rest = &tail[id.len()..];
        } else {
            out.push_str("sp-");
            rest = &tail[3..];
        }
    }
    out.push_str(&esc(rest));
    out
}

/// A disclosure that is one line closed and its rows open. `key` makes its state remembered.
fn fold(key: &str, open: bool, summary: &str, body: &str) -> String {
    format!(
        "<details data-k=\"{key}\"{}><summary class=line>{summary}</summary><div class=body>{body}</div></details>",
        if open { " open" } else { "" }
    )
}

fn plain(summary: &str) -> String {
    format!("<div class=line>{summary}</div>")
}

fn progress_bar(done: u64, total: u64, red: bool) -> String {
    let pct = (done.min(total) * 100).checked_div(total).unwrap_or(0);
    format!("<span class=bar><i{} style=\"width:{pct}%\"></i></span> <span class=small>{done}/{total}</span>", if red { " class=red" } else { "" })
}

pub fn world_chip(v: &View) -> String {
    let w = v.world.to_ascii_uppercase();
    let (class, label) = if w.contains("HALT") || w.contains("STOP") {
        ("bad", "HALTED")
    } else if w.contains("DRAIN") {
        ("warn", "DRAINING")
    } else if v.world_running {
        ("ok", "RUNNING")
    } else {
        ("bad", "NOT RUNNING")
    };
    format!(
        "<span class=\"chip {class}\" title=\"{}\">● {label}</span>",
        esc(&v.world)
    )
}

/// In a narrowed view, the mark on a figure no one repository owns.
fn all_repos(v: &View) -> &'static str {
    match v.narrowed {
        Some(_) => " <span class=dim>[all repos]</span>",
        None => "",
    }
}

/// In a narrowed view, the mark on a thing that names no repository.
fn no_repo(v: &View) -> &'static str {
    match v.narrowed {
        Some(_) => " <span class=dim>[no repo]</span>",
        None => "",
    }
}

/// Every registered repository's open items and landings; its name narrows the page to it.
fn repositories(v: &View) -> String {
    if v.repos.is_empty() {
        return String::new();
    }
    let t = cockpit_ops::narrow::repo_table(
        &v.repos,
        v.narrowed.as_deref(),
        v.landed_filling.as_deref(),
    );
    let table = |head: bool, lines: &[cockpit_ops::narrow::Figures]| {
        let mut b = String::from("<table class=repos>");
        if head {
            let heads: String = t.heads.iter().map(|h| format!("<th>{h}</th>")).collect();
            b.push_str(&format!("<tr><th></th>{heads}</tr>"));
        }
        for (repo, figures) in lines {
            let name = if repo.is_empty() {
                "(no repository)".to_string()
            } else {
                format!("<a class=id href=\"/?repo={0}\">{0}</a>", esc(repo))
            };
            let chosen = if v.narrowed.as_deref() == Some(*repo) {
                " class=on"
            } else {
                ""
            };
            let cells: String = figures.iter().map(|n| format!("<td>{n}</td>")).collect();
            b.push_str(&format!("<tr{chosen}><th>{name}</th>{cells}</tr>"));
        }
        b.push_str("</table>");
        b
    };
    let totals = match &t.totals {
        Some(t) => t
            .iter()
            .map(|(n, head)| format!("<span><b>{n}</b> {head}</span>"))
            .collect(),
        None => "<span class=red>totals not read</span>".to_string(),
    };
    let mut body: String = t
        .unread
        .iter()
        .map(|l| plain(&format!("<span class=\"small red\">{l}</span>")))
        .collect();
    body.extend(
        t.quiet
            .iter()
            .map(|l| plain(&format!("<span class=\"small dim\">{}</span>", esc(l)))),
    );
    body.push_str(&table(true, &t.busy));
    if !t.idle.is_empty() {
        body.push_str(&fold(
            "repos-idle",
            false,
            &format!(
                "<span class=k>{} more with nothing open</span>",
                t.idle.len()
            ),
            &table(false, &t.idle),
        ));
    }
    fold(
        "repos",
        false,
        &format!(
            "<span class=n>{}</span><span class=k>repositories</span><span class=totals>{totals}</span>",
            v.repos.len()
        ),
        &body,
    )
}

fn cap_band(used: i64) -> &'static str {
    if used >= 90 {
        "red"
    } else if used >= 70 {
        "amber"
    } else {
        "green"
    }
}

fn capacity_rows(accounts: &[&AccountUsage], now: i64, show_kind: bool) -> String {
    let live = |w: UsageWindow| w.pct.is_some() || w.resets_at.is_some();
    let mut b = String::new();
    if accounts
        .iter()
        .any(|a| !a.no_usage && (live(a.five_hour) || live(a.seven_day)))
    {
        b.push_str("<div class=cap-head><span></span><span>left</span><span>resets</span><span>full</span></div>");
    }
    for a in accounts {
        let label = if show_kind {
            format!("{} {}", a.kind, a.name)
        } else {
            a.name.clone()
        };
        let name = format!("<span class=cap-name>{}</span>", esc(&label));
        if a.no_usage {
            let status = if a.out {
                "<span class=red>OUT of rotation</span> · <span class=dim>reports no usage</span>"
            } else {
                "<span class=dim>reports no usage</span>"
            };
            b.push_str(&format!(
                "<div class=cap-row>{name}<span class=cap-span>{status}</span></div>"
            ));
            continue;
        }
        if a.observed_at.is_none() && !live(a.five_hour) && !live(a.seven_day) {
            let msg = if a.failed {
                "<span class=red>last usage read failed</span>"
            } else {
                "<span class=dim>usage not read yet</span>"
            };
            let status = if a.out {
                format!("<span class=red>OUT of rotation</span> · {msg}")
            } else {
                msg.to_string()
            };
            b.push_str(&format!(
                "<div class=cap-row>{name}<span class=cap-span>{status}</span></div>"
            ));
            continue;
        }
        let windows: Vec<(&str, UsageWindow)> = [("5h", a.five_hour), ("7d", a.seven_day)]
            .into_iter()
            .filter(|(_, w)| live(*w))
            .collect();
        let mut short_notes: Vec<String> = Vec::new();
        let mut long_notes: Vec<String> = Vec::new();
        if a.out {
            long_notes.push("<span class=red>OUT of rotation</span>".into());
        }
        if live(a.seven_day) {
            if let Some(est) = full_in_text(a.full, now) {
                match a.full {
                    FullAt::Full => short_notes.push(format!("<span class=red>{est}</span>")),
                    FullAt::NotBeforeReset => {
                        long_notes.push(format!("<span class=dim>{est}</span>"))
                    }
                    _ => short_notes.push(format!("<span class=dim>{est}</span>")),
                }
            }
        }
        if !a.costs.is_empty() {
            long_notes.push(format!("<span class=dim>{}</span>", esc(&a.costs)));
        }
        if a.failed {
            short_notes.push("<span class=red>read failed</span>".into());
        }
        if let Some(mins) = stale_age_mins(a.observed_at, now) {
            short_notes.push(format!("<span class=dim>{mins}m ago</span>"));
        } else if a.observed_at.is_none() {
            short_notes.push("<span class=dim>age ?</span>".into());
        }
        let col4 = if short_notes.is_empty() {
            String::new()
        } else {
            short_notes.remove(0)
        };
        long_notes.extend(short_notes);
        if windows.is_empty() {
            let mut notes = vec!["<span class=dim>no live window</span>".to_string()];
            if !col4.is_empty() {
                notes.push(col4);
            }
            notes.extend(long_notes);
            b.push_str(&format!(
                "<div class=cap-row>{name}<span class=cap-span>{}</span></div>",
                notes.join(" · ")
            ));
            continue;
        }
        let last = windows.len() - 1;
        for (idx, (wlabel, w)) in windows.iter().enumerate() {
            let pct = w.pct.map_or("<span class=dim>? left</span>".into(), |p| {
                format!("<span class={}>{}% left</span>", cap_band(p), pct_left(p))
            });
            let reset = w
                .resets_at
                .and_then(|at| pacific_clock(at, now))
                .unwrap_or_else(|| "?".into());
            let col1 = if idx == 0 {
                name.as_str()
            } else {
                "<span></span>"
            };
            let sub = if idx == 0 { "" } else { " cap-sub" };
            let note = if idx == last { col4.as_str() } else { "" };
            b.push_str(&format!(
                "<div class=\"cap-row{sub}\">{col1}<span><span class=dim>{wlabel}</span> {pct}</span><span class=dim>{}</span><span>{note}</span></div>",
                esc(&reset)
            ));
        }
        if !long_notes.is_empty() {
            b.push_str(&format!(
                "<div class=\"cap-row cap-sub\"><span></span><span class=cap-span>{}</span></div>",
                long_notes.join(" · ")
            ));
        }
    }
    b
}

/// Builder sign-ins as a folded group above repositories, aligned with the page's other groups.
fn capacity(v: &View) -> String {
    if v.accounts.is_empty() {
        return plain(
            "<span class=\"n dim\">?</span><span class=k>capacity</span><span class=\"small dim\">sign-in list unread</span>",
        );
    }
    let in_rot = v.accounts.iter().filter(|a| !a.out).count();
    let out = v.accounts.len() - in_rot;
    let tightest = tightest_account(&v.accounts).map_or(
        "<span class=\"small dim\">no reading</span>".to_string(),
        |(a, _, left)| {
            format!(
                "<span class=\"small dim\">tightest {} {} <span class={}>{left}% left</span></span>",
                esc(&a.kind),
                esc(&lcview::cut(&a.name, 12)),
                cap_band(100 - left),
            )
        },
    );
    let out_badge = if out > 0 {
        format!("<span class=\"badge red\">{out} out</span>")
    } else {
        String::new()
    };
    let n_cls = if in_rot == 0 { " red" } else { "" };
    let summary = format!(
        "<span class=\"n{n_cls}\">{in_rot}</span><span class=k>capacity</span>{tightest}{out_badge}"
    );
    let all: Vec<&AccountUsage> = v.accounts.iter().collect();
    let mut kinds: Vec<&str> = Vec::new();
    for a in &all {
        if !kinds.contains(&a.kind.as_str()) {
            kinds.push(&a.kind);
        }
    }
    let body = if kinds.len() < 2 {
        format!(
            "<div class=cap-flat>{}</div>",
            capacity_rows(&all, v.now, true)
        )
    } else {
        kinds
            .iter()
            .map(|kind| {
                let of: Vec<&AccountUsage> =
                    all.iter().filter(|a| a.kind == *kind).copied().collect();
                let k_in = of.iter().filter(|a| !a.out).count();
                let k_out = of.len() - k_in;
                let k_n_cls = if k_in == 0 { " red" } else { "" };
                let k_out_cls = if k_out > 0 { " class=red" } else { "" };
                let key = esc(&format!("capacity/{kind}"));
                let kind_esc = esc(kind);
                let rows = capacity_rows(&of, v.now, false);
                format!(
                    "<details data-k=\"{key}\" open><summary class=\"line cap-kind\"><span class=\"n{k_n_cls}\">{k_in}</span><span class=k>{kind_esc}</span><span class=\"small dim\">in rotation · <span{k_out_cls}>{k_out} out</span></span></summary><div class=cap-rows>{rows}</div></details>"
                )
            })
            .collect()
    };
    fold("capacity", false, &summary, &body)
}

/// One line: world, release, dwarves, data age, and the pane's own diagnostics in grey. Red chips
/// appear only when something is wrong.
pub fn header(p: &Page) -> String {
    let v = p.view;
    let mut chips = String::new();
    if let Some(repo) = &v.narrowed {
        chips.push_str(&format!(
            "<span class=\"chip warn\">ONLY {}</span><a class=\"chip ok\" href=\"/\">show all repos</a><span class=dim>capacity is [all repos]</span>",
            esc(repo)
        ));
    }
    if p.age_s > crate::LIFECYCLE_STALE_S {
        chips.push_str(&format!(
            "<span class=\"chip bad\">stale {}</span>",
            dur(p.age_s)
        ));
    }
    if let Some(l) = lcview::failing_label(v, 48) {
        chips.push_str(&format!(
            "<span class=\"chip bad\" title=\"{}\">{}</span>",
            esc(&v.failures.join("\n")),
            esc(&l)
        ));
    }
    format!(
        "<header class=top id=head>{}<span class=dim title=\"{}\">{}</span><span>dwarves {}/{}{}</span>{}<span class=dim>{} · {} ms · {}</span>{chips}</header>",
        world_chip(v),
        esc(&v.release),
        esc(short(&v.release)),
        crate::now::dwarves(p.snap),
        v.ceiling,
        all_repos(v),
        crate::shell::waiting_link(crate::now::waiting(p.snap)),
        if p.age_s <= 1 { "now".to_string() } else { format!("{} ago", dur(p.age_s)) },
        v.gather_ms,
        cockpit_ops::lcview::collect_label(v),
    )
}

fn item_row(i: &Item) -> String {
    let mut meta = Vec::new();
    for s in [&i.prio, &i.repo, &i.class, &i.who, &i.age] {
        if !s.is_empty() {
            meta.push(esc(s));
        }
    }
    if i.rework {
        meta.push("<span class=amber>REWORK</span>".into());
    }
    if !i.claim.is_empty() {
        meta.push(if i.claim.starts_with('#') {
            format!("<span class=green>{}</span>", linked(&i.claim))
        } else {
            format!("<span class=amber>{}</span>", linked(&i.claim))
        });
    }
    if !i.holds.is_empty() {
        meta.push(format!(
            "<span class=red>held {}</span>",
            esc(&i.holds.join(","))
        ));
    }
    let note = if i.note.is_empty() {
        String::new()
    } else {
        format!("<span class=\"t small dim\">{}</span>", linked(&i.note))
    };
    let why = if i.why.is_empty() || i.why == i.note {
        String::new()
    } else {
        format!(
            "<details class=t><summary class=\"small dim\">why ›</summary><pre>{}</pre></details>",
            linked(&i.why)
        )
    };
    let out = if i.out.is_empty() {
        String::new()
    } else {
        let level = match i.out_level.as_str() {
            "bad" => "red",
            "warn" => "amber",
            _ => "dim",
        };
        format!("<details class=t><summary class=\"small {level}\">output · {} ›</summary><pre>{}</pre></details>", esc(&i.out_age), linked(&i.out.join("\n")))
    };
    format!("<div class=row>{}<span class=\"small dim\">{}</span><span class=t>{}</span>{note}{why}{out}</div>", bead(&i.id), meta.join(" · "), linked(&i.title))
}

fn items(list: &[Item]) -> String {
    list.iter().map(item_row).collect()
}

/// The pipeline, first on the page: one full-width line per state with its count, detail and
/// moves; tapping a line opens its edges and beads. Red states say so on the line itself.
fn pipeline(p: &Page) -> String {
    let v = p.view;
    let mut b = format!(
        "<h2>States <span class=dim>count · moves in/out per hour</span>{}</h2>",
        all_repos(v)
    );
    for s in &v.machine {
        let out: i64 = s.edges.iter().map(|e| e.rate_1h).sum();
        let inn: i64 = v
            .machine
            .iter()
            .flat_map(|m| m.edges.iter())
            .filter(|e| e.to == s.name)
            .map(|e| e.rate_1h)
            .sum();
        let refused: i64 = s
            .edges
            .iter()
            .flat_map(|e| e.events.iter())
            .map(|(_, n, _)| *n)
            .sum();
        let out_chip = format!(" · {inn}/h in · {out}/h out");
        let refused_chip = if refused > 0 {
            format!(" · <span class=red>{refused} refused</span>")
        } else {
            String::new()
        };
        let summary = format!(
            "<span class=\"n{c}\">{count}</span><span class=\"k{c}\">{name}</span><span class=\"small dim\">{detail}{out}{refused}</span>{dot}",
            c = if s.red { " red" } else { "" },
            count = lcview::shown(s.count, s.unknown),
            name = esc(&s.name),
            detail = linked(&s.detail),
            out = out_chip,
            refused = refused_chip,
            dot = if s.red { " <span class=red>●</span>" } else { "" },
        );
        let edges: String = s
            .edges
            .iter()
            .map(|e| {
                let refusals: String = e.events.iter().filter(|(_, n, _)| *n > 0).map(|(ev, n, why)| format!(" <span class=red>{ev} refused {n}/h — {}</span>", linked(why))).collect();
                format!("<div class=\"row small\"><span>{}{}</span><span class=dim>{}/h</span>{refusals}</div>", esc(&e.event), if e.to.is_empty() { String::new() } else { format!(" ▸ {}", esc(&e.to)) }, e.rate_1h)
            })
            .collect();
        let rework = if s.no_rework_exit {
            "<div class=\"row small red\">no exit to REWORK ●</div>"
        } else {
            ""
        };
        if s.beads.is_empty() && edges.is_empty() {
            b.push_str(&plain(&summary));
        } else {
            b.push_str(&fold(
                &format!("st-{}", s.name),
                false,
                &summary,
                &format!("{}{edges}{rework}", items(&s.beads)),
            ));
        }
    }
    let flow = v
        .flow
        .iter()
        .map(|(s, n)| format!("{} {}", esc(s), cockpit_ops::lcview::shown_opt(*n)))
        .collect::<Vec<_>>()
        .join(" → ");
    let mut more = format!(
        "<div class=\"row small dim\"><span class=t>{flow}</span><span>ready {} · held {} ({}%) · rework {}</span><span>24 h: dropped {} · superseded {} · landed all-time {}</span><span>terminal 24 h: {}</span></div>",
        v.ready, v.ready_held, v.held_pct, v.rework, cockpit_ops::lcview::shown_opt(v.dropped_24h), cockpit_ops::lcview::shown_opt(v.superseded_24h), cockpit_ops::lcview::shown_opt(v.landed_total), esc(&v.terminal)
    );
    if v.next_unknown {
        more.push_str(
            "<div class=\"row small amber\">up next: unknown — the claim view is unreadable</div>",
        );
    } else if !v.next.is_empty() {
        let cannot_tell = if v.cannot_tell > 0 {
            format!(" · cannot tell {}", v.cannot_tell)
        } else {
            String::new()
        };
        more.push_str(&format!(
            "<div class=\"row small dim\">up next · {}{cannot_tell}</div>{}",
            v.next_count,
            items(&v.next)
        ));
    }
    for l in v.pipe.iter().filter(|l| l.count > 0) {
        more.push_str(&format!(
            "<div class=\"row small dim\">{} {} · oldest {}</div>{}",
            esc(&l.state),
            l.count,
            esc(&l.oldest),
            items(&l.items)
        ));
    }
    if !v.rework_items.is_empty() {
        more.push_str(&format!(
            "<div class=\"row small amber\">rework · {}</div>{}",
            v.rework_items.len(),
            items(&v.rework_items)
        ));
    }
    b.push_str(&fold(
        "flow",
        false,
        "<span class=\"small dim\">flow · up next · oldest · rework</span>",
        &more,
    ));
    b
}

/// Whether the pass file is this round's. round-vm writes the round's name or, in its other
/// shape, the head sha; a sha can only be placed when exactly one VM round is live.
fn progress_names(p: &lcview::PassProgress, r: &RepoRound, only_vm: bool) -> bool {
    let sha = p.round.len() == 40 && p.round.bytes().all(|b| b.is_ascii_hexdigit());
    if sha {
        return only_vm && r.kind == "VM round";
    }
    r.batch == p.round || r.batch.ends_with(&format!("/{}", p.round))
}

/// One line per round with its single progress bar; members, links and staging open under it.
fn round_line(
    r: &RepoRound,
    prog: Option<&lcview::PassProgress>,
    now: i64,
    only_vm: bool,
) -> String {
    let link = format!(
        "/rounds/{}/{}",
        esc(&r.repo),
        r.batch.rsplit('/').next().map(esc).unwrap_or_default()
    ); // not a path: URL path
    if r.stale {
        return plain(&format!("<a class=id href=\"{link}\">{}</a><span class=\"badge red\">STALE</span><span class=\"small dim\">OPEN {} with no live run and no PR</span>", esc(&r.batch), esc(&r.age)));
    }
    let mine = prog.filter(|p| p.running(now) && progress_names(p, r, only_vm));
    let state = match mine {
        Some(p) if p.phase == "suites" || p.tests => {
            let el = now - p.suites_started;
            let class = if el > p.cap {
                "red"
            } else if el > 720 {
                "amber"
            } else {
                "dim"
            };
            let counted = if p.tests {
                format!(" <span class=\"small\">{}/{} tests</span>", p.done, p.total)
            } else {
                String::new()
            };
            let clock = if p.suites_started > 0 {
                format!(
                    " <span class=\"small {class}\">{} of {}m</span>",
                    dur(el.max(0)),
                    p.cap / 60
                )
            } else {
                String::new()
            };
            format!(
                "{}{counted}{clock}{}",
                progress_bar(p.done as u64, p.total as u64, !p.red.is_empty()),
                if p.red.is_empty() {
                    String::new()
                } else {
                    format!(" <span class=\"small red\">{} red</span>", p.red.len())
                }
            )
        }
        Some(p) => format!(
            "<span class=small>{} {}</span>",
            esc(&p.phase),
            dur((now - p.build_started).max(0))
        ),
        None if r.total > 0 => format!(
            "{}{}{}",
            progress_bar(r.done as u64, r.total as u64, r.red > 0),
            if r.tests {
                format!(" <span class=\"small\">{}/{} tests</span>", r.done, r.total)
            } else {
                String::new()
            },
            if r.red > 0 {
                format!(" <span class=\"small red\">{} red</span>", r.red)
            } else {
                String::new()
            }
        ),
        None => format!("<span class=small>{}</span>", esc(&r.phase)),
    };
    let summary = format!(
        "<span class=s>{}</span><span class=id>{}</span>{state}<span class=s>{}</span>",
        esc(&r.repo),
        esc(r.batch.rsplit('/').next().unwrap_or(&r.batch)),
        esc(&r.age)
    );
    let mut body = format!("<div class=\"row small\"><a class=id href=\"{link}\">{}</a><span class=dim>{} · {}</span></div>", esc(&r.batch), esc(&r.kind), esc(&r.phase));
    let mut links = Vec::new();
    if !r.pr_url.is_empty() {
        links.push(format!("<a class=id href=\"{}\">PR</a>", esc(&r.pr_url)));
    }
    if !r.run_url.is_empty() && r.red > 0 {
        links.push(format!(
            "<a class=red href=\"{}\">failing run</a>",
            esc(&r.run_url)
        ));
    }
    if !r.round_url.is_empty() {
        links.push(format!(
            "<a class=id href=\"{}\">log</a>",
            esc(&r.round_url)
        ));
    }
    if !links.is_empty() {
        body.push_str(&format!(
            "<div class=\"row small\">{}</div>",
            links.join(" · ")
        ));
    }
    if r.round.members.is_empty() {
        body.extend(
            r.members
                .iter()
                .map(|m| format!("<div class=row>{}</div>", bead(m))),
        );
    }
    for m in &r.round.members {
        body.push_str(&format!("<div class=row>{}<span class=\"small dim\">{} {}{}</span><span class=t>{}</span></div>", bead(&m.id), esc(&m.prio), esc(&m.repo), if m.ejects > 0 { format!(" · <span class=amber>ejected {}× before</span>", m.ejects) } else { String::new() }, linked(&m.title)));
    }
    if !r.round.ejected.is_empty() {
        body.push_str(&format!(
            "<div class=\"row small red\">ejected this round: {}</div>",
            r.round
                .ejected
                .iter()
                .map(|e| bead(e))
                .collect::<Vec<_>>()
                .join(" ")
        ));
    }
    for s in &r.round.staged {
        body.push_str(&format!(
            "<div class=\"row small dim\">staged behind it: {} · {} · {} members</div>",
            esc(&s.name),
            esc(&s.state),
            s.members.len()
        ));
    }
    fold(&format!("r-{}", r.batch), false, &summary, &body)
}

fn rounds(p: &Page) -> String {
    let v = p.view;
    let live = v.rounds.iter().filter(|r| !r.stale).count();
    let only_vm = v
        .rounds
        .iter()
        .filter(|r| !r.stale && r.kind == "VM round")
        .count()
        == 1;
    let mut b = format!(
        "<h2>Rounds <span class=dim>{live} live · <a href=\"/rounds\">all ›</a></span></h2>"
    );
    for r in &v.rounds {
        b.push_str(&round_line(r, v.progress.as_ref(), p.now, only_vm));
    }
    if v.rounds.is_empty() {
        match &v.round {
            Some(r) => b.push_str(&fold(
                "last-round",
                false,
                &format!("<span class=\"small dim\">last</span><span class=id>{}</span><span class=small>{}</span><span class=\"small dim\">{} · {} pass{}</span>", esc(&r.name), esc(&r.state), esc(&r.age), r.passes, if r.passes == 1 { "" } else { "es" }),
                &r.members.iter().map(|m| format!("<div class=row>{}<span class=t>{}</span></div>", bead(&m.id), linked(&m.title))).collect::<String>(),
            )),
            None => b.push_str(&plain("<span class=\"small dim\">no round or batch is running</span>")),
        }
    }
    let mut extra = String::new();
    extra.extend(v.menders.iter().map(|m| {
        format!(
            "<div class=\"row small{}\">mender · {} pass {} · {} · {}</div>",
            if m.red { " red" } else { "" },
            esc(&m.batch),
            m.pass,
            esc(&m.suite),
            esc(&m.detail)
        )
    }));
    extra.extend(v.batch.iter().map(|x| {
        format!(
            "<div class=\"row small{}\">batch · {} · {} · {}{}</div>",
            if x.red { " red" } else { "" },
            esc(&x.name),
            x.count,
            esc(&x.detail),
            if x.name == "LANDED" { all_repos(v) } else { "" }
        )
    }));
    extra.extend(v.vm_runs.iter().map(|r| {
        format!(
            "<div class=\"row small dim\">{}{}</div>",
            esc(&r.line()),
            no_repo(v)
        )
    }));
    let theirs = |subject: &str| {
        v.narrowed
            .as_deref()
            .is_some_and(|repo| cockpit_ops::narrow::elsewhere(p.snap, repo, subject))
    };
    for r in p
        .flight
        .rows
        .iter()
        .filter(|r| r.kind != "round" && !theirs(&r.subject))
    {
        let age = r
            .started
            .map_or("?".to_string(), |t| dur((p.now - t).max(0)));
        let prog = match (r.done, r.total) {
            (Some(d), Some(t)) => progress_bar(d, t, false),
            (Some(d), None) => format!("<span class=small>{d}/?</span>"),
            _ => String::new(),
        };
        let why = r.why.as_ref().map_or(String::new(), |w| {
            format!(" title=\"{}\"", esc(w).replace('"', "&quot;"))
        });
        extra.push_str(&format!("<div class=\"row small\"{why}><b>{}</b><span>{}</span><span class=dim>{} · {age}</span>{prog}</div>", esc(&r.kind), linked(&r.subject), esc(&r.detail)));
    }
    if !extra.is_empty() {
        b.push_str(&fold("rounds-more", false, &format!("<span class=\"small dim\">in flight · menders · batches · VM pool <span class=dim>({})</span></span>", esc(&p.flight.world)), &extra));
    }
    b
}

fn dwarves(p: &Page) -> String {
    let v = p.view;
    let mut b = format!("<h2>Dwarves <span class=dim>{} of {} · {} working bead{} · <a href=\"/dwarves\">detail ›</a></span>{}</h2>", crate::now::dwarves(p.snap), v.ceiling, v.working, if v.working == 1 { "" } else { "s" }, all_repos(v));
    if v.now_items.is_empty() {
        b.push_str(&plain("<span class=\"small dim\">no dwarf is live</span>"));
    }
    for i in &v.now_items {
        let name = i.who.split('@').next().unwrap_or_default();
        let id = if i.id == "?" {
            "<span class=dim>?</span>".to_string()
        } else {
            bead(&i.id)
        };
        let summary = format!(
            "<span class=s><b>{}</b> {}</span>{id}<span class=s>{}</span><span class=t>{}</span>",
            esc(name),
            esc(&i.persona),
            esc(&i.age),
            linked(&i.title)
        );
        b.push_str(&fold(&format!("a-{}", i.id), false, &summary, &item_row(i)));
    }
    b
}

/// Everything below the work in progress: one line each, counts on the line, rows on a tap.
/// Questions for the operator live here, not at the top: he cannot answer from this page.
fn below(p: &Page) -> String {
    let v = p.view;
    let mut b = String::from("<h2>More</h2>");
    // Things that are wrong come first among these lines and are red on the line.
    if !v.errors.is_empty() {
        b.push_str(&fold(
            "errors",
            true,
            &format!(
                "<span class=\"n red\">{}</span><span class=\"k red\">sources failing</span>",
                v.errors.len()
            ),
            &v.errors
                .iter()
                .map(|e| format!("<div class=\"row small red\">{}</div>", linked(e)))
                .collect::<String>(),
        ));
    }
    if !p.flight.readable || p.flight.unread() {
        b.push_str(&plain(&format!(
            "<span class=\"k red\">in flight unreadable</span><span class=\"small red\">{}</span>",
            esc(&p.flight.segment)
        )));
    }
    if !v.drift.is_empty() {
        b.push_str(&fold("drift", false, &format!("<span class=\"n red\">{}</span><span class=\"k red\">drift</span><span class=\"small dim\">ready or rework but already on {}</span>", v.drift.len(), esc(&v.base)), &v.drift.iter().map(|d| format!("<div class=row>{}</div>", linked(d))).collect::<String>()));
    }
    let mut past: Vec<(i64, &lcview::DwellRow)> = p
        .snap
        .dwell
        .iter()
        .filter_map(|d| d.p95_s.map(|q| (p.now - d.entered_at - q, d)))
        .filter(|(o, d)| {
            *o > 0
                && v.narrowed
                    .as_deref()
                    .is_none_or(|repo| !cockpit_ops::narrow::elsewhere(p.snap, repo, &d.bead_id))
        })
        .collect();
    past.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.bead_id.cmp(&b.1.bead_id)));
    if !past.is_empty() {
        let rows: String = past
            .iter()
            .map(|(_, d)| {
                let title = p.snap.meta.get(&d.bead_id).map(|m| m.title.as_str()).unwrap_or_default();
                format!("<div class=row>{}<span class=\"badge red\">{} in {} · p95 {}</span><span class=t>{}</span></div>", bead(&d.bead_id), dur(p.now - d.entered_at), esc(&d.state), dur(d.p95_s.unwrap_or(0)), linked(title))
            })
            .collect();
        b.push_str(&fold("p95", false, &format!("<span class=\"n red\">{}</span><span class=k>past p95</span><a class=\"small dim\" href=\"/stuck\">stuck ›</a>", past.len()), &rows));
    }
    if let UnitsState::Held {
        snap: u,
        age_s,
        stale,
    } = p.units
    {
        if let Some(why) = u
            .errors
            .iter()
            .find(|e| e.starts_with(units::NOT_FOLLOWING))
        {
            b.push_str(&plain(&format!("<span class=\"n dim\">?</span><span class=k>units</span><span class=\"small red\">{}</span>", esc(why))));
        }
        let mut bad: Vec<&units::Row> = u
            .rows
            .iter()
            .filter(|r| {
                r.kind != "system"
                    && matches!(r.verdict, units::Verdict::Failing | units::Verdict::Late)
            })
            .collect();
        bad.sort_by(|a, b| (a.verdict as u8, &a.unit).cmp(&(b.verdict as u8, &b.unit)));
        if !bad.is_empty() {
            let mut rows = String::new();
            if *stale {
                rows.push_str(&format!(
                    "<div class=\"row small dim\">unit history is {} old, refreshing</div>",
                    dur(*age_s)
                ));
            }
            for r in &bad {
                let why = if r.verdict == units::Verdict::Failing {
                    "failing".to_string()
                } else {
                    format!(
                        "late — last success {}",
                        r.last_success
                            .map_or("never".into(), |t| format!("{} ago", dur(u.now - t)))
                    )
                };
                rows.push_str(&format!("<div class=row><a class=id href=\"/units\">{}</a><span class=\"badge red\">{}</span></div>", esc(&r.unit), esc(&why)));
            }
            b.push_str(&fold(
                "units",
                false,
                &format!(
                    "<span class=\"n red\">{}</span><span class=k>units failing or late</span>{}",
                    bad.len(),
                    no_repo(v)
                ),
                &rows,
            ));
        }
    } else {
        b.push_str(&plain("<span class=\"n dim\">…</span><span class=k>units</span><span class=\"small dim\">unit history is loading</span>"));
    }
    for l in &v.programs.lines {
        b.push_str(&plain(&format!(
            "<span class=\"n red\">!</span><span class=k>programs</span><span class=\"small red\">{}</span>{}",
            esc(l),
            no_repo(v)
        )));
    }
    match &v.decide_error {
        Some(e) => b.push_str(&plain(&format!("<span class=\"n red\">?</span><span class=k>questions for you</span><span class=\"small red\">{}</span>", linked(e)))),
        None => {
            let rows: String = v
                .decide
                .iter()
                .map(|i| match v.narrowed {
                    Some(_) if i.repo.is_empty() => item_row(&Item {
                        repo: "[no repo]".into(),
                        ..i.clone()
                    }),
                    _ => item_row(i),
                })
                .collect();
            b.push_str(&fold("asks", v.narrowed.is_some(), &format!("<span class=n>{}</span><span class=k>questions for you</span><span class=\"small dim\">answer in chat or mail</span>", v.decide.len()), &rows))
        }
    }
    let epics: String = v
        .epics
        .iter()
        .map(|e| {
            let total = (e.landed + e.certified + e.rework + e.building + e.waiting).max(0) as u64;
            let holds: String = e.holds.iter().map(|h| format!(" · <span class=amber>held {}: {}</span>", esc(&h.label), h.n)).collect();
            format!("<div class=row><span class=t><b>{}</b> <span class=dim>{}</span></span>{}<span class=\"small dim\">{} certified · {} rework · {} building · {} waiting{holds}</span></div>", esc(&e.epic), esc(&e.repo), progress_bar(e.landed as u64, total, false), e.certified, e.rework, e.building, e.waiting)
        })
        .collect();
    b.push_str(&fold(
        "more › epics",
        false,
        &format!(
            "<span class=n>{}</span><span class=k>epics</span>",
            v.epics.len()
        ),
        &epics,
    ));
    b.push_str(&fold(
        "more › blocked",
        false,
        &format!(
            "<span class=n>{}</span><span class=k>blocked</span>",
            v.blocked.len()
        ),
        &items(&v.blocked),
    ));
    let refused_n: i64 = v.refused.iter().map(|r| r.n).sum();
    let refused: String = v.refused.iter().map(|r| format!("<div class=\"row small{}\"><span>{} <b>{}</b></span><span class=dim>{}</span></div>", if r.red { " red" } else { "" }, esc(&r.what), r.n, esc(&r.why))).collect();
    let refused_red = v.refused.iter().any(|r| r.red);
    b.push_str(&fold(
        "more › refused",
        false,
        &format!(
            "<span class=\"n{}\">{refused_n}</span><span class=k>refused (1 h)</span>{}",
            if refused_red { " red" } else { "" },
            all_repos(v)
        ),
        &refused,
    ));
    let holds: String = v.holds.iter().map(|h| format!("<div class=row><b class=\"{}\">{}</b> {}<span class=\"t small dim\">{}</span></div>", if h.kind == "poison" { "red" } else { "amber" }, esc(&h.kind), h.count, h.top.iter().map(|(n, r)| format!("{n}× {}", linked(r))).collect::<Vec<_>>().join(" · "))).collect();
    b.push_str(&fold(
        "more › holds",
        false,
        &format!(
            "<span class=n>{}</span><span class=k>holds</span>",
            v.holds.iter().map(|h| h.count).sum::<usize>()
        ),
        &holds,
    ));
    b.push_str(&fold(
        "more › recent",
        false,
        &format!(
            "<span class=n>{}</span><span class=k>recent</span>",
            v.recent.len()
        ),
        &items(&v.recent),
    ));
    b.push_str(&format!("<div class=\"line small dim\">snapshot {} · <a href=\"/api/lifecycle\">raw JSON</a> · <a href=\"/api/ops\">ops JSON</a></div>", esc(&v.clock)));
    b
}

pub fn main_html(p: &Page) -> String {
    format!(
        "{}{}{}{}{}{}",
        capacity(p.view),
        repositories(p.view),
        pipeline(p),
        rounds(p),
        dwarves(p),
        below(p)
    )
}

pub const TABS: [(&str, &str); 5] = [
    ("overview", "Overview"),
    ("rounds", "Rounds"),
    ("dwarves", "Dwarves"),
    ("stuck", "Stuck"),
    ("units", "Units"),
];

fn tabs(active: &str) -> String {
    let href = |k: &str| {
        if k == "overview" {
            format!("{BASE}/")
        } else {
            format!("/{k}")
        }
    };
    let mut t = String::from("<nav class=tabs>");
    for (k, label) in TABS {
        t.push_str(&format!(
            "<a href=\"{}\"{}>{label}</a>",
            href(k),
            if k == active {
                " class=on aria-current=page"
            } else {
                ""
            }
        ));
    }
    t.push_str("</nav>");
    t
}

pub fn page(p: &Page) -> String {
    format!(
        "<!doctype html><html lang=en><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\"><meta name=color-scheme content=dark><title>Spira</title><style>{CSS}</style><body>{}{}<main id=main>{}</main><script>{JS}</script></body></html>",
        header(p),
        tabs("overview"),
        main_html(p),
    )
}

pub fn fragment(p: &Page) -> String {
    serde_json::json!({ "head": header(p), "main": main_html(p) }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_id(t5fsnwp)]
    #[test]
    fn the_blockers_on_a_state_line_are_whole_ids_that_open() {
        let html = linked("claimable 0 · blocked 1 ← sp-gjvkg1");
        assert!(
            html.contains("<a class=id href=\"/beads/sp-gjvkg1\">sp-gjvkg1</a>"),
            "{html}"
        );
    }

    fn drawn(programs: Result<&str, &str>) -> String {
        drawn_from(Snapshot::default(), programs)
    }

    fn drawn_from(mut snap: Snapshot, programs: Result<&str, &str>) -> String {
        match lcview::stopped_programs(programs.map(String::from).map_err(String::from)) {
            Ok(p) => snap.programs_stopped.extend(p),
            Err(e) => snap.programs_error = Some(e),
        }
        let view = lcview::view(&snap);
        let flight =
            Flight::from_snapshot(&cockpit_ops::health::model::Snapshot::parse(""), None, 60);
        let page = Page {
            snap: &snap,
            view: &view,
            flight: &flight,
            units: &UnitsState::Pending,
            now: 0,
            age_s: 0,
        };
        main_html(&page)
    }

    #[test_id(tw4h6js)]
    #[test]
    fn a_filling_landed_list_is_one_quiet_line_in_the_overview_and_no_failing_source() {
        let snap = Snapshot {
            repos: vec!["alpha".into()],
            landed_filling: Some("the landed list is filling: read 5 of 9 revisions".into()),
            ..Default::default()
        };
        let view = cockpit_ops::narrow::view_of(&snap, None);
        let flight =
            Flight::from_snapshot(&cockpit_ops::health::model::Snapshot::parse(""), None, 60);
        let html = page(&Page {
            snap: &snap,
            view: &view,
            flight: &flight,
            units: &UnitsState::Pending,
            now: 0,
            age_s: 0,
        });
        assert_eq!(
            html.matches("the landed list is filling: read 5 of 9")
                .count(),
            1,
            "{html}"
        );
        assert!(!html.contains("ops_landed failed"), "{html}");
        assert!(!html.contains("sources failing"), "{html}");
    }

    // covers: UC-cockpit-observability-54
    #[test_id(t8dgyje)]
    #[test]
    fn a_narrowed_overview_names_its_repository_and_keeps_the_table_and_the_way_back() {
        let snap = Snapshot {
            repos: vec!["alpha".into(), "beta".into()],
            rows_unread: true,
            ..Default::default()
        };
        let view = cockpit_ops::narrow::view_of(&snap, Some("alpha"));
        let flight =
            Flight::from_snapshot(&cockpit_ops::health::model::Snapshot::parse(""), None, 60);
        let html = page(&Page {
            snap: &snap,
            view: &view,
            flight: &flight,
            units: &UnitsState::Pending,
            now: 0,
            age_s: 0,
        });
        assert!(html.contains("ONLY alpha"), "{html}");
        assert!(html.contains("<a href=/waiting"), "{html}");
        assert!(html.contains("href=\"/\">show all repos"), "{html}");
        assert!(html.contains("href=\"/?repo=beta\""), "{html}");
        assert!(
            html.contains("<details data-k=\"repos\"><summary"),
            "{html}"
        );
        assert!(html.contains("totals not read"), "{html}");
        assert_eq!(
            html.matches("spira-lc ops-view ops_landed failed").count(),
            1,
            "{html}"
        );
        assert!(!html.contains("<td>"), "{html}");
    }

    // covers: UC-cockpit-observability-54
    #[test_id(tn5r8kd)]
    #[test]
    fn the_folded_repositories_header_carries_totals_and_the_idle_ones_sit_behind_one_row() {
        let row = |repo: &str| cockpit_ops::lcview::Row {
            id: "sp-a".into(),
            repo: repo.into(),
            state: "READY".into(),
            ..Default::default()
        };
        let snap = Snapshot {
            repos: vec!["alpha".into(), "beta".into()],
            rows: vec![row("alpha")],
            landings: Some(Vec::new()),
            ..Default::default()
        };
        let html = repositories(&lcview::view(&snap));
        let (head, body) = html.split_once("</summary>").unwrap();
        assert!(head.contains("<b>1</b> to build"), "{html}");
        let (busy, idle) = body.split_once("1 more with nothing open").unwrap();
        assert!(busy.contains("?repo=alpha") && !busy.contains("?repo=beta"));
        assert!(idle.contains("?repo=beta"), "{html}");
    }

    const STOPPED: &str = r#"[{"name":"worker-git","kind":"worker","state":"stopped","how":"exit status: 3","since":1000},{"name":"source-net","kind":"source","state":"running"}]"#;

    #[test_id(tq6vwwp)]
    #[test]
    fn the_capacity_group_sits_above_repositories_folds_closed_and_omits_repeated_kind() {
        let now: i64 = 1_000_000;
        let window = |pct: i64| serde_json::json!({"pct": pct, "resets_at": now + 8_970 * 60});
        let none = serde_json::json!({"pct": null, "resets_at": null});
        let mut snap = serde_json::to_value(Snapshot::default()).unwrap();
        snap["now"] = serde_json::json!(now);
        snap["repos"] = serde_json::json!(["alpha"]);
        snap["accounts"] = serde_json::json!([
            {"name": "builder", "kind": "Claude", "five_hour": none, "seven_day": window(22),
             "full": {"At": now + 18 * 3600 + 5 * 60}, "observed_at": now - 180,
             "costs": "a session uses 1.2% of week"},
            {"name": "builder2", "kind": "Claude", "five_hour": none, "seven_day": window(23),
             "full": "Unknown", "observed_at": now - 960},
            {"name": "agy-home", "kind": "Gemini", "five_hour": none, "seven_day": none,
             "full": "Unknown", "observed_at": null, "no_usage": true},
            {"name": "new-home", "kind": "later", "five_hour": none, "seven_day": none,
             "full": "Unknown", "observed_at": null},
            {"name": "broken", "kind": "later", "five_hour": none, "seven_day": none,
             "full": "Unknown", "observed_at": null, "failed": true},
            {"name": "gone", "kind": "Claude", "five_hour": none, "seven_day": window(100),
             "full": "Full", "observed_at": now, "out": true},
        ]);
        let snap: Snapshot = serde_json::from_value(snap).unwrap();
        let view = lcview::view(&snap);
        let flight =
            Flight::from_snapshot(&cockpit_ops::health::model::Snapshot::parse(""), None, 60);
        let p = Page {
            snap: &snap,
            view: &view,
            flight: &flight,
            units: &UnitsState::Pending,
            now,
            age_s: 0,
        };
        let head = header(&p);
        assert!(
            !head.contains("capacity\"") && !head.contains("class=week"),
            "capacity moved out of header: {head}"
        );
        let html = main_html(&p);
        let cap_at = html
            .find("<details data-k=\"capacity\"><summary class=line>")
            .unwrap();
        let repos_at = html
            .find("<details data-k=\"repos\"><summary class=line>")
            .unwrap();
        assert!(cap_at < repos_at, "capacity sits above repositories");
        let (cap_summary, cap_body) = html[cap_at..repos_at].split_once("</summary>").unwrap();
        for want in [
            "tightest Claude builder2 <span class=green>77% left</span>",
            "<span class=\"badge red\">1 out</span>",
        ] {
            assert!(cap_summary.contains(want), "{want}: {cap_summary}");
        }
        for want in [
            "<details data-k=\"capacity/Claude\" open>",
            "<details data-k=\"capacity/Gemini\" open>",
            "<span class=cap-name>builder</span>",
            "<span class=cap-name>builder2</span>",
            "<span class=cap-name>agy-home</span>",
            "78% left",
            "77% left",
            "full in 18h",
            "a session uses 1.2% of week",
            "16m ago",
            "reports no usage",
            "usage not read yet",
            "last usage read failed",
            "OUT of rotation",
        ] {
            assert!(cap_body.contains(want), "{want}: {cap_body}");
        }
        for forbid in [
            "Claude builder",
            "Gemini agy-home",
            "full in ~",
            "full in ?",
            "18h5m",
            "3m ago",
        ] {
            assert!(
                !cap_body.contains(forbid),
                "unexpected {forbid}: {cap_body}"
            );
        }
        // Single kind has no kind heading and keeps the kind on each row.
        let mut single = serde_json::to_value(Snapshot::default()).unwrap();
        single["now"] = serde_json::json!(now);
        single["accounts"] = serde_json::json!([
            {"name": "builder", "kind": "Claude", "five_hour": none, "seven_day": window(23),
             "full": "Unknown", "observed_at": now}
        ]);
        let single_html = capacity(&lcview::view(&serde_json::from_value(single).unwrap()));
        assert!(
            !single_html.contains("capacity/Claude")
                && single_html.contains("<span class=cap-name>Claude builder</span>"),
            "{single_html}"
        );
        // Unread sign-in list keeps "?".
        let unread_html = capacity(&lcview::view(&Snapshot::default()));
        assert!(
            unread_html.contains(">?</span><span class=k>capacity</span>")
                && unread_html.contains("sign-in list unread"),
            "{unread_html}"
        );
    }

    #[test_id(tusd3bw)]
    #[test]
    fn the_overview_names_a_stopped_program_adds_no_line_when_all_run_and_says_unknown_when_unread()
    {
        let stopped = drawn(Ok(STOPPED));
        assert!(stopped.contains("worker-git stopped"), "{stopped}");
        assert!(!stopped.contains("source-net"));
        assert!(!drawn(Ok("[]")).contains("<span class=k>programs</span>"));
        assert!(drawn(Err("no answer")).contains("programs unknown"));
    }

    #[test_id(tbrk7lm)]
    #[test]
    fn the_overview_names_a_stopped_broker_as_a_stopped_program() {
        use runtime::units::{ScriptedUnits, UnitDetail, UnitState};
        let units = ScriptedUnits::new(std::sync::Arc::new(runtime::ports::VirtualClock::new(0)));
        units.install_detail(UnitDetail {
            name: "spira-broker-beta.service".into(),
            state: UnitState::Failed,
            active_state: Some("failed".into()),
            sub_state: Some("failed".into()),
            ..Default::default()
        });
        let mut snap = Snapshot::default();
        cockpit_ops::lcgather::gather_broker(Some(&units), Ok("beta".into()), &mut snap);
        let html = drawn_from(snap, Ok("[]"));
        assert!(
            html.contains("service broker stopped: failed (failed)"),
            "{html}"
        );
    }
}
