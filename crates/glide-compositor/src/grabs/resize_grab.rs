use std::cell::RefCell;
use std::time::{Duration, Instant};

use smithay::{
    desktop::Space,
    input::{
        pointer::{
            AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
            GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
            GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
            PointerInnerHandle, RelativeMotionEvent,
        },
        touch::{
            DownEvent, GrabStartData as TouchGrabStartData, MotionEvent as TouchMotionEvent, OrientationEvent,
            ShapeEvent, TouchGrab, TouchInnerHandle, UpEvent,
        },
    },
    reexports::{wayland_protocols::xdg::shell::server::xdg_toplevel, wayland_server::protocol::wl_surface::WlSurface},
    utils::{Logical, Point, Rectangle, Serial, Size},
    wayland::{
        compositor,
        shell::xdg::{SurfaceCachedState, ToplevelSurface, XdgToplevelSurfaceData},
    },
};

use crate::{GlideState, focus::PointerFocusTarget, state::window_surface, window::GlideWindow};

bitflags::bitflags! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub struct ResizeEdge: u32 {
        const TOP          = 0b0001;
        const BOTTOM       = 0b0010;
        const LEFT         = 0b0100;
        const RIGHT        = 0b1000;

        const TOP_LEFT     = Self::TOP.bits() | Self::LEFT.bits();
        const BOTTOM_LEFT  = Self::BOTTOM.bits() | Self::LEFT.bits();

        const TOP_RIGHT    = Self::TOP.bits() | Self::RIGHT.bits();
        const BOTTOM_RIGHT = Self::BOTTOM.bits() | Self::RIGHT.bits();
    }
}

impl From<xdg_toplevel::ResizeEdge> for ResizeEdge {
    #[inline]
    fn from(x: xdg_toplevel::ResizeEdge) -> Self {
        Self::from_bits_truncate(x as u32)
    }
}

#[derive(Debug, Default)]
pub struct AspectHint(std::cell::Cell<Option<f64>>);

pub fn set_aspect_hint(window: &GlideWindow, aspect: Option<f64>) {
    let aspect = aspect.filter(|aspect| aspect.is_finite() && *aspect > 0.0);
    window.user_data().insert_if_missing(AspectHint::default);
    if let Some(hint) = window.user_data().get::<AspectHint>() {
        hint.0.set(aspect);
    }
}

#[must_use]
pub fn aspect_hint(window: &GlideWindow) -> Option<f64> {
    window.user_data().get::<AspectHint>().and_then(|hint| hint.0.get())
}

#[must_use]
pub fn keep_aspect(
    size: Size<i32, Logical>, edges: ResizeEdge, aspect: f64, min: Size<i32, Logical>, max: Size<i32, Logical>,
) -> Size<i32, Logical> {
    let horizontal = edges.intersects(ResizeEdge::LEFT | ResizeEdge::RIGHT);
    let vertical = edges.intersects(ResizeEdge::TOP | ResizeEdge::BOTTOM);
    let (width, height) = (f64::from(size.w), f64::from(size.h));
    let by_width = match (horizontal, vertical) {
        (true, false) => true,
        (false, true) => false,
        _ => width / aspect >= height,
    };
    let (mut width, mut height) = if by_width { (width, width / aspect) } else { (height * aspect, height) };
    let (min_w, min_h) = (f64::from(min.w), f64::from(min.h));
    let (max_w, max_h) = (f64::from(max.w), f64::from(max.h));
    if width < min_w {
        (width, height) = (min_w, min_w / aspect);
    }
    if height < min_h {
        (width, height) = (min_h * aspect, min_h);
    }
    if width > max_w {
        (width, height) = (max_w, max_w / aspect);
    }
    if height > max_h {
        (width, height) = (max_h * aspect, max_h);
    }
    Size::from((width.round() as i32, height.round() as i32))
}

const CONFIGURE_WAIT: Duration = Duration::from_millis(100);

fn committed_serial(xdg: &ToplevelSurface) -> Option<Serial> {
    xdg.with_cached_state(|state| state.last_acked.as_ref().map(|configure| configure.serial))
}

fn last_sent_serial(xdg: &ToplevelSurface) -> Option<Serial> {
    compositor::with_states(xdg.wl_surface(), |states| {
        let role = states.data_map.get::<XdgToplevelSurfaceData>()?.lock().ok()?;
        role.pending_configures().last().or(role.last_acked.as_ref()).map(|configure| configure.serial)
    })
}

struct ResizeCore {
    start: Point<f64, Logical>,
    window: GlideWindow,
    edges: ResizeEdge,
    initial_rect: Rectangle<i32, Logical>,
    last_window_size: Size<i32, Logical>,
    sent_at: Option<Instant>,
    finished: bool,
}

impl ResizeCore {
    fn start(
        start: Point<f64, Logical>, window: GlideWindow, edges: ResizeEdge, initial_rect: Rectangle<i32, Logical>,
    ) -> Self {
        ResizeSurfaceState::with(window_surface(&window), |state| {
            *state = ResizeSurfaceState::Resizing { edges, initial_rect };
        });
        Self { start, window, edges, initial_rect, last_window_size: initial_rect.size, sent_at: None, finished: false }
    }

    fn motion(&mut self, location: Point<f64, Logical>) {
        let mut delta = location - self.start;

        let mut new_window_width = self.initial_rect.size.w;
        let mut new_window_height = self.initial_rect.size.h;

        if self.edges.intersects(ResizeEdge::LEFT | ResizeEdge::RIGHT) {
            if self.edges.intersects(ResizeEdge::LEFT) {
                delta.x = -delta.x;
            }
            new_window_width = (f64::from(self.initial_rect.size.w) + delta.x) as i32;
        }

        if self.edges.intersects(ResizeEdge::TOP | ResizeEdge::BOTTOM) {
            if self.edges.intersects(ResizeEdge::TOP) {
                delta.y = -delta.y;
            }
            new_window_height = (f64::from(self.initial_rect.size.h) + delta.y) as i32;
        }

        let (min_size, max_size) = compositor::with_states(window_surface(&self.window), |states| {
            let mut guard = states.cached_state.get::<SurfaceCachedState>();
            let data = guard.current();
            (data.min_size, data.max_size)
        });

        let min_width = min_size.w.max(1);
        let min_height = min_size.h.max(1);

        let max_width = if max_size.w == 0 { i32::MAX } else { max_size.w };
        let max_height = if max_size.h == 0 { i32::MAX } else { max_size.h };

        let clamped = Size::from((
            new_window_width.max(min_width).min(max_width),
            new_window_height.max(min_height).min(max_height),
        ));
        self.last_window_size = match aspect_hint(&self.window) {
            Some(aspect) => keep_aspect(
                clamped,
                self.edges,
                aspect,
                Size::from((min_width, min_height)),
                Size::from((max_width, max_height)),
            ),
            None => clamped,
        };

        let xdg =
            self.window.toplevel().expect("only Window::new_wayland_window is used, so toplevel() is always Some");
        xdg.with_pending_state(|state| {
            state.states.set(xdg_toplevel::State::Resizing);
            state.size = Some(self.last_window_size);
        });

        let waiting = self.sent_at.is_some_and(|at| at.elapsed() < CONFIGURE_WAIT);
        if (!waiting || committed_serial(xdg) == last_sent_serial(xdg)) && xdg.send_pending_configure().is_some() {
            self.sent_at = Some(Instant::now());
        }
    }

    fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;

        let xdg =
            self.window.toplevel().expect("only Window::new_wayland_window is used, so toplevel() is always Some");
        if !xdg.alive() {
            return;
        }
        xdg.with_pending_state(|state| {
            state.states.unset(xdg_toplevel::State::Resizing);
            state.size = Some(self.last_window_size);
        });

        xdg.send_pending_configure();
        let serial = last_sent_serial(xdg);

        ResizeSurfaceState::with(xdg.wl_surface(), |state| {
            *state =
                ResizeSurfaceState::WaitingForLastCommit { edges: self.edges, initial_rect: self.initial_rect, serial };
        });
    }
}

pub struct ResizeSurfaceGrab {
    start_data: PointerGrabStartData<GlideState>,
    core: ResizeCore,
}

impl ResizeSurfaceGrab {
    pub fn start(
        start_data: PointerGrabStartData<GlideState>, window: GlideWindow, edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
    ) -> Self {
        let core = ResizeCore::start(start_data.location, window, edges, initial_rect);
        Self { start_data, core }
    }
}

impl PointerGrab<GlideState> for ResizeSurfaceGrab {
    fn motion(
        &mut self, data: &mut GlideState, handle: &mut PointerInnerHandle<'_, GlideState>,
        _focus: Option<(PointerFocusTarget, Point<f64, Logical>)>, event: &MotionEvent,
    ) {
        handle.motion(data, None, event);
        self.core.motion(event.location);
    }

    forward_pointer_events!();

    fn button(&mut self, data: &mut GlideState, handle: &mut PointerInnerHandle<'_, GlideState>, event: &ButtonEvent) {
        handle.button(data, event);
        if !handle.current_pressed().contains(&self.start_data.button) {
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn unset(&mut self, _data: &mut GlideState) {
        self.core.finish();
    }
}

pub struct TouchResizeGrab {
    start_data: TouchGrabStartData<GlideState>,
    core: ResizeCore,
}

impl TouchResizeGrab {
    pub fn start(
        start_data: TouchGrabStartData<GlideState>, window: GlideWindow, edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
    ) -> Self {
        let core = ResizeCore::start(start_data.location, window, edges, initial_rect);
        Self { start_data, core }
    }
}

impl TouchGrab<GlideState> for TouchResizeGrab {
    forward_touch_events!();

    fn up(&mut self, data: &mut GlideState, handle: &mut TouchInnerHandle<'_, GlideState>, event: &UpEvent) {
        handle.up(data, event);
        if event.slot == self.start_data.slot {
            handle.unset_grab(self, data);
        }
    }

    fn motion(
        &mut self, data: &mut GlideState, handle: &mut TouchInnerHandle<'_, GlideState>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>, event: &TouchMotionEvent,
    ) {
        if event.slot == self.start_data.slot {
            self.core.motion(event.location);
        } else {
            handle.motion(data, None, event);
        }
    }

    fn unset(&mut self, _data: &mut GlideState) {
        self.core.finish();
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Default)]
enum ResizeSurfaceState {
    #[default]
    Idle,
    Resizing {
        edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
    },
    WaitingForLastCommit {
        edges: ResizeEdge,
        initial_rect: Rectangle<i32, Logical>,
        serial: Option<Serial>,
    },
}

impl ResizeSurfaceState {
    fn with<F, T>(surface: &WlSurface, cb: F) -> T
    where
        F: FnOnce(&mut Self) -> T,
    {
        compositor::with_states(surface, |states| {
            states.data_map.insert_if_missing(RefCell::<Self>::default);
            let state = states.data_map.get::<RefCell<Self>>().expect("inserted unconditionally on the line above");

            cb(&mut state.borrow_mut())
        })
    }

    fn commit(&mut self, committed: Option<Serial>) -> Option<(ResizeEdge, Rectangle<i32, Logical>)> {
        match *self {
            Self::Resizing { edges, initial_rect } => Some((edges, initial_rect)),
            Self::WaitingForLastCommit { edges, initial_rect, serial } => {
                if serial.is_none_or(|serial| committed.is_some_and(|committed| committed >= serial)) {
                    *self = Self::Idle;
                }

                Some((edges, initial_rect))
            }
            Self::Idle => None,
        }
    }
}

pub fn handle_commit(space: &mut Space<GlideWindow>, surface: &WlSurface) -> Option<()> {
    if ResizeSurfaceState::with(surface, |state| *state == ResizeSurfaceState::Idle) {
        return None;
    }
    let window = space.elements().find(|w| window_surface(w) == surface).cloned()?;
    let xdg = window.toplevel()?;
    let committed = committed_serial(xdg);
    let resizing = ResizeSurfaceState::with(surface, |state| matches!(state, ResizeSurfaceState::Resizing { .. }));
    if resizing && committed == last_sent_serial(xdg) {
        xdg.send_pending_configure();
    }

    let (edges, initial_rect) = ResizeSurfaceState::with(surface, |state| state.commit(committed))?;

    if !edges.intersects(ResizeEdge::TOP_LEFT) {
        return Some(());
    }

    let mut window_loc = space.element_location(&window)?;
    let geometry = window.geometry();

    let new_x =
        edges.intersects(ResizeEdge::LEFT).then_some(initial_rect.loc.x + (initial_rect.size.w - geometry.size.w));

    let new_y =
        edges.intersects(ResizeEdge::TOP).then_some(initial_rect.loc.y + (initial_rect.size.h - geometry.size.h));

    if let Some(new_x) = new_x {
        window_loc.x = new_x;
    }
    if let Some(new_y) = new_y {
        window_loc.y = new_y;
    }

    if new_x.is_some() || new_y.is_some() {
        space.map_element(window, window_loc, false);
    }

    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(width: i32, height: i32) -> Size<i32, Logical> {
        Size::from((width, height))
    }

    const WIDE: f64 = 16.0 / 9.0;

    #[test]
    fn the_window_follows_the_edge_until_the_last_size_is_committed() {
        let (edges, initial_rect) = (ResizeEdge::LEFT, Rectangle::from_size(size(800, 600)));
        let last = Serial::from(7);
        let mut state = ResizeSurfaceState::WaitingForLastCommit { edges, initial_rect, serial: Some(last) };
        assert_eq!(state.commit(Some(Serial::from(6))), Some((edges, initial_rect)), "an older size");
        assert_ne!(state, ResizeSurfaceState::Idle);
        assert_eq!(state.commit(Some(last)), Some((edges, initial_rect)));
        assert_eq!(state, ResizeSurfaceState::Idle);
        assert_eq!(state.commit(Some(last)), None);
        let mut unsent = ResizeSurfaceState::WaitingForLastCommit { edges, initial_rect, serial: None };
        assert!(unsent.commit(None).is_some());
        assert_eq!(unsent, ResizeSurfaceState::Idle, "nothing was sent, so nothing is waited for");
    }

    #[test]
    fn a_side_edge_drives_the_other_dimension() {
        let least = size(1, 1);
        let most = size(i32::MAX, i32::MAX);
        assert_eq!(keep_aspect(size(1600, 720), ResizeEdge::RIGHT, WIDE, least, most), size(1600, 900));
        assert_eq!(keep_aspect(size(1280, 450), ResizeEdge::BOTTOM, WIDE, least, most), size(800, 450));
        assert_eq!(keep_aspect(size(960, 720), ResizeEdge::LEFT, WIDE, least, most), size(960, 540));
    }

    #[test]
    fn a_corner_follows_whichever_dimension_grew_more() {
        let least = size(1, 1);
        let most = size(i32::MAX, i32::MAX);
        let corner = ResizeEdge::BOTTOM | ResizeEdge::RIGHT;
        assert_eq!(keep_aspect(size(1920, 800), corner, WIDE, least, most), size(1920, 1080));
        assert_eq!(keep_aspect(size(1000, 900), corner, WIDE, least, most), size(1600, 900));
    }

    #[test]
    fn the_client_limits_win_and_the_shape_is_kept_inside_them() {
        let least = size(480, 270);
        let most = size(1920, 1080);
        assert_eq!(keep_aspect(size(200, 270), ResizeEdge::RIGHT, WIDE, least, most), size(480, 270));
        assert_eq!(keep_aspect(size(3000, 1080), ResizeEdge::RIGHT, WIDE, least, most), size(1920, 1080));
        let tall = keep_aspect(size(480, 2000), ResizeEdge::BOTTOM, 9.0 / 16.0, least, most);
        assert_eq!(tall, size(608, 1080));
    }
}
