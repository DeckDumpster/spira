use super::*;

fn host() -> Host {
    Host {
        name: "prod".into(),
        ssh: "u@h".into(),
        home: "d".into(),
    }
}

fn js(action: &str) -> String {
    format!(r#"{{"class":"c","action":"{action}","repo":"r","title":"t","body":"b"}}"#)
}

#[test_id(tqd725w)]
#[test]
fn hosts_parse_and_refuse_malformed_entries() {
    let root = testkit::TempDir::new("filings-collect-hosts");
    let (d, e) = (
        root.join("d").display().to_string(),
        root.join("e").display().to_string(),
    );
    assert_eq!(
        parse_hosts(&format!("prod=u@h:{d}")).unwrap(),
        vec![Host {
            home: d.clone(),
            ..host()
        }]
    );
    assert!(parse_hosts("").unwrap().is_empty());
    for bad in [
        "prod".to_string(),
        "prod=u@h".into(),
        "prod=u@h:rel".into(),
        format!("prod=-oProxy:{d}"),
        format!("a=u@h:{d} a=u@h:{e}"),
    ] {
        assert!(parse_hosts(&bad).is_err(), "{bad}");
    }
}

#[test_id(tbzohpw)]
#[test]
fn a_filing_missing_a_field_or_naming_an_unknown_action_is_refused() {
    assert!(parse_filing(&js("open")).is_ok());
    assert!(parse_filing(&js("close")).is_err());
    assert!(parse_filing(r#"{"class":"c","action":"open","repo":"r","title":"t"}"#).is_err());
}
