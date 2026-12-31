use crate::alert_drill::*;

pub(crate) const CASE: RuleCase = RuleCase {
    rules: &[Declared {
        uid: "spira-pilgrimage-request-unsent",
        group_by: &["pilgrimage"],
        repeat: "8760h",
        runbook: true,
    }],
    emitters: || vec![testkit::manifest_dir().join("../pilgrimage/src")],
    drill: Some(pilgrimage_request),
};

fn pilgrimage_request(d: &Drill) {
    const UID: &str = "spira-pilgrimage-request-unsent";
    const SERIES: &str = "spira_pilgrimage_request_refused";
    let labels = [("pilgrimage", "sp-walk")];

    let set = d.set();
    set.sample(60, SERIES, 1.0, &labels);
    set.fires(UID, &labels, "alarm-pilgrimage-request-unsent");

    let set = d.set();
    set.sample(120, SERIES, 1.0, &labels);
    set.sample(60, SERIES, 0.0, &labels);
    set.quiet(UID, "the request was delivered");
}
