use super::*;

/// A filing as a crate sends it: refused by the server for a missing build spec, written and
/// given its row with one; a description replacement from the request body is a served verb.
#[test_id(txdywgs)]
#[test]
fn a_work_filing_over_the_door_meets_the_contract_and_is_written_with_its_row() {
    let w = World::new();
    let f = Filing(&w, "sp-new");
    let create = ["content", "create", "T", "--labels", "builder-lane,repo:spira", "--body-file", "-", "--silent"];
    let ans = served_with(&w, &f, &create, "just an outcome");
    assert_eq!(ans.code, bead::guard::REFUSED, "{ans:?}");
    assert!(ans.stderr.starts_with("bead: refusing: a bead for builder must name what to build"), "{ans:?}");
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
    let ans = served_with(&w, &f, &create, "## Build\nthe artifact, and where\n");
    assert_eq!((ans.code, ans.stdout.as_str()), (0, "sp-new\n"), "{ans:?}");
    assert_eq!(state(&w, "sp-new").map(|r| r.state), Some("READY".to_string()));
    let ans = served_with(&w, &f, &["content", "update", "sp-new", "--body-file", "-"], "a new description");
    assert_eq!(ans.code, 0, "{ans:?}");
}

/// [`Filing`] over a store that fails every mutation, or whose filing policy cannot be read.
struct Faulty<'w> {
    filing: Filing<'w>,
    policy_down: bool,
}

impl crate::composed::Content for Faulty<'_> {
    fn read(&self, args: &[String]) -> Result<String, crate::composed::ReadError> {
        self.filing.read(args)
    }
    fn write(&self, args: &[&str]) -> Result<String, String> {
        self.filing.write(args)
    }
    fn write_stdin(&self, args: &[String], stdin: Option<&str>) -> Result<String, crate::content_sql::Failure> {
        self.filing.write_stdin(args, stdin)
    }
    fn mutate(&self, _: &crate::content_write::Mutation) -> Result<String, crate::content_sql::Failure> {
        Err(crate::content_sql::Failure::Store("the store is down".into()))
    }
    fn delete(&self, ids: &[String]) -> Result<(), String> {
        self.filing.delete(ids)
    }
    fn ask_label(&self) -> Result<String, String> {
        self.filing.ask_label()
    }
    fn registry(&self) -> spira_config::repos::Registry {
        self.filing.registry()
    }
    fn policy(&self) -> Result<bead::filing::Policy, String> {
        if self.policy_down {
            return Err("no persona directory".into());
        }
        self.filing.policy()
    }
}

const CREATE: [&str; 8] = ["content", "create", "T", "--labels", "builder-lane,repo:spira", "--body-file", "-", "--silent"];

#[test_id(tlj6hb4)]
#[test]
fn a_filing_the_store_failed_to_apply_is_cannot_tell_and_gets_no_row() {
    let w = World::new();
    let f = Faulty { filing: Filing(&w, "sp-new"), policy_down: false };
    let ans = served_with(&w, &f, &CREATE, "## Build\nthe artifact, and where\n");
    assert_eq!((ans.code, ans.stderr.as_str()), (spira_store::lc_call::CANNOT_TELL, "the store is down\n"), "{ans:?}");
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
}

#[test_id(trpaqtl)]
#[test]
fn a_filing_whose_policy_cannot_be_read_is_cannot_tell() {
    let w = World::new();
    let f = Faulty { filing: Filing(&w, "sp-new"), policy_down: true };
    let ans = served_with(&w, &f, &CREATE, "## Build\nthe artifact, and where\n");
    assert_eq!(ans.code, spira_store::lc_call::CANNOT_TELL, "{ans:?}");
    assert!(ans.stderr.starts_with("spira-lc content: the filing policy cannot be read:"), "{ans:?}");
    assert!(state(&w, "sp-new").is_none(), "nothing was filed");
}
