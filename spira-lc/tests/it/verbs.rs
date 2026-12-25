const DISPATCHED: &str = "\
    abandon-batch absolve admin-archive-put admin-backup-times admin-close-root admin-create-beads \
    admin-create-store admin-dolt-assemble admin-dolt-ship admin-drill admin-ensure-indexes admin-history \
    admin-provision-reader admin-provision-writer admin-restore admin-ship-drain admin-store \
    admin-store-compact admin-store-gc ask-attempt attempt-audit attempt-output audits await-attempt \
    backfill-claim-inputs backfill-history-audits backfill-repo batch-progress batches-of \
    bd-note bd-supersede bias bind-attempt cancel-attempt certify change-duty check-config \
    cite-check claim-attempts claimable close close-ask close-duty close-epic close-on-land \
    condition content content-landed content-on-base create-ask \
    create-bead create-duty cut deadline deadline-check delete-bead-row deliver dep-add \
    dep-remove disown-attempt disposition drop drop-bead drop-orphans drop-row duty-deadlines dwell \
    eject-member event event-seq events executor-attempt express fact gh-closeout git-fact held \
    history hold holder-dead holds incidents incoming-hold journal land list list-asks \
    list-attempts list-duties list-held list-state lock mark-duty mark-rejudge mend-watch \
    mending ops-bead ops-graph ops-refusals ops-transitions ops-view owed-attempt pend-attempt phase plan plane-bead \
    plane-ejected plane-gate-red plane-watermarks planning-watermark promote promote-filed \
    publish-readiness publish-section rc reconcile-asks reconcile-closed reconcile-content \
    reconcile-epics reject-attempt release release-attempt renew reopen reply \
    republish-dependents republish-state requeue-orphans reserve-attempt resubmit \
    resubmit-submitted retip rostered run-attempt section send-ask serve set-carrier set-claim-inputs \
    set-repo settle-attempt ship-status show show-ask show-attempt show-batch show-duty \
    skew-check stage start-attempt state stats store-usage submit-apply \
    submit-attempt submit-observe submit-prepare submit-prepared supersede supersede-attempt sync-claim-inputs synced-attempt \
    takeover takeover-end task-reads tip-attempt topics unclaim unhold unland watch withdraw-ask work \
    work-exec work-request work-run writer-grants";

#[test_id(tzhjelh)]
#[test]
fn verbs_are_stated_with_no_config_or_socket_and_nothing_is_written() {
    testkit::assert_states_verbs("spira-lc", DISPATCHED);
}
