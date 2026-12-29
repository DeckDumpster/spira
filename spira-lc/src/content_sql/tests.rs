use super::*;
use std::sync::{Arc, Mutex};

/// A beads database in memory: answers each query shape the reads send, and records them.
#[derive(Default)]
struct Fake {
    issues: Vec<Value>,
    labels: Vec<Value>,
    deps: Vec<Value>,
    counts: Vec<Value>,
    changed: Vec<Value>,
    /// `(id, label)` pairs a label's id read answers from, when any are given.
    tagged: Vec<(&'static str, &'static str)>,
    /// An `issues` read answers only the rows whose id it names.
    by_named_id: bool,
    /// An `issues` read answers only the columns it selects, and an edge read only the type it asks.
    as_selected: bool,
    columns: Mutex<Vec<(String, String)>>,
    seen: Mutex<Vec<String>>,
    reply: Mutex<Vec<Value>>,
}

impl Sql for Fake {
    fn rows(&self, sql: &str) -> Res<Vec<Value>> {
        self.seen.lock().unwrap().push(sql.to_string());
        if sql.contains("FROM information_schema.columns") {
            return Ok(self
                .columns
                .lock()
                .unwrap()
                .iter()
                .map(|(t, c)| json!({ "t": t, "c": c }))
                .collect());
        }
        if sql.contains("COUNT(*) AS n FROM `beads`.comments") {
            return Ok(self.counts.clone());
        }
        if !self.tagged.is_empty() && sql.contains(".labels WHERE label") {
            return Ok(self
                .tagged
                .iter()
                .filter(|(_, l)| sql.contains(&format!("'{l}'")))
                .map(|(id, _)| json!({ "issue_id": id }))
                .collect());
        }
        if sql.contains(".labels WHERE issue_id IN") {
            return Ok(self.labels.clone());
        }
        if sql.contains(".dependencies WHERE issue_id IN") {
            let parents_only = self.as_selected && sql.contains("`type` = 'parent-child'");
            return Ok(self
                .deps
                .iter()
                .filter(|d| !parents_only || d["type"] == "parent-child")
                .cloned()
                .collect());
        }
        if sql.contains("updated_at > '") && sql.ends_with("ORDER BY updated_at") {
            return Ok(self.changed.clone());
        }
        if sql.ends_with("ORDER BY created_at") && sql.starts_with("SELECT issue_id AS id FROM") {
            return Ok(Vec::new());
        }
        if sql.contains(".issues") {
            return Ok(self
                .issues
                .iter()
                .filter(|r| {
                    !self.by_named_id || sql.contains(&format!("'{}'", r["id"].as_str().unwrap()))
                })
                .cloned()
                .map(|mut r| {
                    if self.as_selected {
                        let selected: BTreeSet<&str> = select_list(sql)
                            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                            .collect();
                        r.as_object_mut()
                            .unwrap()
                            .retain(|k, _| selected.contains(k.as_str()));
                    }
                    r
                })
                .collect());
        }
        Ok(self.reply.lock().unwrap().clone())
    }
}

const DB: &str = "`beads`";

fn v(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

fn issue(id: &str, title: &str) -> Value {
    json!({ "id": id, "title": title, "description": "the body", "status": "open", "priority": "1", "issue_type": "task", "created_at": "2026-11-01T00:00:00Z", "updated_at": "2026-11-02T00:00:00Z", "metadata": "{}" })
}

fn parsed_list(a: &[&str]) -> List {
    match parse(&v(a)).unwrap() {
        Read::List(l) => *l,
        other => panic!("{other:?}"),
    }
}

fn first_sql(f: &Fake) -> String {
    f.seen.lock().unwrap()[0].clone()
}

#[test_id(t3lkwya)]
#[test]
fn a_label_any_list_is_one_where_clause_over_the_labels_table() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&[
            "list",
            "--limit",
            "0",
            "--label-any",
            "tag-one,tag-two",
            "--json",
        ]),
    )
    .unwrap();
    let sql = first_sql(&f);
    assert!(
        sql.contains(
            "id IN (SELECT issue_id FROM `beads`.labels WHERE label IN ('tag-one','tag-two'))"
        ),
        "{sql}"
    );
    assert!(
        sql.contains("status <> 'closed'") && !sql.contains("LIMIT"),
        "open beads, unlimited: {sql}"
    );
}

#[test_id(tlqx0f1)]
#[test]
fn an_id_list_selects_exactly_those_ids_whatever_their_status() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&[
            "list",
            "--all",
            "--limit",
            "0",
            "--json",
            "--id",
            "sp-a,sp-b",
        ]),
    )
    .unwrap();
    let sql = first_sql(&f);
    assert!(sql.contains("id IN ('sp-a','sp-b')"), "{sql}");
    assert!(
        !sql.contains("status <> 'closed'") && !sql.contains("issue_type NOT IN"),
        "--all and --id hide nothing: {sql}"
    );
}

#[test_id(t3tgtwa)]
#[test]
fn a_parent_list_finds_the_children_by_the_edge_index_and_reads_them_by_id() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        reply: Mutex::new(vec![
            json!({ "issue_id": "sp-a" }),
            json!({ "issue_id": "sp-b" }),
        ]),
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&[
            "list", "--all", "--limit", "0", "--brief", "--json", "--parent", "sp-e",
        ]),
    )
    .unwrap();
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen[0], "SELECT issue_id FROM `beads`.dependencies WHERE type = 'parent-child' AND depends_on_issue_id IN ('sp-e')");
    assert!(
        seen[1].contains("FROM `beads`.issues WHERE") && seen[1].contains("id IN ('sp-a','sp-b')"),
        "{}",
        seen[1]
    );
    assert!(
        !seen[1].contains("depends_on_issue_id"),
        "no subquery for the planner to scan under: {}",
        seen[1]
    );
    assert!(
        seen[1].contains("issue_type NOT IN"),
        "a parent list hides the types a list hides: {}",
        seen[1]
    );
}

#[test_id(tij94kv)]
#[test]
fn a_list_of_parents_finds_the_children_of_each_in_one_read() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        reply: Mutex::new(vec![json!({ "issue_id": "sp-a" })]),
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&[
            "list",
            "--all",
            "--limit",
            "0",
            "--brief",
            "--json",
            "--parent",
            "sp-e,sp-f",
        ]),
    )
    .unwrap();
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen[0], "SELECT issue_id FROM `beads`.dependencies WHERE type = 'parent-child' AND depends_on_issue_id IN ('sp-e','sp-f')");
}

#[test_id(tegj087)]
#[test]
fn a_descriptions_list_reads_three_fields_and_fills_nothing() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let out: Value =
        serde_json::from_str(&answer(&f, DB, &v(&["list", "--descriptions", "--json"])).unwrap())
            .unwrap();
    assert_eq!(
        out,
        json!([{ "id": "sp-a", "description": "the body", "created_at": "2026-11-01T00:00:00Z" }])
    );
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "no comment, label or edge read: {seen:?}");
    let select = select_list(&seen[0]);
    for col in [
        "title",
        "design",
        "acceptance_criteria",
        "notes",
        "metadata",
    ] {
        assert!(!select.contains(col), "{col} in {select}");
    }
}

#[test_id(th51i3a)]
#[test]
fn a_descriptions_list_cannot_also_be_brief() {
    let e = parse(&v(&["list", "--brief", "--descriptions"])).unwrap_err();
    assert!(e.contains("--descriptions") && e.contains("--brief"), "{e}");
}

#[test_id(t49jmh6)]
#[test]
fn a_label_list_over_closed_beads_reads_the_ids_by_the_label_index_and_reads_them_by_id() {
    for reach in [&["--all"][..], &["--status", "closed"]] {
        let f = Fake {
            issues: vec![issue("sp-a", "A")],
            reply: Mutex::new(vec![
                json!({ "issue_id": "sp-a" }),
                json!({ "issue_id": "sp-b" }),
            ]),
            ..Fake::default()
        };
        let args = [&["list", "--label", "tag", "--limit", "0"][..], reach].concat();
        answer(&f, DB, &v(&args)).unwrap();
        let seen = f.seen.lock().unwrap().clone();
        assert_eq!(
            seen[0],
            "SELECT issue_id FROM `beads`.labels WHERE label = 'tag'"
        );
        assert!(
            seen[1].contains("id IN ('sp-a','sp-b')") && !seen[1].contains(".labels"),
            "no subquery for the planner to scan under: {}",
            seen[1]
        );
        assert!(seen[1].contains("issue_type NOT IN"), "{}", seen[1]);
    }
}

#[test_id(t51b0wt)]
#[test]
fn a_label_list_narrowed_by_open_status_or_a_time_window_keeps_the_one_statement() {
    for narrowed in [&[][..], &["--all", "--closed-after", "2026-11-01"]] {
        let f = Fake {
            issues: vec![issue("sp-a", "A")],
            ..Fake::default()
        };
        answer(
            &f,
            DB,
            &v(&[&["list", "--label", "tag"][..], narrowed].concat()),
        )
        .unwrap();
        let sql = first_sql(&f);
        assert!(
            sql.contains(".issues") && sql.contains(".labels WHERE label = 'tag'"),
            "{sql}"
        );
    }
}

#[test_id(tbuap9z)]
#[test]
fn labels_select_the_ids_carrying_every_label_and_one_of_the_any_labels() {
    let f = Fake {
        issues: vec![issue("sp-both", "A")],
        tagged: vec![
            ("sp-both", "a"),
            ("sp-both", "b"),
            ("sp-both", "y"),
            ("sp-only-a", "a"),
            ("sp-only-a", "x"),
            ("sp-only-b", "b"),
            ("sp-only-b", "x"),
            ("sp-no-any", "a"),
            ("sp-no-any", "b"),
        ],
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&["list", "--all", "--label", "a,b", "--label-any", "x,y"]),
    )
    .unwrap();
    let seen = f.seen.lock().unwrap().clone();
    assert!(seen[3].contains("id IN ('sp-both')"), "{}", seen[3]);
}

#[test_id(teyp1fx)]
#[test]
fn a_label_no_bead_carries_reads_no_issue() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["list", "--all", "--label-any", "x,y"])).unwrap();
    assert_eq!(out, "[]");
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        ["SELECT issue_id FROM `beads`.labels WHERE label IN ('x','y')"]
    );
}

#[test_id(t8uta4v)]
#[test]
fn a_parent_whose_children_were_never_read_selects_nothing() {
    let w = parsed_list(&["list", "--parent", "sp-e"]).where_clause(DB);
    assert!(w.contains("FALSE"), "{w}");
}

#[test_id(tv9n9li)]
#[test]
fn a_childless_parent_reads_no_issue() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    assert_eq!(
        answer(
            &f,
            DB,
            &v(&["list", "--all", "--limit", "0", "--json", "--parent", "sp-e"])
        )
        .unwrap(),
        "[]"
    );
    assert!(!f.seen.lock().unwrap().iter().any(|q| q.contains(".issues")));
}

#[test_id(tbmny87)]
#[test]
fn a_filter_is_never_applied_in_process() {
    // The store answers every bead whatever the filter; the reader returns what the query
    // selected and does not narrow it again.
    let f = Fake {
        issues: vec![issue("sp-a", "A"), issue("sp-b", "B")],
        reply: Mutex::new(vec![json!({ "issue_id": "sp-c" })]),
        ..Fake::default()
    };
    let out: Vec<Value> = serde_json::from_str(
        &answer(&f, DB, &v(&["list", "--label", "x", "--parent", "sp-e"])).unwrap(),
    )
    .unwrap();
    assert_eq!(out.len(), 2);
}

#[test_id(thp4g90)]
#[test]
fn every_list_filter_the_call_sites_use_becomes_a_where_clause() {
    let l = parsed_list(&[
        "list",
        "--all",
        "--limit",
        "0",
        "--brief",
        "--json",
        "--parent",
        "sp-e",
        "--label",
        "a,b",
        "--external-ref",
        "incident:x",
        "--status",
        "open,blocked",
        "--closed-after",
        "2026-11-01",
        "--updated-after",
        "2026-11-02T10:11:12Z",
    ]);
    assert_eq!(l.parent.as_deref(), Some("sp-e"));
    let w = List {
        children: Some(vec!["sp-c".into()]),
        ..l
    }
    .where_clause(DB);
    for part in [
        "id IN ('sp-c')",
        "id IN (SELECT issue_id FROM `beads`.labels WHERE label = 'a')",
        "id IN (SELECT issue_id FROM `beads`.labels WHERE label = 'b')",
        "external_ref = 'incident:x'",
        "status IN ('open','blocked')",
        "closed_at > '2026-11-01 00:00:00'",
        "updated_at > '2026-11-02 10:11:12'",
    ] {
        assert!(w.contains(part), "{part} missing from {w}");
    }
}

#[test_id(tl1zaas)]
#[test]
fn changed_after_is_read_one_statement_per_source_each_ordered_by_its_window_column() {
    let args = [
        "list",
        "--changed-after",
        "2026-11-02T10:11:12Z",
        "--brief",
        "--all",
        "--limit",
        "0",
    ];
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        changed: vec![json!({ "id": "sp-a" }), json!({ "id": "sp-b" })],
        ..Fake::default()
    };
    answer(&f, DB, &v(&args)).unwrap();
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(
        seen[..3],
        [
            "SELECT id FROM `beads`.issues WHERE updated_at > '2026-11-02 10:11:12' ORDER BY updated_at",
            "SELECT issue_id AS id FROM `beads`.events WHERE created_at > '2026-11-02 10:11:12' ORDER BY created_at",
            "SELECT issue_id AS id FROM `beads`.comments WHERE created_at > '2026-11-02 10:11:12' ORDER BY created_at",
        ]
    );
    assert!(
        seen[3].contains("FROM `beads`.issues WHERE")
            && seen[3].contains("id IN ('sp-a','sp-b')")
            && !seen[3].contains("LIMIT"),
        "{}",
        seen[3]
    );
    assert!(
        !seen[3].contains("SELECT id FROM") && !seen[3].contains("events"),
        "no subquery for the planner to scan under: {}",
        seen[3]
    );
    let l = parsed_list(&[&args[..], &["--status", "open", "--parent", "sp-e"]].concat());
    let w = List {
        read_ids: Some(v(&["sp-a"])),
        children: Some(v(&["sp-c"])),
        ..l
    }
    .where_clause(DB);
    assert!(
        w.starts_with("status IN ('open') AND ")
            && w.contains(" AND id IN ('sp-c')")
            && w.ends_with(" AND id IN ('sp-a')"),
        "{w}"
    );
    assert!(parse(&v(&["list", "--changed-after", "x' OR 1=1"]))
        .unwrap_err()
        .contains("--changed-after"));
}

#[test_id(tt6hqdo)]
#[test]
fn changed_before_closes_every_sources_window_and_needs_changed_after() {
    let f = Fake::default();
    answer(
        &f,
        DB,
        &v(&[
            "list",
            "--all",
            "--limit",
            "0",
            "--changed-after",
            "2026-11-02T10:00:00Z",
            "--changed-before",
            "2026-11-02T11:00:00Z",
        ]),
    )
    .unwrap();
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
    for (q, col) in seen.iter().zip(["updated_at", "created_at", "created_at"]) {
        assert!(
            q.ends_with(&format!(
                "{col} > '2026-11-02 10:00:00' AND {col} <= '2026-11-02 11:00:00' ORDER BY {col}"
            )),
            "{q}"
        );
    }
    assert!(parse(&v(&["list", "--changed-before", "2026-11-02"]))
        .unwrap_err()
        .contains("--changed-after"));
    assert!(parse(&v(&[
        "list",
        "--changed-after",
        "2026-11-02",
        "--changed-before",
        "x' OR 1=1"
    ]))
    .unwrap_err()
    .contains("--changed-before"));
}

#[test_id(tkfzxd6)]
#[test]
fn a_change_window_that_was_never_read_selects_nothing() {
    let w = parsed_list(&["list", "--changed-after", "2026-11-02"]).where_clause(DB);
    assert!(w.contains("FALSE"), "{w}");
}

#[test_id(t5ny6yj)]
#[test]
fn an_empty_change_window_reads_no_issue() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    assert_eq!(
        answer(
            &f,
            DB,
            &v(&[
                "list",
                "--all",
                "--limit",
                "0",
                "--changed-after",
                "2026-11-02"
            ])
        )
        .unwrap(),
        "[]"
    );
    let seen = f.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 3, "{seen:?}");
}

#[test_id(tdyf70r)]
#[test]
fn a_change_window_wider_than_a_chunk_keeps_the_lists_order_and_limit() {
    let row = |id: &str, priority: &str, day: u32| json!({ "id": id, "priority": priority, "created_at": format!("2026-11-{day:02}T00:00:00Z") });
    let ids: Vec<String> = (0..=ID_CHUNK).map(|n| format!("sp-{n:03}")).collect();
    let (first, rest) = (quoted(&ids[..ID_CHUNK]), quoted(&ids[ID_CHUNK..]));
    let last = ids[ID_CHUNK].as_str();
    for (limit, want) in [
        ("2", vec!["sp-003", last]),
        ("0", vec!["sp-003", last, "sp-002", "sp-001"]),
    ] {
        let f = Fake {
            issues: vec![
                row("sp-001", "2", 9),
                row("sp-002", "1", 1),
                row("sp-003", "1", 3),
                row(last, "1", 3),
            ],
            changed: ids.iter().map(|i| json!({ "id": i })).collect(),
            by_named_id: true,
            ..Fake::default()
        };
        let out = answer(
            &f,
            DB,
            &v(&[
                "list",
                "--all",
                "--brief",
                "--changed-after",
                "2026-11-02",
                "--limit",
                limit,
            ]),
        )
        .unwrap();
        let out: Vec<Value> = serde_json::from_str(&out).unwrap();
        assert_eq!(
            out.iter()
                .map(|b| b["id"].as_str().unwrap())
                .collect::<Vec<_>>(),
            want,
            "--limit {limit}"
        );
        let seen = f.seen.lock().unwrap().clone();
        let reads: Vec<&String> = seen[3..]
            .iter()
            .filter(|q| q.contains("FROM `beads`.issues WHERE"))
            .collect();
        assert_eq!(reads.len(), 2, "{reads:?}");
        for (read, chunk) in reads.iter().zip([&first, &rest]) {
            let tail = if limit == "0" {
                "id ASC".to_string()
            } else {
                format!("id ASC LIMIT {limit}")
            };
            assert!(
                read.contains(&format!("id IN ({chunk})"))
                    && read.contains("COALESCE(is_template, 0) = 0")
                    && read.ends_with(&tail),
                "{read}"
            );
        }
        assert_eq!(
            seen.iter()
                .filter(|q| q.contains(".labels WHERE issue_id IN"))
                .count(),
            1,
            "only the merged rows are filled"
        );
    }
}

#[test_id(tcnsbnt)]
#[test]
fn the_default_list_is_the_first_fifty_open_beads() {
    let l = parsed_list(&["list", "--json"]);
    let sql = l.issues_sql(DB);
    assert!(
        sql.ends_with("LIMIT 50") && sql.contains("status <> 'closed'"),
        "{sql}"
    );
}

#[test_id(t0qj39m)]
#[test]
fn a_quote_in_a_value_cannot_end_the_string() {
    let l = parsed_list(&["list", "--label-any", "x') OR 1=1 --"]);
    assert!(
        l.where_clause(DB).contains(r"'x\') OR 1=1 --'"),
        "{}",
        l.where_clause(DB)
    );
}

#[test_id(t1r6mks)]
#[test]
fn a_flag_the_door_does_not_serve_is_refused_by_name() {
    let e = parse(&v(&["list", "--spec-id", "a"])).unwrap_err();
    assert!(e.contains("--spec-id"), "{e}");
    assert!(parse(&v(&["list", "--closed-after", "yesterday"]))
        .unwrap_err()
        .contains("--closed-after"));
    assert!(parse(&v(&["list", "--limit"])).is_err());
}

#[test_id(tcpipek)]
#[test]
fn a_row_carries_labels_edges_and_the_parent_as_typed_fields() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        labels: vec![
            json!({ "issue_id": "sp-a", "label": "x" }),
            json!({ "issue_id": "sp-a", "label": "y" }),
        ],
        deps: vec![
            json!({ "issue_id": "sp-a", "depends_on_issue_id": "sp-e", "type": "parent-child" }),
            json!({ "issue_id": "sp-a", "depends_on_issue_id": "sp-b", "type": "blocks" }),
        ],
        ..Fake::default()
    };
    let rows: Vec<Value> = serde_json::from_str(&answer(&f, DB, &v(&["list"])).unwrap()).unwrap();
    let r = &rows[0];
    assert_eq!(r["labels"], json!(["x", "y"]));
    assert_eq!(r["parent"], "sp-e");
    assert_eq!(
        r["dependencies"][1],
        json!({ "issue_id": "sp-a", "depends_on_id": "sp-b", "type": "blocks" })
    );
    assert_eq!(
        (r["priority"].clone(), r["description"].clone()),
        (json!(1), json!("the body"))
    );
}

#[test_id(tjmo7qi)]
#[test]
fn a_bead_with_no_labels_or_edges_has_empty_arrays() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let rows: Vec<Value> = serde_json::from_str(&answer(&f, DB, &v(&["list"])).unwrap()).unwrap();
    assert_eq!(
        (
            rows[0]["labels"].clone(),
            rows[0]["dependencies"].clone(),
            rows[0]["parent"].clone()
        ),
        (json!([]), json!([]), Value::Null)
    );
}

#[test_id(t079axn)]
#[test]
fn brief_leaves_out_the_free_text_and_the_metadata() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let rows: Vec<Value> =
        serde_json::from_str(&answer(&f, DB, &v(&["list", "--brief"])).unwrap()).unwrap();
    assert!(rows[0].get("description").is_none() && rows[0].get("notes").is_none());
    assert_eq!(rows[0]["title"], "A");
}

const FREE_TEXT: [&str; 5] = [
    "description",
    "design",
    "acceptance_criteria",
    "notes",
    "metadata",
];

fn select_list(sql: &str) -> &str {
    sql.split(" FROM ").next().unwrap()
}

#[test_id(tpnasq5)]
#[test]
fn a_brief_list_selects_none_of_the_free_text_columns() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    answer(
        &f,
        DB,
        &v(&[
            "list",
            "--all",
            "--closed-after",
            "2026-11-01T00:00:00Z",
            "--label",
            "spira",
            "--limit",
            "0",
            "--brief",
            "--json",
        ]),
    )
    .unwrap();
    let sql = first_sql(&f);
    for col in FREE_TEXT {
        assert!(!select_list(&sql).contains(col), "{col} in {sql}");
    }
    assert!(
        sql.contains("close_reason") && sql.contains("closed_at"),
        "{sql}"
    );
}

#[test_id(tw0wd11)]
#[test]
fn a_list_without_brief_still_selects_the_free_text_columns() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    answer(&f, DB, &v(&["list", "--json"])).unwrap();
    let sql = first_sql(&f);
    for col in FREE_TEXT {
        assert!(select_list(&sql).contains(col), "{col} in {sql}");
    }
}

#[test_id(tyil60b)]
#[test]
fn a_search_selects_no_free_text_column_but_still_matches_on_them() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    answer(&f, DB, &v(&["search", "foo"])).unwrap();
    let sql = first_sql(&f);
    let select = select_list(&sql);
    for col in FREE_TEXT {
        assert!(!select.contains(col), "{col} in {select}");
    }
    assert!(sql.contains("LOWER(description)"), "{sql}");
}

#[test_id(tun3o15)]
#[test]
fn show_names_the_bead_it_cannot_find() {
    let f = Fake::default();
    let e = answer(&f, DB, &v(&["show", "sp-nope", "--json"])).unwrap_err();
    assert!(
        matches!(&e, Failure::Request(t) if t.contains("no issue found matching") && t.contains("sp-nope")),
        "{e:?}"
    );
}

#[test_id(tm408rp)]
#[test]
fn show_of_several_ids_answers_the_ones_it_finds_and_refuses_only_when_it_finds_none() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let rows: Vec<Value> =
        serde_json::from_str(&answer(&f, DB, &v(&["show", "sp-a", "sp-gone", "--json"])).unwrap())
            .unwrap();
    assert_eq!(rows.len(), 1);
    assert!(
        matches!(answer(&Fake::default(), DB, &v(&["show", "sp-a", "sp-gone"])), Err(Failure::Request(t)) if t.contains("sp-gone"))
    );
}

#[test_id(tb42wff)]
#[test]
fn a_row_carries_how_many_comments_its_bead_has() {
    let f = Fake {
        issues: vec![issue("sp-a", "A"), issue("sp-b", "B")],
        counts: vec![json!({ "issue_id": "sp-b", "n": "3" })],
        ..Fake::default()
    };
    let rows: Vec<Value> = serde_json::from_str(&answer(&f, DB, &v(&["list"])).unwrap()).unwrap();
    assert_eq!(
        (
            rows[0]["comment_count"].clone(),
            rows[1]["comment_count"].clone()
        ),
        (json!(0), json!(3))
    );
}

#[test_id(txtn7ah)]
#[test]
fn show_answers_the_bead_with_its_text() {
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let rows: Vec<Value> =
        serde_json::from_str(&answer(&f, DB, &v(&["show", "sp-a", "--long", "--json"])).unwrap())
            .unwrap();
    assert_eq!(rows[0]["description"], "the body");
}

#[test_id(tf102ra)]
#[test]
fn gate_list_is_the_open_gates() {
    let f = Fake {
        issues: vec![issue("sp-g", "G")],
        ..Fake::default()
    };
    answer(&f, DB, &v(&["gate", "list", "--json"])).unwrap();
    let sql = first_sql(&f);
    assert!(
        sql.contains("issue_type IN ('gate')") && sql.contains("status <> 'closed'"),
        "{sql}"
    );
}

#[test_id(tux1pgh)]
#[test]
fn memories_are_the_config_rows_under_the_memory_prefix_keyed_by_name() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "key": "kv.memory.sop-a", "value": "do a" })]),
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["memories", "--json"])).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!({ "sop-a": "do a" })
    );
    assert!(first_sql(&f).contains("LEFT(`key`, 10) = 'kv.memory.'"));
}

#[test_id(tk50ni2)]
#[test]
fn state_is_the_value_of_the_dimension_label() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "label": "repo:spira" })]),
        ..Fake::default()
    };
    assert_eq!(
        answer(&f, DB, &v(&["state", "sp-a", "repo"])).unwrap(),
        "spira\n"
    );
    let none = Fake::default();
    assert_eq!(
        answer(&none, DB, &v(&["state", "sp-a", "repo"])).unwrap(),
        "(no repo state set)\n"
    );
}

#[test_id(t4kucln)]
#[test]
fn comments_are_the_comment_rows_in_order() {
    let f = Fake {
        reply: Mutex::new(vec![
            json!({ "id": "c1", "issue_id": "sp-a", "author": "me", "text": "hi", "created_at": "2026-11-01T00:00:00Z" }),
        ]),
        ..Fake::default()
    };
    let rows: Vec<Value> =
        serde_json::from_str(&answer(&f, DB, &v(&["comments", "sp-a", "--json"])).unwrap())
            .unwrap();
    assert_eq!(
        (rows[0]["author"].clone(), rows[0]["text"].clone()),
        (json!("me"), json!("hi"))
    );
}

fn full_layout() -> Vec<(String, String)> {
    crate::plan::READER_COLUMNS
        .iter()
        .flat_map(|(t, cs)| cs.iter().map(move |c| (t.to_string(), c.to_string())))
        .collect()
}

#[test_id(t19bmgi)]
#[test]
fn a_renamed_column_refuses_every_read_naming_it_and_the_exit_and_asks_no_bead_query() {
    let mut columns = full_layout();
    columns.retain(|(t, c)| !(t == "labels" && c == "label"));
    columns.push(("labels".into(), "tag".into()));
    let reader = Reader::new(
        Box::new(Fake {
            columns: Mutex::new(columns),
            issues: vec![issue("sp-a", "A")],
            ..Fake::default()
        }),
        DB.into(),
    );
    for args in [v(&["list"]), v(&["show", "sp-a"]), v(&["memories"])] {
        let e = reader.read(&args).unwrap_err();
        assert!(
            matches!(&e, Failure::Store(t) if t.contains("labels.label") && t.contains("exit 2")),
            "{e:?}"
        );
    }
}

impl Sql for Arc<Fake> {
    fn rows(&self, sql: &str) -> Res<Vec<Value>> {
        self.as_ref().rows(sql)
    }
}

fn without_events() -> Reader {
    let mut columns = full_layout();
    columns.retain(|(t, _)| t != "events");
    Reader::new(
        Box::new(Fake {
            columns: Mutex::new(columns),
            issues: vec![issue("sp-a", "A")],
            ..Fake::default()
        }),
        DB.into(),
    )
}

#[test_id(tauk1s4)]
#[test]
fn a_store_without_the_events_columns_still_serves_show_list_and_label_list() {
    let reader = without_events();
    for args in [
        v(&["show", "sp-a"]),
        v(&["list"]),
        v(&["label", "list", "sp-a"]),
        v(&["search", "A"]),
        v(&["dep", "list", "sp-a"]),
        v(&["memories"]),
    ] {
        reader
            .read(&args)
            .unwrap_or_else(|e| panic!("{args:?}: {e:?}"));
    }
    reader.layout().unwrap();
}

#[test_id(tywto10)]
#[test]
fn a_store_without_the_events_columns_refuses_events_alone_naming_them() {
    let e = without_events()
        .read(&v(&["events", "--id", "sp-a"]))
        .unwrap_err();
    assert!(
        matches!(&e, Failure::Store(t) if ["events.issue_id", "events.event_type", "events.new_value", "events.created_at"].iter().all(|c| t.contains(c)) && t.contains("exit 2")),
        "{e:?}"
    );
}

#[test_id(tkbd12w)]
#[test]
fn a_store_without_the_events_columns_refuses_a_changed_after_list_naming_them() {
    let e = without_events()
        .read(&v(&["list", "--changed-after", "2026-11-02"]))
        .unwrap_err();
    assert!(
        matches!(&e, Failure::Store(t) if t.contains("events.created_at")),
        "{e:?}"
    );
}

#[test_id(txygxjz)]
#[test]
fn events_is_served_by_a_layout_that_has_its_columns_and_a_gap_elsewhere_costs_it_no_reprobe() {
    let mut columns = full_layout();
    columns.retain(|(t, c)| !(t == "comments" && c == "text"));
    let f = Arc::new(Fake {
        columns: Mutex::new(columns),
        ..Fake::default()
    });
    let reader =
        Reader::new(Box::new(f.clone()), DB.into()).rechecking_at(std::time::Duration::ZERO);
    reader.read(&v(&["events", "--id", "sp-a"])).unwrap();
    reader.read(&v(&["events", "--id", "sp-a"])).unwrap();
    assert_eq!(
        f.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|q| q.contains("information_schema"))
            .count(),
        1
    );
}

#[test_id(txin8mm)]
#[test]
fn the_events_columns_are_the_ones_the_production_probe_reported() {
    let production = [
        "issue_id",
        "event_type",
        "actor",
        "old_value",
        "new_value",
        "comment",
        "created_at",
        "id",
    ];
    let named = crate::plan::READER_COLUMNS
        .iter()
        .find(|(t, _)| *t == "events")
        .unwrap()
        .1;
    assert!(named.iter().all(|c| production.contains(c)), "{named:?}");
}

#[test_id(t5txon9)]
#[test]
fn a_gap_outside_a_reads_tables_does_not_refuse_it() {
    let mut columns = full_layout();
    columns.retain(|(t, c)| !(t == "comments" && c == "text"));
    let reader = Reader::new(
        Box::new(Fake {
            columns: Mutex::new(columns),
            ..Fake::default()
        }),
        DB.into(),
    );
    reader.read(&v(&["label", "list", "sp-a"])).unwrap();
    assert!(
        matches!(reader.read(&v(&["comments", "sp-a"])), Err(Failure::Store(t)) if t.contains("comments.text"))
    );
}

#[test_id(t1bvbys)]
#[test]
fn every_reads_tables_are_in_the_readers_columns() {
    let known: Vec<&str> = crate::plan::READER_COLUMNS
        .iter()
        .map(|(t, _)| *t)
        .collect();
    for args in [
        &["list"][..],
        &["show", "x"],
        &["comments", "x"],
        &["gate", "list"],
        &["memories"],
        &["state", "x", "d"],
        &["config", "get", "k"],
        &["search", "q"],
        &["dep", "list", "x"],
        &["label", "list", "x"],
        &["events", "--id", "x"],
    ] {
        for t in parse(&v(args)).unwrap().tables() {
            assert!(known.contains(t), "{args:?}: {t}");
        }
    }
}

#[test_id(txj952b)]
#[test]
fn a_known_layout_is_checked_once_and_serves_reads() {
    let f = Arc::new(Fake {
        columns: Mutex::new(full_layout()),
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    });
    let reader = Reader::new(Box::new(f.clone()), DB.into());
    reader.read(&v(&["list"])).unwrap();
    reader.read(&v(&["list"])).unwrap();
    let checks = f
        .seen
        .lock()
        .unwrap()
        .iter()
        .filter(|q| q.contains("information_schema"))
        .count();
    assert_eq!(checks, 1);
}

#[test_id(t748rhp)]
#[test]
fn the_readers_columns_include_every_column_the_queries_name() {
    let l = parsed_list(&["list"]);
    let sql = l.issues_sql(DB);
    let named: Vec<&str> = crate::plan::READER_COLUMNS
        .iter()
        .find(|(t, _)| *t == "issues")
        .unwrap()
        .1
        .to_vec();
    for col in [
        "id",
        "title",
        "description",
        "status",
        "priority",
        "issue_type",
        "is_template",
        "await_type",
        "metadata",
    ] {
        assert!(named.contains(&col) && sql.contains(col), "{col}");
    }
}

#[test_id(tf3149n)]
#[test]
fn a_refused_layout_is_asked_again_and_a_repaired_store_is_served_without_a_restart() {
    let mut broken = full_layout();
    broken.retain(|(t, c)| !(t == "labels" && c == "label"));
    let f = Arc::new(Fake {
        columns: Mutex::new(broken),
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    });
    let reader =
        Reader::new(Box::new(f.clone()), DB.into()).rechecking_at(std::time::Duration::ZERO);
    assert!(reader.read(&v(&["list"])).is_err());
    *f.columns.lock().unwrap() = full_layout();
    assert!(reader.read(&v(&["list"])).is_ok());
}

#[test_id(td30ta0)]
#[test]
fn a_refusal_stands_until_the_recheck_interval_has_passed() {
    let mut broken = full_layout();
    broken.retain(|(t, c)| !(t == "labels" && c == "label"));
    let f = Arc::new(Fake {
        columns: Mutex::new(broken),
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    });
    let reader = Reader::new(Box::new(f.clone()), DB.into());
    assert!(reader.read(&v(&["list"])).is_err());
    *f.columns.lock().unwrap() = full_layout();
    assert!(
        reader.read(&v(&["list"])).is_err(),
        "inside the interval the refusal is not re-asked"
    );
}

#[test_id(th4pqzc)]
#[test]
fn kv_is_the_config_row_under_the_kv_prefix() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "value": "41" })]),
        ..Fake::default()
    };
    assert_eq!(
        kv(&f, DB, "spira.planning_watermark"),
        Ok(Some("41".to_string()))
    );
    assert!(
        first_sql(&f).contains("`key` = 'kv.spira.planning_watermark'"),
        "{}",
        first_sql(&f)
    );
    assert_eq!(
        kv(&Fake::default(), DB, "spira.planning_watermark"),
        Ok(None)
    );
}

#[test_id(tr95xv8)]
#[test]
fn statuses_are_the_rows_of_the_ids_in_any_status_without_labels() {
    let mut closed = issue("sp-a", "A");
    closed["status"] = json!("closed");
    closed["close_reason"] = json!("done");
    let f = Fake {
        issues: vec![closed],
        ..Fake::default()
    };
    let found = statuses(&f, DB, &v(&["sp-a", "sp-b"])).unwrap();
    assert_eq!(
        (
            found[0].id.as_str(),
            found[0].status.as_str(),
            found[0].close_reason.as_deref()
        ),
        ("sp-a", "closed", Some("done"))
    );
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "no label or edge queries: {seen:?}");
    assert!(
        seen[0].contains("id IN ('sp-a','sp-b')") && !seen[0].contains("status <> 'closed'"),
        "{}",
        seen[0]
    );
    assert!(statuses(&f, DB, &[]).unwrap().is_empty());
}

#[test_id(tdha5e4)]
#[test]
fn blockers_are_the_blocks_edges_onto_the_bead() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "issue_id": "sp-d" })]),
        ..Fake::default()
    };
    assert_eq!(blocked_by(&f, DB, "sp-a"), Ok(v(&["sp-d"])));
    let sql = first_sql(&f);
    assert!(
        sql.contains("type = 'blocks'") && sql.contains("depends_on_issue_id = 'sp-a'"),
        "{sql}"
    );
}

#[test_id(tgrvg5w)]
#[test]
fn show_text_leads_with_the_head_line_work_show_rewrites_and_carries_the_description() {
    let f = Fake {
        issues: vec![issue("sp-a", "A title")],
        labels: vec![json!({ "issue_id": "sp-a", "label": "repo:spira" })],
        reply: Mutex::new(vec![json!({ "author": "me", "text": "a comment" })]),
        ..Fake::default()
    };
    let text = show_text(&f, DB, "sp-a").unwrap().unwrap();
    assert!(
        text.starts_with("○ sp-a · A title   [P1 · open]\n"),
        "{text}"
    );
    assert!(
        text.contains("Labels: repo:spira\n")
            && text.contains("DESCRIPTION\nthe body\n")
            && text.contains("me: a comment"),
        "{text}"
    );
    assert_eq!(show_text(&Fake::default(), DB, "sp-none").unwrap(), None);
}

#[test_id(tgc4ptj)]
#[test]
fn search_is_one_issues_query_locating_the_text_in_four_columns_and_a_quote_cannot_end_the_string()
{
    let f = Fake {
        issues: vec![issue("sp-a", "A")],
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["search", "merge queue", "--json"])).unwrap();
    assert!(out.contains("sp-a"));
    let q = first_sql(&f);
    assert!(
        q.contains("LOCATE(LOWER('merge'), LOWER(title))")
            && q.contains("LOCATE(LOWER('queue'), LOWER(title))")
            && q.contains("status <> 'closed'"),
        "{q}"
    );
    for col in ["id", "description", "notes"] {
        assert!(q.contains(&format!("LOWER({col})")), "{col}");
    }
    assert!(q.contains("LIMIT 50"), "{q}");
    let f = Fake::default();
    answer(
        &f,
        DB,
        &v(&["search", "x') OR 1=1 --", "--all", "--limit", "0"]),
    )
    .unwrap();
    let q = first_sql(&f);
    assert!(
        q.contains("LOWER('x\\')')")
            && q.contains("LOWER('OR')")
            && q.contains("LOWER('1=1')")
            && !q.contains("status <> 'closed'")
            && !q.contains("LIMIT"),
        "{q}"
    );
}

#[test_id(toz9767)]
#[test]
fn search_requires_every_word_in_any_order() {
    let f = Fake::default();
    answer(&f, DB, &v(&["search", "hel stranded"])).unwrap();
    let q = first_sql(&f);
    assert!(
        q.contains("LOCATE(LOWER('hel'), LOWER(title))")
            && q.contains("LOCATE(LOWER('stranded'), LOWER(title))"),
        "{q}"
    );
    assert!(
        q.contains(") AND (LOCATE(LOWER('stranded')") && !q.contains("LOWER('hel stranded')"),
        "{q}"
    );
}

#[test_id(tjwzm24)]
#[test]
fn dep_list_up_with_a_type_is_one_dependencies_query_answering_the_other_end() {
    let f = Fake {
        reply: Mutex::new(vec![
            json!({ "issue_id": "sp-b", "depends_on_issue_id": "sp-a", "type": "blocks" }),
        ]),
        ..Fake::default()
    };
    let out = answer(
        &f,
        DB,
        &v(&[
            "dep",
            "list",
            "sp-a",
            "--direction",
            "up",
            "--type",
            "blocks",
            "--json",
        ]),
    )
    .unwrap();
    assert_eq!(f.seen.lock().unwrap().len(), 1);
    let q = first_sql(&f);
    assert!(
        q.contains("depends_on_issue_id = 'sp-a'") && q.contains("type = 'blocks'"),
        "{q}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!([{ "id": "sp-b", "type": "blocks" }])
    );
}

#[test_id(tf51ms2)]
#[test]
fn dep_list_down_reads_the_beads_own_edges_and_accepts_the_equals_form() {
    let f = Fake {
        reply: Mutex::new(vec![
            json!({ "issue_id": "sp-a", "depends_on_issue_id": "sp-z", "type": "parent-child" }),
        ]),
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["dep", "list", "sp-a"])).unwrap();
    assert!(first_sql(&f).contains("issue_id = 'sp-a'"));
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!([{ "id": "sp-z", "type": "parent-child" }])
    );
    let f = Fake::default();
    answer(&f, DB, &v(&["dep", "list", "sp-a", "--direction=up"])).unwrap();
    assert!(first_sql(&f).contains("depends_on_issue_id = 'sp-a'"));
    assert!(parse(&v(&["dep", "list", "sp-a", "--direction", "sideways"])).is_err());
}

#[test_id(th13qv5)]
#[test]
fn label_list_answers_the_labels_sorted_as_a_json_array() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "label": "rune:x" }), json!({ "label": "a" })]),
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["label", "list", "sp-a", "--json"])).unwrap();
    assert!(first_sql(&f).contains(".labels WHERE issue_id = 'sp-a'"));
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        json!(["a", "rune:x"])
    );
}

#[test_id(tcy10qx)]
#[test]
fn events_is_one_typed_query_over_the_ids_and_chunks_by_id_chunk() {
    let f = Fake {
        reply: Mutex::new(vec![
            json!({ "issue_id": "sp-a", "event_type": "claimed", "new_value": "", "created_at": "2026-11-01T00:00:00Z" }),
        ]),
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["events", "--id", "sp-a,sp-b"])).unwrap();
    let q = first_sql(&f);
    assert!(
        q.contains(".events WHERE issue_id IN ('sp-a','sp-b')")
            && q.contains("'poison.cleared'")
            && q.contains("SUBSTRING(COALESCE(new_value,''),1,120)"),
        "{q}"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()[0]["event_type"],
        "claimed"
    );
    let ids: Vec<String> = (0..201 * 5 / 2).map(|i| format!("sp-{i}")).collect();
    assert!(ids.len() > ID_CHUNK);
    let f = Fake::default();
    answer(&f, DB, &v(&["events", "--id", &ids.join(",")])).unwrap();
    let seen = f.seen.lock().unwrap();
    assert_eq!(seen.len(), ids.len().div_ceil(ID_CHUNK));
    for (chunk, q) in ids.chunks(ID_CHUNK).zip(seen.iter()) {
        assert!(
            q.contains(&format!("issue_id IN ({})", quoted(chunk))),
            "{q}"
        );
    }
    drop(seen);
    answer(&f, DB, &v(&["events", "--json", "--id", "sp-a"])).unwrap();
}

#[test_id(twp7znf)]
#[test]
fn events_carry_the_actor() {
    let f = Fake {
        reply: Mutex::new(vec![
            json!({ "issue_id": "sp-a", "event_type": "claimed", "new_value": "", "actor": "dwarf-1", "created_at": "2026-11-01T00:00:00Z" }),
        ]),
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["events", "--id", "sp-a", "--json"])).unwrap();
    assert!(
        first_sql(&f).contains(" actor,"),
        "the query selects the actor: {}",
        first_sql(&f)
    );
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap()[0]["actor"],
        "dwarf-1"
    );
}

#[test_id(t9alko6)]
#[test]
fn a_kv_get_is_one_exact_read_of_the_kv_key_in_bds_json_shape() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "value": "a@b" })]),
        ..Fake::default()
    };
    let out: Value =
        serde_json::from_str(&answer(&f, DB, &v(&["kv", "get", "k", "--json"])).unwrap()).unwrap();
    assert_eq!(out, json!({ "key": "k", "value": "a@b", "found": true }));
    assert!(
        first_sql(&f).contains("`key` = 'kv.k'"),
        "{}",
        first_sql(&f)
    );
    let none = Fake::default();
    let out: Value =
        serde_json::from_str(&answer(&none, DB, &v(&["kv", "get", "k", "--json"])).unwrap())
            .unwrap();
    assert_eq!(out["found"], false);
}

#[test_id(tuu7ihv)]
#[test]
fn a_plain_kv_get_and_a_recall_answer_the_value_and_name_what_is_unset() {
    let f = Fake {
        reply: Mutex::new(vec![json!({ "value": "text" })]),
        ..Fake::default()
    };
    assert_eq!(answer(&f, DB, &v(&["kv", "get", "k"])).unwrap(), "text\n");
    assert_eq!(answer(&f, DB, &v(&["recall", "sop-x"])).unwrap(), "text\n");
    assert!(f.seen.lock().unwrap()[1].contains("`key` = 'kv.memory.sop-x'"));
    let none = Fake::default();
    assert_eq!(
        answer(&none, DB, &v(&["kv", "get", "k"])).unwrap(),
        "k (not set)\n"
    );
    assert!(
        matches!(answer(&none, DB, &v(&["recall", "sop-x"])), Err(Failure::Request(t)) if t.contains("sop-x"))
    );
}

#[test_id(t67geao)]
#[test]
fn events_with_no_id_is_a_request_failure() {
    assert!(matches!(
        answer(&Fake::default(), DB, &v(&["events"])),
        Err(Failure::Request(_))
    ));
}

#[test_id(tdgbhja)]
#[test]
fn the_readers_columns_include_the_events_columns() {
    let named = crate::plan::READER_COLUMNS
        .iter()
        .find(|(t, _)| *t == "events")
        .expect("events table")
        .1;
    for col in ["issue_id", "event_type", "new_value", "created_at"] {
        assert!(named.contains(&col), "{col}");
    }
}

#[test_id(tufz86e)]
#[test]
fn a_ref_read_is_one_exact_match_on_external_ref_and_never_a_scan() {
    let f = Fake {
        issues: vec![json!({ "id": "sp-a", "status": "open", "external_ref": "github:o/r#1" })],
        labels: vec![json!({ "label": "x" })],
        ..Fake::default()
    };
    let out: Vec<Value> =
        serde_json::from_str(&answer(&f, DB, &v(&["ref", "github:o/r#1", "--json"])).unwrap())
            .unwrap();
    assert_eq!(
        out,
        vec![
            json!({ "id": "sp-a", "labels": ["x"], "status": "open", "external_ref": "github:o/r#1" })
        ]
    );
    let sql = first_sql(&f);
    assert!(sql.contains("external_ref = 'github:o/r#1'"), "{sql}");
    assert!(!sql.contains("LOCATE") && !sql.contains("LIMIT 0"), "{sql}");
    let every = f.seen.lock().unwrap().join(" ");
    assert!(
        !every.contains("description") && !every.contains("notes"),
        "{every}"
    );
    let none = Fake::default();
    assert_eq!(
        answer(&none, DB, &v(&["ref", "github:o/r#2"])).unwrap(),
        "[]"
    );
    assert!(parse(&v(&["ref"])).is_err() && parse(&v(&["ref", "a", "b"])).is_err());
}

#[test_id(tm5c8rv)]
#[test]
fn an_items_reference_is_read_as_that_one_column() {
    let f = Fake {
        issues: vec![json!({ "id": "sp-a", "external_ref": "github:o/r#1" })],
        ..Fake::default()
    };
    assert_eq!(
        external_ref(&f, DB, "sp-a").unwrap().as_deref(),
        Some("github:o/r#1")
    );
    assert!(
        first_sql(&f).starts_with("SELECT external_ref FROM"),
        "{}",
        first_sql(&f)
    );
}

#[test_id(tq5l9sz)]
#[test]
fn a_metadata_field_filters_the_list_by_that_keys_exact_value() {
    let l = parsed_list(&["list", "--metadata-field", "flip_test=a'b"]);
    assert!(
        l.where_clause(DB)
            .contains(r#"JSON_UNQUOTE(JSON_EXTRACT(metadata, '$."flip_test"')) = 'a\'b'"#),
        "{}",
        l.where_clause(DB)
    );
    assert!(parse(&v(&["list", "--metadata-field", "no-value"])).is_err());
    assert!(parse(&v(&["list", "--metadata-field", "a\"b=c"])).is_err());
}

#[test_id(tma0b6q)]
#[test]
fn notes_read_is_one_statement_and_answers_the_notes_and_the_record() {
    let mut row = issue("sp-a", "A");
    row["notes"] = json!("one");
    row["metadata"] = json!(r#"{"note_writers":"0:3:ask-answer;"}"#);
    let f = Fake {
        issues: vec![row],
        ..Fake::default()
    };
    let out = answer(&f, DB, &v(&["notes", "sp-a"])).unwrap();
    let got: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(got[0]["notes"], "one");
    assert_eq!(got[0]["metadata"]["note_writers"], "0:3:ask-answer;");
    assert_eq!(f.seen.lock().unwrap().len(), 1);
}

/// A store whose beads hold everything the sweep reads and everything it does not.
fn swept() -> Fake {
    let with = |id: &str, extra: Value| {
        let mut row = issue(id, id);
        row.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        row
    };
    let edge = |from: &str, on: &str, kind: &str| json!({ "issue_id": from, "depends_on_issue_id": on, "type": kind });
    let meta = |key: &str, value: &str| json!({ "metadata": json!({ key: value }).to_string() });
    Fake {
        issues: vec![
            with("sp-child", json!({ "issue_type": "bug" })),
            with("sp-drafted", meta(drafts::DRAFTED_BY_KEY, "sp-req")),
            with("sp-came", meta(drafts::CAME_FROM_KEY, "sp-origin")),
            with("sp-ref", json!({ "external_ref": "gh-7" })),
            with(
                "sp-long",
                json!({ "design": "d", "acceptance_criteria": "a", "notes": "n" }),
            ),
        ],
        labels: vec![json!({ "issue_id": "sp-child", "label": "plan" })],
        deps: vec![
            edge("sp-child", "sp-blocker", "blocks"),
            edge("sp-child", "sp-epic", "parent-child"),
            edge("sp-long", "sp-blocker", "blocks"),
        ],
        counts: vec![json!({ "issue_id": "sp-long", "n": "3" })],
        as_selected: true,
        ..Fake::default()
    }
}

fn sweep_answer(f: &Fake) -> String {
    let argv = deciders::bead_sweep::content_argv();
    answer(f, DB, &argv[1..]).unwrap()
}

#[test_id(tuljk24)]
#[test]
fn the_sweeps_read_asks_for_no_long_text_no_comments_and_only_parent_edges() {
    let f = swept();
    sweep_answer(&f);
    let seen = f.seen.lock().unwrap().clone();
    let issues = select_list(&seen[0]);
    for col in TEXT {
        assert!(!issues.contains(col), "{col} in {issues}");
    }
    assert!(issues.contains("metadata"), "{issues}");
    assert!(!seen.iter().any(|q| q.contains(".comments")), "{seen:?}");
    let edges: Vec<&String> = seen
        .iter()
        .filter(|q| q.contains(".dependencies"))
        .collect();
    assert!(
        !edges.is_empty() && edges.iter().all(|q| q.contains("`type` = 'parent-child'")),
        "{seen:?}"
    );
}

#[test_id(tuob7sy)]
#[test]
fn the_sweep_reads_the_same_beads_from_its_read_as_from_the_full_list() {
    let beads = |printed: String| deciders::bead_sweep::live_beads(&printed).unwrap();
    let full = beads(
        answer(
            &swept(),
            DB,
            &v(&[
                "list",
                "--status",
                "open,in_progress,blocked,deferred",
                "--json",
                "--limit",
                "0",
            ]),
        )
        .unwrap(),
    );
    let by = |id: &str| full.iter().find(|b| b.id == id).unwrap();
    assert_eq!(by("sp-child").parent.as_deref(), Some("sp-epic"));
    assert_eq!(by("sp-drafted").drafted_by.as_deref(), Some("sp-req"));
    assert_eq!(by("sp-came").came_from.as_deref(), Some("sp-origin"));
    assert_eq!(by("sp-ref").external_ref.as_deref(), Some("gh-7"));
    assert_eq!(beads(sweep_answer(&swept())), full);
}

#[test_id(tuvm495)]
#[test]
fn a_lineage_list_cannot_also_be_brief_or_descriptions() {
    for other in ["--brief", "--descriptions"] {
        let e = parse(&v(&["list", "--lineage", other])).unwrap_err();
        assert!(e.contains("--lineage") && e.contains(other), "{e}");
    }
}
