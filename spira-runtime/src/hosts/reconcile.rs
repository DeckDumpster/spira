use crate::Effects;

impl tasks_reconcile::Host for Effects {
    fn run_dir(&self) -> &std::path::Path {
        &self.world.run_dir
    }

    fn lc_socket(&self) -> &std::path::Path {
        &self.world.lc_socket
    }

    fn mail_root(&self) -> &std::path::Path {
        &self.world.mail
    }

    fn ask_label(&self) -> &str {
        &self.world.ask_label
    }

    fn mail(&self) -> Option<&mail::env::Env> {
        self.mail.as_deref()
    }

    fn base_mail(&self) -> Option<&mail::env::Env> {
        self.base_mail.as_deref()
    }

    fn unit_manager(&self) -> Option<std::sync::Arc<dyn runtime::units::Units>> {
        self.units.clone()
    }

    fn broker(&self) -> &heimdall::broker::Bus {
        &self.broker
    }

    fn heimdall_alarms(&self, input: &str) -> Result<String, String> {
        Effects::heimdall_alarms(self, input)
    }

    fn watch_track(&self, input: &str) {
        Effects::watch_track(self, input)
    }

    fn watch_publish(&self, input: &str) -> Result<String, String> {
        Effects::watch_publish(self, input)
    }
}


impl Effects {
    /// Puts `alarm/<key>` on the broker, answering the keys whose clear it took.
    pub(crate) fn heimdall_alarms(&self, input: &str) -> Result<String, String> {
        let alarms: heimdall::alarm::Alarms =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let build = || {
            self.dial
                .publisher("heimdall")
                .inspect_err(|e| eprintln!("heimdall alarm topics: {e}"))
                .ok()
                .map(heimdall::alarm::Announcer::new)
        };
        let cleared = match self.heimdall_alarms.get_or_init(build) {
            Some(announcer) => announcer.deliver(&alarms),
            None => {
                eprintln!("heimdall alarm topics: not published: there is no publisher");
                Vec::new()
            }
        };
        serde_json::to_string(&cleared).map_err(|e| e.to_string())
    }
}
