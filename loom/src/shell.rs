//! The layout the detail pages share: top bar, the same sections as the overview, one stylesheet.

use crate::stuck::esc;

pub const SECTIONS: [(&str, &str, &str); 8] = [
    ("overview", "Overview", "/"),
    ("waiting", "Questions", "/waiting"), // not a path: route URL
    ("dwarves", "Dwarves", "/dwarves"),   // not a path: route URL
    ("goodput", "Goodput", "/goodput"),   // not a path: route URL
    ("rounds", "Rounds", "/rounds"),      // not a path: route URL
    ("stuck", "Stuck", "/stuck"),         // not a path: route URL
    ("units", "Units", "/units"),         // not a path: route URL
    ("factory", "Factory", "/factory"),   // not a path: route URL
];

const BAR_SLOT: &str = "<!--lm-bar-->";
const COUNT_SLOT: &str = "<!--lm-open-->";

const PAGE_CSS: &str = "main{padding:.2rem .8rem}h2{font-size:.95rem;margin:.9rem 0 .3rem}.card{display:block;padding:.5rem .6rem;margin:.3rem 0;background:#161b22;border:1px solid #1d232b;border-radius:4px;overflow-wrap:anywhere}\
body{margin:0;font:14px/1.35 system-ui,sans-serif;background:#10141a;color:#d8dee9}\
header{padding:.6rem .8rem;border-bottom:1px solid #2a323d}\
h1{font-size:1rem;margin:0}.dim{color:#7d8896}a{color:inherit;text-decoration:none}\
.row{display:block;padding:.5rem .8rem;border-bottom:1px solid #1d232b}.row.stuck{background:#1e1416}\
.head{display:flex;gap:.5rem;align-items:baseline;flex-wrap:wrap}.id{font-weight:600}.t{flex:1 1 12rem;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}\
.bar{position:relative;height:16px;margin-top:.3rem;background:#161b22;border-radius:3px}\
.seg{position:absolute;top:0;bottom:0;border-radius:2px;box-sizing:border-box;min-width:3px}\
.seg.over{outline:2px solid #ff4d4f;outline-offset:-1px;z-index:1}\
.s-OPEN{background:#4a5568}.s-READY{background:#3b82c4}.s-WORKING{background:#3aa57a}.s-SUBMITTED{background:#8b6fd0}\
.s-CERTIFIED{background:#d6a032}.s-IN_DELIVERY{background:#d9772b}.s-REWORK{background:#c25a8a}.s-LANDED{background:#2f6f4f}\
.badge{font-size:.75rem;padding:0 .35rem;border-radius:3px;background:#2a323d}.red{color:#ff6b6d}.badge.red{background:#4a1f21}\
table{border-collapse:collapse;width:100%}td{padding:.3rem .5rem;border-bottom:1px solid #1d232b;vertical-align:top;word-break:break-word}\
tr.refused td{color:#ff6b6d}.legend{display:flex;gap:.6rem;flex-wrap:wrap;padding:.4rem .8rem;font-size:.75rem}.legend i{display:inline-block;width:.7rem;height:.7rem;margin-right:.25rem;border-radius:2px}";

pub(crate) const NAV_CSS: &str = ".lm-top{position:sticky;top:0;z-index:5;display:flex;flex-wrap:wrap;gap:.2rem .8rem;align-items:baseline;padding:.4rem .8rem;background:#0b0e13;border-bottom:1px solid #2a323d;font:13px/1.35 system-ui,sans-serif;color:#d8dee9;overflow-wrap:anywhere}\
.lm-top b{letter-spacing:.08em}.lm-top .lm-bad{color:#ff6b6d}.lm-top .lm-dim{color:#7d8896}\
.lm-tabs{display:flex;flex-wrap:wrap;gap:.2rem;background:#0b0e13;font:14px/1.2 system-ui,sans-serif;padding:0 .8rem;border-bottom:1px solid #2a323d}\
.lm-tabs a{padding:.5rem .9rem;color:#9aa5b1;text-decoration:none;border-bottom:2px solid transparent}\
.lm-tabs a.on{color:#d8dee9;border-bottom-color:#3b82c4}\
@media(max-width:639px){body{overflow-x:hidden;padding-bottom:5.8rem}\
.lm-tabs{display:grid;grid-template-columns:repeat(4,1fr);gap:0;position:fixed;left:0;right:0;bottom:0;z-index:6;padding:0;border-top:1px solid #2a323d;border-bottom:0}\
.lm-tabs a{min-width:0;text-align:center;padding:.8rem .1rem;font-size:.8rem;border-bottom:0;border-top:2px solid transparent}\
.lm-tabs a.on{border-top-color:#3b82c4}}";

/// What the top bar says. Every field is read from the lifecycle snapshot the cockpit pane writes.
#[derive(Debug, Clone, Default)]
pub struct Bar {
    pub release: String,
    pub world: String,
    pub dwarves: Option<(usize, usize)>,
    /// Questions waiting on the operator; `None` when that cannot be read.
    pub waiting: Option<usize>,
    pub age_s: Option<i64>,
}

fn count(n: Option<usize>) -> String {
    n.map_or("?".to_string(), |n| n.to_string())
}

/// The tab bar every page shows; `open` is the number of questions waiting.
pub fn tabs(active: &str, open: Option<usize>) -> String {
    tabs_with(active, &count(open))
}

fn tabs_with(active: &str, open: &str) -> String {
    let mut t = String::from("<nav class=lm-tabs>");
    for (key, label, href) in SECTIONS {
        let n = if key == "waiting" {
            format!(" {open}")
        } else {
            String::new()
        };
        t.push_str(&format!(
            "<a href=\"{href}\"{}>{label}{n}</a>",
            if key == active {
                " class=on aria-current=page"
            } else {
                ""
            }
        ));
    }
    t.push_str("</nav>");
    t
}

pub fn waiting_link(n: Option<usize>) -> String {
    let n = count(n);
    format!("<a href=/waiting style=\"text-decoration:underline\">waiting on you {n}</a>")
}

pub fn bar_html(b: &Bar) -> String {
    let dash = |s: &str| {
        if s.is_empty() {
            "?".to_string()
        } else {
            esc(s)
        }
    };
    let dwarves = b
        .dwarves
        .map_or("?".to_string(), |(n, cap)| format!("{n}/{cap}"));
    let age = match b.age_s {
        Some(a) if a > crate::LIFECYCLE_STALE_S => {
            format!("<span class=lm-bad>stale {}</span>", crate::stuck::dur(a))
        }
        Some(a) => format!("{} ago", crate::stuck::dur(a)),
        None => "<span class=lm-bad>no snapshot</span>".to_string(),
    };
    format!(
        "<div class=lm-top><b>SPIRA</b><span>{}</span><span>world {}</span><span>dwarves {dwarves}</span>{}<span class=lm-dim>refreshed {age}</span></div>",
        dash(&b.release),
        dash(&b.world),
        waiting_link(b.waiting),
    )
}

/// A full page: the bar slot, the tabs, then `body`. Fill the slot with `with_bar`. A
/// `refresh_s` of 0 never reloads.
pub fn shell(active: &str, title: &str, refresh_s: u32, body: &str) -> String {
    let refresh = match refresh_s {
        0 => String::new(),
        s => format!("<meta http-equiv=refresh content={s}>"),
    };
    format!(
        "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width,initial-scale=1\">{refresh}<title>{} · Loom</title><style>{PAGE_CSS}{NAV_CSS}</style><body>{BAR_SLOT}{}{body}</body>",
        esc(title),
        tabs_with(active, COUNT_SLOT),
    )
}

pub fn with_bar(html: &str, bar: &Bar) -> String {
    html.replacen(COUNT_SLOT, &count(bar.waiting), 1)
        .replacen(BAR_SLOT, &bar_html(bar), 1)
}

/// A page rendered elsewhere (the lifecycle view) put inside the shell: bar and tabs after its `<body>`.
pub fn wrap_foreign(html: &str, active: &str, bar: &Bar) -> String {
    let head = format!(
        "<style>{NAV_CSS}</style>{}{}",
        bar_html(bar),
        tabs(active, bar.waiting)
    );
    match html.find("<body>") {
        Some(i) => format!("{}<body>{head}{}", &html[..i], &html[i + 6..]),
        None => format!("{head}{html}"),
    }
}
