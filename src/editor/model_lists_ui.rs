//! Background fetching and render-only access to the active machine's model catalog.

use gpui::Context;

use super::GraphEditor;
use super::model_lists::{ModelReply, ModelSource};
use crate::machines::MachineId;
use crate::model::Runtime;

impl GraphEditor {
    pub(super) fn model_source(&self, rt: Runtime) -> ModelSource {
        let Some(m) = self.machine(&self.active_machine) else {
            return ModelSource::Local;
        };
        self.model_lists.source(&m.id, m.epoch, m.connected(), rt)
    }

    pub(super) fn model_options_ready(&self, rt: Runtime) -> Option<Vec<(String, String)>> {
        self.model_source(rt).options_with(|| rt.model_options_ready())
    }

    pub(super) fn poll_models(&mut self, cx: &mut Context<Self>) {
        if self.active_machine == MachineId::Local {
            return;
        }
        let Some(m) = self.machine(&self.active_machine) else { return };
        let (id, epoch, connected, backend) = (m.id.clone(), m.epoch, m.connected(), m.backend.clone());
        let now = std::time::Instant::now();
        let state = self.model_lists.machine(id.clone(), epoch);
        let Some(serial) = state.begin(connected && backend.is_some(), now) else { return };
        let Some(backend) = backend else { return };
        cx.spawn(async move |this, cx| {
            let reply = cx.background_executor().spawn(async move { ModelReply::from_result(backend.models()) }).await;
            this.update(cx, |this, cx| {
                // An answer belongs to one connection, even if its saved machine id was reused.
                if !this.machine(&id).is_some_and(|m| m.epoch == epoch && m.connected()) {
                    return;
                }
                if this.model_lists.machine(id, epoch).finish(epoch, serial, reply, std::time::Instant::now()) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}
