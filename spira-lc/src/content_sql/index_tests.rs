use super::*;
use std::sync::Mutex;

struct Statistics {
    /// (table, column, index, position in it)
    indexed: Vec<(&'static str, &'static str, &'static str, &'static str)>,
    seen: Mutex<Vec<String>>,
}

impl Sql for Statistics {
    fn rows(&self, sql: &str) -> Res<Vec<Value>> {
        self.seen.lock().unwrap().push(sql.to_string());
        assert!(sql.contains("information_schema.statistics"), "{sql}");
        Ok(self
            .indexed
            .iter()
            .map(|(t, c, i, n)| json!({ "t": t, "c": c, "i": i, "n": n }))
            .collect())
    }
}

#[test_id(ttjzawx)]
#[test]
fn index_gaps_names_each_window_index_the_statistics_lack() {
    let none = Statistics {
        indexed: vec![("issues", "status", "idx_issues_status", "1")],
        seen: Mutex::new(vec![]),
    };
    assert_eq!(
        index_gaps(&none, "`beads`").unwrap(),
        vec![
            "issues.updated_at".to_string(),
            "issues.closed_at".to_string()
        ]
    );
    let one = Statistics {
        indexed: vec![("issues", "updated_at", "idx_issues_updated_at", "1")],
        seen: Mutex::new(vec![]),
    };
    assert_eq!(
        index_gaps(&one, "`beads`").unwrap(),
        vec!["issues.closed_at".to_string()]
    );
}

#[test_id(tl8ae5e)]
#[test]
fn index_gaps_is_empty_when_both_indexes_are_present() {
    let both = Statistics {
        indexed: vec![
            ("issues", "closed_at", "idx_issues_closed_at", "1"),
            ("issues", "updated_at", "idx_issues_updated_at", "1"),
        ],
        seen: Mutex::new(vec![]),
    };
    assert_eq!(index_gaps(&both, "`beads`").unwrap(), Vec::<String>::new());
}

#[test_id(t6c59j5)]
#[test]
fn a_leading_index_named_after_a_composite_that_also_holds_the_column_does_not_cover_it() {
    let composite = [
        ("issues", "closed_at", "idx_issues_closed_at", "1"),
        ("issues", "status", "idx_issues_status_updated_at", "1"),
        ("issues", "updated_at", "idx_issues_status_updated_at", "2"),
    ];
    let after = Statistics {
        indexed: [
            &composite[..],
            &[("issues", "updated_at", "idx_issues_updated_at", "1")],
        ]
        .concat(),
        seen: Mutex::new(vec![]),
    };
    assert_eq!(
        index_gaps(&after, "`beads`").unwrap(),
        vec!["issues.updated_at".to_string()]
    );
    let before = Statistics {
        indexed: [
            &composite[..],
            &[
                ("issues", "updated_at", "idx_issues_updated_at", "1"),
                ("issues", "updated_at", "idx_issues__updated_at", "1"),
            ],
        ]
        .concat(),
        seen: Mutex::new(vec![]),
    };
    assert_eq!(
        index_gaps(&before, "`beads`").unwrap(),
        Vec::<String>::new()
    );
}

#[test_id(t874ux1)]
#[test]
fn index_gaps_asks_for_every_index_of_the_named_schema_with_each_columns_position() {
    let f = Statistics {
        indexed: vec![],
        seen: Mutex::new(vec![]),
    };
    index_gaps(&f, "`beads`").unwrap();
    let q = f.seen.lock().unwrap()[0].clone();
    assert!(
        q.contains("table_schema = 'beads'")
            && q.contains("index_name")
            && q.contains("seq_in_index"),
        "{q}"
    );
}
