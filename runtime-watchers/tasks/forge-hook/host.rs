use runtime_watchers::forge_hook::HostBinding;

use crate::Effects;

impl HostBinding for Effects {
    fn funnel_returned(&self) -> Result<String, String> {
        let handles = self
            .forge_catchup
            .as_ref()
            .ok_or("no forge.changed source is running here")?;
        handles.funnel_returned();
        Ok("forge.changed told Funnel returned".into())
    }
}
