//! The testenv image a refused member waits on: built once, its members readmitted when it is
//! there, and sent to rework when it cannot be built.

use super::kit::*;
use super::*;

const TAG: &str = "t1";

/// `b1`'s round, its open refused for want of [`TAG`]: the cut ends and the build is asked for.
fn waiting_on_image() -> Decision<Kept> {
    let refused = Opened {
        refused: vec![("b1".into(), IMAGE_ABSENT.into(), "no image".into())],
        images: [("b1".to_string(), TAG.to_string())].into(),
        ..Opened::default()
    };
    reply(&round_assembled(&["b1"]), ROUND_OPEN, ok(&refused))
}

fn build_ran(carried: &Kept, exit: Exit, said: &str) -> Decision<Kept> {
    turn(
        ran_heard(&image_unit_key(R, TAG), exit, said),
        carried,
        &quiet(),
    )
}

#[test_id(te58p48)]
#[test]
fn a_member_refused_for_an_absent_image_waits_on_one_build_of_its_tag() {
    let d = waiting_on_image();
    assert_eq!(names(&d), [IMAGE_BUILD]);
    let build = leg_asked(&d, IMAGE_BUILD);
    assert_eq!(
        (
            key_of(&d, IMAGE_BUILD).as_str(),
            build.image.as_str(),
            build.head.as_str()
        ),
        ("repo-a:image:t1", TAG, "tip-b1")
    );
    let want = &rc(&d.carry).images[TAG];
    assert_eq!(want.members, ["b1"]);
    assert_eq!(want.unit.as_deref(), Some(image_unit_key(R, TAG).as_str()));
    let again = observed(&d.carry, pooled(&["b1"]));
    assert_eq!(names(&again), [NOTE_LEFT_OUT], "b1 waits, noted");
    assert!(leg_asked(&again, NOTE_LEFT_OUT).why.contains("b1"));
}

#[test_id(tb0ee8y)]
#[test]
fn a_built_image_readmits_its_members_and_cleans_its_checkout() {
    let built = build_ran(&waiting_on_image().carry, Exit::Code(0), "");
    assert_eq!(names(&built), [IMAGE_CLEAN]);
    assert_eq!(rc(&built.carry).images[TAG].unit, None);
    let absent = observed(&built.carry, pooled(&["b1"]));
    assert_eq!(names(&absent), [NOTE_LEFT_OUT], "not yet in the store");
    let present = Repo {
        images_present: vec![TAG.into()],
        ..pooled(&["b1"])
    };
    let d = observed(&built.carry, present);
    assert_eq!(leg_asked(&d, ASSEMBLE).members, members(&["b1"]));
    assert!(rc(&d.carry).images.is_empty());
}

#[test_id(tgoiwvt)]
#[test]
fn a_failed_image_build_sends_its_members_to_rework_and_is_not_built_again() {
    let failed = build_ran(&waiting_on_image().carry, Exit::Code(1), "step 3 failed");
    assert_eq!(names(&failed), [IMAGE_CLEAN, IMAGE_REWORK]);
    let rework = leg_asked(&failed, IMAGE_REWORK);
    assert_eq!(
        (rework.members, rework.cause.as_str()),
        (members(&["b1"]), "exit")
    );
    assert!(rc(&failed.carry).images[TAG].failed);
    let later = observed(&failed.carry, pooled(&["b1"]));
    assert!(
        !names(&later).contains(&IMAGE_BUILD.to_string()),
        "{:?}",
        names(&later)
    );
}

#[test_id(tm8n56h)]
#[test]
fn an_image_build_with_no_result_past_the_wall_is_stopped_and_sent_to_rework() {
    let p = Policy {
        wall_ms: 1_000,
        ..Policy::default()
    };
    let waiting = waiting_on_image().carry;
    let at_wall = observed_at(&p, &waiting, pooled(&["b1"]), NOW + 1_000 + LEG_GRACE_MS);
    assert_eq!(names(&at_wall), [NOTE_LEFT_OUT]);
    let past = observed_at(
        &p,
        &waiting,
        pooled(&["b1"]),
        NOW + 1_000 + LEG_GRACE_MS + 1,
    );
    assert_eq!(
        names(&past),
        [
            unit_model::UNIT_STOP,
            IMAGE_CLEAN,
            IMAGE_REWORK,
            NOTE_LEFT_OUT
        ]
    );
    assert_eq!(leg_asked(&past, IMAGE_REWORK).cause, "wall");
}

#[test_id(t6x95jz)]
#[test]
fn an_image_of_unknown_presence_is_neither_held_nor_built_again_nor_failed() {
    let p = Policy {
        wall_ms: 1_000,
        ..Policy::default()
    };
    let unknown = || Repo {
        images_unknown: vec![TAG.into()],
        ..pooled(&["b1"])
    };
    let late = NOW + 1_000 + LEG_GRACE_MS + 1;
    let built = build_ran(&waiting_on_image().carry, Exit::Code(0), "").carry;
    let d = observed_at(&p, &built, unknown(), late);
    assert_eq!(names(&d), [NOTE_LEFT_OUT]);
    assert!(!rc(&d.carry).images[TAG].failed);

    let unbuilt = observed_at(&p, &waiting_on_image().carry, unknown(), late);
    assert_eq!(leg_asked(&unbuilt, IMAGE_REWORK).cause, "wall");
}

const EXECUTOR: &str = "adapter-x";

/// `b1`'s round, its open refused because `EXECUTOR` lacks [`TAG`].
fn waiting_on_executor_image() -> Decision<Kept> {
    let refused = Opened {
        refused: vec![("b1".into(), IMAGE_ABSENT.into(), "no image".into())],
        images: [("b1".to_string(), TAG.to_string())].into(),
        executors: [("b1".to_string(), EXECUTOR.to_string())].into(),
        ..Opened::default()
    };
    reply(&round_assembled(&["b1"]), ROUND_OPEN, ok(&refused))
}

#[test_id(te4il8m)]
#[test]
fn a_member_refused_for_an_image_its_executor_lacks_starts_no_build_here() {
    let d = waiting_on_executor_image();
    assert!(!names(&d).contains(&IMAGE_BUILD.to_string()), "{:?}", names(&d));
    let want = &rc(&d.carry).images[TAG];
    assert_eq!(
        (want.members.clone(), want.unit.clone(), want.executor.as_deref()),
        (vec!["b1".to_string()], None, Some(EXECUTOR))
    );
    let again = observed(&d.carry, pooled(&["b1"]));
    assert_eq!(names(&again), [NOTE_LEFT_OUT], "b1 waits, noted");
}

#[test_id(tcyceqa)]
#[test]
fn a_member_waiting_on_its_executor_is_readmitted_when_the_executor_holds_the_image() {
    let waiting = waiting_on_executor_image().carry;
    let present = Repo {
        images_present: vec![TAG.into()],
        ..pooled(&["b1"])
    };
    let d = observed(&waiting, present);
    assert_eq!(leg_asked(&d, ASSEMBLE).members, members(&["b1"]));
    assert!(rc(&d.carry).images.is_empty());
}

#[test_id(tn5cl10)]
#[test]
fn an_executor_that_has_not_yet_the_image_past_the_wall_is_not_a_failed_build() {
    let p = Policy {
        wall_ms: 1_000,
        ..Policy::default()
    };
    let waiting = waiting_on_executor_image().carry;
    let past = observed_at(
        &p,
        &waiting,
        pooled(&["b1"]),
        NOW + 1_000 + LEG_GRACE_MS + 1,
    );
    assert_eq!(names(&past), [NOTE_LEFT_OUT]);
    assert!(!rc(&past.carry).images[TAG].failed);
}

/// `b1` and `b2`'s round, its open refused for want of the one image their changes make together.
fn waiting_on_joint_image() -> Decision<Kept> {
    let refused = Opened {
        refused: ["b1", "b2"]
            .map(|id| (id.into(), IMAGE_ABSENT.into(), "no image".into()))
            .into(),
        images: ["b1", "b2"]
            .map(|id| (id.to_string(), TAG.to_string()))
            .into(),
        built: [(
            TAG.to_string(),
            ImageOf {
                rev: "merged".into(),
                of: vec!["b1".into(), "b2".into()],
            },
        )]
        .into(),
        ..Opened::default()
    };
    reply(&round_assembled(&["b1", "b2"]), ROUND_OPEN, ok(&refused))
}

#[test_id(t1qg7vk)]
#[test]
fn a_joint_image_is_built_from_the_merged_commit_and_its_failure_sends_nobody_back() {
    let d = waiting_on_joint_image();
    assert_eq!(leg_asked(&d, IMAGE_BUILD).head, "merged");

    let failed = build_ran(&d.carry, Exit::Code(1), "step 3 failed");
    assert_eq!(names(&failed), [IMAGE_CLEAN]);
    assert!(rc(&failed.carry).images.is_empty());

    let first = observed(&failed.carry, pooled(&["b1", "b2"]));
    assert_eq!(leg_asked(&first, ASSEMBLE).members, members(&["b1"]));
    assert!(leg_asked(&first, NOTE_LEFT_OUT).why.contains("b2"));

    let next = observed(&failed.carry, pooled(&["b2"]));
    assert_eq!(leg_asked(&next, ASSEMBLE).members, members(&["b2"]));
    assert!(rc(&next.carry).image_turn.is_empty());
}

#[test_id(t4mzp2e)]
#[test]
fn a_merged_image_of_one_member_that_fails_sends_that_member_back_at_its_own_tip() {
    let refused = Opened {
        refused: vec![("b1".into(), IMAGE_ABSENT.into(), "no image".into())],
        images: [("b1".to_string(), TAG.to_string())].into(),
        built: [(
            TAG.to_string(),
            ImageOf {
                rev: "merged".into(),
                of: vec!["b1".into()],
            },
        )]
        .into(),
        ..Opened::default()
    };
    let waiting = reply(&round_assembled(&["b1"]), ROUND_OPEN, ok(&refused));
    let failed = build_ran(&waiting.carry, Exit::Code(1), "step 3 failed");
    let rework = leg_asked(&failed, IMAGE_REWORK);
    assert_eq!(
        (rework.members, rework.head.as_str()),
        (members(&["b1"]), "merged")
    );
}

#[test_id(ti7qy8q)]
#[test]
fn a_refusal_that_leaves_this_cut_only_is_asked_again_with_tip_and_base_unchanged() {
    let refused = Opened {
        refused: vec![("b1".into(), "image-unknown".into(), "unnamed".into())],
        again: ["b1".to_string()].into(),
        ..Opened::default()
    };
    let d = reply(&round_assembled(&["b1"]), ROUND_OPEN, ok(&refused));
    assert!(rc(&d.carry).refused.is_empty());
    let later = observed(&d.carry, pooled(&["b1"]));
    assert_eq!(leg_asked(&later, ASSEMBLE).members, members(&["b1"]));
}
