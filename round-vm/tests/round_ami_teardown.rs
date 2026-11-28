//! No instance a Round AMI run launched outlives the run, and no image or snapshot it made does
//! unless the build reported it: always() steps on a fresh role session find them by the run's tag.

#[macro_use]
extern crate spira_test_id;
const WORKFLOW: &str = include_str!("../../.github/workflows/round-ami-build.yml");
const ATTEMPT: &str = include_str!("../setup-attempt.sh");
const RUNS_ATTEMPT: &str = "run: bash round-vm/setup-attempt.sh";
const RUN_TAG_KEY: &str = "spira:round-build-run";
const BUILD: &str = "name: Launch and set up the build instance";
const RETRY: &str = "name: Set up again on a new instance";
const IMAGE: &str = "name: Image and tag";
const INSTANCES: &str = "name: Remove the build instances";
const STAGED: &str = "name: Remove the staged tree";

fn code(text: &str) -> String {
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
    lines.join("\n").replace("\\\n", " ")
}

/// The job's steps, comment lines dropped and continued shell lines joined, each run of the
/// attempt script replaced by the script.
fn steps() -> Vec<String> {
    assert!(WORKFLOW.contains(RUNS_ATTEMPT), "no step runs the attempt script");
    let code = code(WORKFLOW).replace(RUNS_ATTEMPT, &format!("{RUNS_ATTEMPT}\n{}", code(ATTEMPT)));
    let (_, body) = code.split_once("\n    steps:\n").expect("the job has steps");
    format!("\n{body}").split("\n      - ").skip(1).map(str::to_string).collect()
}

fn step_named(steps: &[String], name: &str) -> usize {
    steps.iter().position(|s| s.lines().next() == Some(name)).unwrap_or_else(|| panic!("the workflow has no step {name:?}"))
}

fn always(step: &str) -> bool {
    step.lines().any(|l| l.trim() == "if: always() && steps.have.outputs.fresh != '1'")
}

fn assert_same_role(session: &str, first: &str) {
    for key in ["role-to-assume:", "aws-region:"] {
        let of = |s: &str| s.lines().map(str::trim).find(|l| l.starts_with(key)).map(str::to_string).unwrap_or_else(|| panic!("a session step has no {key}"));
        assert_eq!(of(session), of(first));
    }
}

#[test_id(t5hlfjp)]
#[test]
fn every_instance_is_launched_with_the_runs_tag() {
    let steps = steps();
    let build = &steps[step_named(&steps, BUILD)];
    let spec = build.lines().find(|l| l.contains("ResourceType=instance,Tags=")).expect("run-instances tags its instance");
    assert!(spec.contains(&format!("{{Key={RUN_TAG_KEY},Value=$RUN_TAG}}")), "the instance tag specification carries no {RUN_TAG_KEY}: {}", spec.trim());
    assert!(WORKFLOW.contains("\n      RUN_TAG: ${{ github.run_id }}-${{ github.run_attempt }}\n"), "RUN_TAG does not name the run and attempt");
}

#[test_id(ta9b6qa)]
#[test]
fn no_failed_termination_is_swallowed() {
    let steps = steps();
    let terminations: Vec<&str> = steps.iter().flat_map(|s| s.lines()).filter(|l| l.contains("terminate-instances")).collect();
    assert!(!terminations.is_empty(), "the matcher found no terminate-instances in the workflow");
    let swallowed: Vec<&&str> = terminations.iter().filter(|l| l.contains("|| true")).collect();
    assert!(swallowed.is_empty(), "a failed termination reads as success: {swallowed:?}");
}

#[test_id(t422e0l)]
#[test]
fn the_cleanup_steps_run_on_a_fresh_role_session() {
    let steps = steps();
    let build = step_named(&steps, BUILD);
    let sessions: Vec<usize> = (0..steps.len()).filter(|&i| steps[i].contains("aws-actions/configure-aws-credentials@v4")).collect();
    let first = &steps[*sessions.first().expect("the job takes a role session")];
    let fresh = *sessions.iter().find(|&&i| i > build && always(&steps[i])).unwrap_or_else(|| panic!("no always() configure-aws-credentials step follows {BUILD:?}"));
    for cleanup in [INSTANCES, STAGED] {
        assert!(fresh < step_named(&steps, cleanup), "{cleanup:?} runs before the fresh session");
        assert!(always(&steps[step_named(&steps, cleanup)]), "{cleanup:?} does not always run");
    }
    assert_same_role(&steps[fresh], first);
}

#[test_id(tcv867e)]
#[test]
fn the_runs_instances_are_found_by_tag_terminated_and_awaited() {
    let steps = steps();
    let step = &steps[step_named(&steps, INSTANCES)];
    assert!(always(step), "{INSTANCES:?} does not always run");
    let at = |needle: &str| step.find(needle).unwrap_or_else(|| panic!("{INSTANCES:?} has no {needle:?}"));
    let found = at(&format!("--filters \"Name=tag:{RUN_TAG_KEY},Values=$RUN_TAG\""));
    let named = at("echo \"found build instance $id ($state)\"");
    let terminate = at("ec2 terminate-instances");
    let wait = at("ec2 wait instance-terminated");
    let done = at("echo \"no build instance left for run $RUN_TAG\"");
    assert!(found < named && named < terminate && terminate < wait && wait < done, "find, name, terminate, wait, report: {step}");
    assert!(!step.contains("|| true") && step.contains("set -euo pipefail"), "a failed call must fail the step: {step}");
    for named in ["spira:round-build-run=$RUN_TAG", "${doomed[*]}", "${unfinished[*]}"] {
        let handler = step.lines().find(|l| l.contains("|| { echo") && l.contains(named)).unwrap_or_else(|| panic!("no failure handler names {named}"));
        assert!(handler.ends_with(">&2; exit 1; }"), "the handler does not fail the step: {}", handler.trim());
    }
    for arm in [r#"pending|running|stopping|stopped) doomed+=("$id"); unfinished+=("$id") ;;"#, "terminated) ;;", r#"*) unfinished+=("$id") ;;"#] {
        assert!(step.lines().any(|l| l.trim() == arm), "no state arm {arm}");
    }
}

#[test_id(tojy3rk)]
#[test]
fn the_build_times_out_before_the_job_does() {
    let minutes = |text: &str, indent: &str| -> Option<u32> { text.lines().find_map(|l| l.strip_prefix(indent)?.strip_prefix("timeout-minutes: ")?.parse().ok()) };
    let job = minutes(WORKFLOW, "    ").expect("the job has a timeout");
    let steps = steps();
    let [setup, retry, image] = [BUILD, RETRY, IMAGE].map(|name| minutes(&steps[step_named(&steps, name)], "        ").unwrap_or_else(|| panic!("{name:?} has no timeout of its own")));
    assert!(job >= setup + retry + image + 20, "job {job} min leaves the cleanup steps no room after {setup} + {retry} + {image} min of build");
}

#[test_id(t99ile0)]
#[test]
fn the_image_is_made_and_awaited_on_a_session_taken_after_setup() {
    let steps = steps();
    let with = |needle: &str| steps.iter().position(|s| s.contains(needle)).unwrap_or_else(|| panic!("no step has {needle:?}"));
    let [send, create, wait] = ["ssm send-command", "ec2 create-image", "round-vm/wait-image.sh"].map(with);
    let retry = step_named(&steps, RETRY);
    let session = |s: &String| s.contains("aws-actions/configure-aws-credentials@v4");
    let fresh = (retry + 1..create.min(wait)).find(|&i| session(&steps[i])).unwrap_or_else(|| panic!("no configure-aws-credentials step sits between send-command and create-image"));
    assert!(!steps[send].contains("ec2 create-image"), "one step both sets up and makes the image");
    assert!(steps[fresh].lines().any(|l| l.trim() == "if: steps.have.outputs.fresh != '1'"), "a failed setup must go straight to cleanup: {}", steps[fresh]);
    let first = steps.iter().find(|s| session(s)).expect("the job takes a role session");
    assert_same_role(&steps[fresh], first);
    let max: u32 = steps[wait].lines().find_map(|l| l.trim().strip_prefix("ROUND_AMI_WAIT_MAX: ")?.parse().ok()).expect("the wait step sets ROUND_AMI_WAIT_MAX");
    assert!(max < 3600, "a {max}s wait outlasts the one-hour session");
    assert!(steps[send].contains(r#"echo "id=$id" >> "$GITHUB_OUTPUT""#) && steps[send].lines().any(|l| l.trim() == "id: setup"), "setup does not hand on its instance");
    assert!(steps[retry].lines().any(|l| l.trim() == "id: retry"), "the retry does not hand on its instance");
    assert!(steps[create].contains(r#"--instance-id "${{ steps.retry.outputs.id || steps.setup.outputs.id }}""#), "the image is not taken of the instance that was set up");
    assert!(create < step_named(&steps, INSTANCES) && (create + 1..step_named(&steps, INSTANCES)).any(|i| session(&steps[i]) && always(&steps[i])), "cleanup takes no session of its own after the image");
}

const SESSION_REFRESH: &str = "name: Refresh the role session";
const UNKEPT: &str = "name: Remove the run's unkept images";

fn unkept_step() -> String {
    let steps = steps();
    steps[step_named(&steps, UNKEPT)].clone()
}

#[test_id(trbv7r6)]
#[test]
fn every_image_and_snapshot_is_created_with_the_runs_tag() {
    let steps = steps();
    let image = &steps[step_named(&steps, IMAGE)];
    for kind in ["image", "snapshot"] {
        let spec = image.split('"').find(|s| s.starts_with(&format!("ResourceType={kind},Tags="))).unwrap_or_else(|| panic!("create-image tags no {kind}"));
        assert!(spec.contains(&format!("{{Key={RUN_TAG_KEY},Value=$RUN_TAG}}")), "the {kind} tag specification carries no {RUN_TAG_KEY}: {spec}");
    }
}

#[test_id(trb5e2u)]
#[test]
fn unkept_images_are_removed_whatever_ended_the_run_on_a_fresh_session() {
    let steps = steps();
    let unkept = step_named(&steps, UNKEPT);
    assert!(always(&steps[unkept]), "{UNKEPT:?} does not always run");
    assert!(step_named(&steps, SESSION_REFRESH) < unkept, "{UNKEPT:?} runs before the fresh session");
}

#[test_id(t7250ew)]
#[test]
fn the_runs_images_and_snapshots_are_both_found_by_tag_and_named() {
    let step = unkept_step();
    for listing in ["ec2 describe-images --owners self", "ec2 describe-snapshots --owner-ids self"] {
        let call = step.lines().find(|l| l.contains(listing)).unwrap_or_else(|| panic!("{UNKEPT:?} has no {listing:?}"));
        assert!(call.contains(&format!("--filters \"Name=tag:{RUN_TAG_KEY},Values=$RUN_TAG\"")), "the listing is not narrowed to this run: {call}");
    }
    for named in ["echo \"found image $id ($state) snapshots ${snaps:-none}\"", "echo \"found snapshot $id ($state)\""] {
        assert!(step.contains(named), "{UNKEPT:?} has no {named:?}");
    }
}

#[test_id(thjkb2q)]
#[test]
fn only_the_image_the_build_reported_is_kept() {
    let step = unkept_step();
    assert!(step.lines().any(|l| l.trim() == "KEPT: ${{ steps.build.outputs.ami }}"), "the kept image is not the build step's output: {step}");
    assert_eq!(step.matches("steps.").count(), 2, "something besides the build's output and the fresh-run guard decides what is kept: {step}");
    assert!(step.contains("not_null(BlockDeviceMappings[].Ebs.SnapshotId, `[]`)"), "the image listing reads no snapshot mappings: {step}");
    for spared in [r#"if [ -n "$KEPT" ] && [ "$id" = "$KEPT" ]; then"#, "kept_snaps+=(${snaps//,/ })", r#"case " ${kept_snaps[*]} " in *" $id "*) continue ;; esac"#] {
        assert!(step.lines().any(|l| l.trim() == spared), "no guard {spared}");
    }
    let steps = steps();
    let image = &steps[step_named(&steps, IMAGE)];
    assert!(image.lines().any(|l| l.trim() == "id: build"), "no step is steps.build");
}

#[test_id(tn8vzr6)]
#[test]
fn an_image_is_reported_to_cleanup_only_once_it_is_available() {
    let steps = steps();
    let image = &steps[step_named(&steps, IMAGE)];
    let at = |needle: &str| image.find(needle).unwrap_or_else(|| panic!("{IMAGE:?} has no {needle:?}"));
    assert!(at("bash round-vm/wait-image.sh \"$ami\"") < at("echo \"ami=$ami\" >> \"$GITHUB_OUTPUT\""));
    assert_eq!(WORKFLOW.matches("ami=$ami").count(), 1, "the image is reported on a second path");
    assert!(image.contains("set -euo pipefail"), "a failed wait would still report the image");
}

#[test_id(tqfnijo)]
#[test]
fn images_are_deregistered_before_their_snapshots_are_deleted_and_awaited_within_a_bound() {
    let step = unkept_step();
    let at = |needle: &str| step.find(needle).unwrap_or_else(|| panic!("{UNKEPT:?} has no {needle:?}"));
    let order = [
        at("ec2 describe-images"),
        at("echo \"found image "),
        at("ec2 deregister-image"),
        at("ec2 delete-snapshot"),
        at("echo \"no unkept image left for run $RUN_TAG\""),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "find, name, deregister, delete, report: {step}");
    assert!(at("echo \"removed image $id\"") > at("ec2 deregister-image") && at("echo \"removed snapshot $id\"") > at("ec2 delete-snapshot"), "a removal is not named: {step}");
    assert!(at("deadline=$((SECONDS + ") < at("ec2 delete-snapshot") && step.contains("[ \"$SECONDS\" -lt \"$deadline\" ]"), "the wait for a pending snapshot has no deadline: {step}");
}

#[test_id(t22iyt6)]
#[test]
fn every_found_leftover_reaches_its_removal_loop() {
    let step = unkept_step();
    let lines: Vec<&str> = step.lines().map(str::trim).collect();
    let line = |want: &str| lines.iter().position(|l| *l == want).unwrap_or_else(|| panic!("{UNKEPT:?} has no line {want}"));
    for feeds in [r#"doomed_images+=("$id")"#, "candidates+=(${snaps//,/ })", r#"candidates+=("$id")"#, r#"doomed_snaps+=("$id")"#] {
        line(feeds);
    }
    for (list, removal) in [("doomed_images", r#"deregister-image --image-id "$id""#), ("doomed_snaps", r#"delete-snapshot --snapshot-id "$id""#)] {
        let head = line(&format!(r#"for id in "${{{list}[@]}}"; do"#));
        assert!(lines.get(head + 1..head + 3).is_some_and(|body| body.iter().any(|l| l.contains(removal))), "the {list} loop does not call {removal}");
    }
    line(r#"for id in "${candidates[@]}"; do"#);
}

#[test_id(tt0qp73)]
#[test]
fn nothing_is_removed_when_the_kept_image_is_not_listed() {
    let step = unkept_step();
    let at = |needle: &str| step.find(needle).unwrap_or_else(|| panic!("{UNKEPT:?} has no {needle:?}"));
    let guard = at(r#"[ -z "$KEPT" ] || [ -n "$kept_seen" ]"#);
    assert!(at("kept_seen=1") < guard && guard < at("ec2 deregister-image") && guard < at("ec2 delete-snapshot"), "the guard does not precede every removal: {step}");
    let handler = step[guard..].lines().next().unwrap_or_default();
    assert!(handler.contains("|| { echo") && handler.trim_end().ends_with(">&2; exit 1; }"), "the guard does not fail the step: {handler}");
}

#[test_id(tng1x2c)]
#[test]
fn no_failed_listing_or_removal_reads_as_success() {
    let step = unkept_step();
    assert!(!step.contains("|| true") && step.contains("set -euo pipefail"), "a failed call must fail the step: {step}");
    let calls: Vec<&str> = step.lines().filter(|l| l.contains("aws ec2 ")).collect();
    assert_eq!(calls.len(), 4, "two listings, one deregister, one delete: {calls:?}");
    for named in ["images tagged spira:round-build-run=$RUN_TAG", "snapshots tagged spira:round-build-run=$RUN_TAG", "cannot deregister image $id", "cannot delete snapshot $id"] {
        let handler = step.lines().find(|l| l.contains("echo") && l.contains(named) && l.contains("exit 1")).unwrap_or_else(|| panic!("no failure handler says {named:?}"));
        assert!(handler.trim_end().ends_with(">&2; exit 1; }"), "the handler does not fail the step: {}", handler.trim());
    }
    for handler in step.lines().filter(|l| l.contains("|| { ")) {
        assert!(handler.trim_end().ends_with(">&2; exit 1; }"), "the handler does not fail the step: {}", handler.trim());
    }
}
