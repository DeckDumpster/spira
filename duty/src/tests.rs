use super::*;

type Calls = Vec<Vec<String>>;

fn argv(line: &str) -> Vec<String> {
    line.split('|')
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// Runs the real parse path with a store that answers `reply`, and the calls it was sent.
fn go(line: &str, reply: (i32, &str)) -> (Done, Calls) {
    let mut calls = Calls::new();
    let done = run(&argv(line), &mut |a: &[String]| {
        calls.push(a.to_vec());
        Ok((reply.0, reply.1.to_string()))
    });
    (done, calls)
}

fn refused(line: &str) -> String {
    let (done, calls) = go(line, (0, "{}"));
    assert_eq!(done.code, BAD_ARGUMENTS, "{line}: {done:?}");
    assert!(
        calls.is_empty(),
        "{line}: a refused call reached the store: {calls:?}"
    );
    assert!(
        !done.err.contains('\n') && done.err.starts_with("duty: "),
        "{line}: one line: {}",
        done.err
    );
    done.err
}

const NEW: &str = r#"{"duty_id":"du-00000007","owner":"concierge","state":"WAITING"}"#;

#[test_id(tmj7zyh)]
#[test]
fn add_with_no_owner_records_the_concierge_and_prints_the_id_the_store_assigned() {
    let (done, calls) = go(
        "add|--text|reply to Ryan|--by|2026-12-05T09:00:00-08:00",
        (0, NEW),
    );
    assert_eq!((done.code, done.out.as_str()), (OK, "du-00000007"));
    assert_eq!(
        calls,
        [argv(
            "create-duty|--owner|concierge|--deadline|1796490000|--text|reply to Ryan"
        )]
    );
}

#[test_id(tjc02v5)]
#[test]
fn add_passes_an_owner_an_item_and_a_condition_through() {
    let (done, calls) = go(
        "add|--text|x|--by|2026-12-05T17:00:00Z|--owner|dwarf|--item|sp-a|--when|item-state=LANDED",
        (0, NEW),
    );
    assert_eq!(done.code, OK, "{done:?}");
    assert_eq!(calls, [argv("create-duty|--owner|dwarf|--deadline|1796490000|--text|x|--item|sp-a|--when|item-state=LANDED")]);
}

#[test_id(tfiu4ns)]
#[test]
fn add_passes_a_condition_on_items_or_an_ask_through_without_an_item() {
    for when in ["items-landed=sp-a,sp-b", "ask-answered=sp-q"] {
        let (done, calls) = go(
            &format!("add|--text|x|--by|2026-12-05T17:00:00Z|--when|{when}"),
            (0, NEW),
        );
        assert_eq!(done.code, OK, "{done:?}");
        assert_eq!(
            calls,
            [argv(&format!(
                "create-duty|--owner|concierge|--deadline|1796490000|--text|x|--when|{when}"
            ))]
        );
    }
}

#[test_id(t3de3m0)]
#[test]
fn add_without_by_names_the_flag_and_the_instant_it_takes() {
    let e = refused("add|--text|x");
    assert!(e.contains("--by <RFC 3339 instant with a zone>"), "{e}");
}

#[test_id(t2h35g1)]
#[test]
fn a_by_that_is_not_an_instant_with_a_zone_is_refused() {
    for by in [
        "tomorrow",
        "2026-12-05",
        "2026-12-05T09:00:00",
        "2026-13-05T09:00:00Z",
        "1796490000",
    ] {
        let e = refused(&format!("add|--text|x|--by|{by}"));
        assert!(
            e.contains("--by") && e.contains("RFC 3339 instant with a zone"),
            "{by}: {e}"
        );
    }
}

#[test_id(tsgfroy)]
#[test]
fn a_when_outside_the_closed_list_names_every_condition() {
    let e = refused("add|--text|x|--by|2026-12-05T17:00:00Z|--when|whenever");
    for c in [
        "item-state",
        "item-live",
        "round-finished",
        "fleet-idle",
        "release-active",
        "items-landed",
        "ask-answered",
    ] {
        assert!(e.contains(c), "{e}");
    }
}

#[test_id(tur88h0)]
#[test]
fn a_condition_missing_its_item_or_argument_is_refused() {
    for (when, item, names) in [
        ("item-live", "", "--item"),
        ("item-state=LANDED", "", "--item"),
        ("item-state", "|--item|sp-a", "argument"),
        ("round-finished", "", "argument"),
        ("release-active", "", "argument"),
        ("fleet-idle=now", "", "no argument"),
    ] {
        let e = refused(&format!(
            "add|--text|x|--by|2026-12-05T17:00:00Z|--when|{when}{item}"
        ));
        assert!(e.contains(names), "{when}: {e}");
    }
    assert_eq!(
        go(
            "add|--text|x|--by|2026-12-05T17:00:00Z|--when|fleet-idle",
            (0, NEW)
        )
        .0
        .code,
        OK
    );
    assert_eq!(
        go(
            "add|--text|x|--by|2026-12-05T17:00:00Z|--when|round-finished=spira",
            (0, NEW)
        )
        .0
        .code,
        OK
    );
}

#[test_id(tbdy96t)]
#[test]
fn done_without_did_and_withdraw_without_reason_are_refused() {
    assert!(refused("done|--id|du-1").contains("--did"));
    assert!(refused("withdraw|--id|du-1").contains("--reason"));
    assert!(refused("show").contains("--id"));
}

#[test_id(tpte0nx)]
#[test]
fn a_bare_positional_word_names_the_flag_it_should_have_been() {
    assert!(refused("show|du-1").contains("--id"));
    assert!(refused("add|reply to Ryan").contains("--text"));
    assert!(refused("done|du-1|--did|x").contains("--id"));
    assert!(refused("list|concierge").contains("--owner"));
}

#[test_id(tgrnxca)]
#[test]
fn an_unknown_flag_a_missing_value_and_an_unknown_verb_are_refused() {
    refused("show|--id|du-1|--verbose");
    refused("show|--id");
    refused("add|--text|--by|2026-12-05T17:00:00Z");
    refused("remind|--id|du-1");
    refused("");
    refused("change|--id|du-1");
    refused("list|--state|OPEN");
}

#[test_id(t4oamr3)]
#[test]
fn an_id_with_no_duty_exits_one_naming_how_to_find_the_ids() {
    for line in [
        "show|--id|du-9",
        "change|--id|du-9|--text|x",
        "done|--id|du-9|--did|x",
        "withdraw|--id|du-9|--reason|x",
    ] {
        let (done, _) = go(line, (1, "no duty du-9"));
        assert_eq!(done.code, NO_DUTY, "{line}");
        assert!(
            done.err.contains("duty list") && done.err.contains("du-9"),
            "{}",
            done.err
        );
    }
}

#[test_id(thr1lbl)]
#[test]
fn a_closed_duty_is_refused_with_its_state_and_duty_add() {
    let (done, _) = go(
        "done|--id|du-1|--did|x",
        (
            3,
            "refused: close-duty: duty du-1 is DONE; `duty add` records a new one",
        ),
    );
    assert_eq!(done.code, REFUSED);
    assert!(
        done.err.contains("DONE") && done.err.contains("duty add"),
        "{}",
        done.err
    );
}

#[test_id(te8v5su)]
#[test]
fn a_store_that_does_not_answer_exits_four() {
    let done = run(&argv("show|--id|du-1"), &mut |_: &[String]| {
        Err("spira-lc.service is not running".into())
    });
    assert_eq!(done.code, NO_ANSWER);
    assert!(done.err.contains("not running"), "{}", done.err);
}

#[test_id(t82jksx)]
#[test]
fn list_forwards_its_filters_and_prints_a_line_per_duty_and_where_the_next_page_starts() {
    let page = r#"{"duties":[{"duty_id":"du-00000001","owner":"concierge","state":"DUE","overdue":true,"condition":"item-live","deadline":1796490000,"item":"sp-a","text":"reply"}],"next":"du-00000001"}"#;
    let (done, calls) = go(
        "list|--owner|concierge|--item|sp-a|--state|DUE|--overdue|--limit|1|--after|du-0",
        (0, page),
    );
    assert_eq!(calls, [argv("list-duties|--owner|concierge|--item|sp-a|--state|DUE|--limit|1|--after|du-0|--overdue")]);
    assert_eq!(done.out, "du-00000001\tconcierge\tDUE\toverdue\titem-live\t2026-12-05T17:00:00Z\tsp-a\treply\nmore: --after du-00000001");
    let (json, _) = go("list|--json", (0, page));
    assert_eq!(json.out, page);
}

#[test_id(trsrdet)]
#[test]
fn change_sends_each_field_it_was_given_and_nothing_else() {
    let (done, calls) = go(
        "change|--id|du-1|--by|2026-12-05T17:00:00Z|--text|new words",
        (0, NEW),
    );
    assert_eq!(done.code, OK, "{done:?}");
    assert_eq!(
        calls,
        [argv(
            "change-duty|du-1|--deadline|1796490000|--text|new words"
        )]
    );
}

#[test_id(t1ud4hu)]
#[test]
fn done_and_withdraw_record_their_words() {
    let (_, calls) = go("done|--id|du-1|--did|sent it", (0, NEW));
    assert_eq!(calls, [argv("close-duty|du-1|--exit|done|--text|sent it")]);
    let (_, calls) = go("withdraw|--id|du-1|--reason|moot", (0, NEW));
    assert_eq!(
        calls,
        [argv("close-duty|du-1|--exit|withdrawn|--text|moot")]
    );
}

#[test_id(t34g7ie)]
#[test]
fn help_documents_every_verb_and_the_exit_codes() {
    let done = run(&argv("-h"), &mut |_: &[String]| {
        panic!("help reaches no store")
    });
    assert_eq!(done.code, OK);
    for w in [
        "duty add",
        "duty list",
        "duty show",
        "duty change",
        "duty done",
        "duty withdraw",
        "Exit codes",
    ] {
        assert!(done.out.contains(w), "{w}");
    }
}

#[test_id(thxmvk6)]
#[test]
fn instants_round_trip_and_a_zone_is_required() {
    let t = instant::parse("2026-12-05T09:00:00-08:00").unwrap();
    assert_eq!(instant::utc(t), "2026-12-05T17:00:00Z");
    assert_eq!(instant::parse("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(instant::parse("2026-12-05T17:00:00.5Z"), Some(t));
    assert_eq!(instant::parse("2026-12-05T17:00:00"), None);
}

#[test_id(tllgb32)]
#[test]
fn the_verbs_stated_are_the_verbs_dispatch_accepts() {
    let accepts = |verb: &str| {
        let argv = [verb.to_string()];
        let done = crate::run(&argv, &mut |_| Err("no store in this test".into()));
        !done.err.contains("is not a verb")
    };
    for v in crate::verbs() {
        assert!(accepts(v), "{v}");
    }
    assert!(!accepts("no-such-verb"));
}
