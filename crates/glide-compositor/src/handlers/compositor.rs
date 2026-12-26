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

#[must_use]
fn only_outputs_showing<T>(
    before: Option<Rectangle<i32, Logical>>, after: Option<Rectangle<i32, Logical>>, shown_elsewhere: bool,
    outputs: Vec<T>,
) -> Option<Vec<T>> {
    (before.is_some() && before == after && !shown_elsewhere && !outputs.is_empty()).then_some(outputs)
}

impl GlideState {
    fn window_bounds(&self, surface: &WlSurface) -> Option<Rectangle<i32, Logical>> {
        self.mapped_window(surface).and_then(|window| self.space.element_bbox(&window))
    }

    fn redraw_after_commit(&mut self, root: &WlSurface, bounds_before: Option<Rectangle<i32, Logical>>) {
        let shown_elsewhere = self.overview.is_some()
            || self.session_lock.is_some()
            || self.dock.preview_index().is_some()
            || self.session.share_picker.is_some()
            || !self.session.screen_shares.is_empty();
        let outputs =
            self.mapped_window(root).map(|window| self.space.outputs_for_element(&window)).unwrap_or_default();
        match only_outputs_showing(bounds_before, self.window_bounds(root), shown_elsewhere, outputs) {
            Some(outputs) => outputs.iter().for_each(|output| self.queue_redraw_output(output)),
            None => self.queue_redraw(),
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
    use super::only_outputs_showing;
    use smithay::utils::Rectangle;

    #[test]
    fn only_a_settled_window_redraws_just_its_own_monitors() {
        let at = |x: i32| Some(Rectangle::new((x, 0).into(), (100, 100).into()));
        assert_eq!(only_outputs_showing(at(0), at(0), false, vec!["left"]), Some(vec!["left"]));
        assert_eq!(only_outputs_showing(at(0), at(50), false, vec!["left"]), None, "it moved or changed size");
        assert_eq!(only_outputs_showing(None, at(0), false, vec!["left"]), None, "it has just appeared");
        assert_eq!(only_outputs_showing(None, None, false, vec!["left"]), None, "not a mapped window");
        assert_eq!(only_outputs_showing(at(0), at(0), true, vec!["left"]), None, "a preview shows it elsewhere");
        assert_eq!(only_outputs_showing::<&str>(at(0), at(0), false, Vec::new()), None, "no monitor is known");
    }
}
