use spira_test_id::test_id;
use testenv::testdb::{ensure_template, locate_exe, Tools};

#[test_id(tl22x1a)]
#[test]
fn a_create_database_delivered_twice_does_not_fail_the_schema_template() {
    let dir = testkit::TempDir::new("schema-template");
    let path = std::env::var("PATH").unwrap_or_default();
    let dolt = locate_exe("dolt", &path).expect("dolt on PATH");
    let repeated = dir.join("repeated");
    let shim = dir.join("dolt-shim");
    testkit::write_exe(
        &shim,
        &format!(
            "#!/bin/sh\ncase \"$*\" in\n*\"CREATE DATABASE\"*) \"{dolt}\" \"$@\" || exit; : >\"{repeated}\" ;;\nesac\nexec \"{dolt}\" \"$@\"\n",
            dolt = dolt.display(),
            repeated = repeated.display(),
        ),
    );
    let schema = dir.join("schema.sql");
    std::fs::write(&schema, "CREATE TABLE t (id int PRIMARY KEY);\n").unwrap();
    let tools = Tools::resolve_schema(&schema.display().to_string(), &shim.display().to_string())
        .expect("tools resolve");

    let built = ensure_template(&dir.join("root"), &tools);

    assert!(
        repeated.is_file(),
        "the statement was never delivered twice"
    );
    let template = built.expect("the template builds");
    assert!(template.join("READY").is_file());
}

#[test_id(tmi0oqc)]
#[test]
fn statements_that_land_on_another_server_do_not_make_a_ready_template() {
    let dir = testkit::TempDir::new("schema-template-elsewhere");
    let shim = dir.join("dolt-shim");
    let path = std::env::var("PATH").unwrap_or_default();
    let dolt = locate_exe("dolt", &path).expect("dolt on PATH");
    testkit::write_exe(
        &shim,
        &format!(
            "#!/bin/sh\n[ \"$1\" = sql-server ] && exec \"{}\" \"$@\"\nexit 0\n",
            dolt.display()
        ),
    );
    let schema = dir.join("schema.sql");
    std::fs::write(&schema, "CREATE TABLE t (id int PRIMARY KEY);\n").unwrap();
    let tools = Tools::resolve_schema(&schema.display().to_string(), &shim.display().to_string())
        .expect("tools resolve");

    let why = ensure_template(&dir.join("root"), &tools).expect_err("an empty template is refused");

    assert!(why.contains("holds no database"), "{why}");
}
