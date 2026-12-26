use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    reexports::{
        calloop::{
            EventSource, Interest,
            timer::{TimeoutAction, Timer},
        },
        wayland_server::{
            Client, Resource,
            protocol::{wl_buffer, wl_surface::WlSurface},
        },
    },
    utils::{Logical, Point, Rectangle},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            BufferAssignment, CompositorClientState, CompositorHandler, CompositorState, SurfaceAttributes,
            add_blocker, add_destruction_hook, add_pre_commit_hook, get_parent, is_sync_subsurface, with_states,
        },
        dmabuf::get_dmabuf,
        drm_syncobj::DrmSyncobjCachedState,
        shm::{ShmHandler, ShmState},
    },
};

use crate::{GlideState, grabs::resize_grab, state::ClientState};

use super::xdg_shell;

const BUFFER_WAIT_WARN: Duration = Duration::from_secs(2);

impl CompositorHandler for GlideState {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.protocols.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client
            .get_data::<ClientState>()
            .expect("every client is inserted with a ClientState in state.rs")
            .compositor_state
    }

    fn new_surface(&mut self, surface: &WlSurface) {
        add_destruction_hook::<Self, _>(surface, |state: &mut Self, surface: &WlSurface| {
            if state.window_id_for_surface(surface).is_some() {
                state.untrack_window(surface);
            }
        });
        add_pre_commit_hook::<Self, _>(surface, |state: &mut Self, _display, surface: &WlSurface| {
            state.wait_for_buffer(surface);
        });
    }

    fn destroyed(&mut self, surface: &WlSurface) {
        if self.window_id_for_surface(surface).is_some() {
            self.untrack_window(surface);
        }
    }

    fn commit(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let bounds_before = self.window_bounds(&root);
        let unmapping = self.window_id_for_surface(surface).filter(|_| {
            with_states(surface, |states| {
                matches!(
                    states.cached_state.get::<SurfaceAttributes>().current().buffer,
                    Some(BufferAssignment::Removed)
                )
            })
        });
        if let Some(id) = unmapping
            && let Some(window) = self.window_map.get(&id).cloned()
        {
            self.capture_closing_window(id, &window);
        }

        on_commit_buffer_handler::<Self>(surface);
        if let Some(id) = unmapping {
            self.on_window_unmapped(id);
        }
        if self.drag.icon.as_ref() == Some(surface)
            && let Some(delta) = with_states(surface, |states| {
                states.cached_state.get::<SurfaceAttributes>().current().buffer_delta.take()
            })
        {
            self.drag.move_icon(delta);
        }
        if !is_sync_subsurface(surface)
            && let Some(window) = self.window_id_for_surface(&root).and_then(|id| self.window_map.get(&id))
        {
            window.on_commit();
        }

        if super::layer_shell::handle_commit(self, surface) {
            self.queue_redraw();
            return;
        }

        xdg_shell::handle_commit(self, surface);

        let location_before = self.mapped_location(surface);
        resize_grab::handle_commit(&mut self.space, surface);
        let location_after = self.mapped_location(surface);
        if let Some(window) = self.mapped_window(surface) {
            let moved_to = location_after.filter(|_| location_after != location_before);
            self.record_window_resize(&window, moved_to);
        }
        self.redraw_after_commit(&root, bounds_before);
    }
}

#[derive(Debug, PartialEq, Eq)]
enum RedrawScope<T> {
    Everything,
    Only(Vec<T>),
}

#[derive(Debug, Clone, Copy)]
struct Commit {
    before: Option<Rectangle<i32, Logical>>,
    after: Option<Rectangle<i32, Logical>>,
    window: bool,
    desktop_hidden: bool,
    shown_elsewhere: bool,
}

fn redraw_scope<T>(commit: Commit, outputs: Vec<T>, viewers: Vec<T>) -> RedrawScope<T> {
    let Commit { before, after, window, desktop_hidden, shown_elsewhere } = commit;
    if !window {
        return RedrawScope::Everything;
    }
    if desktop_hidden {
        return RedrawScope::Only(viewers);
    }
    match (before, after) {
        _ if shown_elsewhere => RedrawScope::Everything,
        (None, None) => RedrawScope::Only(viewers),
        (Some(before), Some(after)) if before == after && !outputs.is_empty() => {
            RedrawScope::Only(outputs.into_iter().chain(viewers).collect())
        }
        _ => RedrawScope::Everything,
    }
}

impl GlideState {
    fn window_bounds(&self, surface: &WlSurface) -> Option<Rectangle<i32, Logical>> {
        self.mapped_window(surface).and_then(|window| self.space.element_bbox(&window))
    }

    fn redraw_after_commit(&mut self, root: &WlSurface, bounds_before: Option<Rectangle<i32, Logical>>) {
        let commit = Commit {
            before: bounds_before,
            after: self.window_bounds(root),
            window: self.window_id_for_surface(root).is_some(),
            desktop_hidden: self.desktop_hidden(),
            shown_elsewhere: self.overview.is_some()
                || self.dock.preview_index().is_some()
                || self.session.share_picker.is_some(),
        };
        let outputs =
            self.mapped_window(root).map(|window| self.space.outputs_for_element(&window)).unwrap_or_default();
        let recorded = self.session.recording.iter().map(|recording| recording.output().clone());
        let shared = self.session.screen_shares.iter().map(|stream| stream.output().clone());
        match redraw_scope(commit, outputs, recorded.chain(shared).collect()) {
            RedrawScope::Only(outputs) => outputs.iter().for_each(|output| self.queue_content_redraw(output)),
            RedrawScope::Everything => self.queue_redraw(),
        }
    }

    fn wait_for_buffer(&mut self, surface: &WlSurface) {
        let mut acquire = None;
        let dmabuf = with_states(surface, |states| {
            acquire.clone_from(&states.cached_state.get::<DrmSyncobjCachedState>().pending().acquire_point);
            match states.cached_state.get::<SurfaceAttributes>().pending().buffer.as_ref() {
                Some(BufferAssignment::NewBuffer(buffer)) => get_dmabuf(buffer).cloned().ok(),
                _ => None,
            }
        });
        let Some(dmabuf) = dmabuf else {
            return;
        };
        let Some(client) = surface.client() else {
            return;
        };
        if let Some(acquire) = acquire {
            match acquire.generate_blocker() {
                Ok((blocker, source)) => {
                    if self.unblock_when(source, client, surface, "drm_syncobj").is_ok() {
                        add_blocker(surface, blocker);
                    }
                    return;
                }
                Err(err) => tracing::debug!(target: "glide::gpu", ?err, "cannot wait on an acquire point"),
            }
        }
        match dmabuf.generate_blocker(Interest::READ) {
            Ok((blocker, source)) => {
                if self.unblock_when(source, client, surface, "dmabuf").is_ok() {
                    add_blocker(surface, blocker);
                }
            }
            Err(err) => tracing::trace!(target: "glide::gpu", ?err, "no implicit fence to wait on"),
        }
    }

    fn unblock_when<S>(&self, source: S, client: Client, surface: &WlSurface, kind: &'static str) -> Result<(), ()>
    where
        S: EventSource<Event = (), Ret = Result<(), std::io::Error>> + 'static,
    {
        let started = Instant::now();
        let resolved = Arc::new(AtomicBool::new(false));
        let surface_id = surface.id();

        let timer_resolved = Arc::clone(&resolved);
        let warn_client = client.clone();
        let warn_surface = surface.clone();
        let mut timer_token = self
            .loop_handle
            .insert_source(Timer::from_duration(BUFFER_WAIT_WARN), move |_, (), _state| {
                if !timer_resolved.load(Ordering::Acquire) {
                    tracing::warn!(
                        target: "glide::gpu",
                        kind,
                        client = ?warn_client.id(),
                        surface = ?warn_surface.id(),
                        surface_alive = warn_surface.is_alive(),
                        waited = ?started.elapsed(),
                        "client buffer fence blocker stalled"
                    );
                }
                TimeoutAction::Drop
            })
            .ok();

        let cleanup_token = timer_token;
        let result = self.loop_handle.insert_source(source, move |(), _, state| {
            resolved.store(true, Ordering::Release);
            if let Some(token) = timer_token.take() {
                state.loop_handle.remove(token);
            }
            let waited = started.elapsed();
            if waited >= BUFFER_WAIT_WARN {
                tracing::info!(
                    target: "glide::gpu",
                    kind,
                    client = ?client.id(),
                    surface = ?surface_id,
                    ?waited,
                    "stalled client buffer fence blocker cleared"
                );
            }
            let display = state.display_handle.clone();
            state.client_compositor_state(&client).blocker_cleared(state, &display);
            Ok(())
        });

        match result {
            Ok(_) => Ok(()),
            Err(err) => {
                if let Some(token) = cleanup_token {
                    self.loop_handle.remove(token);
                }
                tracing::warn!(target: "glide::gpu", kind, ?err, "cannot wait for a client buffer");
                Err(())
            }
        }
    }

    fn mapped_location(&self, surface: &WlSurface) -> Option<Point<i32, Logical>> {
        self.mapped_window(surface).and_then(|window| self.space.element_location(&window))
    }
}

impl BufferHandler for GlideState {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for GlideState {
    fn shm_state(&self) -> &ShmState {
        &self.protocols.shm_state
    }
}

#[cfg(test)]
mod tests {
    use super::{Commit, RedrawScope, redraw_scope};
    use smithay::utils::Rectangle;

    #[test]
    fn a_window_commit_redraws_only_the_monitors_that_can_show_it() {
        let at = |x: i32| Some(Rectangle::new((x, 0).into(), (100, 100).into()));
        let settled =
            Commit { before: at(0), after: at(0), window: true, desktop_hidden: false, shown_elsewhere: false };
        let scope = |commit| redraw_scope(commit, vec!["left"], vec!["shared"]);
        assert_eq!(scope(settled), RedrawScope::Only(vec!["left", "shared"]));
        assert_eq!(scope(Commit { after: at(50), ..settled }), RedrawScope::Everything, "it moved or changed size");
        assert_eq!(scope(Commit { before: None, ..settled }), RedrawScope::Everything, "it has just appeared");
        assert_eq!(scope(Commit { after: None, ..settled }), RedrawScope::Everything, "it has just gone");
        assert_eq!(scope(Commit { shown_elsewhere: true, ..settled }), RedrawScope::Everything, "a preview shows it");
        assert_eq!(scope(Commit { window: false, ..settled }), RedrawScope::Everything, "a popup, cursor or lock");
        assert_eq!(redraw_scope(settled, Vec::<&str>::new(), Vec::new()), RedrawScope::Everything, "no known monitor");
        let away = Commit { before: None, after: None, ..settled };
        assert_eq!(
            redraw_scope(away, Vec::<&str>::new(), Vec::new()),
            RedrawScope::Only(Vec::new()),
            "not on a screen"
        );
        assert_eq!(scope(Commit { shown_elsewhere: true, ..away }), RedrawScope::Everything, "the overview shows it");
        let locked = Commit { desktop_hidden: true, ..settled };
        assert_eq!(scope(locked), RedrawScope::Only(vec!["shared"]), "only a share sees behind the lock screen");
        assert_eq!(scope(Commit { window: false, ..locked }), RedrawScope::Everything, "the lock screen itself");
    }
}
