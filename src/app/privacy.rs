//! Settings → Privacy: the one place the switches are read into the
//! settings document and moved by it. The page never owns the state — it
//! asks on load and repaints from the push after every change, so the
//! app's `privacy.json` is the only copy.

use super::App;
use crate::privacy::Request;
use crate::shell::settings::privacy_rows;
use crate::tabs::TabId;

impl App {
    pub(super) fn on_privacy_request(&mut self, id: TabId, request: Request) -> anyhow::Result<()> {
        if let Request::Changed { switch, on } = request {
            self.shields.set(switch, on);
        }
        self.push_privacy(id)
    }

    fn push_privacy(&self, id: TabId) -> anyhow::Result<()> {
        let Some(view) = self.view_of(id) else {
            return Ok(());
        };
        let rows = privacy_rows(self.shields.settings());
        let json = serde_json::to_string(&rows)?;
        view.eval(&format!("window.__cryo_privacy({json})"))?;
        Ok(())
    }
}
