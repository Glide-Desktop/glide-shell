use smithay::{
    backend::input::InputTime,
    desktop::PopupManager,
    reexports::calloop::timer::{TimeoutAction, Timer},
    reexports::wayland_protocols::ext::session_lock::v1::server::ext_session_lock_v1::ExtSessionLockV1,
    reexports::wayland_server::{
        Resource,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
    utils::Size,
    wayland::session_lock::{
        LockSurface, LockSurfaceConfigure, SessionLockHandler, SessionLockManagerState, SessionLocker,
    },
};

use crate::state::{GlideState, SessionLock};

const LOCK_CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

impl SessionLockHandler for GlideState {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock_state
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.session_lock.as_ref().is_some_and(|lock| lock.locker.as_ref().is_some_and(Resource::is_alive)) {
            tracing::warn!("another program asked to lock a session that is already locked");
            return;
        }
        tracing::info!("session locked");
        let mut lock = SessionLock::new(confirmation);
        if self.outputs_blanked || !self.backend_data.session_active() || self.space.outputs().next().is_none() {
            lock.confirm();
        }
        lock.confirm_timer = self
            .loop_handle
            .insert_source(Timer::from_duration(LOCK_CONFIRM_TIMEOUT), |_, (), state| {
                if let Some(lock) = state.session_lock.as_mut() {
                    lock.confirm_timer = None;
                    lock.confirm();
                }
                TimeoutAction::Drop
            })
            .ok();
        if let Some(timer) = self.session_lock.replace(lock).and_then(|previous| previous.confirm_timer) {
            self.loop_handle.remove(timer);
        }
        self.break_grabs_for_lock();
        self.refocus_pointer();
        if let Some(launcher) = self.launcher.as_mut() {
            launcher.begin_close();
        }
        self.begin_close_overview(None);
        self.snapshots.clear();
        if self.session.recording.is_some() {
            self.stop_recording();
        }
        self.stop_all_screen_shares();
        self.queue_redraw();
    }

    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        if let Some(timer) = self.session_lock.take().and_then(|lock| lock.confirm_timer) {
            self.loop_handle.remove(timer);
        }
        self.apply_keyboard_focus();
        self.refocus_pointer();
        self.queue_redraw();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let Some(output) = smithay::output::Output::from_resource(&wl_output) else {
            return;
        };
        let size = self.space.output_geometry(&output).map_or(Size::from((0, 0)), |geometry| geometry.size);
        surface.with_pending_state(|state| {
            state.size = Some(Size::from((u32::try_from(size.w).unwrap_or(0), u32::try_from(size.h).unwrap_or(0))));
        });
        surface.send_configure();
        let lock_surface = surface.wl_surface().clone();
        if let Some(lock) = self.session_lock.as_mut() {
            lock.surfaces.insert(output, surface);
        }
        self.sync_surface_scale(&lock_surface);
        self.focus_lock_surface();
        self.refocus_pointer();
        self.queue_redraw();
    }

    fn ack_configure(&mut self, _surface: WlSurface, _configure: LockSurfaceConfigure) {
        self.queue_redraw();
    }

    fn lock_destroyed(&mut self, lock: &ExtSessionLockV1) {
        if self.session_lock.as_ref().is_none_or(|held| held.locker.as_ref() != Some(lock)) {
            return;
        }
        tracing::info!("the locker gave up before the lock took hold");
        SessionLockHandler::unlock(self);
    }
}

impl GlideState {
    pub(crate) fn break_grabs_for_lock(&mut self) {
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.unset_grab(self);
        }
        if let Some(pointer) = self.seat.get_pointer() {
            pointer.unset_grab(self, serial, InputTime::now());
        }
        if let Some(touch) = self.seat.get_touch() {
            touch.unset_grab(self);
        }
        self.cancel_picker();
        let roots: Vec<WlSurface> =
            self.space.elements().filter_map(|window| window.toplevel().map(|t| t.wl_surface().clone())).collect();
        for root in roots {
            for (popup, _) in PopupManager::popups_for_surface(&root) {
                let _ = PopupManager::dismiss_popup(&root, &popup);
            }
        }
        self.cancel_touchpad_gesture();
        self.focus_lock_surface();
    }
}
