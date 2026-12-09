//! What the watcher rows deliver outside the process, as the composition drives it.

use crate::compose::{run_with, Declared, Delivery, Drive, Hosted};
use runtime_watchers::{deploy_verdict, reconciler_flow, topic_feed};

pub fn deploy_verdict() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        let note = deploy_verdict::Note {
            subject: "NOT LIVE [r] 012345678".into(),
            body: "NOT LIVE [r] 012345678: no deploy.yml on o/r\n".into(),
        };
        run_with(hosted, deploy_verdict::OPERATOR_NOTE, &note)
    };
    vec![Declared {
        delivers: Delivery::Mail {
            mailbox: "operator",
        },
        drive,
    }]
}

pub fn reconciler_flow_status() -> Vec<Declared> {
    vec![Declared {
        delivers: Delivery::Row {
            family: reconciler_engine::io::STATUS_FAMILY,
            mark: "composition-flow",
        },
        drive: |hosted, _| {
            let statuses = reconciler_flow::Statuses {
                ts: tsd::now_iso(),
                rows: vec![serde_json::json!({ "invariant": "composition-flow", "status": "ok" })],
            };
            run_with(hosted, reconciler_flow::STATUS, &statuses)
        },
    }]
}

pub fn reconciler_flow() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        let note = reconciler_flow::Mail {
            subject: "probe".into(),
            body: "probe".into(),
        };
        run_with(hosted, reconciler_flow::MAIL, &note)
    };
    vec![Declared {
        delivers: Delivery::Mail {
            mailbox: "concierge",
        },
        drive,
    }]
}

pub fn topic_feed() -> Vec<Declared> {
    let drive = |hosted: &Hosted, _: &Drive| {
        let publish = topic_feed::decide(&topic_feed::Carry::default(), Some("probe"), 1)
            .1
            .ok_or("a lost subscription asked for no publish")?;
        hosted.run(&publish.name, &publish.input).map(|_| ())
    };
    vec![Declared {
        delivers: Delivery::Topic {
            family: "watch/topic-feed/broker",
            sample: "watch/topic-feed/broker",
        },
        drive,
    }]
}
