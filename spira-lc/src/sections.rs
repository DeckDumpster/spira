//! `section` and `lock` on the control store: components publish their sections and the
//! operator's apply publishes spec targets. Every write passes the section schema's admission before its txn. Every
//! answer is JSON: the value on exit 0, `{}`-shaped not-found on 1, `{"cannot_tell": …}` on 2
//! and `{"refused": {"field", "rule", "code"}}` on 3.

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde_json::{json, Value};
use spira_desired_state::section::{
    self, admit, admit_publish, caught_up, freshness, parse_ref, parse_section, registered,
    section_key, Refusal, Section, SectionMeta, Target, COMPOSE, SECTIONS_PREFIX, SECTION_TTL_SECS,
};
use spira_desired_state::store::format_rfc3339;
use spira_otel::metrics::{MetricsSink, Point};
use state_store::{
    Backend, Compare, Contract, Error, Fence, Item, Object, Request, Rev, Selector, Txn,
    LOCKS_PREFIX,
};

use crate::{flag, keys, CANNOT_TELL, REFUSED};

/// The verbs this module answers.
pub const VERBS: &[&str] = &["section", "lock"];

pub const WRITES: &str = "spira_section_writes";
pub const REFUSALS: &str = "spira_section_refusals";

/// The `observedAt` of each publish that moved nothing else, so was not committed. It is held
/// against the revision it matched: a section written since never wears it.
#[derive(Default)]
pub struct Heard(Mutex<BTreeMap<String, (Rev, String)>>);

impl Heard {
    fn hear(&self, key: &str, at: Rev, observed: &str) {
        let mut heard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if heard
            .get(key)
            .is_none_or(|(rev, held)| *rev != at || newer(observed, Some(held)))
        {
            heard.insert(key.to_string(), (at, observed.to_string()));
        }
    }

    /// `s`, stored at `item`, wearing the newer of its own `observedAt` and the one heard.
    pub fn overlay(&self, item: &Item, s: &mut Section) {
        let heard = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((rev, observed)) = heard.get(&item.key) {
            if *rev == item.mod_rev && newer(observed, s.metadata.observed_at.as_deref()) {
                s.metadata.observed_at = Some(observed.clone());
            }
        }
    }
}

fn newer(observed: &str, than: Option<&str>) -> bool {
    section::parse_rfc3339(observed) > than.and_then(section::parse_rfc3339)
}

/// Whether `incoming` differs from `existing` in nothing but `observedAt`. `incoming` is read
/// back as the store would hold it: a number need not survive that trip bit for bit.
fn same_but_observed(existing: &Section, incoming: &Section) -> bool {
    let Ok(mut incoming) = serde_json::to_vec(&stored(incoming).data)
        .and_then(|b| serde_json::from_slice::<Section>(&b))
    else {
        return false;
    };
    incoming.metadata.observed_at = existing.metadata.observed_at.clone();
    incoming.metadata.resource_version = existing.metadata.resource_version.clone();
    incoming == *existing
}

/// The longest `target_latency` of an owner that is heard again soon enough after a restart
/// that its stored copy need not stay fresh.
const PROMPT_LATENCY_SECS: u64 = 300;

/// Whether the stored copy is rewritten although only `observedAt` moved: past half its TTL, so
/// the row is renewed long before it expires, and for a slower owner past half its `max_age`
/// too, so that a restart that forgets what was heard still reads it fresh. A prompt owner's
/// section costs no revision while it does not change.
fn due_rewrite(existing: &Section, incoming: &Section, now_ms: u64) -> bool {
    let meta = &existing.metadata;
    let observed = meta.observed_at.as_deref().and_then(section::parse_rfc3339);
    let (Some(observed), Some(max_age)) = (
        observed,
        meta.max_age.as_deref().and_then(section::parse_duration),
    ) else {
        return true;
    };
    let prompt = meta
        .target_latency
        .as_deref()
        .and_then(section::parse_duration)
        .is_some_and(|l| l <= PROMPT_LATENCY_SECS);
    let half = if prompt {
        SECTION_TTL_SECS
    } else {
        max_age.min(SECTION_TTL_SECS)
    } / 2;
    (now_ms / 1000).saturating_sub(observed) > half
        && incoming
            .metadata
            .observed_at
            .as_deref()
            .is_some_and(|o| newer(o, meta.observed_at.as_deref()))
}

/// What one call carries besides its argv: the wall clock it is judged at, the request id its
/// writes commit under, where its write and refusal counts go, and what the serving process
/// has heard without committing.
pub struct Call<'a> {
    pub heard: &'a Heard,
    pub now_ms: u64,
    pub request: &'a str,
    pub metrics: &'a MetricsSink,
}

pub enum Answer {
    Ok(Value),
    Missing(Value),
    Refused(Refusal),
    CannotTell(String),
}

impl From<Refusal> for Answer {
    fn from(r: Refusal) -> Self {
        Answer::Refused(r)
    }
}

pub fn cannot(e: impl std::fmt::Display) -> Answer {
    Answer::CannotTell(format!("cannot tell: {e}"))
}

fn refuse(field: &str, code: &'static str, rule: impl Into<String>) -> Answer {
    Answer::Refused(Refusal::new(field, code, rule))
}

pub fn render(a: Answer) -> (i32, String) {
    match a {
        Answer::Ok(v) => (0, v.to_string()),
        Answer::Missing(v) => (1, v.to_string()),
        Answer::Refused(r) => (
            REFUSED,
            json!({ "refused": { "field": r.field, "rule": r.rule, "code": r.code } }).to_string(),
        ),
        Answer::CannotTell(e) => (CANNOT_TELL, json!({ "cannot_tell": e }).to_string()),
    }
}

/// `lock show`'s answer for a lock no store holds.
pub fn unheld(resource: &str) -> (i32, String) {
    render(Answer::Missing(
        json!({ "resource": resource, "held": false, "store": "none configured" }),
    ))
}

/// `{"cannot_tell": reason}`, for the routing seam's own failures.
pub fn cannot_tell(reason: &str) -> (i32, String) {
    render(Answer::CannotTell(format!("cannot tell: {reason}")))
}

pub fn run<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> (i32, String) {
    let sub = args.get(1).map(String::as_str);
    let rest = args.get(2..).unwrap_or(&[]);
    let verb = format!("{} {}", args[0], sub.unwrap_or(""));
    let (answer, kind) = match (args[0].as_str(), sub) {
        ("section", Some("get")) => (section_get(store, rest, call), None),
        ("section", Some("list")) => (section_list(store, rest, call), None),
        ("section", Some("snapshot")) => (section_snapshot(store, call), None),
        ("section", Some("apply-spec")) => written(apply_spec(store, rest, call)),
        ("section", Some("publish-status")) => written(publish_status(store, rest, call)),
        ("lock", Some("show")) => (lock_show(store, rest, call), None),
        ("lock", Some("acquire")) => written(lock_acquire(store, rest, call)),
        ("lock", Some("renew")) => written(lock_renew(store, rest, call)),
        ("lock", Some("release")) => written(lock_release(store, rest, call)),
        _ => (
            Answer::CannotTell(format!(
                "cannot tell: {verb:?} is not a verb: section get|list|snapshot|apply-spec|publish-status, lock show|acquire|renew|release"
            )),
            None,
        ),
    };
    if let Some(kind) = kind {
        record(call.metrics, verb.trim(), &kind, &answer);
    }
    render(answer)
}

/// A mutating verb's answer and the kind its metrics are labelled by.
fn written(a: (Answer, String)) -> (Answer, Option<String>) {
    (a.0, Some(a.1))
}

fn outcome(a: &Answer) -> (&'static str, &str) {
    match a {
        Answer::Ok(_) => (WRITES, "ok"),
        Answer::Refused(r) => (REFUSALS, r.code),
        Answer::Missing(_) => (REFUSALS, "not-found"),
        Answer::CannotTell(_) => (REFUSALS, "cannot-tell"),
    }
}

pub fn record(sink: &MetricsSink, verb: &str, kind: &str, a: &Answer) {
    let (name, reason) = outcome(a);
    crate::metrics_handoff::push(
        sink,
        &[Point::Count { name, value: 1 }],
        &[("verb", verb), ("kind", kind), ("reason", reason)],
    );
}

/// The count `record` pushes, as a value to hold for the metrics thread.
pub fn record_series(verb: &str, kind: &str, a: &Answer) -> spira_otel::metrics::Series {
    let (name, reason) = outcome(a);
    let labels = [("verb", verb), ("kind", kind), ("reason", reason)]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .to_vec();
    spira_otel::metrics::Series {
        name: name.into(),
        value: 1.0,
        labels,
        at: std::time::SystemTime::now(),
    }
}

fn body(args: &[String]) -> Result<Value, Answer> {
    let text = flag(args, "--json").ok_or_else(|| cannot("the body is required on stdin"))?;
    serde_json::from_str(&text).map_err(|e| refuse("body", "schema", format!("is not JSON: {e}")))
}

fn required(args: &[String], name: &str) -> Result<String, Answer> {
    flag(args, name).ok_or_else(|| cannot(format!("{name} is required")))
}

fn positional(args: &[String], what: &str) -> Result<String, Answer> {
    args.first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .ok_or_else(|| cannot(format!("missing {what}")))
}

pub fn rfc3339(now_ms: u64) -> String {
    format_rfc3339(now_ms / 1000)
}

fn token_text(t: Rev) -> String {
    format!("{}.{}", t.main, t.sub)
}

fn parse_token(s: &str) -> Result<Rev, Answer> {
    let bad = || {
        refuse(
            "--token",
            "token",
            format!("{s:?} is not a fencing token (<main>.<sub>)"),
        )
    };
    let (m, sub) = s.split_once('.').ok_or_else(bad)?;
    Ok(Rev::new(
        m.parse().map_err(|_| bad())?,
        sub.parse().map_err(|_| bad())?,
    ))
}

/// The section at `item`, its `resourceVersion` filled in from the store.
fn decode_section(item: &Item) -> Result<Section, Answer> {
    let mut s = parse_section(&item.value.data)
        .map_err(|r| cannot(format!("{} does not decode: {r}", item.key)))?;
    s.metadata.resource_version = Some(item.mod_rev.main.to_string());
    Ok(s)
}

fn stored(s: &Section) -> Object {
    let mut s = s.clone();
    s.metadata.resource_version = None;
    Object::new(serde_json::to_value(&s).unwrap_or(Value::Null)).with_ttl(SECTION_TTL_SECS)
}

fn shown(s: &Section, now_ms: u64) -> Value {
    json!({
        "section": s,
        "freshness": freshness(s, now_ms),
        "caught_up": caught_up(s),
    })
}

pub fn read_section<B: Backend>(
    store: &Contract<B>,
    key: &str,
) -> Result<Option<(Section, Item)>, Answer> {
    let Some(item) = store.get(key).map_err(cannot)? else {
        return Ok(None);
    };
    Ok(Some((decode_section(&item)?, item)))
}

/// `section get <Kind>/<name>`: the section, its freshness and whether it has caught up.
fn section_get<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> Answer {
    let r = match positional(args, "<Kind>/<name>") {
        Ok(r) => r,
        Err(a) => return a,
    };
    let Some((kind, name)) = parse_ref(&r) else {
        return cannot(format!("{r:?} is not <Kind>/<name>"));
    };
    if registered(kind).is_err() {
        return Answer::Missing(json!({ "not_found": r }));
    }
    match read_section(store, &section_key(kind, name)) {
        Ok(Some((mut s, item))) => {
            call.heard.overlay(&item, &mut s);
            Answer::Ok(shown(&s, call.now_ms))
        }
        Ok(None) => Answer::Missing(json!({ "not_found": r })),
        Err(a) => a,
    }
}

/// Every listed section of a registered kind, and the keys of any that no longer decode: a
/// kind not registered reads as absent, and one bad record does not blind the rest.
fn sections_of(items: &[Item], call: &Call) -> (Vec<Value>, Vec<String>) {
    let mut out = Vec::new();
    let mut undecodable = Vec::new();
    for i in items.iter().filter(|i| i.key.starts_with(SECTIONS_PREFIX)) {
        match decode_section(i) {
            Ok(mut s) if registered(&s.kind).is_ok() => {
                call.heard.overlay(i, &mut s);
                out.push(shown(&s, call.now_ms))
            }
            Ok(_) => {}
            Err(_) => undecodable.push(i.key.clone()),
        }
    }
    (out, undecodable)
}

/// `section list [--kind K]`.
fn section_list<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> Answer {
    let prefix = match flag(args, "--kind") {
        Some(k) => format!("{SECTIONS_PREFIX}{k}/"),
        None => SECTIONS_PREFIX.to_string(),
    };
    let (items, list_rev) = match store.list(&[&prefix], &Selector::Everything) {
        Ok(x) => x,
        Err(e) => return cannot(e),
    };
    let (sections, undecodable) = sections_of(&items, call);
    Answer::Ok(json!({ "sections": sections, "undecodable": undecodable, "list_rev": list_rev }))
}

/// `section snapshot`: every section at one revision.
fn section_snapshot<B: Backend>(store: &Contract<B>, call: &Call) -> Answer {
    let (items, list_rev) = match store.list(&[SECTIONS_PREFIX], &Selector::Everything) {
        Ok(x) => x,
        Err(e) => return cannot(e),
    };
    let (sections, undecodable) = sections_of(&items, call);
    Answer::Ok(json!({ "sections": sections, "undecodable": undecodable, "list_rev": list_rev }))
}

/// A spec document: the shape of a composite resource of a section kind.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecDoc {
    #[serde(rename = "apiVersion")]
    api_version: String,
    kind: String,
    metadata: SpecMeta,
    #[serde(default)]
    spec: std::collections::BTreeMap<String, Target>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct SpecMeta {
    name: String,
}

fn parse_spec_doc(v: &Value) -> Result<SpecDoc, Refusal> {
    serde_path_to_error::deserialize(v).map_err(|e| {
        let path = e.path().to_string();
        let field = if path.is_empty() || path == "." {
            "spec document".into()
        } else {
            path
        };
        Refusal::new(field, "schema", e.inner().to_string())
    })
}

/// How far past this store's clock an owner's `observedAt` may be.
const CLOCK_SKEW_SECS: u64 = 60;

/// How often a write that lost its compare to a concurrent one is re-planned.
const ATTEMPTS: usize = 5;

/// `section apply-spec --actor compose` (body on stdin): the operator's targets. A changed
/// spec bumps `generation`; an unchanged one writes nothing.
fn apply_spec<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> (Answer, String) {
    let doc = match body(args).and_then(|v| parse_spec_doc(&v).map_err(Answer::from)) {
        Ok(d) => d,
        Err(a) => return (a, "unknown".into()),
    };
    let kind = doc.kind.clone();
    (apply_spec_doc(store, args, call, doc), kind)
}

fn apply_spec_doc<B: Backend>(
    store: &Contract<B>,
    args: &[String],
    call: &Call,
    doc: SpecDoc,
) -> Answer {
    let actor = match required(args, "--actor") {
        Ok(a) => a,
        Err(a) => return a,
    };
    if actor != COMPOSE {
        return refuse(
            "actor",
            "ownership",
            format!("spec is written only by the operator's apply ({COMPOSE}), not {actor:?}"),
        );
    }
    if doc.api_version != section::API_VERSION {
        return refuse(
            "apiVersion",
            "api-version",
            format!("{:?} is not {:?}", doc.api_version, section::API_VERSION),
        );
    }
    let kind = match registered(&doc.kind) {
        Ok(k) => k,
        Err(r) => return r.into(),
    };
    let key = section_key(kind.name, &doc.metadata.name);
    for attempt in 0..ATTEMPTS {
        let existing = match read_section(store, &key) {
            Ok(e) => e,
            Err(a) => return a,
        };
        let (mut s, prev) = match existing {
            Some((mut s, item)) => {
                call.heard.overlay(&item, &mut s);
                (s, Some(item.mod_rev))
            }
            None => (
                Section {
                    api_version: section::API_VERSION.into(),
                    kind: kind.name.into(),
                    metadata: SectionMeta {
                        name: doc.metadata.name.clone(),
                        owner: kind.owner.into(),
                        generation: Some(0),
                        ..SectionMeta::default()
                    },
                    spec: Default::default(),
                    status: Default::default(),
                    flow: Default::default(),
                    distance: None,
                    actions: Vec::new(),
                },
                None,
            ),
        };
        let generation = s.metadata.generation.unwrap_or(0);
        if prev.is_some() && s.spec == doc.spec {
            return Answer::Ok(
                json!({ "applied": false, "generation": generation, "resourceVersion": s.metadata.resource_version }),
            );
        }
        s.spec = doc.spec.clone();
        s.metadata.generation = Some(generation + 1);
        s.metadata.resource_version = None;
        if let Err(r) = admit(&s) {
            return r.into();
        }
        let t = Txn::new()
            .when(Compare::ModRev(key.clone(), prev))
            .put(&key, stored(&s));
        let req = Request::new(
            &format!("{}/{attempt}", call.request),
            COMPOSE,
            "lc.section.apply-spec",
        );
        match store.txn(&t, &req) {
            Ok(r) if r.succeeded => {
                return Answer::Ok(
                    json!({ "applied": true, "generation": generation + 1, "resourceVersion": r.rev.to_string() }),
                )
            }
            Ok(_) => continue,
            Err(e) => return cannot(e),
        }
    }
    cannot(format!(
        "{key} kept moving under {ATTEMPTS} attempts; retry"
    ))
}

/// `section publish-status --actor A --expect-rev R` (body on stdin): the owner's status, flow,
/// distance and actions, compared on the revision it read (0: the section does not exist). One
/// that moves only `observedAt` commits nothing and answers that revision, until
/// [`due_rewrite`].
fn publish_status<B: Backend>(
    store: &Contract<B>,
    args: &[String],
    call: &Call,
) -> (Answer, String) {
    let s = match body(args).and_then(|v| parse_section(&v).map_err(Answer::from)) {
        Ok(s) => s,
        Err(a) => return (a, "unknown".into()),
    };
    let kind = s.kind.clone();
    (publish(store, args, call, s), kind)
}

pub fn publish<B: Backend>(
    store: &Contract<B>,
    args: &[String],
    call: &Call,
    mut s: Section,
) -> Answer {
    let actor = match required(args, "--actor") {
        Ok(a) => a,
        Err(a) => return a,
    };
    let expect: u64 = match required(args, "--expect-rev").map(|r| r.parse()) {
        Ok(Ok(r)) => r,
        Ok(Err(_)) => return cannot("--expect-rev must be a non-negative integer"),
        Err(a) => return a,
    };
    let kind = match registered(&s.kind) {
        Ok(k) => k,
        Err(r) => return r.into(),
    };
    if actor != kind.owner {
        return refuse(
            "actor",
            "ownership",
            format!(
                "{} status is written only by {:?}, not {actor:?}",
                kind.name, kind.owner
            ),
        );
    }
    // The schema judges the body before the store's revision does, so a malformed write is
    // refused for what is wrong with it, whatever revision it names.
    if let Err(r) = admit_publish(&s) {
        return r.into();
    }
    let key = section_key(kind.name, &s.metadata.name);
    let existing = match read_section(store, &key) {
        Ok(e) => e,
        Err(a) => return a,
    };
    let at = existing.as_ref().map_or(0, |(_, i)| i.mod_rev.main);
    if at != expect {
        return refuse(
            "--expect-rev",
            "revision",
            format!("{key} is at {at}, not {expect}: re-read and republish"),
        );
    }
    let (spec, generation) = existing.as_ref().map_or((Default::default(), 0), |(e, _)| {
        (e.spec.clone(), e.metadata.generation.unwrap_or(0))
    });
    if !s.spec.is_empty() && s.spec != spec {
        return refuse(
            "spec",
            "ownership",
            format!("spec is written only by the operator's apply ({COMPOSE})"),
        );
    }
    if s.metadata.generation.is_some_and(|g| g != generation) {
        return refuse(
            "metadata.generation",
            "generation",
            format!("is the store's, {generation}"),
        );
    }
    if s.status.observed_generation > generation {
        return refuse(
            "status.observedGeneration",
            "generation",
            format!(
                "{} is past the section's generation {generation}",
                s.status.observed_generation
            ),
        );
    }
    s.spec = spec;
    s.metadata.generation = Some(generation);
    if let Err(r) = admit_publish(&s) {
        return r.into();
    }
    // A future stamp would read fresh until the clock caught up with it.
    let observed = s
        .metadata
        .observed_at
        .as_deref()
        .and_then(section::parse_rfc3339);
    if observed.is_some_and(|o| o > call.now_ms / 1000 + CLOCK_SKEW_SECS) {
        return refuse(
            "metadata.observedAt",
            "time",
            format!("is more than {CLOCK_SKEW_SECS}s past this store's clock"),
        );
    }
    if let Some((e, item)) = &existing {
        if same_but_observed(e, &s) && !due_rewrite(e, &s, call.now_ms) {
            if let Some(observed) = &s.metadata.observed_at {
                call.heard.hear(&key, item.mod_rev, observed);
            }
            return Answer::Ok(
                json!({ "published": true, "generation": generation, "resourceVersion": at.to_string() }),
            );
        }
    }
    let prev = existing.map(|(_, i)| i.mod_rev);
    let t = Txn::new()
        .when(Compare::ModRev(key.clone(), prev))
        .put(&key, stored(&s));
    let req = Request::new(call.request, &actor, "lc.section.publish-status");
    match store.txn(&t, &req) {
        Ok(r) if r.succeeded => Answer::Ok(
            json!({ "published": true, "generation": generation, "resourceVersion": r.rev.to_string() }),
        ),
        Ok(_) => refuse(
            "--expect-rev",
            "revision",
            format!("{key} moved before the write: re-read and republish"),
        ),
        Err(e) => cannot(e),
    }
}

/// A lock resource these verbs may take: not a claim, which only the bead machine takes.
fn resource(args: &[String]) -> Result<String, Answer> {
    let r = positional(args, "<resource>")?;
    if r.chars().any(char::is_whitespace) || r.starts_with(&keys::claim_resource("")) {
        return Err(refuse(
            "resource",
            "resource",
            format!("{r:?} is not a resource these verbs lock"),
        ));
    }
    Ok(r)
}

fn ttl_ms(args: &[String]) -> Result<Option<u64>, Answer> {
    let Some(s) = flag(args, "--ttl") else {
        return Ok(None);
    };
    match s.parse::<u64>() {
        Ok(n) if n > 0 => Ok(Some(n.saturating_mul(1000))),
        _ => Err(refuse(
            "--ttl",
            "ttl",
            format!("{s:?} is not a positive number of seconds"),
        )),
    }
}

fn lock_error(e: Error) -> Answer {
    match e {
        Error::Locked { resource, token } => refuse(
            "resource",
            "locked",
            format!("{resource} is held under token {}", token_text(token)),
        ),
        Error::LockLost { resource } => refuse(
            "--token",
            "lock-lost",
            format!("{resource}'s lock has expired or is held under another token"),
        ),
        Error::LockTtlBelowMinimum { min_ms, got_ms } => refuse(
            "--ttl",
            "ttl",
            format!("{got_ms} ms is below the {min_ms} ms minimum"),
        ),
        other => cannot(other),
    }
}

/// `lock acquire <resource> --ttl S --holder H`: the fencing token is the lock's `create_rev`.
fn lock_acquire<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> (Answer, String) {
    let answer = (|| {
        let r = resource(args)?;
        let holder = required(args, "--holder")?;
        let ttl = ttl_ms(args)?.ok_or_else(|| cannot("--ttl is required"))?;
        let req = Request::new(call.request, &holder, "lc.lock.acquire");
        let fence = store.lock(&r, ttl, &req).map_err(lock_error)?;
        Ok(Answer::Ok(
            json!({ "resource": r, "token": token_text(fence.token), "holder": holder, "ttl_secs": ttl / 1000 }),
        ))
    })();
    (answer.unwrap_or_else(|a| a), "lock".into())
}

fn holder_fence(args: &[String]) -> Result<(Fence, String), Answer> {
    let r = resource(args)?;
    let token = parse_token(&required(args, "--token")?)?;
    let holder = flag(args, "--holder").unwrap_or_else(|| "lock-holder".into());
    Ok((Fence { resource: r, token }, holder))
}

/// `lock renew <resource> --token T [--ttl S]`.
fn lock_renew<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> (Answer, String) {
    let answer = (|| {
        let (fence, holder) = holder_fence(args)?;
        let req = Request::new(call.request, &holder, "lc.lock.renew");
        match ttl_ms(args)? {
            Some(ttl) => store.renew_for(&fence, ttl, &req),
            None => store.renew(&fence, &req),
        }
        .map_err(lock_error)?;
        Ok(Answer::Ok(
            json!({ "resource": fence.resource, "token": token_text(fence.token), "renewed": true }),
        ))
    })();
    (answer.unwrap_or_else(|a| a), "lock".into())
}

/// `lock release <resource> --token T`.
fn lock_release<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> (Answer, String) {
    let answer = (|| {
        let (fence, holder) = holder_fence(args)?;
        let req = Request::new(call.request, &holder, "lc.lock.release");
        store.release(&fence, &req).map_err(lock_error)?;
        Ok(Answer::Ok(
            json!({ "resource": fence.resource, "released": true }),
        ))
    })();
    (answer.unwrap_or_else(|a| a), "lock".into())
}

/// `lock show <resource>`: the live lock's token and TTL left, and, for a round's lease
/// (`round/<repo>/<batch>`), the holder its batch record names under that token. 1 when no live
/// lock holds it.
fn lock_show<B: Backend>(store: &Contract<B>, args: &[String], call: &Call) -> Answer {
    (|| {
        let r = resource(args)?;
        let key = format!("{LOCKS_PREFIX}{r}");
        let live = store
            .get(&key)
            .map_err(cannot)?
            .and_then(|l| Some((l.create_rev, l.lock_expires_at_ms?)));
        let Some((token, expires)) = live else {
            return Ok(Answer::Missing(json!({ "resource": r, "held": false })));
        };
        let holder = match r.strip_prefix("round/") {
            Some(round) => round_holder(store, &format!("{}{round}", keys::BATCHES), token)?,
            None => None,
        };
        Ok(Answer::Ok(json!({
            "resource": r,
            "held": true,
            "token": token_text(token),
            "holder": holder,
            "ttl_left_secs": expires.saturating_sub(call.now_ms) / 1000,
        })))
    })()
    .unwrap_or_else(|a| a)
}

/// The holder a round's batch record names, when its last lease token is `token`.
fn round_holder<B: Backend>(
    store: &Contract<B>,
    record: &str,
    token: Rev,
) -> Result<Option<String>, Answer> {
    let Some(item) = store.get(record).map_err(cannot)? else {
        return Ok(None);
    };
    let d = &item.value.data;
    let last = d.get("last_lease_token");
    let named = last.and_then(|t| {
        Some(Rev::new(
            t.get("main")?.as_u64()?,
            u32::try_from(t.get("sub")?.as_u64()?).ok()?,
        ))
    });
    Ok((named == Some(token))
        .then(|| {
            d.get("lease_holder")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .flatten())
}

#[cfg(test)]
mod tests;
