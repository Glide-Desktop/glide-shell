use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat;

use crate::GlideState;
use crate::i18n::{Key, t};

pub const RESTORED_ID: u32 = u32::MAX - 7;

impl GlideState {
    pub fn restore_shortcuts(&mut self) {
        let Some(surface) = self.seat.get_keyboard().and_then(|keyboard| keyboard.current_focus()) else {
            return;
        };
        let Some(inhibitor) = self.seat.keyboard_shortcuts_inhibitor_for_surface(&surface) else {
            return;
        };
        inhibitor.inactivate();
        tracing::info!("keyboard shortcuts taken back with Super+Esc");
        let notice = glide_notify::Notification {
            id: RESTORED_ID,
            app_name: "Glide".to_string(),
            app_icon: "input-keyboard".to_string(),
            summary: t(Key::ShortcutsRestored).to_string(),
            transient: true,
            ..glide_notify::Notification::default()
        };
        self.notifications.push(&mut self.dock.icons, notice, true);
        self.queue_redraw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_restored_notice_id_stays_clear_of_the_other_local_ids() {
        assert!(crate::notifications::is_local(RESTORED_ID));
        for taken in [u32::MAX - 1, u32::MAX - 2, u32::MAX - 3, u32::MAX - 4, u32::MAX - 5, u32::MAX - 6] {
            assert_ne!(RESTORED_ID, taken);
        }
    }
}
