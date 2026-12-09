//! What the scheduler and the round programs read from git, recorded for lc-serve to answer from,
//! so no served verb runs git. `git-fact put <kind> --json <body>` and `git-fact get <kind> <key…>`.
//! `range` is pinned to its two SHAs, so a put of an existing key changes nothing.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use state_store::{Backend, Compare, Object, Request, Result, Selector, Txn};

use super::keys;
use super::store::Store;
use crate::{flag, CANNOT_TELL, REFUSED};

pub const VERB: &str = "git-fact";

/// The programs (a caller is `<program>` or `<program>/<subcommand>`) that may record a fact: the
/// scheduler, the batcher and the queue it runs record `range`.
const WRITERS: &[&str] = &["spira-runtime", "batcher", "queue"];

/// Kinds no program records or reads any longer, whose records serve deletes.
const RETIRED_KINDS: &[&str] = &["unpublished"];

fn range_key(repo: &str, base: &str, tip: &str) -> String {
    format!(
        "{}range/{}/{}/{}",
        keys::GIT_FACTS,
        keys::component(repo),
        keys::component(base),
        keys::component(tip)
    )
}

impl<B: Backend> Store<B> {
    /// Deletes every record of a retired kind, answering how many went.
    pub fn forget_retired_git_facts(&self, req: &Request) -> Result<usize> {
        let prefixes: Vec<String> = RETIRED_KINDS
            .iter()
            .map(|k| format!("{}{k}/", keys::GIT_FACTS))
            .collect();
        let prefixes: Vec<&str> = prefixes.iter().map(String::as_str).collect();
        let (items, _) = self.contract().list(&prefixes, &Selector::Everything)?;
        if items.is_empty() {
            return Ok(0);
        }
        let txn = items.iter().fold(Txn::new(), |t, i| t.delete(&i.key));
        self.contract().txn(&txn, req)?;
        Ok(items.len())
    }

    /// The commits of `tip ^base` as recorded, or `None` when none was.
    pub fn git_fact_range(
        &self,
        repo: &str,
        base: &str,
        tip: &str,
    ) -> Result<Option<BTreeSet<String>>> {
        Ok(self.contract().get(&range_key(repo, base, tip))?.map(|i| {
            i.value.data["commits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        }))
    }

    /// A pinned range never changes: the put is refused by its own compare when the key exists.
    pub fn put_git_fact_range(
        &self,
        repo: &str,
        base: &str,
        tip: &str,
        commits: &[String],
        req: &Request,
    ) -> Result<()> {
        let key = range_key(repo, base, tip);
        let t = Txn::new()
            .when(Compare::ModRev(key.clone(), None))
            .put(&key, Object::new(json!({ "commits": commits })));
        self.contract().txn(&t, req).map(|_| ())
    }
}

fn text<'a>(v: &'a Value, k: &str) -> Option<&'a str> {
    v[k].as_str().filter(|s| !s.is_empty())
}

pub fn run<B: Backend>(
    store: &Store<B>,
    args: &[String],
    request: &str,
    caller: &str,
) -> (i32, String) {
    let cannot = |why: String| (CANNOT_TELL, format!("cannot tell: {why}"));
    match (
        args.get(1).map(String::as_str),
        args.get(2).map(String::as_str),
    ) {
        (Some("put"), Some(kind)) => {
            let program = caller.split('/').next().unwrap_or("");
            if !WRITERS.contains(&program) {
                return (
                    REFUSED,
                    format!(
                        "git-fact put {kind}: {caller} may not record it; only {} do",
                        WRITERS.join(", ")
                    ),
                );
            }
            let Some(body) = flag(args, "--json") else {
                return cannot("git-fact put: --json <body> is required".into());
            };
            let Ok(v) = serde_json::from_str::<Value>(&body) else {
                return cannot("git-fact put: the body is not JSON".into());
            };
            let req = Request::new(request, program, "lc.git-fact");
            let put = match kind {
                "range" => put_range(store, &v, &req),
                other => return cannot(format!("git-fact put: no kind {other:?} (range)")),
            };
            match put {
                Ok(Ok(())) => (0, json!({ "recorded": kind }).to_string()),
                Ok(Err(why)) => cannot(format!("git-fact put {kind}: {why}")),
                Err(e) => cannot(e.to_string()),
            }
        }
        (Some("get"), Some("range")) => match (args.get(3), args.get(4), args.get(5)) {
            (Some(repo), Some(base), Some(tip)) => match store.git_fact_range(repo, base, tip) {
                Ok(Some(c)) => (0, json!(c).to_string()),
                Ok(None) => cannot(format!("git-fact get range {repo} {base} {tip}: no record")),
                Err(e) => cannot(e.to_string()),
            },
            _ => cannot("git-fact get range <repo> <base> <tip>".into()),
        },
        _ => {
            cannot("usage: git-fact put range --json <body> | get range <repo> <base> <tip>".into())
        }
    }
}

fn put_range<B: Backend>(
    store: &Store<B>,
    v: &Value,
    req: &Request,
) -> Result<std::result::Result<(), String>> {
    let (Some(repo), Some(base), Some(tip), Some(commits)) = (
        text(v, "repo"),
        text(v, "base"),
        text(v, "tip"),
        v["commits"].as_array(),
    ) else {
        return Ok(Err("repo, base, tip and commits are required".into()));
    };
    let commits: Vec<String> = commits
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();
    store
        .put_git_fact_range(repo, base, tip, &commits, req)
        .map(Ok)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtime::ports::VirtualClock;
    use state_store::{Config, Contract, MemBackend, Ports};

    fn store() -> Store<MemBackend> {
        let clock = VirtualClock::new(100_000);
        Store::new(
            Contract::open(
                MemBackend::new(),
                Ports::virtual_clock(&clock),
                Config {
                    min_lock_ttl_ms: 1_000,
                },
            )
            .unwrap(),
            1_000,
        )
    }

    fn git_fact(s: &Store<MemBackend>, caller: &str, argv: &[&str]) -> (i32, String) {
        let args: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        run(s, &args, &format!("t/{argv:?}"), caller)
    }

    fn put(s: &Store<MemBackend>, kind: &str, body: Value) -> (i32, String) {
        git_fact(
            s,
            "spira-runtime",
            &["git-fact", "put", kind, "--json", &body.to_string()],
        )
    }

    #[test_id(t23v4mt)]
    #[test]
    fn a_program_that_is_not_a_writer_is_refused_and_nothing_is_recorded() {
        let s = store();
        let body = json!({ "repo": "r", "base": "b", "tip": "t", "commits": [] }).to_string();
        for caller in ["spira-lc", "-", "dwarf/work", "spira-runtimes", "dwarf"] {
            let (code, out) = git_fact(&s, caller, &["git-fact", "put", "range", "--json", &body]);
            assert_eq!(code, REFUSED, "{caller}: {out}");
        }
        assert_eq!(s.git_fact_range("r", "b", "t").unwrap(), None);
        for caller in ["batcher", "queue/round", "spira-runtime"] {
            assert_eq!(
                git_fact(&s, caller, &["git-fact", "put", "range", "--json", &body]).0,
                0,
                "{caller}"
            );
        }
    }

    #[test_id(ty8938n)]
    #[test]
    fn a_permitted_writer_putting_an_unknown_kind_is_told_the_kinds_and_a_stranger_is_refused() {
        let s = store();
        let argv =
            |caller: &str| git_fact(&s, caller, &["git-fact", "put", "bogus", "--json", "{}"]);
        let (code, out) = argv("batcher");
        assert_eq!(code, CANNOT_TELL);
        assert!(out.contains("no kind"), "{out}");
        assert_eq!(argv("dwarf").0, REFUSED);
    }

    #[test_id(twrzfe1)]
    #[test]
    fn serve_start_deletes_the_records_of_a_retired_kind_and_keeps_every_range() {
        let s = store();
        let req = Request::new("t/seed", "spira-runtime", "t");
        let retired = format!("{}unpublished/r", keys::GIT_FACTS);
        s.contract()
            .txn(
                &Txn::new().put(&retired, Object::new(json!({ "count": 2 }))),
                &req,
            )
            .unwrap();
        assert_eq!(
            put(
                &s,
                "range",
                json!({ "repo": "r", "base": "b", "tip": "t", "commits": ["c1"] })
            )
            .0,
            0
        );
        let forgot = Request::new("t/forget", "spira-lc", "t");
        assert_eq!(s.forget_retired_git_facts(&forgot).unwrap(), 1);
        assert!(s.contract().get(&retired).unwrap().is_none());
        assert_eq!(
            s.git_fact_range("r", "b", "t").unwrap(),
            Some(["c1".to_string()].into())
        );
        assert_eq!(
            s.forget_retired_git_facts(&forgot).unwrap(),
            0,
            "a second start finds none"
        );
    }

    #[test_id(t77940l)]
    #[test]
    fn a_range_is_pinned_to_its_shas_and_a_second_put_of_the_key_changes_nothing() {
        let s = store();
        let body =
            |commits: &[&str]| json!({ "repo": "r", "base": "b", "tip": "t", "commits": commits });
        assert_eq!(put(&s, "range", body(&["c1", "c2"])).0, 0);
        assert_eq!(put(&s, "range", body(&["other"])).0, 0);
        assert_eq!(
            s.git_fact_range("r", "b", "t").unwrap(),
            Some(["c1", "c2"].map(String::from).into())
        );
        assert_eq!(s.git_fact_range("r", "b", "t2").unwrap(), None);
        let (code, out) = git_fact(&s, "-", &["git-fact", "get", "range", "r", "b", "t"]);
        assert_eq!((code, out.as_str()), (0, r#"["c1","c2"]"#));
    }

    #[test_id(t9w3b9f)]
    #[test]
    fn a_range_with_no_commits_is_a_fact_not_an_absence() {
        let s = store();
        assert_eq!(
            put(
                &s,
                "range",
                json!({ "repo": "r", "base": "b", "tip": "t", "commits": [] })
            )
            .0,
            0
        );
        assert_eq!(
            s.git_fact_range("r", "b", "t").unwrap(),
            Some(BTreeSet::new())
        );
    }

    #[test_id(tu8arkc)]
    #[test]
    fn a_repo_name_with_a_slash_cannot_reach_another_repos_key() {
        let s = store();
        put(
            &s,
            "range",
            json!({ "repo": "a/b", "base": "x", "tip": "y", "commits": ["c"] }),
        );
        assert_eq!(s.git_fact_range("a", "b/x", "y").unwrap(), None);
    }
}
