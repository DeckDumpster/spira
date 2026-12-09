use crate::wake_audit;
use crate::world::Watched;

impl Watched<'_> {
    /// The store prefixes each task read that its row in the task table does not declare.
    pub fn task_reads_undeclared<'a, S: 'static, E: 'static>(
        &self,
        rows: impl Iterator<Item = &'a task_kernel::Task<S, E>>,
    ) -> Result<String, String> {
        let said = crate::reconcile_host::lc_read(&self.lc_socket, &["task-reads"])?; // BDQ_READ_CONSIDERED="the spira-lc store door, not a bd read"
        let read: std::collections::BTreeMap<String, Vec<String>> =
            serde_json::from_str(&said).map_err(|e| format!("task-reads unparsed: {e}"))?;
        self.undeclared_in(&read, rows)
    }

    pub fn undeclared_in<'a, S: 'static, E: 'static>(
        &self,
        read: &std::collections::BTreeMap<String, Vec<String>>,
        rows: impl Iterator<Item = &'a task_kernel::Task<S, E>>,
    ) -> Result<String, String> {
        let rows: Vec<&task_kernel::Task<S, E>> = rows.collect();
        let declared = |task: &str| {
            rows.iter()
                .find(|t| t.name == task)
                .filter(|t| !matches!(t.reads, task_kernel::Reads::Undeclarable(_)))
                .map(|t| t.reads.declared())
        };
        serde_json::to_string(&wake_audit::undeclared(read, declared)).map_err(|e| e.to_string())
    }
}
