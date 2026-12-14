// SPDX-License-Identifier: GPL-3.0-or-later
use crate::state::State;
use bkpt_client::EventBody;

impl State {
    pub(crate) fn symbol_event(&mut self, order: u64, body: &EventBody) {
        match body {
            EventBody::Sample(e) => {
                for watch in self.view.live_watches.values_mut() {
                    watch.sample(&e.activity_id, &e.sample, self.model.connection());
                    watch.hardware_sample(&e.activity_id, &e.sample, self.model.connection());
                }
            }
            EventBody::Samples(e) => {
                for watch in self.view.live_watches.values_mut() {
                    for sample in &e.samples {
                        watch.sample(&e.activity_id, sample, self.model.connection());
                        watch.hardware_sample(&e.activity_id, sample, self.model.connection());
                    }
                }
            }
            EventBody::Activity(e) => {
                if e.session_id == e.result.session_id {
                    self.reconcile_activity(order, &e.result);
                }
            }
            EventBody::Closed(_) => {
                self.end_capture_health();
                self.view.trace_channels.clear();
                for watch in self.view.live_watches.values_mut() {
                    watch.disconnected();
                }
            }
            _ => {}
        }
    }
    pub(crate) fn reconcile_activity(
        &mut self,
        order: u64,
        status: &bkpt_client::protocol::results::ActivityStatus,
    ) {
        if self
            .model
            .connection()
            .is_none_or(|connection| connection.session_id() != status.session_id)
        {
            return;
        }
        if let Some(resource) = self.view.agent_resources.get_mut(&status.activity_id) {
            if resource.session == status.session_id {
                resource.state = if status.cleanup_error.is_some() {
                    "cleanup_pending".into()
                } else {
                    status.state.clone()
                };
            }
        }
        self.retain_capture_status(order, status, None);
        for watch in self.view.live_watches.values_mut() {
            if order > watch.profile_status_order
                && watch.profile.as_ref().is_some_and(|a| {
                    a.activity_id == status.activity_id && a.session_id == status.session_id
                })
            {
                if let Some(error) = &status.error {
                    watch.capture_error = Some(crate::hardware_trace::activity_error(error));
                }
                if let Some(error) = &status.cleanup_error {
                    watch.error = Some(crate::hardware_trace::activity_error(error));
                    watch.cleanup_uncertain = true;
                }
                watch.profile = Some(status.clone());
                watch.profile_status_order = order;
            }
            if order > watch.hardware_status_order
                && watch.hardware.as_ref().is_some_and(|a| {
                    a.activity_id == status.activity_id && a.session_id == status.session_id
                })
            {
                if let Some(error) = &status.error {
                    watch.capture_error = Some(crate::hardware_trace::activity_error(error));
                }
                if let Some(error) = &status.cleanup_error {
                    watch.error = Some(crate::hardware_trace::activity_error(error));
                    watch.cleanup_uncertain = true;
                }
                watch.hardware = Some(status.clone());
                watch.hardware_status_order = order;
            }
            if order > watch.poll_status_order
                && watch.activity.as_ref().is_some_and(|a| {
                    a.activity_id == status.activity_id && a.session_id == status.session_id
                })
            {
                if let Some(error) = &status.error {
                    watch.error = Some(crate::hardware_trace::activity_error(error));
                }
                if let Some(error) = &status.cleanup_error {
                    watch.error = Some(crate::hardware_trace::activity_error(error));
                    watch.cleanup_uncertain = true;
                }
                watch.activity = Some(status.clone());
                watch.poll_status_order = order;
            }
        }
    }
}
