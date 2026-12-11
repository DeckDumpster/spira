use crate::Effects;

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
            let pressure = watchtower::pressure_topic::Pressure::on(
                publisher,
                run,
                &watchtower::host_real::cgroup_root(),
            );
            pressure.connect();
            Ok(pressure)
        });
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        watchtower::host_real::pressure_pass(held.as_ref(), now);
    }
}
