//! SLOW QUERY CHECK: one incident for every slow shape the lifecycle store's slow-query log gained
//! since the carried offset (`<epoch>\t<verb>\t<caller>\t<millis>\t<shape>`, then `key=value` fields;
//! the older four-field line has no caller), with the retry budgets callers gave up on. A `REQUEST`
//! whose `waited_ms=` is most of its time is grouped as `REQUEST-STALLED`: no query accounts for it;
//! a `REQUEST-CUT` like that stays a cut and is named a stall. The reference is fixed, so one slow
//! store is one incident. The log's lines and the metrics store arrive as the source's reading.

use std::collections::BTreeMap;

use crate::sentinel_wire::{
    heard, read, Alarm, Heard, SlowAsk, SlowSeen, Spent, EVERY_MS, SLOW_QUERY_READ,
};
use decider::{Ask, Decider, Decision, Effect, Input, Values};
use serde::{Deserialize, Serialize};

pub const NAME: &str = "slow-query-check";
const THRESHOLD_MS: &str = "SPIRA_SLOW_QUERY_MS";
const METRICS_ENDPOINT: &str = "SPIRA_METRICS_ENDPOINT";
const REFERENCE: &str = "incident:slow-query";
/// How long no new slow call must be logged before the store counts as recovered.
pub const QUIET_SECS: i64 = 3600;
/// A point younger than this is left for the next pass: the metrics store may not show it yet.
const SETTLE_SECS: i64 = 30;
/// A request that spent most of its time waiting for its work to begin.
const STALLED: &str = "REQUEST-STALLED";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    pub threshold_ms: u64,
    pub endpoint: String,
}

/// What the check keeps from pass to pass.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Carry {
    /// Where the last incident's lines ended; none before one was filed.
    pub offset: Option<u64>,
    /// The metrics store's time, in epoch milliseconds, up to which spent budgets are filed.
    pub spent_upto_ms: Option<i64>,
    /// When the unbroken run of passes that saw nothing began.
    pub quiet_since: Option<i64>,
}

#[derive(Clone, Debug, Default)]
pub struct Decide;

#[derive(Debug, PartialEq, Eq)]
pub struct Shape {
    pub shape: String,
    pub verbs: Vec<String>,
    pub callers: Vec<String>,
    pub millis: Vec<u64>,
    pub slowest: (String, String),
    /// How many of these calls spent most of their time waiting for their work to begin.
    pub stalled: usize,
}

impl Shape {
    pub fn count(&self) -> usize {
        self.millis.len()
    }
    pub fn max(&self) -> u64 {
        self.millis.iter().copied().max().unwrap_or(0)
    }
    pub fn p50(&self) -> u64 {
        let mut m = self.millis.clone();
        m.sort_unstable();
        m.get(m.len() / 2).copied().unwrap_or(0)
    }
}

pub fn group(text: &str) -> Vec<Shape> {
    let mut by: BTreeMap<String, Shape> = BTreeMap::new();
    for l in text.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let (verb, caller, ms, shape) = match f[..] {
            [_, verb, caller, ms, shape, ..] if ms.parse::<u64>().is_ok() => {
                (verb, caller, ms, shape)
            }
            [_, verb, ms, ..] => (verb, "-", ms, l.splitn(4, '\t').nth(3).unwrap_or("")),
            _ => continue,
        };
        let Ok(ms) = ms.parse::<u64>() else { continue };
        let waited = f
            .iter()
            .find_map(|x| x.strip_prefix("waited_ms=")?.parse::<u64>().ok());
        let stalled = waited.is_some_and(|w| w.saturating_mul(2) > ms);
        let shape = if shape == "REQUEST" && stalled {
            STALLED
        } else {
            shape
        };
        let s = by.entry(shape.to_string()).or_insert_with(|| Shape {
            shape: shape.to_string(),
            verbs: vec![],
            callers: vec![],
            millis: vec![],
            slowest: (String::new(), String::new()),
            stalled: 0,
        });
        if !s.verbs.iter().any(|v| v == verb) {
            s.verbs.push(verb.to_string());
        }
        if !s.callers.iter().any(|c| c == caller) {
            s.callers.push(caller.to_string());
        }
        if s.millis.iter().all(|m| *m < ms) {
            s.slowest = (verb.to_string(), caller.to_string());
        }
        s.millis.push(ms);
        s.stalled += usize::from(stalled);
    }
    by.into_values().collect()
}

fn is_stall(shape: &str) -> bool {
    shape == STALLED
}

/// The verb a shape's `verbs:` line names: a brokered lane verb reads as `work`, which standing
/// procedures match on. `work:open-items` is a read of its own and keeps its name.
fn family(verb: &str) -> String {
    match verb.strip_prefix("work:") {
        Some(lane) if !lane.starts_with("open-items") => match lane.split_once('@') {
            Some((_, phase)) => format!("work@{phase}"),
            None => "work".to_string(),
        },
        _ => verb.to_string(),
    }
}

fn verb_lines(s: &Shape) -> String {
    let mut families: Vec<String> = Vec::new();
    for f in s.verbs.iter().map(|v| family(v)) {
        if !families.contains(&f) {
            families.push(f);
        }
    }
    let lanes: Vec<&str> = s
        .verbs
        .iter()
        .filter(|v| family(v) != **v)
        .map(String::as_str)
        .collect();
    let mut out = format!(
        "verbs: {}\ncallers: {}\n",
        families.join(", "),
        s.callers.join(", ")
    );
    if !lanes.is_empty() {
        out.push_str(&format!("lane verbs: {}\n", lanes.join(", ")));
    }
    out
}

fn is_host_bound(shape: &str) -> bool {
    let u = shape.trim().to_ascii_uppercase();
    u == "CONNECT" || u.starts_with("START TRANSACTION") || u.starts_with("BEGIN")
}

/// A request the server abandoned at its deadline: its time is the deadline, and no statement is on the line.
fn is_cut(shape: &str) -> bool {
    shape == "REQUEST-CUT"
}

/// The store's single writer kept past the threshold by one job: its verb is the holder, not a caller's query.
fn is_hold(shape: &str) -> bool {
    shape == "WRITER-HOLD"
}

fn is_wal(shape: &str) -> bool {
    shape == "WAL-RESET-ENDED" || shape == "WAL-OVER-LINE"
}

fn spent_lines(spent: &[Spent]) -> String {
    let mut out = String::from(
        "Callers gave up: their retry budget ran out with no answer, whether or not the store was restarting.\n",
    );
    for s in spent {
        out.push_str(&format!(
            "verb: {}, caller: {}, attempts: {}, spent: {}ms, the last: {}\n",
            s.verb, s.caller, s.attempts, s.millis, s.last
        ));
    }
    out.push('\n');
    out
}

fn spent_title(first: &Spent, count: usize) -> String {
    format!(
        "RETRY BUDGET SPENT: {} by {} after {} attempt(s) over {}ms; {count} call(s) given up in window",
        first.verb, first.caller, first.attempts, first.millis
    )
}

/// What the shapes of a window are made of, as the verdict and the body read them.
struct Mix<'a> {
    cut: Option<&'a Shape>,
    hold: Option<&'a Shape>,
    stall: Option<&'a Shape>,
    slowest: Option<&'a Shape>,
    wal: Vec<&'a Shape>,
    contended: bool,
    only_cuts: bool,
    only_stalled: bool,
}

impl<'a> Mix<'a> {
    fn of(shapes: &'a [Shape]) -> Mix<'a> {
        let cut = shapes.iter().find(|s| is_cut(&s.shape));
        let hold = shapes.iter().find(|s| is_hold(&s.shape));
        let stall = shapes.iter().find(|s| is_stall(&s.shape));
        let slowest = shapes
            .iter()
            .filter(|s| !is_cut(&s.shape) && !is_hold(&s.shape) && !is_stall(&s.shape))
            .max_by_key(|s| s.max());
        Mix {
            cut,
            hold,
            stall,
            slowest,
            wal: shapes.iter().filter(|s| is_wal(&s.shape)).collect(),
            contended: shapes.iter().any(|s| is_host_bound(&s.shape)),
            only_cuts: shapes.iter().all(|s| is_cut(&s.shape)),
            only_stalled: stall.is_some() && slowest.is_none() && hold.is_none(),
        }
    }

    fn lead(&self) -> &'static str {
        if self.only_stalled {
            "Requests waited before their work began. No statement was logged as slow in this window.\n\n"
        } else if self.only_cuts {
            "Requests were abandoned at the server's request deadline. No statement was logged as slow in this window.\n\n"
        } else if self.hold.is_some() && self.slowest.is_none() {
            "The control store's single writer was held past the threshold. No statement was logged as slow in this window.\n\n"
        } else {
            "The lifecycle store is responding slowly. One incident covers every statement seen slow; the shapes are listed as evidence.\n\n"
        }
    }

    fn verdict(&self) -> String {
        let cuts = self.cut.map_or(0, Shape::count);
        let cuts_stalled = self.cut.map_or(0, |c| c.stalled);
        if !self.wal.is_empty() {
            format!(
                "Verdict: WAL pressure. The control store's WAL stood past its line, or a restart past it cut a read at its limit; the verbs open were: {}. Find what holds a read open across checkpoints, not a slow query.\n\n",
                self.wal.iter().flat_map(|s| s.verbs.iter().cloned()).collect::<Vec<_>>().join(", ")
            )
        } else if self.contended {
            "Verdict: host contention. A connection handshake or transaction start has no plan and no index, and it was slow in the same window, so the latency is the host (process churn, CPU or memory pressure), not any one query. Do not tune indexes; find what is loading the box.\n\n".into()
        } else if self.only_stalled || (self.only_cuts && cuts_stalled == cuts) {
            "Verdict: pre-work stall.\n\n".into()
        } else if self.only_cuts {
            "Verdict: abandoned at the deadline.\n\n".into()
        } else if self.hold.is_some() && self.slowest.is_none() {
            "Verdict: writer held. Every other commit waited behind it; find why the job named below keeps the writer, not a query plan.\n\n".into()
        } else {
            let others: Vec<&str> = [self.cut, self.hold, self.stall]
                .into_iter()
                .flatten()
                .map(|s| s.shape.as_str())
                .collect();
            let scope = if others.is_empty() {
                String::new()
            } else {
                format!(" For the shapes other than {}:", others.join(" and "))
            };
            format!("Verdict: query-attributable.{scope} No connect or transaction-start was slow in this window; find each verb's query and fix its plan or its index.\n\n")
        }
    }

    fn named(&self) -> String {
        let mut body = String::new();
        if let Some(s) = self.stall {
            body.push_str(&format!(
                "Stalled before the work began: {} (callers: {}). Most of each call's time passed before the server started its work, so there is no plan or index to fix: find what kept the server from running it (host CPU or IO pressure, no thread free).\n\n",
                s.verbs.join(", "),
                s.callers.join(", ")
            ));
        }
        if let Some(h) = self.hold {
            body.push_str(&format!(
                "Writer held past the threshold by: {} (callers: {}). A cut line's held_by= names the holder at that cut.\n\n",
                h.verbs.join(", "),
                h.callers.join(", ")
            ));
        }
        if let Some(c) = self.cut {
            let stalled = match c.stalled {
                0 => String::new(),
                n => format!(" {n} of them waited most of that time before their work began: a pre-work stall (host CPU or IO pressure, no thread free), not slow work."),
            };
            body.push_str(&format!(
                "Abandoned at the deadline: {} (callers: {}). The server stopped waiting at its request deadline and answered \"cannot tell: deadline\". The logged time is not how long the work takes, and the line names no query: find why that call does not answer inside the deadline.{stalled}\n\n",
                c.verbs.join(", "),
                c.callers.join(", ")
            ));
        }
        body
    }
}

/// The incident's verdict and body over the shapes the window held.
fn narrative(shapes: &[Shape]) -> String {
    let mix = Mix::of(shapes);
    let mut body = String::from(mix.lead());
    body.push_str(&mix.verdict());
    body.push_str(&mix.named());
    for s in shapes {
        body.push_str(&format!(
            "shape: {}\n{}count: {}\np50: {}ms\nmax: {}ms\n\n",
            s.shape,
            verb_lines(s),
            s.count(),
            s.p50(),
            s.max()
        ));
    }
    body
}

/// The incident's title over the shapes the window held.
fn titled(shapes: &[Shape], threshold_ms: u64) -> String {
    let cut = shapes.iter().find(|s| is_cut(&s.shape));
    let cuts = cut.map_or(0, Shape::count);
    let hold = shapes.iter().find(|s| is_hold(&s.shape));
    let holds = hold.map_or(0, Shape::count);
    let stall = shapes.iter().find(|s| is_stall(&s.shape));
    let stalls = stall.map_or(0, Shape::count);
    let slowest = shapes
        .iter()
        .filter(|s| !is_cut(&s.shape) && !is_hold(&s.shape) && !is_stall(&s.shape))
        .max_by_key(|s| s.max());
    let hits: usize = shapes.iter().map(Shape::count).sum();
    let wal: Vec<&Shape> = shapes.iter().filter(|s| is_wal(&s.shape)).collect();
    if !wal.is_empty() {
        format!(
            "WAL PRESSURE: {} open; {} shape(s) in window",
            wal.iter()
                .flat_map(|s| s.verbs.iter().cloned())
                .collect::<Vec<_>>()
                .join("/"),
            wal.len()
        )
    } else if let Some(s) = slowest {
        let mut slow = format!(
            "SLOW STORE: {} by {} {}ms over {threshold_ms}ms; {} call(s) over in window",
            s.slowest.0,
            s.slowest.1,
            s.max(),
            hits - cuts - holds - stalls
        );
        if stalls > 0 {
            slow.push_str(&format!("; {stalls} pre-work stall(s)"));
        }
        if holds > 0 {
            slow.push_str(&format!("; {holds} writer hold(s)"));
        }
        if cuts > 0 {
            slow.push_str(&format!("; {cuts} call(s) cut at the deadline"));
        }
        slow
    } else if let Some(h) = hold {
        let held = format!(
            "WRITER HELD: {} by {} {}ms over {threshold_ms}ms; {holds} hold(s) in window",
            h.slowest.0,
            h.slowest.1,
            h.max()
        );
        if cuts == 0 {
            held
        } else {
            format!("{held}; {cuts} call(s) cut at the deadline")
        }
    } else if let Some(s) = stall {
        let stalled = format!(
            "PRE-WORK STALL: {} by {} {}ms over {threshold_ms}ms; {stalls} call(s) in window",
            s.slowest.0,
            s.slowest.1,
            s.max()
        );
        if cuts == 0 {
            stalled
        } else {
            format!("{stalled}; {cuts} call(s) cut at the deadline")
        }
    } else {
        let verbs = cut.map(|c| c.verbs.join("/")).unwrap_or_default();
        format!(
            "DEADLINE CUT: {verbs} abandoned at the request deadline; {cuts} call(s) cut in window"
        )
    }
}

/// The incident for the shapes and spent budgets of the window.
fn incident(shapes: &[Shape], spent: &[Spent], threshold_ms: u64) -> (String, String) {
    let (title, body) = (titled(shapes, threshold_ms), narrative(shapes));
    match spent.first() {
        None => (title, body),
        Some(first) if shapes.is_empty() => (spent_title(first, spent.len()), spent_lines(spent)),
        Some(_) => (
            format!("{title}; {} retry budget(s) spent", spent.len()),
            format!("{}{body}", spent_lines(spent)),
        ),
    }
}

fn unix_ms(s: i64) -> i64 {
    s * 1000
}

/// What the source is asked at `now_s`: the carried mark and offset, and the window up to now less the settle time.
fn asked(config: &Config, carried: &Carry, now_s: i64) -> SlowAsk {
    SlowAsk {
        offset: carried.offset,
        after_ms: carried
            .spent_upto_ms
            .unwrap_or_else(|| unix_ms(now_s - QUIET_SECS)),
        upto_ms: unix_ms(now_s - SETTLE_SECS),
        endpoint: config.endpoint.clone(),
    }
}

/// The pass over what the source read: what to file or clear, and what to carry.
fn pass(
    config: &Config,
    carried: &Carry,
    ask: &SlowAsk,
    seen: &SlowSeen,
    now_s: i64,
    now_ms: u64,
) -> (Vec<Effect>, Carry) {
    let mut carry = carried.clone();
    let (spent, upto, unread) = match &seen.spent {
        Ok(spent) => (spent.as_slice(), Some(ask.upto_ms.max(ask.after_ms)), false),
        Err(_) => (&[][..], None, true),
    };
    if seen.log.is_none() && spent.is_empty() {
        return (vec![], carry);
    }
    let shapes = group(seen.log.as_ref().map_or("", |t| t.text.as_str()));
    if let Some(upto) = upto {
        carry.spent_upto_ms = Some(upto);
    }
    if shapes.is_empty() && spent.is_empty() {
        let first = *carry.quiet_since.get_or_insert(now_s);
        let quiet = now_s - first;
        let held = seen.noted.iter().any(|r| r == REFERENCE);
        let effects = if !unread && quiet >= QUIET_SECS && held {
            vec![Alarm::Clear {
                references: vec![REFERENCE.into()],
            }
            .effect(now_ms)]
        } else {
            vec![]
        };
        return (effects, carry);
    }
    carry.quiet_since = None;
    carry.offset = Some(seen.log.as_ref().map_or(0, |t| t.end));
    let (title, body) = incident(&shapes, spent, config.threshold_ms);
    (
        vec![Alarm::raise(&title, &body, 1, REFERENCE, "slow-query").effect(now_ms)],
        carry,
    )
}

impl Decider for Decide {
    type State = Carry;
    type Config = Config;

    fn min_gap_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn period_ms(_: &Config) -> u64 {
        EVERY_MS
    }

    fn configure(values: &Values) -> Result<Config, String> {
        Ok(Config {
            threshold_ms: values.positive(THRESHOLD_MS)?,
            endpoint: values.get(METRICS_ENDPOINT)?.to_string(),
        })
    }

    fn declares(&self) -> &[Ask] {
        &[]
    }

    fn decide(&self, input: &Input<'_, Carry, Config>) -> Decision<Carry> {
        let now_s = (input.now_ms / 1000) as i64;
        let mut decision = Decision {
            effects: vec![],
            carry: input.carried.clone(),
            next_wake_ms: None,
        };
        match heard(input.event, SLOW_QUERY_READ) {
            Heard::Wake => {
                decision.next_wake_ms = Some(input.now_ms + EVERY_MS);
                decision.effects = vec![read(
                    SLOW_QUERY_READ,
                    &asked(input.config, input.carried, now_s),
                )];
            }
            Heard::Read {
                asked: ask,
                body: Ok(body),
            } => {
                if let (Ok(ask), Ok(seen)) = (
                    serde_json::from_str::<SlowAsk>(ask),
                    serde_json::from_str::<SlowSeen>(body),
                ) {
                    (decision.effects, decision.carry) = pass(
                        input.config,
                        input.carried,
                        &ask,
                        &seen,
                        now_s,
                        input.now_ms,
                    );
                }
            }
            Heard::Read { body: Err(_), .. } | Heard::Other => {}
        }
        decision
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sentinel_wire::{Tail, ALARM};
    use decider::{Asked, Event, Outcome};

    const NOW_S: i64 = 1_000_000;

    fn cfg() -> Config {
        Config {
            threshold_ms: 400,
            endpoint: "http://metrics".into(),
        }
    }

    fn line(verb: &str, ms: u64, shape: &str, extra: &str) -> String {
        format!("{NOW_S}\t{verb}\tcaller\t{ms}\t{shape}{extra}\n")
    }

    fn spent(n: usize) -> Vec<Spent> {
        (0..n)
            .map(|i| Spent {
                verb: "show".into(),
                caller: format!("c{i}"),
                attempts: "4".into(),
                millis: 9_000,
                last: "cannot tell".into(),
            })
            .collect()
    }

    fn seen(text: Option<&str>, spent: Result<Vec<Spent>, String>, noted: &[&str]) -> SlowSeen {
        SlowSeen {
            log: text.map(|t| Tail {
                from: 0,
                end: t.len() as u64,
                text: t.into(),
            }),
            spent,
            noted: noted.iter().map(|s| s.to_string()).collect(),
        }
    }

    fn turn(carried: &Carry, seen: &SlowSeen) -> Decision<Carry> {
        let ask = asked(&cfg(), carried, NOW_S);
        let event = Event::Answered {
            asked: Asked {
                name: SLOW_QUERY_READ.into(),
                input: serde_json::to_string(&ask).unwrap(),
            },
            outcome: Outcome::Succeeded(serde_json::to_string(seen).unwrap()),
        };
        Decide.decide(&Input {
            event: &event,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried,
            config: &cfg(),
        })
    }

    fn alarms(d: &Decision<Carry>) -> Vec<serde_json::Value> {
        d.effects
            .iter()
            .filter_map(|e| match e {
                Effect::Request(r) if r.name == ALARM => serde_json::from_str(&r.input).ok(),
                _ => None,
            })
            .collect()
    }

    #[test_id(tzrjcmt)]
    #[test]
    fn a_wake_asks_the_source_from_the_carried_offset_and_mark_and_wakes_again() {
        let carried = Carry {
            offset: Some(120),
            spent_upto_ms: Some(5_000),
            quiet_since: None,
        };
        let d = Decide.decide(&Input {
            event: &Event::Woke,
            now_ms: NOW_S as u64 * 1000,
            facts: Ok(&decider::Facts::default()),
            delivered: &[],
            carried: &carried,
            config: &cfg(),
        });
        let [Effect::Probe(p)] = &d.effects[..] else {
            panic!("{:?}", d.effects)
        };
        let ask: SlowAsk = serde_json::from_str(&p.input).unwrap();
        assert_eq!(p.name, SLOW_QUERY_READ);
        assert_eq!(
            (ask.offset, ask.after_ms, ask.upto_ms, ask.endpoint.as_str()),
            (
                Some(120),
                5_000,
                (NOW_S - SETTLE_SECS) * 1000,
                "http://metrics"
            )
        );
        assert_eq!(d.next_wake_ms, Some(NOW_S as u64 * 1000 + EVERY_MS));
        let first = asked(&cfg(), &Carry::default(), NOW_S);
        assert_eq!(
            (first.offset, first.after_ms),
            (None, (NOW_S - QUIET_SECS) * 1000)
        );
    }

    #[test_id(tt11ziv)]
    #[test]
    fn a_slow_line_files_one_incident_and_the_offset_it_ended_at_is_carried() {
        let text = line("show", 900, "SELECT x", "");
        let d = turn(&Carry::default(), &seen(Some(&text), Ok(vec![]), &[]));
        let [raised] = &alarms(&d)[..] else {
            panic!("{:?}", d.effects)
        };
        let raise = &raised["raise"];
        assert_eq!(raise["reference"], REFERENCE);
        assert_eq!(raise["priority"], 1);
        assert_eq!(
            raise["title"],
            "SLOW STORE: show by caller 900ms over 400ms; 1 call(s) over in window"
        );
        assert!(raise["body"]
            .as_str()
            .unwrap()
            .contains("Verdict: query-attributable."));
        assert_eq!(d.carry.offset, Some(text.len() as u64));
        assert_eq!(d.carry.quiet_since, None);
    }

    #[test_id(tp8ggwc)]
    #[test]
    fn the_next_turn_over_the_offset_it_carried_files_none() {
        let first = turn(
            &Carry::default(),
            &seen(Some(&line("show", 900, "SELECT x", "")), Ok(vec![]), &[]),
        );
        let end = first.carry.offset.unwrap();
        let ask = asked(&cfg(), &first.carry, NOW_S);
        assert_eq!(ask.offset, Some(end));
        let nothing = SlowSeen {
            log: Some(Tail {
                from: end,
                end,
                text: String::new(),
            }),
            spent: Ok(vec![]),
            noted: vec![REFERENCE.into()],
        };
        let second = turn(&first.carry, &nothing);
        assert!(second.effects.is_empty(), "{:?}", second.effects);
        assert_eq!(second.carry.offset, Some(end));
    }

    #[test_id(t8rzbhh)]
    #[test]
    fn the_incident_is_cleared_only_after_the_quiet_run_reaches_an_hour_and_the_metrics_could_be_read(
    ) {
        let quiet = seen(Some(""), Ok(vec![]), &[REFERENCE]);
        let first = turn(&Carry::default(), &quiet);
        assert!(first.effects.is_empty());
        assert_eq!(first.carry.quiet_since, Some(NOW_S));
        let nearly = Carry {
            quiet_since: Some(NOW_S - QUIET_SECS + 1),
            ..Carry::default()
        };
        assert!(turn(&nearly, &quiet).effects.is_empty());
        let hour = Carry {
            quiet_since: Some(NOW_S - QUIET_SECS),
            ..Carry::default()
        };
        assert_eq!(
            alarms(&turn(&hour, &quiet)),
            [serde_json::json!({"clear": {"references": [REFERENCE]}})]
        );
        let unread = seen(Some(""), Err("metrics down".into()), &[REFERENCE]);
        let held = turn(&hour, &unread);
        assert!(held.effects.is_empty());
        assert_eq!(held.carry.spent_upto_ms, hour.spent_upto_ms);
    }

    #[test_id(t6v9nd2)]
    #[test]
    fn a_line_after_a_quiet_run_ends_the_run() {
        let carried = Carry {
            quiet_since: Some(NOW_S - 100),
            ..Carry::default()
        };
        let d = turn(
            &carried,
            &seen(Some(&line("show", 900, "SELECT x", "")), Ok(vec![]), &[]),
        );
        assert_eq!(d.carry.quiet_since, None);
    }

    #[test_id(ta1ctbh)]
    #[test]
    fn a_spent_retry_budget_files_the_incident_alone_or_with_the_shapes_and_marks_the_window_read()
    {
        let alone = turn(&Carry::default(), &seen(None, Ok(spent(2)), &[]));
        let [raised] = &alarms(&alone)[..] else {
            panic!("{:?}", alone.effects)
        };
        assert!(raised["raise"]["title"].as_str().unwrap().starts_with(
            "RETRY BUDGET SPENT: show by c0 after 4 attempt(s) over 9000ms; 2 call(s)"
        ));
        assert_eq!(
            alone.carry.spent_upto_ms,
            Some((NOW_S - SETTLE_SECS) * 1000)
        );
        assert_eq!(alone.carry.offset, Some(0));
        let with = turn(
            &Carry::default(),
            &seen(Some(&line("show", 900, "SELECT x", "")), Ok(spent(1)), &[]),
        );
        let title = alarms(&with)[0]["raise"]["title"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(title.ends_with("; 1 retry budget(s) spent"), "{title}");
    }

    #[test_id(tdxiwb0)]
    #[test]
    fn no_log_and_nothing_spent_changes_nothing() {
        let d = turn(&Carry::default(), &seen(None, Ok(vec![]), &[REFERENCE]));
        assert!(d.effects.is_empty());
        assert_eq!(d.carry, Carry::default());
    }

    #[test_id(t2rflx7)]
    #[test]
    fn a_request_that_waited_most_of_its_time_is_grouped_as_a_stall_and_a_cut_stays_a_cut() {
        let text = [
            line("show", 1000, "REQUEST", "\twaited_ms=900"),
            line("show", 5000, "REQUEST-CUT", "\twaited_ms=4000"),
            line("list", 5000, "REQUEST-CUT", ""),
        ]
        .concat();
        let shapes = group(&text);
        let by: BTreeMap<&str, &Shape> = shapes.iter().map(|s| (s.shape.as_str(), s)).collect();
        assert_eq!(by[STALLED].count(), 1);
        assert_eq!(
            (by["REQUEST-CUT"].count(), by["REQUEST-CUT"].stalled),
            (2, 1)
        );
        assert_eq!(
            titled(&shapes, 400),
            "PRE-WORK STALL: show by caller 1000ms over 400ms; 1 call(s) in window; 2 call(s) cut at the deadline"
        );
    }

    #[test_id(tqp1doc)]
    #[test]
    fn a_connect_slow_in_the_window_is_named_host_contention_and_a_wal_shape_wal_pressure() {
        let host = group(&line("show", 900, "CONNECT", ""));
        assert!(narrative(&host).contains("Verdict: host contention."));
        let wal = group(&line("show", 900, "WAL-OVER-LINE", ""));
        assert!(narrative(&wal).contains("Verdict: WAL pressure."));
        assert!(titled(&wal, 400).starts_with("WAL PRESSURE: show open"));
    }

    #[test_id(tak9yd0)]
    #[test]
    fn lane_verbs_read_as_work_in_the_verb_line_and_are_listed_apart() {
        let shapes = group(&line("work:groom@pass", 900, "SELECT x", ""));
        let lines = verb_lines(&shapes[0]);
        assert!(
            lines.contains("verbs: work@pass") && lines.contains("lane verbs: work:groom@pass"),
            "{lines}"
        );
    }

    #[test_id(t8o4m0f)]
    #[test]
    fn a_source_reported_down_raises_and_clears_nothing_and_the_offset_stays() {
        let carried = Carry {
            offset: Some(40),
            ..Carry::default()
        };
        for outcome in [
            Outcome::Failed("source-disk exited: exit status: 3".into()),
            Outcome::TimedOut {
                lost_at_restart: false,
            },
        ] {
            let event = Event::Answered {
                asked: Asked {
                    name: SLOW_QUERY_READ.into(),
                    input: String::new(),
                },
                outcome,
            };
            let d = Decide.decide(&Input {
                event: &event,
                now_ms: NOW_S as u64 * 1000,
                facts: Ok(&decider::Facts::default()),
                delivered: &[],
                carried: &carried,
                config: &cfg(),
            });
            assert!(d.effects.is_empty(), "{:?}", d.effects);
            assert_eq!(d.carry, carried);
        }
    }

    #[test_id(tobohpq)]
    #[test]
    fn the_declared_keys_are_read_and_a_threshold_that_is_not_a_positive_number_is_refused_by_name()
    {
        let values = |ms: &str| Values::of([(THRESHOLD_MS, ms), (METRICS_ENDPOINT, "")]);
        assert_eq!(
            Decide::configure(&values("400")).unwrap(),
            Config {
                threshold_ms: 400,
                endpoint: String::new()
            }
        );
        assert!(Decide::configure(&values("0"))
            .unwrap_err()
            .contains(THRESHOLD_MS));
    }
}
