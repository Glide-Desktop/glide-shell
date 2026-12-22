use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use glide_layout::WindowId;
use smithay::{
    reexports::{
        calloop::timer::{TimeoutAction, Timer},
        wayland_server::{Resource, backend::ClientId},
    },
    utils::SERIAL_COUNTER,
    wayland::shell::PingError,
};

use crate::{
    GlideState,
    i18n::{Key, t},
};

const PATIENCE: Duration = Duration::from_secs(5);
const PING_EVERY: Duration = Duration::from_secs(2);
const FIRST_ID: u32 = u32::MAX - 3400;
const SLOTS: u32 = 200;
const WAIT: &str = "wait-for-app";
const QUIT: &str = "force-quit-app";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Probe {
    window: WindowId,
    since: Option<Instant>,
    notice: Option<u32>,
}

#[derive(Debug, Default)]
pub struct Watch {
    probes: HashMap<ClientId, Probe>,
    pinged: Option<Instant>,
    next: u32,
}

impl Watch {
    fn wants_ping(&mut self, client: &ClientId, now: Instant) -> bool {
        if let Some(probe) = self.probes.get(client) {
            return probe.since.is_none() && probe.notice.is_none();
        }
        if self.pinged.is_some_and(|at| now.saturating_duration_since(at) < PING_EVERY) {
            return false;
        }
        self.pinged = Some(now);
        true
    }

    fn sent(&mut self, client: ClientId, window: WindowId, now: Instant) {
        self.probes.insert(client, Probe { window, since: Some(now), notice: None });
    }

    fn overdue(&mut self, client: &ClientId, sent: Instant) -> Option<(WindowId, u32)> {
        let probe = self.probes.get_mut(client).filter(|probe| probe.since == Some(sent))?;
        let id = FIRST_ID + self.next % SLOTS;
        self.next = self.next.wrapping_add(1);
        probe.since = None;
        probe.notice = Some(id);
        Some((probe.window, id))
    }

    fn answered(&mut self, client: &ClientId) -> Option<u32> {
        self.probes.remove(client)?.notice
    }

    fn window_gone(&mut self, window: WindowId) -> Option<u32> {
        let client = self.probes.iter().find(|(_, probe)| probe.window == window)?.0.clone();
        self.answered(&client)
    }

    fn settle(&mut self, notice: u32) -> Option<WindowId> {
        let probe = self.probes.values_mut().find(|probe| probe.notice == Some(notice))?;
        probe.notice = None;
        Some(probe.window)
    }
}

#[must_use]
pub const fn owns(id: u32) -> bool {
    id >= FIRST_ID && id < FIRST_ID + SLOTS
}

impl GlideState {
    pub fn check_focused_app(&mut self) {
        if self.screen_locked() {
            return;
        }
        let Some(id) = self.layout.focused_window() else {
            return;
        };
        let Some(toplevel) = self.window_map.get(&id).and_then(|window| window.toplevel()) else {
            return;
        };
        let Some(client) = toplevel.wl_surface().client().map(|client| client.id()) else {
            return;
        };
        let now = Instant::now();
        if !self.session.hang.wants_ping(&client, now) {
            return;
        }
        let shell = toplevel.client();
        let _ = shell.with_data(|data| data.insert_if_missing_threadsafe(|| client.clone()));
        match shell.send_ping(SERIAL_COUNTER.next_serial()) {
            Ok(()) | Err(PingError::PingAlreadyPending(_)) => {}
            Err(PingError::DeadSurface) => return,
        }
        self.session.hang.sent(client.clone(), id, now);
        let timer = Timer::from_duration(PATIENCE);
        let inserted = self.loop_handle.insert_source(timer, move |_, (), state| {
            state.app_is_silent(&client, now);
            TimeoutAction::Drop
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "could not wait for an app to answer");
        }
    }

    fn app_is_silent(&mut self, client: &ClientId, sent: Instant) {
        let Some((window, id)) = self.session.hang.overdue(client, sent) else {
            return;
        };
        let Some(name) = self.window_map.get(&window).map(crate::window::GlideWindow::display_name) else {
            self.session.hang.settle(id);
            return;
        };
        tracing::warn!(app = name, "an app does not answer");
        let notice = glide_notify::Notification {
            id,
            app_name: "Glide".to_string(),
            app_icon: "dialog-warning".to_string(),
            summary: t(Key::AppHung).replace("{app}", &name),
            body: t(Key::AppHungBody).to_string(),
            actions: vec![
                glide_notify::Action { key: WAIT.into(), label: t(Key::AppHungWait).into() },
                glide_notify::Action { key: QUIT.into(), label: t(Key::ForceQuit).into() },
            ],
            urgency: glide_notify::Urgency::Critical,
            transient: true,
            ..glide_notify::Notification::default()
        };
        self.notifications.push(&mut self.dock.icons, notice, true);
        self.refresh_topbar();
        self.queue_redraw();
    }

    fn drop_hang_notice(&mut self, notice: Option<u32>) {
        if let Some(id) = notice {
            self.notifications.dismiss(id);
            self.queue_redraw();
        }
    }

    pub fn app_answered(&mut self, client: &ClientId) {
        let notice = self.session.hang.answered(client);
        self.drop_hang_notice(notice);
    }

    pub fn forget_hung_window(&mut self, window: WindowId) {
        let notice = self.session.hang.window_gone(window);
        self.drop_hang_notice(notice);
    }

    pub fn hang_notice_event(&mut self, id: u32, action: Option<&str>) {
        let window = self.session.hang.settle(id);
        if action.is_none() {
            return;
        }
        self.drop_hang_notice(Some(id));
        if action == Some(QUIT)
            && let Some(window) = window.and_then(|window| self.window_map.get(&window).cloned())
        {
            self.force_quit_window(&window);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client() -> (smithay::reexports::wayland_server::Display<()>, ClientId) {
        let display = smithay::reexports::wayland_server::Display::<()>::new().expect("a display");
        let (server, _client) = std::os::unix::net::UnixStream::pair().expect("a socket pair");
        let client = display.handle().insert_client(server, std::sync::Arc::new(())).expect("a client");
        (display, client.id())
    }

    #[test]
    fn an_app_that_answers_in_time_is_left_alone() {
        let (_display, client) = client();
        let (mut watch, start) = (Watch::default(), Instant::now());
        assert!(watch.wants_ping(&client, start));
        watch.sent(client.clone(), WindowId(1), start);
        assert!(!watch.wants_ping(&client, start + PING_EVERY), "one question at a time");
        assert_eq!(watch.answered(&client), None);
        assert_eq!(watch.overdue(&client, start), None, "the late timer finds nothing");
        assert!(!watch.wants_ping(&client, start + PING_EVERY / 2), "typing does not ask on every key");
        assert!(watch.wants_ping(&client, start + PING_EVERY));
    }

    #[test]
    fn a_silent_app_is_reported_once_and_again_after_waiting() {
        let (_display, client) = client();
        let (mut watch, start) = (Watch::default(), Instant::now());
        watch.sent(client.clone(), WindowId(1), start);
        let (window, notice) = watch.overdue(&client, start).expect("overdue");
        assert_eq!(window, WindowId(1));
        assert!(owns(notice));
        assert!(!watch.wants_ping(&client, start + PATIENCE), "the notice is still up");
        assert_eq!(watch.settle(notice), Some(WindowId(1)));
        assert!(watch.wants_ping(&client, start + PATIENCE), "waiting starts over");
    }

    #[test]
    fn an_answer_or_a_closed_window_takes_the_notice_down() {
        let (_display, client) = client();
        let (mut watch, start) = (Watch::default(), Instant::now());
        for gone in [false, true] {
            watch.sent(client.clone(), WindowId(1), start);
            let (_, notice) = watch.overdue(&client, start).expect("overdue");
            let dropped = if gone { watch.window_gone(WindowId(1)) } else { watch.answered(&client) };
            assert_eq!(dropped, Some(notice));
        }
    }
}
