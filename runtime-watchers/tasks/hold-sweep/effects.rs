use crate::effects::Standing;
use std::sync::atomic::Ordering;

/// Marks a pass running and frees the mark on drop, so two passes never overlap.
struct Passing<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Passing<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Standing<'_> {
    pub fn hold_sweep_observe(&self, input: &str) -> Result<String, String> {
        // The sweep acts as it reads, so two never run at once.
        if self.reconciling.swap(true, Ordering::SeqCst) {
            return Err("a hold sweep is still running".into());
        }
        let _passing = Passing(self.reconciling);
        self.standing_observe(input, |cfg, _| ::reconciler::observe_holds(cfg))
    }

    pub fn hold_sweep_record(&self, input: &str) -> Result<String, String> {
        let r = self.reconciler.as_ref().ok_or("no reconciler configured")?;
        let rec: crate::hold_sweep::Record =
            serde_json::from_str(input).map_err(|e| e.to_string())?;
        let endpoint = r
            .values
            .get("SPIRA_METRICS_ENDPOINT")
            .cloned()
            .filter(|e| !e.trim().is_empty());
        let store = tsd::store::Pusher::new(endpoint);
        let now_iso = reconciler_engine::clock::iso_of(rec.at / 1000);
        let release = ::reconciler::release_of(&r.home);
        for e in &rec.events {
            reconciler_engine::effect::append_event(
                &store,
                &reconciler_engine::effect::RemedyEvent {
                    ts: &now_iso,
                    event: &e.event,
                    kind: reconciler_engine::effect::kind_of(&e.key),
                    key: &e.key,
                    action: &e.action,
                    metric: "gap",
                    before: 1.0,
                    after: None,
                    release: &release,
                },
            );
        }
        rec.log.iter().for_each(|l| self.log_line(l));
        Ok(format!("{} events", rec.events.len()))
    }
}
