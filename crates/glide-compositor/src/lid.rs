use smithay::backend::input::{InputBackend, Switch, SwitchState, SwitchToggleEvent};
use smithay::output::Output;

use crate::GlideState;

#[derive(Debug, Default)]
pub struct Lid {
    closed: bool,
    blanked: bool,
}

#[must_use]
pub fn is_internal(name: &str) -> bool {
    ["eDP", "LVDS", "DSI"].iter().any(|prefix| name.starts_with(prefix))
}

#[must_use]
pub fn panels_hidden(lid_closed: bool, connected: &[String]) -> bool {
    lid_closed && connected.iter().any(|name| !is_internal(name))
}

fn only_internal(connected: &[String]) -> bool {
    !connected.is_empty() && connected.iter().all(|name| is_internal(name))
}

impl GlideState {
    pub fn handle_switch<I: InputBackend>(&mut self, event: &I::SwitchToggleEvent) {
        if event.switch() != Some(Switch::Lid) {
            return;
        }
        let closed = event.state() == SwitchState::On;
        if !closed {
            self.protocols.idle_notifier_state.notify_activity(&self.seat);
            self.idle.activity(std::time::Instant::now());
            self.session.lid.blanked = false;
            if self.outputs_blanked {
                self.set_outputs_blanked(false);
                self.wake_face_unlock(crate::face_unlock::Trigger::Wake);
            }
            self.release_held_keys("lid opened");
            self.session.wifi_scan.wake(std::time::Instant::now());
        }
        if self.session.lid.closed != closed {
            tracing::info!(closed, "lid switch");
            self.session.lid.closed = closed;
            self.apply_lid();
            if closed {
                self.darken_closed_panel();
            }
        }
    }

    fn darken_closed_panel(&mut self) {
        let names: Vec<String> = self.connected_outputs().iter().map(Output::name).collect();
        let watched = self.session.cast.label().is_some()
            || self.session.recording.is_some()
            || !self.session.screen_shares.is_empty();
        if self.outputs_blanked || watched || !only_internal(&names) {
            return;
        }
        tracing::info!("lid closed with no other display, blanking the panel");
        self.set_outputs_blanked(true);
        self.session.lid.blanked = true;
    }

    pub fn relight_after_lid(&mut self) {
        if std::mem::take(&mut self.session.lid.blanked) && self.outputs_blanked {
            self.set_outputs_blanked(false);
            self.wake_face_unlock(crate::face_unlock::Trigger::Wake);
        }
    }

    pub fn apply_lid(&mut self) -> bool {
        let outputs = self.connected_outputs();
        let names: Vec<String> = outputs.iter().map(Output::name).collect();
        let mut changed = false;
        if panels_hidden(self.session.lid.closed, &names) {
            self.relight_after_lid();
            let panels: Vec<Output> = outputs
                .iter()
                .filter(|output| is_internal(&output.name()) && self.space.output_geometry(output).is_some())
                .cloned()
                .collect();
            for panel in panels {
                tracing::info!(output = %panel.name(), "lid closed with another display, switching the panel off");
                self.space.unmap_output(&panel);
                let on_panel = self.layer_focus.as_ref().is_some_and(|focus| {
                    smithay::desktop::layer_map_for_output(&panel).layers().any(|layer| layer == focus)
                });
                if on_panel {
                    self.layer_focus = None;
                }
                self.session.lid_hidden.push(panel);
                changed = true;
            }
        } else {
            for panel in std::mem::take(&mut self.session.lid_hidden) {
                if outputs.contains(&panel) {
                    self.space.map_output(&panel, panel.current_location());
                    changed = true;
                }
            }
        }
        if changed {
            self.apply_output_configs();
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn laptop_panels_are_recognised_by_connector() {
        assert!(is_internal("eDP-1"));
        assert!(is_internal("LVDS-1"));
        assert!(is_internal("DSI-1"));
        assert!(!is_internal("DP-1"));
        assert!(!is_internal("HDMI-A-1"));
    }

    #[test]
    fn a_closed_lid_hides_the_panel_only_when_another_display_is_connected() {
        assert!(panels_hidden(true, &names(&["eDP-1", "HDMI-A-1"])));
        assert!(!panels_hidden(true, &names(&["eDP-1"])));
        assert!(!panels_hidden(true, &[]));
        assert!(!panels_hidden(false, &names(&["eDP-1", "HDMI-A-1"])));
    }

    #[test]
    fn a_closed_lid_darkens_the_panel_only_when_it_is_the_only_display() {
        assert!(only_internal(&names(&["eDP-1"])));
        assert!(!only_internal(&names(&["eDP-1", "DP-3"])));
        assert!(!only_internal(&[]));
    }
}
