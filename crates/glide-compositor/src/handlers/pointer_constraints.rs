use smithay::{
    desktop::{WindowSurfaceType, layer_map_for_output},
    input::pointer::PointerHandle,
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
    wayland::{
        pointer_constraints::{PointerConstraintsHandler, with_pointer_constraint},
        seat::WaylandFocus,
    },
};

use crate::GlideState;

impl PointerConstraintsHandler for GlideState {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        let Some(current_focus) = pointer.current_focus() else {
            return;
        };
        if current_focus.wl_surface().as_deref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |constraint| {
                constraint.expect("just created").activate();
            });
        }
    }

    fn remove_constraint(
        &mut self, surface: &WlSurface, pointer: &PointerHandle<Self>,
        _removal: smithay::wayland::pointer_constraints::ConstraintRemove,
    ) {
        if !with_pointer_constraint(surface, pointer, |constraint| constraint.is_none()) {
            return;
        }
        let Some((hint_surface, hint_location)) =
            self.cursor_position_hint.as_ref().filter(|(hint_surface, _)| hint_surface == surface)
        else {
            return;
        };
        let origin: Option<Point<f64, Logical>> = self
            .space
            .elements()
            .find(|window| window.wl_surface().as_deref() == Some(hint_surface))
            .and_then(|window| {
                let loc = self.space.element_location(window)?;
                Some(loc.to_f64() + window.geometry().loc.to_f64())
            })
            .or_else(|| {
                self.space.outputs().find_map(|output| {
                    let map = layer_map_for_output(output);
                    let layer = map.layer_for_surface(hint_surface, WindowSurfaceType::TOPLEVEL)?;
                    let layer_location = map.layer_geometry(layer)?.loc.to_f64();
                    let output_location = self.space.output_geometry(output)?.loc.to_f64();
                    Some(output_location + layer_location)
                })
            });
        let target = origin.map(|origin| origin + *hint_location);
        self.cursor_position_hint = None;
        let Some(target) = target.filter(|_| !self.screen_locked()) else {
            return;
        };
        if self
            .space
            .outputs()
            .any(|output| self.space.output_geometry(output).is_some_and(|g| g.to_f64().contains(target)))
        {
            pointer.set_location(target);
        }
    }

    fn cursor_position_hint(
        &mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>,
    ) {
        let is_active_lock =
            with_pointer_constraint(surface, pointer, |constraint| constraint.is_some_and(|c| c.is_active()));
        if is_active_lock {
            self.cursor_position_hint = Some((surface.clone(), location));
        }
    }
}
