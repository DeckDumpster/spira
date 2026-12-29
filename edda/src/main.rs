//! `edda <from> <to> [--about X] [--json]` and `edda --why <entry> [--json]`; see README.md.

use edda::entry::{words, Entry};
use edda::order::{counts, Elsewhere, Graph};
use edda::point::{point, Point};
use edda::store::{self, Audit};
use edda::{askers, entry, git, redact, render, saga_source, scheduler, why};
use jiff::{tz::TimeZone, Timestamp};
use serde_json::{json, Value};
use spira_config::repos::Registry;
use spira_otel::vlogs::Logs;
use spira_store::lc_call::LcClient;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage: edda <from> <to> [--about <id>] [--json]
       edda --why <entry> [--json]
A point is a store change number or a time: `2030-01-02 09:00`, `09:00` (today), or with an offset.";

/// How far before the first point the store is read to say what was live then.
const LIVE_LOOKBACK_SECS: u64 = 86_400;
const NOT_READ: &[&str] = &[
    "gates",
    "rounds' test logs",
    "releases",
    "GitHub deliveries beyond what the scheduler kept",
    "Dolt (titles, notes, priority)",
    "session logs",
    "the dwarf ledger",
    "mail",
    "the lifecycle transition log",
    "suspensions",
    "configuration changes",
];

#[derive(Debug)]
enum Ask {
    Between {
        from: String,
        to: String,
        about: Option<String>,
    },
    Why(String),
}

fn parse(args: &[String]) -> Option<(Ask, bool)> {
    let (mut about, mut why, mut json, mut points) = (None, None, false, Vec::new());
    let mut args = args.iter();
    while let Some(a) = args.next() {
        match a.as_str() {
            "--about" => about = Some(args.next()?.clone()),
            "--why" => why = Some(args.next()?.clone()),
            "--json" => json = true,
            a if a.starts_with("--") => return None,
            a => points.push(a.to_string()),
        }
    }
    match (why, points.as_slice()) {
        (Some(id), []) if about.is_none() => Some((Ask::Why(id), json)),
        (None, [from, to]) => Some((
            Ask::Between {
                from: from.clone(),
                to: to.clone(),
                about,
            },
            json,
        )),
        _ => None,
    }
}

struct World {
    lc: LcClient,
    logs: Result<Logs, String>,
    run: Result<PathBuf, String>,
    mark: String,
    repos: Vec<(String, PathBuf)>,
    tz: TimeZone,
}

impl World {
    fn new() -> Result<World, String> {
        let cfg = spira_config::process::cfg;
        let home = spira_config::resolve::locate_home_for_process()?;
        let registry = Registry::from_env(std::env::vars().collect(), &home);
        let repos = registry
            .all()
            .into_iter()
            .filter_map(|name| Some((name.clone(), PathBuf::from(registry.root(&name)?))))
            .filter(|(_, root)| root.join(".git").exists())
            .collect();
        Ok(World {
            lc: LcClient::configured()?,
            logs: cfg("SPIRA_VICTORIALOGS_URL")
                .and_then(|u| Logs::new(&u).map_err(|e| e.to_string())),
            run: cfg("SPIRA_RUN").map(PathBuf::from),
            mark: cfg("SPIRA_TRACE_MARK").unwrap_or_default(),
            repos,
            tz: TimeZone::system(),
        })
    }

    fn lc(&self) -> impl Fn(&[&str]) -> Result<String, String> + '_ {
        |argv| self.lc.answer(argv).map_err(|e| e.to_string())
    }

    fn sagas(&self) -> Result<Vec<(String, PathBuf)>, String> {
        let run = self.run.clone()?;
        let dir = std::fs::read_dir(&run).map_err(|e| format!("{}: {e}", run.display()))?;
        let mut out: Vec<(String, PathBuf)> = dir
            .filter_map(Result::ok)
            .map(|f| f.path())
            .filter(|p| p.extension().is_some_and(|x| x == "saga"))
            .filter_map(|p| Some((p.file_stem()?.to_str()?.to_string(), p)))
            .collect();
        out.extend(spira_config::history::sagas(&run).map_err(|e| format!("history: {e}"))?);
        out.sort();
        Ok(out)
    }

    fn asks(&self) -> Result<Vec<PathBuf>, String> {
        let run = self.run.clone()?;
        let dir = std::fs::read_dir(&run).map_err(|e| format!("{}: {e}", run.display()))?;
        let mut out: Vec<PathBuf> = dir
            .filter_map(Result::ok)
            .map(|f| f.path())
            .filter(|p| {
                p.extension()
                    .is_some_and(|x| x == spira_store::askers::EXTENSION)
            })
            .collect();
        out.sort();
        Ok(out)
    }

    fn saga(&self, item: &str, path: &Path) -> Result<Vec<Entry>, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        saga_source::entries(item, &bytes, &self.mark)
    }
}

fn rfc3339(secs: u64) -> String {
    Timestamp::from_second(i64::try_from(secs).unwrap_or(i64::MAX))
        .map(|t| t.to_string())
        .unwrap_or_default()
}

fn newest(entries: &[Entry], source: &str) -> Option<u64> {
    let mine = entries.iter().filter(|e| e.writer.starts_with(source));
    mine.filter_map(|e| e.at).max()
}

/// Everything read for one edda, before the order leaves anything out.
struct Read {
    entries: Vec<Entry>,
    /// Causes a source holds that were not read into the edda.
    elsewhere: Elsewhere,
    sources: Vec<String>,
    /// Set when the causes were not all followed, so the count of those missing is not whole.
    stopped: Option<String>,
}

fn read(w: &World, audits: &[Audit], start: u64, end: u64, about: Option<&str>) -> Read {
    let mut entries = store::entries(audits);
    let asked = askers::requests(audits.iter().filter_map(|a| a.because.clone()));
    let known: HashSet<String> = audits
        .iter()
        .map(|a| a.lc_key.clone())
        .chain(about.map(str::to_string))
        .collect();
    let mut elsewhere = Elsewhere::default();
    let mut sources = Vec::new();
    let mut stopped = None;
    let until =
        |entries: &[Entry], source: &str| render::clock(newest(entries, source), &w.tz, "%F %T");

    let scheduled = w.logs.as_ref().map_err(String::clone).and_then(|logs| {
        let mut records = scheduler::span(logs, &rfc3339(start), &rfc3339(end + 1))?;
        let inside = records
            .iter()
            .filter(|r| r.message != "turn.committed")
            .count();
        let lost = scheduler::lost(&records);
        let closed = scheduler::close(logs, &mut records, &asked);
        let turns = scheduler::turns(logs, &records, (&rfc3339(start), start), end);
        Ok((records, inside, closed, lost, turns))
    });
    match scheduled {
        Ok((records, inside, closed, lost, turns)) => {
            let turns = match turns {
                Ok(t) => {
                    for w in &t.unheard {
                        sources.push(format!(
                            "scheduler: writer {w} has no turn.committed record in the read: its turns are unknown"
                        ));
                    }
                    Some(t)
                }
                Err(e) => {
                    sources.push(format!(
                        "scheduler: whether turns committed COULD NOT BE READ: {e}"
                    ));
                    None
                }
            };
            for (writer, n) in lost {
                sources.push(format!(
                    "scheduler: writer {writer} lost {n} entries: its numbers skip them"
                ));
            }
            let found: Vec<Entry> = records
                .iter()
                .filter_map(|r| scheduler::entry(r, &known, turns.as_ref()))
                .collect();
            let n = found.len();
            entries.extend(found);
            sources.push(format!(
                "scheduler: {inside} events of the span and {} followed as causes or answers, newest {}",
                n.saturating_sub(inside),
                until(&entries, "sched:")
            ));
            if let Err(e) = closed {
                sources.push(format!("scheduler: causes not all followed: {e}"));
                stopped = Some(e);
            }
        }
        Err(e) => sources.push(format!("scheduler: COULD NOT READ: {e}")),
    }

    let mut effects = std::collections::HashMap::new();
    match w.asks() {
        Ok(files) => {
            let (mut read, mut kept) = (0, 0);
            for path in files {
                let touched = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
                if touched.is_some_and(|t| t.as_secs() < start) {
                    continue;
                }
                let text = match std::fs::read_to_string(&path) {
                    Ok(t) => t,
                    Err(e) => {
                        sources.push(format!("asks: COULD NOT READ: {}: {e}", path.display()));
                        continue;
                    }
                };
                read += 1;
                let found = askers::read(&text);
                effects.extend(found.effects);
                for e in found.entries {
                    if e.at.is_none_or(|ms| (start..=end).contains(&(ms / 1000))) {
                        kept += 1;
                        entries.push(e);
                    } else {
                        if e.class == entry::Class::Answered {
                            elsewhere.answered.extend(e.because);
                        }
                        elsewhere.ids.insert(e.id);
                    }
                }
            }
            sources.push(format!(
                "asks: {kept} entries of the span from {read} files, newest {}",
                until(&entries, "work:")
            ));
        }
        Err(e) => sources.push(format!("asks: COULD NOT READ: {e}")),
    }
    askers::answer_effects(&mut entries, &effects);

    match w.sagas() {
        Ok(files) => {
            let (mut read, mut kept) = (0, 0);
            for (item, path) in files {
                let touched = std::fs::metadata(&path)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok());
                if touched.is_some_and(|t| t.as_secs() < start) {
                    continue;
                }
                match w.saga(&item, &path) {
                    Ok(all) => {
                        read += 1;
                        for e in all {
                            let inside =
                                e.at.is_some_and(|ms| (start..=end).contains(&(ms / 1000)));
                            if inside {
                                kept += 1;
                                entries.push(e);
                            } else {
                                if e.class == entry::Class::Answered {
                                    elsewhere.answered.extend(e.because);
                                }
                                elsewhere.ids.insert(e.id);
                            }
                        }
                    }
                    Err(e) => sources.push(format!("sagas: COULD NOT READ: {e}")),
                }
            }
            sources.push(format!(
                "sagas: {kept} entries of the span from {read} files, newest {} (signs of life left out)",
                until(&entries, "saga:")
            ));
        }
        Err(e) => sources.push(format!("sagas: COULD NOT READ: {e}")),
    }

    let since = format!("--since-as-filter=@{start}");
    let before = format!("--until=@{end}");
    for (repo, root) in &w.repos {
        match git::log(root, repo, &["--all", &since, &before]) {
            Ok(log) => {
                let found = git::entries(repo, &log, &known);
                if found.is_empty() {
                    sources.push(format!("git {repo}: no commits in the span"));
                    continue;
                }
                let newest = render::clock(found.iter().filter_map(|e| e.at).max(), &w.tz, "%F %T");
                sources.push(format!(
                    "git {repo}: {} commits, newest {newest}",
                    found.len()
                ));
                entries.extend(found);
            }
            Err(e) => sources.push(format!("git {repo}: COULD NOT READ: {e}")),
        }
    }
    // A parent outside the span is in git all the same.
    let read: HashSet<&str> = entries.iter().map(|e| e.id.as_str()).collect();
    let parents = entries
        .iter()
        .filter(|e| e.writer.starts_with("git:"))
        .flat_map(|e| &e.because)
        .filter(|c| !read.contains(c.as_str()))
        .cloned()
        .collect::<Vec<_>>();
    elsewhere.ids.extend(parents);
    Read {
        entries,
        elsewhere,
        sources,
        stopped,
    }
}

fn is_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What the store's entries say of commits, against what the repositories hold now.
fn compare_git(w: &World, entries: &[Entry], keep: &[bool]) -> String {
    let mut named: Vec<String> = entries
        .iter()
        .zip(keep)
        .filter(|(e, k)| **k && e.writer == "store")
        .flat_map(|(e, _)| e.about.iter().filter(|a| is_sha(a)).cloned())
        .collect();
    named.sort();
    named.dedup();
    let total = named.len();
    for (repo, root) in &w.repos {
        if named.is_empty() {
            break;
        }
        match git::absent(root, &named) {
            Ok(absent) => named = absent,
            Err(e) => return format!("git against the store: COULD NOT TELL: {repo}: {e}"),
        }
    }
    format!(
        "git against the store: {total} commit ids named, {} held by no registered repository now; GitHub and the titles and notes store were not compared",
        named.len()
    )
}

fn between(
    w: &World,
    from: &str,
    to: &str,
    about: Option<&str>,
    json: bool,
) -> Result<String, String> {
    let lc = w.lc();
    let today = Timestamp::now().to_zoned(w.tz.clone()).date();
    let (from_point, to_point) = (point(from, &w.tz, today)?, point(to, &w.tz, today)?);
    let head = store::head(&lc)?;
    let first = match from_point {
        Point::Change(n) => n,
        Point::Time(t) => {
            store::first_at(&lc, t)?
                .ok_or_else(|| format!("the store has no change at or after {from}"))?
                .seq
        }
    };
    let last = match to_point {
        Point::Change(n) => n,
        Point::Time(t) => store::first_at(&lc, t)?.map_or(head, |a| a.seq),
    };
    if first > last {
        return Err(format!(
            "{from} opens at store change {first}, after {to} at {last}"
        ));
    }
    let audits = store::audits(&lc, first, last)?;
    let span_of = |p: &Point, change: Option<&Audit>| match p {
        Point::Time(t) => Some(*t),
        Point::Change(_) => change.map(|a| a.at),
    };
    let start = span_of(&from_point, audits.first());
    let end = span_of(&to_point, audits.last());
    let (Some(start), Some(end)) = (start, end) else {
        return Err(format!(
            "no store change from {first} to {last} to take the span from"
        ));
    };
    let end = end.max(audits.last().map_or(end, |a| a.at));

    let mut r = read(w, &audits, start, end, about);
    let live = match store::first_at(&lc, start.saturating_sub(LIVE_LOOKBACK_SECS))? {
        Some(a) if a.seq < first => store::live(&store::audits(&lc, a.seq, first - 1)?),
        _ => store::Live::default(),
    };

    let graph = Graph::build(&r.entries);
    let mut keep = graph.between(&r.entries, first, last);
    if let Some(x) = about {
        let rounds = store::rounds_of(&r.entries, x);
        let concerned = entry::concerning(&r.entries, x, &rounds);
        for (k, c) in keep.iter_mut().zip(concerned) {
            *k &= c;
        }
    }
    // A cause missing anywhere up a shown entry's chain is missing from its story.
    let shown: Vec<usize> = (0..r.entries.len()).filter(|&i| keep[i]).collect();
    let missing = counts(&r.entries, &keep, &graph.causes(&shown), &r.elsewhere);
    let comparison = compare_git(w, &r.entries, &keep);
    r.entries.iter_mut().for_each(|e| {
        redact::value(&mut e.what);
        e.who = redact::text(&e.who);
    });
    let folded = if json || about.is_some() {
        Vec::new()
    } else {
        render::fold(&r.entries, &mut keep, &w.tz)
    };
    let line = graph.line(&r.entries);
    let links = graph.among(&r.entries, &keep);
    let threads = render::threads(&r.entries, &line, &keep, &links);
    let cycles: Vec<Vec<usize>> = graph
        .cycles()
        .into_iter()
        .filter(|c| c.iter().any(|&i| keep[i]))
        .collect();
    let id = |i: usize| r.entries[i].id.as_str();
    let causes = causes(
        &r.entries,
        &keep,
        &graph.between(&r.entries, first, last),
        &r.elsewhere,
    );

    let store_reach = format!(
        "store: lifecycle changes {first} to {last} (head {head}), newest {}; a write that made no lifecycle event, a filing among them, is not in it",
        render::clock(newest(&r.entries, "store"), &w.tz, "%F %T")
    );
    r.sources.insert(0, store_reach);

    if json {
        let after: Vec<Value> = line
            .iter()
            .filter(|&&i| keep[i])
            .flat_map(|&i| links[i].iter().map(move |(&p, rule)| (p, i, rule)))
            .map(|(p, i, rule)| json!([id(p), id(i), rule.word()]))
            .collect();
        let out = json!({
            "opens_at": first,
            "closes_at": last,
            "live": live,
            // A line that respects the order.
            "entries": line.iter().filter(|&&i| keep[i]).map(|&i| &r.entries[i]).collect::<Vec<_>>(),
            "threads": threads.iter().map(|t| t.iter().map(|&i| id(i)).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "after": after,
            "cycles": cycles.iter().map(|c| c.iter().map(|&i| id(i)).collect::<Vec<_>>()).collect::<Vec<_>>(),
            "sources": r.sources,
            "git": comparison,
            "not_read": NOT_READ,
            "counts": missing,
            "counts_stopped": r.stopped,
        });
        return Ok(format!("{out}\n"));
    }

    let mut out = format!(
        "edda: opens at store change {first}, closes at {last}; {} to {} ({})\n",
        render::clock(Some(start * 1000), &w.tz, "%F %T"),
        render::clock(Some(end * 1000), &w.tz, "%F %T"),
        render::clock(Some(start * 1000), &w.tz, "%Z"),
    );
    out.push_str(
        "Scheduler, sagas and git are read for that span of clocks: what no record orders and was written outside it is not here.\n",
    );
    if let Some(x) = about {
        out.push_str(&format!("about {x}\n"));
    }
    out.push_str("\nLive at the start (from the day of store changes before it):\n");
    for (name, list) in [
        ("items", &live.items),
        ("sessions", &live.sessions),
        ("rounds", &live.rounds),
    ] {
        let list: Vec<&String> = list
            .iter()
            .filter(|l| about.is_none_or(|x| words(l).any(|w| w == x)))
            .collect();
        let shown: Vec<&str> = list.iter().map(|s| s.as_str()).collect();
        let shown = if shown.is_empty() {
            "none".into()
        } else {
            shown.join(", ")
        };
        out.push_str(&format!("  {name}: {shown}\n"));
    }
    for cycle in &cycles {
        out.push_str("\nCONTRADICTION: these come before themselves:\n");
        for &i in cycle {
            let from: Vec<String> = graph.preds[i]
                .iter()
                .filter(|(p, _)| cycle.binary_search(p).is_ok())
                .map(|(&p, rule)| format!("{} ({})", id(p), rule.word()))
                .collect();
            out.push_str(&format!("  {} after {}\n", id(i), from.join(", ")));
        }
    }
    out.push('\n');
    out.push_str(&render::body(&r.entries, &threads, &links, &causes, &w.tz));
    if !folded.is_empty() {
        out.push_str("\nFolded routine scheduler work (--json or --about shows every entry):\n");
        for f in &folded {
            out.push_str(&format!("  {f}\n"));
        }
    }
    out.push_str("\nRead:\n");
    for s in r.sources.iter().chain([&comparison]) {
        out.push_str(&format!("  {s}\n"));
    }
    out.push_str(&format!("Not read: {}.\n", NOT_READ.join(", ")));
    let unfollowed = r
        .stopped
        .as_ref()
        .map(|e| format!(" (not a whole count, {e})"))
        .unwrap_or_default();
    out.push_str(&format!(
        "\nMissing:\n  causes that lead to no entry: {}{unfollowed}\n  things asked with no answer: {}\n  changes (store, git) with no asker: {}\n",
        missing.causes_with_no_entry, missing.asked_with_no_answer, missing.changes_with_no_asker
    ));
    Ok(out)
}

/// For each shown entry, the causes it names that the threads cannot show: those no source
/// holds, those that were not read and those before the start.
fn causes(
    entries: &[Entry],
    keep: &[bool],
    inside: &[bool],
    elsewhere: &Elsewhere,
) -> Vec<Vec<String>> {
    let at: std::collections::HashMap<&str, usize> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| (e.id.as_str(), i))
        .collect();
    entries
        .iter()
        .zip(keep)
        .map(|(e, shown)| {
            let named = e.because.iter().filter(|_| *shown);
            named
                .filter_map(|c| match at.get(c.as_str()) {
                    Some(&i) if inside[i] => None,
                    Some(_) => Some(format!("{c}, before the start")),
                    None if elsewhere.ids.contains(c) => {
                        Some(format!("{c}, outside what was read"))
                    }
                    None => Some(format!("{c}, which no record holds")),
                })
                .collect()
        })
        .collect()
}

/// The entry an id names, or `None` when no source holds it.
fn entry_of(w: &World, id: &str) -> Result<Option<Entry>, String> {
    let none = HashSet::new();
    let found = if let Some(rev) = id.strip_prefix("store:") {
        let rev: u64 = rev
            .parse()
            .map_err(|_| format!("{id}: not a store entry"))?;
        store::entries(&store::audits(&w.lc(), rev, rev)?)
    } else if let Some(rest) = id.strip_prefix("git:") {
        let (repo, sha) = rest
            .split_once(':')
            .ok_or_else(|| format!("{id}: not a commit"))?;
        match w.repos.iter().find(|(name, _)| name == repo) {
            Some((_, root)) if is_sha(sha) => {
                git::entries(repo, &git::log(root, repo, &["-1", sha])?, &none)
            }
            _ => Vec::new(),
        }
    } else if let Some(rest) = id.strip_prefix("saga:") {
        let item = rest.split('#').next().unwrap_or("");
        match w.sagas()?.into_iter().find(|(name, _)| name == item) {
            Some((_, path)) => w.saga(item, &path)?,
            None => Vec::new(),
        }
    } else if id.starts_with("sched:") {
        let records = scheduler::find(w.logs.as_ref().map_err(String::clone)?, id)?;
        let mut found: Vec<Entry> = records
            .iter()
            .filter_map(|r| scheduler::entry(r, &none, None))
            .collect();
        let mut effects = std::collections::HashMap::new();
        for path in w.asks()? {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            effects.extend(askers::read(&text).effects);
        }
        askers::answer_effects(&mut found, &effects);
        found
    } else if askers::kept(id) {
        let mut found = Vec::new();
        for path in w.asks()? {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            found.extend(askers::read(&text).entries);
        }
        found
    } else {
        return Err(format!(
            "{id}: an entry id starts with store:, sched:, work:, run:, gh:, saga: or git:"
        ));
    };
    let mut found: Vec<Entry> = found.into_iter().filter(|e| e.id == id).collect();
    let one = found.pop();
    if !found.is_empty() {
        return Err(format!("{id} names more than one record"));
    }
    Ok(one)
}

fn why(w: &World, id: &str, json: bool) -> Result<String, String> {
    let first = entry_of(w, id)?.ok_or_else(|| format!("{id}: no source holds it"))?;
    let (mut chain, stops) = why::chain(first, |cause| entry_of(w, cause));
    for e in &mut chain {
        redact::value(&mut e.what);
        e.who = redact::text(&e.who);
    }
    let graph = Graph::build(&chain);
    let cycles: Vec<Vec<&str>> = graph
        .cycles()
        .iter()
        .map(|c| c.iter().map(|&i| chain[i].id.as_str()).collect())
        .collect();
    if json {
        let out = json!({"entries": chain, "stops": stops, "cycles": cycles});
        return Ok(format!("{out}\n"));
    }
    let mut out = String::new();
    for e in &chain {
        out.push_str(&format!(
            "{}  {}\n",
            render::clock(e.at, &w.tz, "%F"),
            render::line(e, &w.tz)
        ));
        if !e.because.is_empty() {
            out.push_str(&format!("          because {}\n", e.because.join(", ")));
        }
    }
    for c in &cycles {
        out.push_str(&format!(
            "CONTRADICTION: these come before themselves: {}\n",
            c.join(", ")
        ));
    }
    for s in &stops {
        out.push_str(&format!("The chain stops at {s}.\n"));
    }
    Ok(out)
}

fn run(args: &[String]) -> Result<Option<String>, String> {
    let Some((ask, json)) = parse(args) else {
        return Ok(None);
    };
    let w = World::new()?;
    match ask {
        Ask::Between { from, to, about } => between(&w, &from, &to, about.as_deref(), json),
        Ask::Why(id) => why(&w, &id, json),
    }
    .map(Some)
}

fn main() -> ExitCode {
    spira_otel::metrics::process::begin_with("edda", || {
        spira_config::process::cfg("SPIRA_METRICS_ENDPOINT").ok()
    });
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match run(&args) {
        Ok(Some(out)) => {
            use std::io::Write;
            // A reader that closes the pipe has what it wanted.
            let _ = std::io::stdout().write_all(out.as_bytes());
            0
        }
        Ok(None) => {
            eprintln!("{USAGE}");
            2
        }
        Err(e) => {
            eprintln!("edda: {e}");
            2
        }
    };
    spira_otel::metrics::process::finish(code);
    ExitCode::from(code as u8)
}
