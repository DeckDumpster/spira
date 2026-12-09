use crate::Effects;

impl tasks_alert::watch_off_box::Needs for Effects {
    fn ship_head(&self) -> Result<tasks_alert::watch_off_box::ShipHead, String> {
        self.alerted.ship_head()
    }
}
