use decider::{Asked, Decider, Decision, Effect, Event, Facts, Input, Outcome, Request};

use super::*;

/// 2026-10-21T00:00:00Z in epoch milliseconds, the day the upstream fixtures are judged on.
const TODAY_MS: u64 = 1_792_540_800_000;

fn channel(stable: &str) -> String {
    format!("[pkg.rust]\nversion = \"{stable} (abc 2026-01-01)\"\n")
}

fn toolchain(v: &str) -> String {
    format!("[toolchain]\nchannel = \"{v}\"\n")
}

fn repo(name: &str, files: &[(&str, &str)]) -> Repo {
    Repo {
        name: name.into(),
        path: format!("r/{name}"),
        ref_: "main".into(),
        files: files
            .iter()
            .map(|(f, t)| (f.to_string(), Some(t.to_string())))
            .collect(),
        naming: BTreeMap::new(),
        packages: None,
    }
}

fn snap(repos: Vec<Repo>) -> Snapshot {
    Snapshot {
        repos,
        rust: Ok(channel("1.94.0")),
        node: Err("node unreachable".into()),
        python: Err("python unreachable".into()),
    }
}

fn stale_rust() -> Snapshot {
    snap(vec![repo(
        "old",
        &[("rust-toolchain.toml", &toolchain("1.92.0"))],
    )])
}

fn with_node(mut s: Snapshot, schedule: &str, index: &str) -> Snapshot {
    s.node = Ok(serde_json::to_string(&NodeTexts {
        schedule: schedule.into(),
        index: index.into(),
    })
    .unwrap());
    s
}

fn node_pinned(nvmrc: &str, schedule: &str) -> Snapshot {
    with_node(
        snap(vec![repo("web", &[(".nvmrc", nvmrc)])]),
        schedule,
        r#"[{"version":"v22.11.0","lts":"Jod"}]"#,
    )
}

fn live_rows(rows: &[(&str, &str, &str, &str)]) -> Facts {
    let rows: Vec<serde_json::Value> = rows
        .iter()
        .map(|(id, state, title, repo)| {
            serde_json::json!({"bead_id": id, "state": state, "title": title, "repo": repo})
        })
        .collect();
    Facts {
        reads: [
            (LIVE.to_string(), serde_json::to_string(&rows).unwrap()),
            (JOBS.to_string(), "[]".to_string()),
        ]
        .into(),
        ..Facts::default()
    }
}

fn call(event: &Event, carried: &Carry, facts: Result<&Facts, &str>, now_ms: u64) -> Decision<Carry> {
    call_with(&Config::default(), event, carried, facts, now_ms)
}

fn call_with(
    config: &Config,
    event: &Event,
    carried: &Carry,
    facts: Result<&Facts, &str>,
    now_ms: u64,
) -> Decision<Carry> {
    Decide::default().decide(&Input {
        event,
        now_ms,
        facts,
        delivered: &[],
        carried,
        config,
    })
}

fn observed(s: &Snapshot) -> Event {
    Event::Answered {
        asked: Asked {
            name: OBSERVE.into(),
            input: String::new(),
        },
        outcome: Outcome::Succeeded(serde_json::to_string(s).unwrap()),
    }
}

/// The turn on the observe's answer of `s` at `now_ms`, the store printing `facts`.
fn turn(carried: &Carry, s: &Snapshot, facts: &Facts, now_ms: u64) -> Decision<Carry> {
    call(&observed(s), carried, Ok(facts), now_ms)
}

fn requests<'a>(d: &'a Decision<Carry>, name: &str) -> Vec<&'a Request> {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == name => Some(r),
            _ => None,
        })
        .collect()
}

fn metrics_of(d: &Decision<Carry>) -> Metrics {
    let m = requests(d, METRICS);
    assert_eq!(m.len(), 1, "one metrics push a turn");
    serde_json::from_str(&m[0].input).unwrap()
}

fn bump(d: &Decision<Carry>) -> Bump {
    let b = requests(d, FILE_BUMP);
    assert_eq!(b.len(), 1, "{:?}", d.effects);
    serde_json::from_str(&b[0].input).unwrap()
}

#[test_id(tj7q2fe)]
#[test]
fn a_wake_asks_one_probe_of_the_observe_and_nothing_else_not_even_a_wake() {
    assert_eq!(
        Decide::default().declares(),
        [
            Ask::read(LIVE, ["list", "--live"].map(Arg::text).to_vec()),
            Ask::read(
                JOBS,
                vec![
                    Arg::text("list"),
                    Arg::text("--ids"),
                    Arg::carried("/asking", NO_JOBS) // not a path: a JSON pointer into the carry
                ]
            ),
        ]
    );
    let d = call(&Event::Woke, &Carry::default(), Ok(&Facts::default()), TODAY_MS);
    match d.effects.as_slice() {
        [Effect::Probe(r)] => {
            assert_eq!((r.name.as_str(), r.input.as_str()), (OBSERVE, ""));
            assert_eq!(r.deadline_ms, OBSERVE_DEADLINE_MS);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
}

#[test_id(tz4c9ud)]
#[test]
fn a_rust_pin_two_releases_behind_files_one_keyed_bump_under_the_builder_persona() {
    let d = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), TODAY_MS);
    let r = requests(&d, FILE_BUMP);
    assert_eq!(r.len(), 1, "{:?}", d.effects);
    assert_eq!(r[0].key, "watch.runtime:old:rust");
    assert_eq!(r[0].deadline_ms, FILE_DEADLINE_MS);
    let b = bump(&d);
    assert_eq!((b.key.as_str(), b.repo.as_str()), ("old\trust", "old"));
    assert_eq!(b.persona, PERSONA);
    assert_eq!(b.title, "bump rust 1.92.0 to 1.94.0");
    assert!(b.body.contains("- rust-toolchain.toml"), "{}", b.body);
    assert_eq!(needles(&stale_rust().repos[0]), ["1.92.0"]);
    assert_eq!(d.carry, Carry::default());
}

#[test_id(tg6e1pk)]
#[test]
fn a_turn_that_files_counts_it_in_its_one_metrics_push_keyed_by_the_turn_time() {
    let d = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), 7_000);
    assert_eq!(metrics_of(&d), Metrics { cannot_check: 0, filed: 1, refused: 0 });
    let m = requests(&d, METRICS)[0];
    assert_eq!(m.key, "watch.runtime:metrics:7000");
    assert_eq!(m.deadline_ms, ACT_DEADLINE_MS);
    assert!(requests(&d, LOG).is_empty());
}

#[test_id(tn8w3sa)]
#[test]
fn a_pin_on_stable_or_within_the_grace_files_nothing_and_only_pushes_metrics() {
    let s = snap(vec![
        repo("current", &[("rust-toolchain.toml", &toolchain("1.94.0"))]),
        repo("grace", &[("rust-toolchain.toml", &toolchain("1.93.1"))]),
    ]);
    let d = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS);
    assert_eq!(d.effects.len(), 1, "{:?}", d.effects);
    assert_eq!(metrics_of(&d), Metrics::default());
}

#[test_id(tb5h7yq)]
#[test]
fn a_node_support_table_past_end_of_life_files_one_bump_and_a_supported_pin_files_none() {
    let mut s = with_node(
        snap(vec![repo("web", &[(".nvmrc", "v18.20.0\n")])]),
        r#"{"v18":{"end":"2025-04-30"},"v22":{"end":"2027-04-30"}}"#,
        r#"[{"version":"v22.11.0","lts":"Jod"}]"#,
    );
    s.repos.push(repo("ok", &[(".nvmrc", "22\n")]));
    let d = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS);
    let b = bump(&d);
    assert_eq!(b.key, "web\tnode");
    assert_eq!(b.title, "bump node 18.20.0 to 22.11.0");
}

#[test_id(tf2k6ra)]
#[test]
fn end_of_life_is_judged_at_the_turn_time_so_a_line_ending_today_is_stale_and_one_ending_tomorrow_is_not(
) {
    let s = node_pinned("18\n", r#"{"v18":{"end":"2026-10-21"},"v22":{"end":"2027-04-30"}}"#);
    let on_the_day = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS + 3_600_000);
    assert_eq!(requests(&on_the_day, FILE_BUMP).len(), 1);
    let day_before = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS - 1);
    assert!(requests(&day_before, FILE_BUMP).is_empty(), "{:?}", day_before.effects);
}

#[test_id(tu9d4mc)]
#[test]
fn a_pin_with_a_live_bump_in_the_ledger_is_not_filed_again() {
    let carry = Carry {
        ledger: [("old\trust".to_string(), "sp-filed".to_string())].into(),
        ..Carry::default()
    };
    let facts = live_rows(&[("sp-filed", "READY", "anything", "old")]);
    let d = turn(&carry, &stale_rust(), &facts, TODAY_MS);
    assert!(requests(&d, FILE_BUMP).is_empty(), "{:?}", d.effects);
    assert_eq!(metrics_of(&d).filed, 0);
}

#[test_id(tw3y8ge)]
#[test]
fn a_ledgered_bump_that_has_landed_is_filed_again() {
    let carry = Carry {
        ledger: [("old\trust".to_string(), "sp-filed".to_string())].into(),
        ..Carry::default()
    };
    let facts = live_rows(&[("sp-filed", "LANDED", "bump rust", "old")]);
    let d = turn(&carry, &stale_rust(), &facts, TODAY_MS);
    assert_eq!(requests(&d, FILE_BUMP).len(), 1);
}

#[test_id(te6s1nz)]
#[test]
fn a_live_bead_of_the_repo_titled_as_a_bump_of_the_runtime_counts_as_open_whoever_filed_it() {
    let facts = live_rows(&[("sp-hand", "WORKING", "Upgrade Rust to 1.94", "old")]);
    let d = turn(&Carry::default(), &stale_rust(), &facts, TODAY_MS);
    assert!(requests(&d, FILE_BUMP).is_empty(), "{:?}", d.effects);
    assert_eq!(metrics_of(&d).filed, 0);
}

#[test_id(ts0p5wb)]
#[test]
fn a_live_bump_of_another_runtime_or_another_repo_or_a_landed_one_does_not_stop_the_filing() {
    let facts = live_rows(&[
        ("sp-n", "READY", "bump node", "old"),
        ("sp-o", "READY", "bump rust", "other"),
        ("sp-l", "LANDED", "bump rust", "old"),
    ]);
    let d = turn(&Carry::default(), &stale_rust(), &facts, TODAY_MS);
    assert_eq!(requests(&d, FILE_BUMP).len(), 1);
}

#[test_id(tk8x2hd)]
#[test]
fn an_upstream_that_cannot_be_read_files_nothing_and_logs_each_cannot_check_once() {
    let mut s = stale_rust();
    s.rust = Err("rust upstream down".into());
    s.repos.push(repo("web", &[(".nvmrc", "18\n")]));
    let d = turn(&Carry::default(), &s, &live_rows(&[]), 9_000);
    assert!(requests(&d, FILE_BUMP).is_empty());
    let logs = requests(&d, LOG);
    assert_eq!(logs.len(), 2, "{:?}", d.effects);
    assert!(logs
        .iter()
        .all(|l| l.input.starts_with("runtime-watch: cannot check — ")));
    assert!(logs[0].input.contains("old rust"), "{}", logs[0].input);
    assert!(logs[1].input.contains("web node"), "{}", logs[1].input);
    assert_eq!(logs[0].key, "watch.runtime:log:9000:0");
    assert_eq!(logs[1].key, "watch.runtime:log:9000:1");
    assert_eq!(metrics_of(&d), Metrics { cannot_check: 2, filed: 0, refused: 0 });
}

#[test_id(ta4j7vu)]
#[test]
fn a_node_pin_the_upstream_does_not_list_is_cannot_check_not_a_filing() {
    let s = node_pinned("17\n", r#"{"v22":{"end":"2027-04-30"}}"#);
    let d = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS);
    assert!(requests(&d, FILE_BUMP).is_empty());
    assert_eq!(metrics_of(&d).cannot_check, 1);
}

#[test_id(tq1c6ne)]
#[test]
fn a_turn_files_no_more_than_ten_bumps() {
    let repos = (0..12)
        .map(|i| repo(&format!("r{i:02}"), &[("rust-toolchain.toml", &toolchain("1.80.0"))]))
        .collect();
    let d = turn(&Carry::default(), &snap(repos), &live_rows(&[]), TODAY_MS);
    assert_eq!(requests(&d, FILE_BUMP).len(), MAX_FILES);
    assert_eq!(metrics_of(&d).filed, MAX_FILES as u64);
}

#[test_id(tx5m9yg)]
#[test]
fn the_next_wake_is_the_start_of_the_day_the_earliest_pinned_line_ends() {
    let s = node_pinned("22\n", r#"{"v22":{"end":"2027-04-30"},"v24":{"end":"2030-04-30"}}"#);
    let d = turn(&Carry::default(), &s, &live_rows(&[]), TODAY_MS);
    assert_eq!(d.next_wake_ms, Some(1_809_043_200_000));
}

#[test_id(th3r8kq)]
#[test]
fn a_line_already_past_its_end_is_not_a_wake_and_nor_is_an_unpinned_one() {
    let past = node_pinned("18\n", r#"{"v18":{"end":"2025-04-30"},"v22":{"end":"2027-04-30"}}"#);
    let d = turn(&Carry::default(), &past, &live_rows(&[]), TODAY_MS);
    assert_eq!(requests(&d, FILE_BUMP).len(), 1);
    assert_eq!(d.next_wake_ms, None);
    let bare = turn(&Carry::default(), &snap(vec![repo("bare", &[])]), &live_rows(&[]), TODAY_MS);
    assert_eq!(metrics_of(&bare), Metrics::default());
    assert_eq!(bare.next_wake_ms, None);
}

#[test_id(tc7v2ds)]
#[test]
fn a_succeeded_filing_records_the_trimmed_bead_id_under_the_ledger_key_and_asks_nothing() {
    let d = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), TODAY_MS);
    let ended = Event::Answered {
        asked: Asked {
            name: FILE_BUMP.into(),
            input: requests(&d, FILE_BUMP)[0].input.clone(),
        },
        outcome: Outcome::Succeeded("  sp-new\n".into()),
    };
    let after = call(&ended, &Carry::default(), Ok(&Facts::default()), TODAY_MS);
    assert_eq!(
        after.carry.ledger.get("old\trust").map(String::as_str),
        Some("sp-new")
    );
    assert!(after.effects.is_empty() && after.next_wake_ms.is_none());
}

#[test_id(tl0b4wf)]
#[test]
fn a_filing_that_answered_no_id_failed_or_named_an_unreadable_request_leaves_the_ledger_alone() {
    let d = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), TODAY_MS);
    let input = requests(&d, FILE_BUMP)[0].input.clone();
    let ended = |input: &str, outcome| Event::Answered {
        asked: Asked {
            name: FILE_BUMP.into(),
            input: input.into(),
        },
        outcome,
    };
    for event in [
        ended(&input, Outcome::Succeeded(" \n".into())),
        ended("not json", Outcome::Succeeded("sp-x".into())),
    ] {
        let after = call(&event, &Carry::default(), Ok(&Facts::default()), TODAY_MS);
        assert_eq!(after.carry, Carry::default(), "{event:?}");
    }
}

#[test_id(tr4m8cx)]
#[test]
fn a_refused_filing_is_counted_and_logged_and_leaves_the_ledger_alone() {
    let d = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), TODAY_MS);
    let event = Event::Answered {
        asked: Asked {
            name: FILE_BUMP.into(),
            input: requests(&d, FILE_BUMP)[0].input.clone(),
        },
        outcome: Outcome::Failed("refused: may not run `work file`".into()),
    };
    let after = call(&event, &Carry::default(), Ok(&Facts::default()), TODAY_MS);
    assert_eq!(after.carry, Carry::default());
    assert_eq!(metrics_of(&after).refused, 1);
    let log = requests(&after, LOG);
    assert_eq!(log.len(), 1);
    assert!(log[0].input.contains("refused: may not run"), "{}", log[0].input);
}

#[test_id(ty2g6hj)]
#[test]
fn an_observe_that_failed_timed_out_or_answered_unreadably_decides_nothing() {
    let carried = Carry {
        ledger: [("old\trust".to_string(), "sp-1".to_string())].into(),
        ..Carry::default()
    };
    let answered = turn(&carried, &stale_rust(), &live_rows(&[]), TODAY_MS);
    assert!(!answered.effects.is_empty(), "the control decides");
    for outcome in [
        Outcome::Failed("curl exited 22".into()),
        Outcome::TimedOut { lost_at_restart: false },
        Outcome::Succeeded("{".into()),
    ] {
        let event = Event::Answered {
            asked: Asked {
                name: OBSERVE.into(),
                input: String::new(),
            },
            outcome,
        };
        let d = call(&event, &carried, Ok(&live_rows(&[])), TODAY_MS);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!((d.carry, d.next_wake_ms), (carried.clone(), None));
    }
}

#[test_id(tp9n3zm)]
#[test]
fn live_beads_that_could_not_be_read_or_were_not_a_list_decide_nothing_rather_than_file_blind() {
    let unreadable = Facts {
        reads: [(LIVE.to_string(), "not json".to_string()), (JOBS.to_string(), "[]".to_string())].into(),
        ..Facts::default()
    };
    let read = turn(&Carry::default(), &stale_rust(), &live_rows(&[]), TODAY_MS);
    assert_eq!(requests(&read, FILE_BUMP).len(), 1, "the control files");
    for facts in [Err("store down"), Ok(&Facts::default()), Ok(&unreadable)] {
        let d = call(&observed(&stale_rust()), &Carry::default(), facts, TODAY_MS);
        assert!(d.effects.is_empty(), "{:?}", d.effects);
        assert_eq!((d.carry, d.next_wake_ms), (Carry::default(), None));
    }
}

#[test_id(tm6e0ka)]
#[test]
fn a_live_bead_with_no_title_or_repo_as_the_store_prints_it_is_read_and_stops_nothing() {
    let facts = Facts {
        reads: [(
            LIVE.to_string(),
            r#"[{"bead_id":"sp-bare","state":"READY","title":null,"repo":null}]"#.to_string(),
        ), (JOBS.to_string(), "[]".to_string())]
        .into(),
        ..Facts::default()
    };
    let d = turn(&Carry::default(), &stale_rust(), &facts, TODAY_MS);
    assert_eq!(requests(&d, FILE_BUMP).len(), 1, "{:?}", d.effects);
}

const WEEK: u64 = upgrade::WEEK_MS;

fn switched_on() -> Config {
    Config::parse("old:nix old:rust old:packages").unwrap()
}

fn jobs_facts(jobs: &str) -> Facts {
    let mut f = live_rows(&[]);
    f.reads.insert(JOBS.into(), jobs.into());
    f
}

fn upgrade_turn(config: &Config, carry: &Carry, jobs: &str, now_ms: u64) -> Decision<Carry> {
    upgrade_turn_checked(config, carry, jobs, now_ms, upgrade::MOVES)
}

/// `old` declares a packages command; `bare` declares none.
fn upgradable() -> Snapshot {
    let old = Repo { packages: Some("make refresh".into()), ..repo("old", &[]) };
    snap(vec![old, repo("bare", &[])])
}

/// The turn, with each Nix check it asks answered `verdict`.
fn upgrade_turn_checked(config: &Config, carry: &Carry, jobs: &str, now_ms: u64, verdict: &str) -> Decision<Carry> {
    let facts = jobs_facts(jobs);
    let mut d = call_with(config, &observed(&upgradable()), carry, Ok(&facts), now_ms);
    let probes: Vec<Request> = d
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Probe(r) if r.name == NIX_CHECK => Some(r.clone()),
            _ => None,
        })
        .collect();
    for r in probes {
        let event = Event::Answered {
            asked: Asked { name: r.name, input: r.input },
            outcome: Outcome::Succeeded(verdict.into()),
        };
        let a = call_with(config, &event, &d.carry, Ok(&facts), now_ms);
        d.effects.extend(a.effects);
        d.carry = a.carry;
        d.next_wake_ms = [d.next_wake_ms, a.next_wake_ms].into_iter().flatten().min();
    }
    d
}

fn filed_kinds(d: &Decision<Carry>) -> Vec<String> {
    let mut kinds: Vec<String> = requests(d, FILE_BUMP)
        .iter()
        .map(|r| serde_json::from_str::<Bump>(&r.input).unwrap().kind)
        .collect();
    kinds.sort();
    kinds
}

fn answered(d: &Decision<Carry>, carry: &Carry, id: &str) -> Carry {
    d.effects
        .iter()
        .filter_map(|e| match e {
            Effect::Request(r) if r.name == FILE_BUMP => Some(r),
            _ => None,
        })
        .fold(carry.clone(), |c, r| filed(&c, &r.input, id))
}

#[test_id(t4wq9rd)]
#[test]
fn a_kind_switched_on_is_filed_at_once_then_at_the_week_after_its_job_lands_and_never_while_one_is_open() {
    let on = switched_on();
    let first = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
    assert_eq!(filed_kinds(&first), ["nix", "packages", "rust"]);
    let bodies: Vec<String> = requests(&first, FILE_BUMP)
        .iter()
        .map(|r| serde_json::from_str::<Bump>(&r.input).unwrap().body)
        .collect();
    assert!(bodies.iter().any(|b| b.contains("`nix flake update`")));
    assert!(bodies.iter().any(|b| b.contains("`cargo update`")));
    assert!(bodies.iter().any(|b| b.contains("`make refresh`")));

    for kind in upgrade::Kind::ALL {
        one_job_a_week(kind.name());
    }
}

fn one_job_a_week(kind: &str) {
    let on = Config::parse(&format!("old:{kind}")).unwrap();
    let first = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
    let filed_carry = answered(&first, &first.carry, "sp-job");
    let open = r#"[{"bead_id":"sp-job","state":"WORKING"}]"#;
    let waiting = upgrade_turn(&on, &filed_carry, open, TODAY_MS + 30 * WEEK);
    assert!(filed_kinds(&waiting).is_empty(), "{:?}", waiting.effects);

    let landed = r#"[{"bead_id":"sp-job","state":"LANDED"}]"#;
    let at = TODAY_MS + 3 * 86_400_000;
    let settled = upgrade_turn(&on, &filed_carry, landed, at);
    assert!(filed_kinds(&settled).is_empty());
    assert_eq!(settled.next_wake_ms, Some(at + WEEK));
    let early = upgrade_turn(&on, &settled.carry, "[]", at + WEEK - 1);
    assert!(filed_kinds(&early).is_empty(), "{:?}", early.effects);
    let due = upgrade_turn(&on, &settled.carry, "[]", at + WEEK);
    assert_eq!(filed_kinds(&due), [kind]);
}

#[test_id(t6yinb6)]
#[test]
fn a_nix_repository_whose_inputs_are_current_is_logged_and_checked_again_in_a_week_and_one_that_would_move_is_filed() {
    let on = Config::parse("old:nix old:rust").unwrap();
    let asked = upgrade_turn_checked(&on, &Carry::default(), "[]", TODAY_MS, upgrade::CURRENT);
    assert_eq!(filed_kinds(&asked), ["rust"]);
    let logs = requests(&asked, LOG);
    assert_eq!(logs.len(), 1, "{:?}", asked.effects);
    assert!(logs[0].input.contains("old: Nix inputs current, no upgrade job this week"), "{}", logs[0].input);
    assert_eq!(asked.next_wake_ms, Some(TODAY_MS + WEEK));

    let rust_filed = answered(&asked, &asked.carry, "sp-rust");
    let early = upgrade_turn_checked(&on, &rust_filed, "[]", TODAY_MS + WEEK - 1, upgrade::CURRENT);
    assert!(early.effects.iter().all(|e| !matches!(e, Effect::Probe(_))));
    assert!(requests(&early, LOG).is_empty() && filed_kinds(&early).is_empty(), "{:?}", early.effects);
    let due = upgrade_turn_checked(&on, &rust_filed, "[]", TODAY_MS + WEEK, upgrade::MOVES);
    assert!(due.effects.iter().any(|e| matches!(e, Effect::Probe(r) if r.name == NIX_CHECK)));
    assert_eq!(filed_kinds(&due), ["nix"]);

    let on = Config::parse("old:nix").unwrap();
    let unreadable = upgrade_turn_checked(&on, &Carry::default(), "[]", TODAY_MS, "unreadable");
    assert!(filed_kinds(&unreadable).is_empty() && requests(&unreadable, LOG).is_empty());
    assert_eq!(unreadable.carry, Carry::default());
}

#[test_id(tn1xj6e)]
#[test]
fn the_nix_job_body_unpins_hash_pinned_inputs_then_updates_and_the_rust_body_does_not() {
    let nix = upgrade::body("repo", upgrade::Kind::Nix, "");
    for want in [
        "pinned to a commit hash follow its channel or default branch",
        "nixpkgs follows nixpkgs-unstable",
        "flake.lock holds the revision",
        "pinned to a release tag stays as it is",
        "/nix/var/nix/profiles/default/bin", // not a path: text the job body must say
    ] {
        assert!(nix.contains(want), "{want}: {nix}");
    }
    assert!(nix.find("commit hash").unwrap() < nix.find("Then run `nix flake update`").unwrap());
    let rust = upgrade::body("repo", upgrade::Kind::Rust, "");
    for not in ["commit hash", "flake.lock", "nixpkgs", "release tag", "/nix/"] { // not a path: text the Rust body must not say
        assert!(!rust.contains(not), "{not}: {rust}");
    }
}

#[test_id(t7hc2vb)]
#[test]
fn the_deadline_survives_a_restart_and_a_dropped_job_sets_none() {
    let on = Config::parse("old:nix").unwrap();
    let first = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
    let carry = answered(&first, &first.carry, "sp-job");
    let landed = upgrade_turn(&on, &carry, r#"[{"bead_id":"sp-job","state":"LANDED"}]"#, TODAY_MS);
    let restarted: Carry = serde_json::from_str(&serde_json::to_string(&landed.carry).unwrap()).unwrap();
    assert!(filed_kinds(&upgrade_turn(&on, &restarted, "[]", TODAY_MS + WEEK - 1)).is_empty());
    assert_eq!(filed_kinds(&upgrade_turn(&on, &restarted, "[]", TODAY_MS + WEEK)), ["nix"]);

    let dropped = upgrade_turn(&on, &carry, r#"[{"bead_id":"sp-job","state":"DROPPED"}]"#, TODAY_MS + 1);
    assert_eq!(filed_kinds(&dropped), ["nix"], "a drop sets no deadline, so the next is filed");
}

#[test_id(tq3m7ds)]
#[test]
fn a_job_closed_as_superseded_or_done_counts_as_landed_and_a_dropped_follow_up_files_nothing_before_the_week() {
    let on = Config::parse("old:nix").unwrap();
    for state in ["SUPERSEDED", "DONE"] {
        let first = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
        let carry = answered(&first, &first.carry, "sp-job");
        let rows = format!(r#"[{{"bead_id":"sp-job","state":"{state}"}}]"#);
        let closed = upgrade_turn(&on, &carry, &rows, TODAY_MS);
        assert!(filed_kinds(&closed).is_empty(), "{state}: {:?}", closed.effects);
        assert!(filed_kinds(&upgrade_turn(&on, &closed.carry, "[]", TODAY_MS + WEEK - 1)).is_empty());

        let follow_up = answered(&upgrade_turn(&on, &closed.carry, "[]", TODAY_MS + WEEK), &closed.carry, "sp-next");
        let dropped = r#"[{"bead_id":"sp-next","state":"DROPPED"}]"#;
        let early = upgrade_turn(&on, &follow_up, dropped, TODAY_MS + WEEK + 1);
        assert_eq!(filed_kinds(&early), ["nix"], "a drop after the week is up files the next");
        let mid = answered(&first, &closed.carry, "sp-next");
        assert!(filed_kinds(&upgrade_turn(&on, &mid, dropped, TODAY_MS + WEEK - 1)).is_empty());
    }
}

#[test_id(ty0ild0)]
#[test]
fn a_packages_repository_that_declares_no_command_is_named_and_gets_no_job_while_the_rest_file() {
    let on = Config::parse("bare:packages old:packages").unwrap();
    let d = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
    let filed: Vec<String> = requests(&d, FILE_BUMP)
        .iter()
        .map(|r| serde_json::from_str::<Bump>(&r.input).unwrap().repo)
        .collect();
    assert_eq!(filed, ["old"]);
    let logs = requests(&d, LOG);
    let named: Vec<_> = logs.iter().filter(|r| r.input.contains("no update command")).collect();
    assert_eq!(named.len(), 1, "{:?}", d.effects);
    assert!(named[0].input.contains("bare: no packages job"), "{}", named[0].input);
    assert!(named[0].input.contains(".spira/upgrade.toml"), "{}", named[0].input);
}

#[test_id(tyxj3jg)]
#[test]
fn the_packages_job_title_is_not_read_as_an_open_runtime_bump() {
    let on = Config::parse("old:packages").unwrap();
    let d = upgrade_turn(&on, &Carry::default(), "[]", TODAY_MS);
    let title = serde_json::from_str::<Bump>(&requests(&d, FILE_BUMP)[0].input).unwrap().title;
    for rt in runtime_watch::Runtime::ALL {
        assert!(!runtime_watch::names_bump(&title, rt), "{title}");
    }
}

#[test_id(t2n8ykf)]
#[test]
fn nothing_switched_on_files_nothing_and_a_repository_not_in_the_map_is_skipped() {
    let idle = upgrade_turn(&Config::default(), &Carry::default(), "[]", TODAY_MS + 52 * WEEK);
    assert!(filed_kinds(&idle).is_empty());
    assert_eq!(idle.next_wake_ms, None);
    let elsewhere = Config::parse("absent:nix").unwrap();
    assert!(filed_kinds(&upgrade_turn(&elsewhere, &Carry::default(), "[]", TODAY_MS)).is_empty());
}

#[test_id(tk5r0zp)]
#[test]
fn an_unreadable_setting_is_refused_naming_the_entry() {
    assert!(Config::parse("old:nix  spira:rust").is_ok());
    for bad in ["old", ":nix", "old:python"] {
        let err = Config::parse(bad).unwrap_err();
        assert!(err.contains(bad), "{err}");
    }
}
