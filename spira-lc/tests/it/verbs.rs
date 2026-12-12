use std::process::Command;

const DISPATCHED: &str = "\
    abandon-batch absolve admin-archive-put admin-close-root admin-create-beads \
    admin-create-store admin-dolt-assemble admin-dolt-ship admin-drill admin-ensure-indexes \
    admin-provision-reader admin-provision-writer admin-restore admin-store \
    admin-store-compact admin-store-gc attempt-audit attempt-output audits await-attempt \
    backfill-claim-inputs backfill-history-audits backfill-repo batch-progress batches-of \
    bd-note bd-supersede bias bind-attempt cancel-attempt certify change-duty check-config \
    cite-check claim-attempts claimable close close-ask close-duty close-epic close-on-land \
    condition content content-landed content-on-base convert-note-writers create-ask \
    create-bead create-duty cut deadline deadline-check delete-bead-row deliver dep-add \
    dep-remove disposition drop drop-bead drop-orphans drop-row duty-deadlines dwell \
    eject-member event event-seq executor-attempt express fact gh-closeout git-fact held \
    history hold holder-dead holds incidents incoming-hold journal land list list-asks \
    list-attempts list-duties list-held list-state lock mark-duty mark-rejudge mend-watch \
    mending ops-bead ops-graph ops-refusals ops-transitions ops-view phase plan plane-bead \
    plane-ejected plane-gate-red plane-watermarks planning-watermark promote promote-filed \
    publish-readiness publish-section rc reconcile-asks reconcile-closed reconcile-content \
    reconcile-epics reject-attempt release release-attempt renew reopen reply \
    republish-dependents republish-state requeue-orphans reserve-attempt resubmit \
    resubmit-submitted retip rostered run-attempt section serve set-carrier set-claim-inputs \
    set-repo settle-attempt ship-status show show-ask show-attempt show-batch show-duty \
    skew-check skuld-apply stage start-attempt state stats store-usage submit-apply \
    submit-attempt submit-observe submit-prepare submit-prepared supersede sync-claim-inputs \
    takeover takeover-end task-reads topics unclaim unhold unland watch withdraw-ask work \
    work-exec work-request work-run writer-grants";

#[test_id(tzhjelh)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    let dir = testkit::TempDir::new("spira-lc-verbs");
    let o = Command::new(testkit::bin_exe("spira-lc"))
        .arg("--verbs")
        .env_clear()
        .current_dir(dir.path())
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!((o.status.code(), err.as_ref()), (Some(0), ""));
    let said = String::from_utf8(o.stdout).unwrap();
    let listed: Vec<&str> = said.lines().collect();
    for verb in DISPATCHED.split_whitespace() {
        assert!(listed.contains(&verb), "{verb} is not listed:\n{said}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
