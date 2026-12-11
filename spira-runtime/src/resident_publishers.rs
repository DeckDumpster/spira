use crate::Effects;

impl Effects {
    fn watch_topics(&self) -> Option<&runtime_host::watch_topics::WatchTopics> {
        let build = || {
            runtime_host::pr_topics::source_publisher(&self.dial)
                .inspect_err(|e| eprintln!("watch rows: nothing will be published: {e}"))
                .ok()
                .map(runtime_host::watch_topics::WatchTopics::new)
        };
        self.watch_topics.get_or_init(build).as_ref()
    }

    /// What a watch row's observe was asked with: nothing to say builds no publisher.
    pub(crate) fn watch_track(&self, input: &str) {
        if !runtime_host::watch_topics::carries(input) {
            return;
        }
        if let Some(topics) = self.watch_topics() {
            topics.track(input);
        }
    }

    /// What the mail observe was asked with: each mailbox's retained unread mail, under its own
    /// prefix.
    pub(crate) fn mail_track(&self, input: &str) {
        let Ok(asked) = serde_json::from_str::<deciders::mail_answers::ObserveIn>(input) else {
            return;
        };
        for (mailbox, published) in asked.published {
            self.watch_track(&runtime_host::watch_topics::carried_under(
                &deciders::mail_answers::mail_prefix(&mailbox),
                published,
            ));
        }
    }

    pub(crate) fn watch_publish(&self, input: &str) -> Result<String, String> {
        self.watch_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }
}

impl Effects {
    /// `intake.gh.publish`: the issues that changed, each retained on its own topic by the
    /// scheduler's resident source, since the program that read them ends with its turn.
    pub(crate) fn issues_publish(&self, input: &str) -> Result<String, String> {
        self.issue_topics().map_or_else(
            || Ok("not published: no broker configured".into()),
            |t| t.publish(input),
        )
    }

    /// The publisher, built and connected on first use: the intake observe asks for it, so the
    /// source reads up before any issue moves.
    pub(crate) fn issue_topics(&self) -> Option<&runtime_host::resident_topics::ResidentTopics> {
        self.issues
            .get_or_init(|| {
                runtime_host::pr_topics::source_publisher(&self.dial)
                    .inspect_err(|e| eprintln!("issue topics: nothing will be published: {e}"))
                    .ok()
                    .map(|p| {
                        let topics = runtime_host::resident_topics::ResidentTopics::new(p);
                        topics.connect();
                        topics
                    })
            })
            .as_ref()
    }
}

fn say(line: &str) {
    println!("{}", runtime_host::stamped(&format!("spira: {line}")));
}

impl Effects {
    /// One pressure pass, published under the scheduler's resident source name: the program that
    /// runs the host section starts for a turn and ends, so it cannot hold the publisher.
    pub(crate) fn pressure_band(&self) {
        let run = &self.world.run_dir;
        let held = self.pressure.get_or_init(|| {
            let publisher = runtime_host::pr_topics::source_publisher(&self.dial).map_err(|e| {
                format!(
                    "{}: nothing will be published: {e}",
                    runtime_host::pr_topics::SOURCE
                )
            })?;
            let (pressure, said) =
                pressure_topic::Pressure::on(publisher, run, &pressure_topic::cgroup_root());
            if let Some(said) = said {
                say(&format!("pressure topic — {said}"));
            }
            pressure.connect();
            Ok(pressure)
        });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let said = pressure_topic::run_pass(
            held.as_ref(),
            std::path::Path::new(&pressure_topic::psi_dir()),
            &spira_config::process::cfg,
            now,
        );
        if let Some(line) = said {
            say(&line);
        }
    }
}
