use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use glide_layout::WindowId;
use glide_share::render::{Layer, Placed};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement};
use smithay::backend::renderer::element::solid::SolidColorRenderElement;
use smithay::backend::renderer::element::utils::{Relocate, RelocateRenderElement, RescaleRenderElement};
use smithay::backend::renderer::element::{Id, Kind, render_elements};
use smithay::backend::renderer::gles::{GlesRenderer, GlesTexture};
use smithay::backend::renderer::{Bind, Offscreen, Renderer};
use smithay::utils::{Logical, Physical, Point, Rectangle, Scale, Size, Transform};

use crate::clip::{ClipCapableRenderer, Clipped, RoundedClip};
use crate::overview::{OverviewRenderElement, WindowDraw};
use crate::snapshot::SnapshotRenderElement;
use crate::window::GlideWindow;

const FADE_STEP: i32 = 4;

render_elements! {
    pub StageRenderElement<=GlesRenderer>;
    Paint=MemoryRenderBufferRenderElement<GlesRenderer>,
    Shell=RelocateRenderElement<RescaleRenderElement<MemoryRenderBufferRenderElement<GlesRenderer>>>,
    Window=OverviewRenderElement<GlesRenderer>,
    Picture=Clipped<SnapshotRenderElement>,
    Strip=SnapshotRenderElement,
    Solid=SolidColorRenderElement,
}

pub(super) struct Wall {
    pub area: Rectangle<i32, Logical>,
    pub picture: MemoryRenderBuffer,
    pub blurred: Arc<Vec<u8>>,
    pub pixels: (i32, i32),
    pub blurred_pixels: (i32, i32),
    pub blurred_scale: f64,
    pub generation: u64,
}

impl Wall {
    fn backdrop(&self) -> crate::dock::Backdrop<'_> {
        crate::dock::Backdrop {
            pixels: self.blurred.as_slice(),
            width: self.blurred_pixels.0,
            height: self.blurred_pixels.1,
            fractional_scale: self.blurred_scale,
            generation: self.generation,
        }
    }
}

pub(super) struct Shell<'a> {
    pub topbar: &'a mut crate::topbar::Topbar,
    pub dock: Option<(&'a mut crate::dock::Dock, Rectangle<i32, Logical>)>,
    pub icons: &'a mut crate::icon::IconLoader,
    pub painter: &'a crate::paint::Painter,
    pub names_app: bool,
}

pub(super) struct Set<'a> {
    pub windows: &'a HashMap<WindowId, GlideWindow>,
    pub frame: &'a dyn Fn(WindowId) -> Option<Rectangle<i32, Logical>>,
    pub left_out: &'a HashSet<WindowId>,
    pub hidden: &'a HashSet<u64>,
    pub screens: &'a [glide_share::model::Screen],
    pub walls: &'a HashMap<String, Wall>,
}

pub(super) struct Stage<'a> {
    pub renderer: &'a mut GlesRenderer,
    pub set: Set<'a>,
    pub shell: Shell<'a>,
    pub scale: Scale<f64>,
    pub output_scale: i32,
}

fn covers_the_screen(screen: &glide_share::model::Screen, desk: usize) -> bool {
    let top = screen.desks.get(desk).and_then(|windows| windows.iter().rev().find(|entry| !entry.minimized));
    top.is_some_and(|entry| entry.frame == Rectangle::from_size(screen.size))
}

fn strips(width: i32, edge: i32) -> impl Iterator<Item = (i32, i32, f32)> {
    let ramp =
        (0..edge / FADE_STEP).map(move |step| (step * FADE_STEP, (step as f32 + 0.5) * FADE_STEP as f32 / edge as f32));
    let edges = ramp.flat_map(move |(x, alpha)| [(x, FADE_STEP, alpha), (width - x - FADE_STEP, FADE_STEP, alpha)]);
    edges.chain([(edge, width - edge * 2, 1.0)])
}

impl Stage<'_> {
    pub(super) fn compose(&mut self, layers: Vec<Layer>) -> Vec<StageRenderElement> {
        layers.into_iter().flat_map(|layer| self.layer(layer)).collect()
    }

    fn layer(&mut self, layer: Layer) -> Vec<StageRenderElement> {
        match layer {
            Layer::Paint { at, buffer, of, alpha } => {
                self.memory(&buffer, at, of, alpha).map(StageRenderElement::Paint).into_iter().collect()
            }
            Layer::Picture { at, alpha, radius, desk, ground, over, windows } => {
                let over = self.compose(over);
                self.picture(at, (alpha, radius), desk, ground, over, windows).into_iter().collect()
            }
            Layer::Faded { at, alpha, edge, layers } => {
                let inside = self.compose(layers);
                let Some(texture) = self.texture(&inside, at.size, [0.0; 4]) else {
                    return Vec::new();
                };
                strips(at.size.w.round() as i32, edge)
                    .filter(|(_, width, _)| *width > 0)
                    .map(|(x, width, level)| {
                        let size = Size::from((width, at.size.h.round() as i32));
                        let part = Rectangle::new(Point::from((x, 0)), size);
                        StageRenderElement::Strip(self.textured(&texture, at.loc, part, alpha * level))
                    })
                    .collect()
            }
        }
    }

    fn memory(
        &mut self, buffer: &MemoryRenderBuffer, at: Rectangle<f64, Logical>, of: Size<i32, Logical>, alpha: f32,
    ) -> Option<MemoryRenderBufferRenderElement<GlesRenderer>> {
        MemoryRenderBufferRenderElement::from_buffer(
            self.renderer,
            at.loc.to_physical(self.scale),
            buffer,
            Some(alpha),
            Some(Rectangle::from_size(of.to_f64())),
            Some(at.size.to_i32_ceil()),
            Kind::Unspecified,
        )
        .inspect_err(|err| tracing::warn!(?err, "failed to import a part of the share stage"))
        .ok()
    }

    fn texture(
        &mut self, elements: &[StageRenderElement], size: Size<f64, Logical>, clear: [f32; 4],
    ) -> Option<GlesTexture> {
        let physical: Size<i32, Physical> = size.to_physical(self.scale).to_i32_round();
        if physical.is_empty() {
            return None;
        }
        let mut draw = || -> anyhow::Result<GlesTexture> {
            let mut texture = self.renderer.create_buffer(Fourcc::Abgr8888, (physical.w, physical.h).into())?;
            let mut target = self.renderer.bind(&mut texture)?;
            OutputDamageTracker::new((physical.w, physical.h), self.scale, Transform::Normal)
                .render_output(self.renderer, &mut target, 0, elements, clear)
                .map_err(|err| anyhow::anyhow!("{err:?}"))?;
            drop(target);
            Ok(texture)
        };
        draw().inspect_err(|err| tracing::warn!(?err, "failed to draw a picture of the share stage")).ok()
    }

    fn textured(
        &self, texture: &GlesTexture, corner: Point<f64, Logical>, part: Rectangle<i32, Logical>, alpha: f32,
    ) -> SnapshotRenderElement {
        let src = Rectangle::new(part.loc.to_f64().to_physical(self.scale), part.size.to_f64().to_physical(self.scale));
        SnapshotRenderElement::from_static_texture(
            Id::new(),
            self.renderer.context_id(),
            (corner + part.loc.to_f64()).to_physical(self.scale),
            texture.clone(),
            1,
            Transform::Normal,
            Some(alpha),
            Some(Rectangle::new((src.loc.x, src.loc.y).into(), (src.size.w, src.size.h).into())),
            Some(part.size),
            None,
            Kind::Unspecified,
        )
    }

    fn picture(
        &mut self, at: Rectangle<f64, Logical>, (alpha, radius): (f32, f32), desk: Option<(usize, usize)>,
        ground: glide_theme::Color, mut inside: Vec<StageRenderElement>, windows: Vec<Placed>,
    ) -> Option<StageRenderElement> {
        if alpha <= 0.0 {
            return None;
        }
        let at = at.to_i32_round::<i32>();
        if let Some((screen, desk)) = desk {
            self.desk_shell(screen, desk, at.size, &mut inside);
        }
        for placed in windows {
            let id = WindowId::from_u64(placed.id);
            let goes_with_another = self.set.left_out.contains(&id) && !self.set.hidden.contains(&placed.id);
            if desk.is_none() || !goes_with_another {
                self.window(id, placed, &mut inside);
            }
        }
        if let Some((screen, _)) = desk {
            let set = &self.set;
            let wall = set.screens.get(screen).and_then(|screen| set.walls.get(&screen.name));
            if let Some((buffer, (w, h))) = wall.map(|wall| (wall.picture.clone(), wall.pixels)) {
                let whole = Rectangle::from_size(at.size.to_f64());
                inside.extend(self.memory(&buffer, whole, (w, h).into(), 1.0).map(StageRenderElement::Paint));
            }
        }
        let texture = self.texture(&inside, at.size.to_f64(), ground.0)?;
        let element = self.textured(&texture, at.loc.to_f64(), Rectangle::from_size(at.size), alpha);
        let geometry = at.to_f64().to_physical(self.scale).to_i32_round();
        let round = (f64::from(radius) * self.scale.x) as f32;
        let clip = RoundedClip::from_frame(geometry, geometry, round).filter(|_| self.renderer.prepare_rounded_clip());
        Some(match clip {
            Some(clip) => StageRenderElement::Picture(Clipped::new(element, clip)),
            None => StageRenderElement::Strip(element),
        })
    }

    fn window(&mut self, id: WindowId, placed: Placed, inside: &mut Vec<StageRenderElement>) {
        inside.extend(self.compose(placed.over));
        let (Some(window), Some(frame)) = (self.set.windows.get(&id), (self.set.frame)(id)) else {
            return;
        };
        if placed.alpha <= 0.0 {
            return;
        }
        let factor = (placed.at.size.w / f64::from(frame.size.w.max(1))) as f32;
        let locked = window.try_decoration_state().is_some_and(|state| state.header.maximized);
        let radius = crate::shot::window_capture_radius(locked, window).0 * factor;
        let draw = WindowDraw { id, frame, rect: placed.at, alpha: placed.alpha, radius, shadow_alpha: 0.0 };
        inside.extend(
            crate::overview::window_elements(self.renderer, window, &draw, self.scale).map(StageRenderElement::Window),
        );
    }

    fn desk_shell(
        &mut self, index: usize, desk: usize, size: Size<i32, Logical>, inside: &mut Vec<StageRenderElement>,
    ) {
        let Some(screen) = self.set.screens.get(index).filter(|screen| !covers_the_screen(screen, desk)) else {
            return;
        };
        let Some(wall) = self.set.walls.get(&screen.name) else {
            return;
        };
        let backdrop = wall.backdrop();
        let bar = crate::topbar::render(
            self.shell.topbar,
            self.renderer,
            self.shell.painter,
            self.shell.icons,
            wall.area,
            self.scale,
            self.output_scale,
            (Some(&backdrop), false),
        );
        let (app, tray) = (desk == screen.active && self.shell.names_app, self.set.left_out.is_empty());
        let shown = self.shell.topbar.parts().iter().map(|part| part.shown(app, tray));
        let mut bar: Vec<_> =
            bar.into_iter().zip(shown).filter_map(|(element, shown)| shown.then_some(element)).collect();
        if let Some((dock, area)) = self.shell.dock.as_mut().filter(|(_, area)| wall.area.overlaps(*area)) {
            let hidden = dock.autohide_level();
            bar.extend(crate::dock::render(
                dock,
                self.renderer,
                self.shell.painter,
                *area,
                self.scale,
                self.output_scale,
                hidden,
                Some(&backdrop),
            ));
        }
        let factor = f64::from(size.w) / f64::from(screen.size.w.max(1));
        let corner = wall.area.loc.to_f64().to_physical(self.scale).upscale(factor).to_i32_round();
        inside.extend(bar.into_iter().map(|element| {
            let small = RescaleRenderElement::from_element(element, Point::default(), factor);
            let offset = Point::<i32, Physical>::default() - corner;
            StageRenderElement::Shell(RelocateRenderElement::from_element(small, offset, Relocate::Relative))
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fading_edges_cover_the_shelf_once_and_grow_clearer_inwards() {
        let mut parts: Vec<_> = strips(1440, 64).collect();
        parts.sort_by_key(|(x, ..)| *x);
        assert_eq!(parts.iter().map(|(_, width, _)| width).sum::<i32>(), 1440);
        assert!(parts.windows(2).all(|pair| pair[0].0 + pair[0].1 == pair[1].0));
        let middle = parts.iter().position(|(.., alpha)| *alpha >= 1.0).expect("the middle is fully shown");
        assert_eq!(parts[middle], (64, 1312, 1.0));
        assert!(parts[..=middle].windows(2).all(|pair| pair[0].2 < pair[1].2));
        assert!(parts[middle..].windows(2).all(|pair| pair[0].2 > pair[1].2));
    }
}
