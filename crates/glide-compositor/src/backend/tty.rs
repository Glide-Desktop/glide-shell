use libdisplay_info::info::Info;
use std::{collections::HashMap, path::PathBuf, time::Duration};

use smithay::backend::renderer::element::{
    Id, RenderElementPresentationState, RenderElementState, RenderElementStates, default_primary_scanout_output_compare,
};
use smithay::desktop::utils::{
    OutputPresentationFeedback, surface_presentation_feedback_flags_from_states, surface_primary_scanout_output,
    update_surface_primary_scanout_output,
};

use super::frame_clock::FrameClock;
use super::frame_stats::{FrameStats, Origin};
use anyhow::{Context, anyhow};
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            dmabuf::Dmabuf,
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmError, DrmEvent, DrmEventMetadata, DrmNode,
            compositor::{DrmCompositor, FrameError, FrameFlags, PrimaryPlaneElement, RenderFrameError},
            exporter::gbm::GbmFramebufferExporter,
            output::{DrmOutput, DrmOutputManager, DrmOutputRenderElements},
        },
        egl::{EGLContext, EGLDisplay},
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{
            ImportDma,
            element::{
                AsRenderElements, Kind,
                memory::MemoryRenderBuffer,
                solid::{SolidColorBuffer, SolidColorRenderElement},
                surface::WaylandSurfaceRenderElement,
                utils::{Relocate, RelocateRenderElement, RescaleRenderElement},
            },
            gles::GlesRenderer,
        },
        session::{Event as SessionEvent, Session, libseat::LibSeatSession, libseat::LibSeatSessionNotifier},
        udev::{UdevBackend, UdevEvent, all_gpus, primary_gpu},
    },
    desktop::{
        Space,
        space::{SpaceRenderElements, space_render_elements},
    },
    input::pointer::{CursorIcon, CursorImageAttributes, CursorImageStatus},
    output::{Mode as WlMode, Output, PhysicalProperties},
    reexports::{
        calloop::{
            EventLoop, RegistrationToken,
            timer::{TimeoutAction, Timer},
        },
        drm::control::{ModeTypeFlags, connector, crtc},
        input::Libinput,
        rustix::fs::OFlags,
        wayland_server::backend::GlobalId,
    },
    render_elements,
    utils::{Buffer, Clock, DeviceFd, IsAlive, Logical, Monotonic, Physical, Point, Rectangle, Scale, Transform},
    wayland::{
        compositor,
        dmabuf::{DmabufFeedbackBuilder, DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier},
        drm_syncobj::{DrmSyncobjHandler, DrmSyncobjState, supports_syncobj_eventfd},
    },
};
use smithay_drm_extras::drm_scanner::{DrmScanEvent, DrmScanner};

use super::screenshot::Capture;
use crate::{
    GlideState,
    cursor::{Cursor, PointerElement, PointerRenderElement},
    window::{GlideWindow, GlideWindowRenderElement},
};

type GbmDrmOutputManager = DrmOutputManager<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;
type GbmDrmOutput = DrmOutput<
    GbmAllocator<DrmDeviceFd>,
    GbmFramebufferExporter<DrmDeviceFd>,
    Option<OutputPresentationFeedback>,
    DrmDeviceFd,
>;

const SUPPORTED_FORMATS: &[Fourcc] = &[Fourcc::Xrgb8888, Fourcc::Xbgr8888, Fourcc::Argb8888, Fourcc::Abgr8888];

render_elements! {
    pub GlideRenderElements<=GlesRenderer>;
    Space=SpaceRenderElements<GlesRenderer, GlideWindowRenderElement<GlesRenderer>>,
    Window=GlideWindowRenderElement<GlesRenderer>,
    Pointer=PointerRenderElement<GlesRenderer>,
    MagnifiedPointer=RescaleRenderElement<PointerRenderElement<GlesRenderer>>,
    Overview=crate::overview::OverviewRenderElement<GlesRenderer>,
    Memory=smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>,
    Snapshot=crate::snapshot::SnapshotRenderElement,
    Launcher=crate::launcher::LauncherRenderElement<GlesRenderer>,
    Switcher=crate::switcher::SwitcherRenderElement<GlesRenderer>,
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    LockBackdrop=SolidColorRenderElement,
    RelocatedMemory=RelocateRenderElement<smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement<GlesRenderer>>,
    RelocatedOverview=RelocateRenderElement<crate::overview::OverviewRenderElement<GlesRenderer>>,
    RelocatedLauncher=RelocateRenderElement<crate::launcher::LauncherRenderElement<GlesRenderer>>,
    RelocatedSwitcher=RelocateRenderElement<crate::switcher::SwitcherRenderElement<GlesRenderer>>,
    Stage=super::stage::StageRenderElement,
}

fn prepend(elements: &mut Vec<GlideRenderElements>, front: impl IntoIterator<Item = GlideRenderElements>) {
    elements.splice(0..0, front);
}

fn dock_thumbnail(
    renderer: &mut GlesRenderer, window: &crate::window::GlideWindow,
    (frame_width, live): (i32, crate::dock_preview::Live), scale: smithay::utils::Scale<f64>,
    origin: Point<i32, Logical>,
) -> Vec<GlideRenderElements> {
    if frame_width <= 0 || live.content.size.w <= 0 {
        return Vec::new();
    }
    let factor = f64::from(live.content.size.w) / f64::from(frame_width);
    let frame_origin = live.content.loc - origin;
    let buffer_offset = window.geometry().loc;
    let content_origin = Point::<i32, Logical>::from((
        frame_origin.x - buffer_offset.x,
        frame_origin.y + window.header_height() - buffer_offset.y,
    ));
    let real = content_origin.to_f64().to_physical(scale).to_i32_round();
    let frame_physical = frame_origin.to_f64().to_physical(scale).to_i32_round();
    let shape =
        crate::window::PreviewShape { radius: crate::dock_preview::THUMB_RADIUS, scale: factor, shadow_alpha: 0.0 };
    window
        .preview_render_elements(renderer, real, scale, live.alpha, shape)
        .into_iter()
        .map(|element| {
            let scaled = RescaleRenderElement::from_element(element, frame_physical, factor);
            let placed = RelocateRenderElement::from_element(scaled, (0, 0), Relocate::Relative);
            GlideRenderElements::Overview(crate::overview::OverviewRenderElement::Preview(placed))
        })
        .collect()
}

fn backdrop_element(
    renderer: &mut GlesRenderer, buffer: &MemoryRenderBuffer, alpha: f32, (phys_w, phys_h): (i32, i32),
    logical_size: (i32, i32),
) -> Option<GlideRenderElements> {
    let shrink = f64::from(BLUR_SHRINK);
    let pixels = (f64::from(phys_w) / shrink, f64::from(phys_h) / shrink);
    screen_element(renderer, buffer, alpha, pixels, logical_size)
}

fn screen_element(
    renderer: &mut GlesRenderer, buffer: &MemoryRenderBuffer, alpha: f32, pixels: (f64, f64), logical_size: (i32, i32),
) -> Option<GlideRenderElements> {
    let src = smithay::utils::Rectangle::from_size(smithay::utils::Size::<f64, Logical>::from(pixels));
    let size: smithay::utils::Size<i32, Logical> = logical_size.into();
    smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        (0.0, 0.0),
        buffer,
        Some(alpha),
        Some(src),
        Some(size),
        Kind::Unspecified,
    )
    .ok()
    .map(GlideRenderElements::Memory)
}

fn relocate<E: smithay::backend::renderer::element::Element>(
    element: E, offset: Point<i32, smithay::utils::Physical>,
) -> RelocateRenderElement<E> {
    RelocateRenderElement::from_element(element, offset, Relocate::Relative)
}

fn display_info_for(
    device: &impl smithay::reexports::drm::control::Device, connector: connector::Handle,
) -> Option<Info> {
    let (info, value) = device
        .get_properties(connector)
        .ok()?
        .into_iter()
        .filter_map(|(handle, value)| Some((device.get_property(handle).ok()?, value)))
        .find(|(info, _)| info.name().to_str() == Ok("EDID"))?;
    let blob = info.value_type().convert_value(value).as_blob()?;
    Info::parse_edid(&device.get_property_blob(blob).ok()?).ok()
}

fn mode_candidates(modes: &[smithay::reexports::drm::control::Mode]) -> Vec<(i32, i32, i32, bool)> {
    modes
        .iter()
        .map(|mode| {
            let wl = WlMode::from(*mode);
            (wl.size.w, wl.size.h, wl.refresh, mode.mode_type().contains(ModeTypeFlags::PREFERRED))
        })
        .collect()
}

impl SurfaceData {
    fn show_wallpaper(&mut self, Composed { key, sharp, blurred }: Composed) {
        let (width, height, fit, ..) = key;
        let buffer = |bytes: &[u8], size: (i32, i32)| {
            let opaque = fit.always_covers_the_output().then(|| vec![Rectangle::<i32, Buffer>::from_size(size.into())]);
            MemoryRenderBuffer::from_slice(bytes, Fourcc::Argb8888, size, 1, Transform::Normal, opaque)
        };
        let same = same_screen(self.wallpaper_key, key);
        let (sharp_login, blurred_old) = (self.sharp_login(), self.wallpaper_blur_buf.take());
        self.wallpaper_old = self.wallpaper_buf.take().filter(|_| same).map(|sharp| OldWallpaper {
            sharp,
            blurred: blurred_old,
            since: glide_ui::clock::now(),
            sharp_login,
        });
        self.wallpaper_buf = Some(buffer(&sharp, (width, height)));
        self.wallpaper_blur_buf = Some(buffer(&blurred, blurred_size((width, height))));
        self.wallpaper_blur_rgba = Some(std::sync::Arc::new(blurred));
        self.wallpaper_key = Some(key);
        self.wallpaper_wanted = None;
    }

    fn sharp_login(&self) -> bool {
        self.wallpaper_key.is_some_and(|(_, _, _, generation, _)| crate::wallpapers::is_sharp_login(generation))
    }

    fn cover(
        &self, renderer: &mut GlesRenderer, sharp: bool, alpha: f32, mode: (i32, i32), logical_size: (i32, i32),
    ) -> Option<GlideRenderElements> {
        if sharp {
            let pixels = (f64::from(mode.0), f64::from(mode.1));
            return screen_element(renderer, self.wallpaper_buf.as_ref()?, alpha, pixels, logical_size);
        }
        backdrop_element(renderer, self.wallpaper_blur_buf.as_ref()?, alpha, mode, logical_size)
    }

    fn leaving_cover(
        &self, renderer: &mut GlesRenderer, sharp: bool, mode: (i32, i32), logical_size: (i32, i32),
    ) -> Option<GlideRenderElements> {
        let old = self.wallpaper_old.as_ref()?;
        let left = wallpaper_fade_left(old.since);
        if sharp {
            return screen_element(renderer, &old.sharp, left, (f64::from(mode.0), f64::from(mode.1)), logical_size);
        }
        backdrop_element(renderer, old.blurred.as_ref()?, left, mode, logical_size)
    }
}

fn pixels_of(buffer: &MemoryRenderBuffer) -> Vec<u8> {
    let mut pixels = Vec::new();
    let _ = buffer.clone().render().draw(|bytes| {
        pixels.extend_from_slice(bytes);
        Ok::<_, std::convert::Infallible>(Vec::new())
    });
    pixels
}

fn wallpaper_fade_left(since: std::time::Instant) -> f32 {
    let fade = glide_theme::motion::t3();
    if fade.is_zero() {
        return 0.0;
    }
    let done = glide_ui::clock::since(since).as_secs_f64() / fade.as_secs_f64();
    (1.0 - glide_theme::motion::ease_io(done.min(1.0))) as f32
}

fn same_screen(shown: Option<WallpaperKey>, next: WallpaperKey) -> bool {
    shown.is_some_and(|(w, h, _, _, scale)| (w, h, scale) == (next.0, next.1, next.4))
}

fn switch_mode(
    surface: &mut SurfaceData, renderer: &mut GlesRenderer, drm_mode: smithay::reexports::drm::control::Mode,
) -> bool {
    let result = surface.drm_output.use_mode(
        drm_mode,
        renderer,
        &DrmOutputRenderElements::<GlesRenderer, GlideRenderElements>::default(),
    );
    if let Err(err) = result {
        tracing::warn!(output = %surface.output.name(), ?err, "failed to switch the display mode");
        return false;
    }
    surface.output.change_current_state(Some(WlMode::from(drm_mode)), None, None, None);
    surface.wallpaper_key = None;
    surface.debt.settle = true;
    true
}

fn advertise_modes(output: &Output, modes: &[smithay::reexports::drm::control::Mode], preferred: usize) {
    for mode in modes {
        output.add_mode(WlMode::from(*mode));
    }
    if let Some(mode) = modes.get(preferred) {
        output.set_preferred(WlMode::from(*mode));
    }
}

fn layer_elements(
    renderer: &mut GlesRenderer, output: &Output, scale: Scale<f64>, upper: bool,
) -> Vec<GlideRenderElements> {
    use smithay::desktop::layer_map_for_output;
    use smithay::wayland::shell::wlr_layer::Layer;

    let map = layer_map_for_output(output);
    let wanted = if upper { [Layer::Overlay, Layer::Top] } else { [Layer::Bottom, Layer::Background] };

    let mut elements = Vec::new();
    for layer in wanted {
        for surface in map.layers_on(layer).rev() {
            let Some(geometry) = map.layer_geometry(surface) else {
                continue;
            };
            let location = geometry.loc.to_f64().to_physical(scale).to_i32_round();
            let alpha = if upper { crate::surface_fade::alpha(surface.wl_surface()) } else { 1.0 };
            let surface_elements: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
                AsRenderElements::render_elements(surface, renderer, location, scale, alpha);
            elements
                .extend(surface_elements.into_iter().map(SpaceRenderElements::Surface).map(GlideRenderElements::Space));
        }
    }
    elements
}

type WallpaperKey = (i32, i32, crate::config::WallpaperFit, u64, u64);

struct Composed {
    key: WallpaperKey,
    sharp: Vec<u8>,
    blurred: Vec<u8>,
}

fn compose_wallpaper(picture: &crate::wallpapers::Picture, key: WallpaperKey) -> Composed {
    let (width, height, fit, _, fractional) = key;
    let mut sharp = vec![0; usize::try_from(width * height * 4).unwrap_or_default()];
    picture.draw(&mut sharp, width, height, fit);
    let (small_w, small_h) = blurred_size((width, height));
    if picture.blurred {
        let mut blurred = vec![0; usize::try_from(small_w * small_h * 4).unwrap_or_default()];
        picture.draw(&mut blurred, small_w, small_h, fit);
        return Composed { key, sharp, blurred };
    }
    let mut blurred = shrunk(&sharp, usize::try_from(width).unwrap_or_default());
    let radius = backdrop_box_radius(f64::from_bits(fractional) / f64::from(BLUR_SHRINK));
    glide_paint::box_blur_rgba(&mut blurred, small_w, small_h, radius);
    glide_paint::saturate_in_place(&mut blurred, BACKDROP_SATURATION);
    Composed { key, sharp, blurred }
}

fn compose_wallpaper_later(
    handle: &smithay::reexports::calloop::LoopHandle<'static, GlideState>, crtc: crtc::Handle,
    picture: crate::wallpapers::Picture, key: WallpaperKey,
) -> bool {
    let (sender, receiver) = smithay::reexports::calloop::channel::channel();
    let source = handle.insert_source(receiver, move |event, (), state| {
        if let smithay::reexports::calloop::channel::Event::Msg(composed) = event {
            state.wallpaper_composed(crtc, composed);
        }
    });
    let Ok(token) = source else {
        return false;
    };
    let work = move || {
        let _ = sender.send(compose_wallpaper(&picture, key));
    };
    let started = std::thread::Builder::new().name("glide-wallpaper".into()).spawn(work);
    if let Err(err) = &started {
        tracing::warn!(%err, "could not prepare the wallpaper in the background");
        handle.remove(token);
    }
    started.is_ok()
}

#[derive(Default)]
struct CoverIds {
    masks: Vec<Id>,
    dot: Vec<Id>,
}

struct OldWallpaper {
    sharp: MemoryRenderBuffer,
    blurred: Option<MemoryRenderBuffer>,
    since: std::time::Instant,
    sharp_login: bool,
}

struct SurfaceData {
    output: Output,
    global: Option<GlobalId>,
    drm_output: GbmDrmOutput,
    modes: Vec<smithay::reexports::drm::control::Mode>,
    pending_repaint: Option<RegistrationToken>,
    redraw_queued: bool,
    debt: RedrawDebt,
    flip_stall: FlipStallTracker,
    switched_off: bool,
    wallpaper_buf: Option<MemoryRenderBuffer>,
    wallpaper_blur_buf: Option<MemoryRenderBuffer>,
    wallpaper_blur_rgba: Option<std::sync::Arc<Vec<u8>>>,
    wallpaper_key: Option<WallpaperKey>,
    wallpaper_wanted: Option<WallpaperKey>,
    wallpaper_old: Option<OldWallpaper>,
    cover_ids: CoverIds,
    lock_backdrop: SolidColorBuffer,
    screenshot_flash: SolidColorBuffer,
    power_scrim: SolidColorBuffer,
    blank_scrim: SolidColorBuffer,
    power_blur: Option<(WallpaperKey, MemoryRenderBuffer)>,
    stats: Option<FrameStats>,
    origin: Origin,
    frame_clock: FrameClock,
    estimated_vblank: Option<RegistrationToken>,
    repaint_deadline: Option<std::time::Instant>,
    render_errors: crate::gpu_log::Throttle,
    flip_stalls: crate::gpu_log::Throttle,
    recovery_logs: crate::gpu_log::Throttle,
}

pub(crate) struct DeviceData {
    drm_output_manager: GbmDrmOutputManager,
    drm_scanner: DrmScanner,
    surfaces: HashMap<crtc::Handle, SurfaceData>,
    pub(crate) gles_renderer: GlesRenderer,
    cursor: Cursor,
    cursor_buffers: CursorBuffers,
    pointer_element: PointerElement,
    drm_errors: crate::gpu_log::Throttle,
}

pub struct TtyData {
    session: LibSeatSession,
    primary_gpu: DrmNode,
    primary_gpu_path: PathBuf,
    pub(crate) device: Option<DeviceData>,
    dmabuf_state: Option<(DmabufState, DmabufGlobal)>,
    syncobj_state: Option<DrmSyncobjState>,
}

impl TtyData {
    #[must_use]
    pub fn session_active(&self) -> bool {
        self.session.is_active()
    }

    pub fn new(session: LibSeatSession) -> anyhow::Result<Self> {
        let seat_name = session.seat();
        let primary_gpu_path = match primary_gpu(&seat_name).context("failed to enumerate the primary GPU via udev")? {
            Some(path) => path,
            None => all_gpus(&seat_name)
                .context("failed to enumerate GPUs via udev")?
                .into_iter()
                .next()
                .ok_or_else(|| anyhow!("no GPU found on seat {seat_name}"))?,
        };
        let primary_gpu = DrmNode::from_path(&primary_gpu_path)
            .with_context(|| format!("{} is not a DRM node", primary_gpu_path.display()))?;

        Ok(Self { session, primary_gpu, primary_gpu_path, device: None, dmabuf_state: None, syncobj_state: None })
    }
}

impl TtyData {
    pub fn seat_name(&self) -> String {
        self.session.seat()
    }

    pub fn change_vt(&mut self, vt: i32) {
        if let Err(err) = self.session.change_vt(vt) {
            tracing::error!(vt, "failed to switch vt: {}", err);
        }
    }
}

pub fn init_tty(
    event_loop: &mut EventLoop<GlideState>, state: &mut GlideState, notifier: LibSeatSessionNotifier,
) -> anyhow::Result<()> {
    let seat_name = state.backend_data.seat_name();
    let session = state.backend_data.session.clone();

    let mut libinput_context = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.into());
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| anyhow!("failed to assign libinput seat {seat_name}"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    event_loop
        .handle()
        .insert_source(libinput_backend, move |mut event, (), state| {
            use smithay::backend::input::InputEvent;
            match &mut event {
                InputEvent::DeviceAdded { device } => {
                    state.configure_input_device(device);
                    state.input_devices.push(device.clone());
                    state.sync_keyboard_leds();
                }
                InputEvent::DeviceRemoved { device } => {
                    state.input_devices.retain(|known| known != device);
                }
                _ => {}
            }
            state.process_input_event(event);
        })
        .map_err(|e| e.error)
        .context("failed to register the libinput event source")?;

    event_loop
        .handle()
        .insert_source(notifier, move |event, &mut (), state| match event {
            SessionEvent::PauseSession => {
                tracing::info!("session paused");
                libinput_context.suspend();

                if let Some(device) = state.backend_data.device.as_mut() {
                    device.drm_output_manager.pause();
                }
            }
            SessionEvent::ActivateSession => {
                tracing::info!("session resumed");
                if let Err(err) = libinput_context.resume() {
                    tracing::error!("failed to resume libinput context: {:?}", err);
                }
                state.release_held_keys("session resumed");

                let Some(device) = state.backend_data.device.as_mut() else {
                    return;
                };
                if let Err(err) = device.drm_output_manager.lock().activate(false) {
                    tracing::error!("failed to activate drm device: {:?}", err);
                    return;
                }

                for surface in device.surfaces.values_mut() {
                    surface.flip_stall.reset();
                    surface.debt.settle = true;
                }
                let crtcs: Vec<_> = device.surfaces.keys().copied().collect();
                for crtc in crtcs {
                    state.render_surface(crtc);
                }
                state.restore_gamma();
                state.device_changed();
            }
        })
        .map_err(|e| e.error)
        .context("failed to register the libseat session-event source")?;

    Ok(())
}

pub fn init_udev_monitor(event_loop: &mut EventLoop<GlideState>, state: &mut GlideState) -> anyhow::Result<()> {
    let seat_name = state.backend_data.seat_name();
    let primary_gpu = state.backend_data.primary_gpu;

    let udev_backend = UdevBackend::new(&seat_name).context("failed to initialize the udev device monitor")?;
    tracing::info!(seat = seat_name, "watching udev for monitor hot-plug");

    event_loop
        .handle()
        .insert_source(udev_backend, move |event, _, state| match event {
            UdevEvent::Added { device_id, path } => {
                tracing::info!(?device_id, ?path, "udev device added; ignored, Glide only drives the primary GPU");
            }
            UdevEvent::Changed { device_id } => match DrmNode::from_dev_id(device_id) {
                Ok(node) if node == primary_gpu => state.device_changed(),
                Ok(_) => {}
                Err(err) => {
                    tracing::warn!(?device_id, ?err, "udev change event on a non-DRM device");
                }
            },
            UdevEvent::Removed { device_id } => {
                if DrmNode::from_dev_id(device_id).ok() == Some(primary_gpu) {
                    tracing::error!("the primary GPU was removed; Glide cannot recover from this");
                }
            }
        })
        .map_err(|e| e.error)
        .context("failed to register the udev device-monitor event source")?;

    Ok(())
}

fn cursor_hotspot(status: &CursorImageStatus, named: Point<f64, Logical>) -> Point<f64, Logical> {
    match status {
        CursorImageStatus::Surface(surface) => compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<std::sync::Mutex<CursorImageAttributes>>()
                .map(|attrs| attrs.lock().expect("single-threaded event loop, this mutex is never poisoned").hotspot)
                .unwrap_or_default()
                .to_f64()
        }),
        CursorImageStatus::Named(_) => named,
        CursorImageStatus::Hidden => Point::default(),
    }
}

fn named_hotspot(image: &xcursor::parser::Image, scale: u32) -> Point<f64, Logical> {
    let scale = f64::from(scale.max(1));
    Point::from((f64::from(image.xhot) / scale, f64::from(image.yhot) / scale))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CursorFrame {
    icon: CursorIcon,
    size: u32,
    index: usize,
    scale: u32,
}

type CursorBuffers = Vec<(CursorFrame, MemoryRenderBuffer)>;

fn resolve_cursor_buffer(
    cursor: &mut Cursor, cursor_buffers: &mut CursorBuffers, icon: CursorIcon, scale: u32, elapsed: Duration,
) -> (MemoryRenderBuffer, Point<f64, Logical>) {
    let size = cursor.nominal_size(scale);
    let (image, index) = crate::cursor::frame_with_index(elapsed, size, cursor.images_for(icon));
    let hotspot = named_hotspot(image, scale);
    (cached_cursor_buffer(cursor_buffers, CursorFrame { icon, size, index, scale }, image), hotspot)
}

fn cached_cursor_buffer(
    cursor_buffers: &mut CursorBuffers, frame: CursorFrame, image: &xcursor::parser::Image,
) -> MemoryRenderBuffer {
    if let Some((_, buffer)) = cursor_buffers.iter().find(|(cached, _)| *cached == frame) {
        return buffer.clone();
    }
    let buffer = MemoryRenderBuffer::from_slice(
        &image.pixels_rgba,
        Fourcc::Argb8888,
        (image.width.cast_signed(), image.height.cast_signed()),
        frame.scale.cast_signed().max(1),
        Transform::Normal,
        None,
    );
    cursor_buffers.push((frame, buffer.clone()));
    buffer
}

fn resolve_magnified_cursor(
    cursor: &mut Cursor, cursor_buffers: &mut CursorBuffers, icon: CursorIcon, scale: u32, elapsed: Duration,
) -> (MemoryRenderBuffer, Point<f64, Logical>, crate::cursor::CursorView) {
    let scale = scale.max(1);
    let normal = cursor.nominal_size(scale);
    let size = (f64::from(normal) * crate::find_cursor::MAGNIFY).ceil() as u32;
    let images = cursor.images_for(icon);
    let (base, _) = crate::cursor::frame_with_index(elapsed, normal, images);
    let (image, index) = crate::cursor::frame_with_index(elapsed, size, images);
    let (shown, view) = magnified_geometry(base, image, scale);
    (cached_cursor_buffer(cursor_buffers, CursorFrame { icon, size, index, scale }, image), shown, view)
}

fn magnified_geometry(
    base: &xcursor::parser::Image, large: &xcursor::parser::Image, scale: u32,
) -> (Point<f64, Logical>, crate::cursor::CursorView) {
    let buffer_scale = f64::from(scale.max(1));
    let ratio = f64::from(base.width) / f64::from(large.width.max(1)) / buffer_scale;
    let hotspot = Point::from((f64::from(large.xhot) * ratio, f64::from(large.yhot) * ratio));
    let size = smithay::utils::Size::from((
        (f64::from(large.width) * ratio).round() as i32,
        (f64::from(large.height) * ratio).round() as i32,
    ));
    let src = Rectangle::from_size(smithay::utils::Size::from((
        f64::from(large.width) / buffer_scale,
        f64::from(large.height) / buffer_scale,
    )));
    (hotspot, crate::cursor::CursorView { src, size })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameOutcome {
    Queued,
    NoDamage,
    Failed,
}

fn states_by_surface(states: &RenderElementStates) -> RenderElementStates {
    let rank = |state: &RenderElementState| {
        (state.presentation_state != RenderElementPresentationState::Skipped, state.visible_area)
    };
    let mut merged = HashMap::with_capacity(states.states.len());
    for (id, state) in &states.states {
        let kept = merged.entry(id.unnamespaced()).or_insert(*state);
        if rank(state) > rank(kept) {
            *kept = *state;
        }
    }
    RenderElementStates { states: merged }
}

fn note_primary_outputs(space: &Space<GlideWindow>, output: &Output, states: &RenderElementStates) {
    for window in space.elements() {
        let shown_on = space.outputs_for_element(window);
        window.with_surfaces(|surface, surface_states| {
            update_surface_primary_scanout_output(
                surface,
                output,
                surface_states,
                None,
                states,
                |current, current_state, next, next_state| {
                    if shown_on.contains(current) {
                        default_primary_scanout_output_compare(current, current_state, next, next_state)
                    } else {
                        next
                    }
                },
            );
        });
    }
    for layer in smithay::desktop::layer_map_for_output(output).layers() {
        layer.with_surfaces(|surface, surface_states| {
            update_surface_primary_scanout_output(surface, output, surface_states, None, states, |_, _, next, _| next);
        });
    }
}

fn take_presentation_feedback(
    output: &Output, space: &Space<GlideWindow>, render_element_states: &RenderElementStates,
) -> OutputPresentationFeedback {
    use smithay::desktop::layer_map_for_output;

    let mut feedback = OutputPresentationFeedback::new(output);

    for window in space.elements() {
        if space.outputs_for_element(window).contains(output) {
            window.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, |surface, _| {
                surface_presentation_feedback_flags_from_states(surface, None, render_element_states)
            });
        }
    }

    for layer_surface in layer_map_for_output(output).layers() {
        layer_surface.take_presentation_feedback(&mut feedback, surface_primary_scanout_output, |surface, _| {
            surface_presentation_feedback_flags_from_states(surface, None, render_element_states)
        });
    }

    feedback
}

fn present_feedback(
    output: &Output, mut feedback: OutputPresentationFeedback, metadata: Option<&DrmEventMetadata>,
    clock: &Clock<Monotonic>,
) {
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    use smithay::wayland::presentation::Refresh;

    let hw_time = metadata.and_then(|metadata| match metadata.time {
        smithay::backend::drm::DrmEventTime::Monotonic(tp) => (!tp.is_zero()).then_some(tp),
        smithay::backend::drm::DrmEventTime::Realtime(_) => None,
    });
    let sequence = metadata.map_or(0, |metadata| metadata.sequence);

    let (time, flags): (Duration, Kind) = hw_time
        .map_or_else(|| (clock.now().into(), Kind::Vsync), |tp| (tp, Kind::Vsync | Kind::HwClock | Kind::HwCompletion));

    let refresh = output
        .current_mode()
        .filter(|m| m.refresh > 0)
        .map_or(Refresh::Unknown, |mode| Refresh::fixed(Duration::from_secs_f64(1_000.0 / f64::from(mode.refresh))));

    feedback.presented::<_, Monotonic>(time, refresh, u64::from(sequence), flags);
}

fn has_primary_output(window: &GlideWindow, output: &Output) -> bool {
    let mut here = false;
    window.with_surfaces(|surface, states| {
        here |= surface_primary_scanout_output(surface, states).as_ref() == Some(output);
    });
    here
}

const HIDDEN_FRAME_THROTTLE: Duration = Duration::from_secs(1);

const OVERVIEW_WALLPAPER_ZOOM: f64 = 1.06;

const OPAQUE_BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

const FLIP_WAIT: Duration = Duration::from_millis(100);

const FLIP_RECOVERY_THRESHOLD: u32 = 3;

#[derive(Debug, Default)]
struct RedrawDebt {
    owed: bool,
    settle: bool,
}

impl RedrawDebt {
    const fn finished(&mut self, outcome: FrameOutcome) {
        match outcome {
            FrameOutcome::Queued => self.owed |= std::mem::replace(&mut self.settle, false),
            FrameOutcome::NoDamage => self.settle = false,
            FrameOutcome::Failed => {}
        }
    }
}

#[derive(Debug, Default)]
struct FlipStallTracker {
    pending_since: Option<std::time::Instant>,
    last_timeout_at: Option<std::time::Instant>,
    consecutive_timeouts: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlipGuardAction {
    Ready,
    Wait,
    TimedOut { consecutive: u32, waited: Duration },
    Recover { consecutive: u32, waited: Duration },
}

impl FlipStallTracker {
    const fn on_queued(&mut self, now: std::time::Instant) {
        self.pending_since = Some(now);
        self.last_timeout_at = None;
    }

    const fn on_vblank(&mut self) {
        self.pending_since = None;
        self.last_timeout_at = None;
        self.consecutive_timeouts = 0;
    }

    const fn reset(&mut self) {
        self.pending_since = None;
        self.last_timeout_at = None;
        self.consecutive_timeouts = 0;
    }

    fn is_blocking_redraw(&self, now: std::time::Instant) -> bool {
        let Some(since) = self.pending_since else {
            return false;
        };
        let reference = self.last_timeout_at.unwrap_or(since);
        now.saturating_duration_since(reference) < FLIP_WAIT
    }

    fn check(&mut self, now: std::time::Instant) -> FlipGuardAction {
        let Some(since) = self.pending_since else {
            return FlipGuardAction::Ready;
        };
        let reference = self.last_timeout_at.unwrap_or(since);
        if now.saturating_duration_since(reference) < FLIP_WAIT {
            return FlipGuardAction::Wait;
        }
        self.consecutive_timeouts = self.consecutive_timeouts.saturating_add(1);
        self.last_timeout_at = Some(now);
        let waited = now.saturating_duration_since(since);
        if self.consecutive_timeouts >= FLIP_RECOVERY_THRESHOLD {
            FlipGuardAction::Recover { consecutive: self.consecutive_timeouts, waited }
        } else {
            FlipGuardAction::TimedOut { consecutive: self.consecutive_timeouts, waited }
        }
    }
}

fn wait_for_sync(sync: &smithay::backend::renderer::sync::SyncPoint, output: &str) {
    for attempt in 0..3 {
        match sync.wait() {
            Ok(()) => return,
            Err(err) if attempt == 2 => {
                tracing::warn!(target: "glide::gpu", output, ?err, "primary swapchain sync wait interrupted");
            }
            Err(_) => {}
        }
    }
}

fn recover_output_surface(surface: &mut SurfaceData, renderer: &mut GlesRenderer, reason: &'static str) {
    let output_name = surface.output.name();
    if let Err(err) = surface.drm_output.with_compositor(DrmCompositor::frame_submitted) {
        tracing::warn!(
            target: "glide::gpu",
            output = %output_name,
            reason,
            ?err,
            "failed to clear pending DRM frame during recovery"
        );
    }
    surface.drm_output.reset_buffers();
    if let Err(err) = surface.drm_output.with_compositor(DrmCompositor::reset_state) {
        tracing::warn!(
            target: "glide::gpu",
            output = %output_name,
            reason,
            ?err,
            "failed to reset DRM compositor state during recovery"
        );
    }
    let current_mode = surface
        .output
        .current_mode()
        .and_then(|wl_mode| surface.modes.iter().copied().find(|candidate| WlMode::from(*candidate) == wl_mode));
    if let Some(drm_mode) = current_mode
        && let Err(err) = surface.drm_output.use_mode(
            drm_mode,
            renderer,
            &DrmOutputRenderElements::<GlesRenderer, GlideRenderElements>::default(),
        )
    {
        tracing::warn!(
            target: "glide::gpu",
            output = %output_name,
            reason,
            ?err,
            "failed to re-apply display mode during DRM recovery"
        );
    }
    surface.flip_stall.reset();
}

fn report_frame_error(throttle: &mut crate::gpu_log::Throttle, output: &str, stage: &str, err: &dyn std::fmt::Debug) {
    match throttle.hit(std::time::Instant::now()) {
        crate::gpu_log::Report::First => tracing::error!(target: "glide::gpu", output, stage, ?err, "frame failed"),
        crate::gpu_log::Report::Summary(count) => {
            tracing::error!(target: "glide::gpu", output, stage, count, ?err, "frames keep failing");
        }
        crate::gpu_log::Report::Quiet => {}
    }
}

fn stage_walls<'a>(
    surfaces: impl Iterator<Item = &'a SurfaceData>, space: &Space<GlideWindow>,
) -> HashMap<String, super::stage::Wall> {
    surfaces
        .filter_map(|surface| {
            let (width, height, _, generation, fractional) = surface.wallpaper_key?;
            let wall = super::stage::Wall {
                area: space.output_geometry(&surface.output)?,
                picture: surface.wallpaper_buf.clone()?,
                blurred: surface.wallpaper_blur_rgba.clone()?,
                pixels: (width, height),
                blurred_pixels: blurred_size((width, height)),
                blurred_scale: f64::from_bits(fractional) / f64::from(BLUR_SHRINK),
                generation,
            };
            Some((surface.output.name(), wall))
        })
        .collect()
}

fn scanout_flags(overlay_planes: bool) -> FrameFlags {
    let base = FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT | FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT;
    if overlay_planes { base | FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT } else { base }
}

fn frame_flags() -> FrameFlags {
    static FLAGS: std::sync::OnceLock<FrameFlags> = std::sync::OnceLock::new();
    *FLAGS.get_or_init(|| {
        let overlay = std::env::var_os("GLIDE_OVERLAY_PLANES").is_some_and(|value| value == "1");
        let flags = scanout_flags(overlay);
        tracing::info!(overlay_planes = overlay, ?flags, "direct scanout policy");
        flags
    })
}

fn frame_stats_enabled() -> bool {
    std::env::var_os("GLIDE_FRAME_STATS").is_some_and(|value| value == "1")
}

fn vblank_instant(metadata: Option<&DrmEventMetadata>, clock: &Clock<Monotonic>) -> std::time::Instant {
    let wall = std::time::Instant::now();
    let Some(hw_time) = metadata.and_then(|metadata| match metadata.time {
        smithay::backend::drm::DrmEventTime::Monotonic(tp) => (!tp.is_zero()).then_some(tp),
        smithay::backend::drm::DrmEventTime::Realtime(_) => None,
    }) else {
        return wall;
    };
    let mono: Duration = clock.now().into();
    wall.checked_sub(mono.saturating_sub(hw_time)).unwrap_or(wall)
}

const BACKDROP_BLUR_SIGMA: f64 = 22.0;

const BACKDROP_SATURATION: f32 = 1.6;

const BLUR_SHRINK: u8 = 4;

fn blurred_size((width, height): (i32, i32)) -> (i32, i32) {
    let shrink = i32::from(BLUR_SHRINK);
    ((width + shrink - 1) / shrink, (height + shrink - 1) / shrink)
}

fn shrunk(pixels: &[u8], width: usize) -> Vec<u8> {
    let (row, block) = (width * 4, usize::from(BLUR_SHRINK));
    if row == 0 {
        return Vec::new();
    }
    let mut small = Vec::with_capacity(pixels.len() / (block * block));
    for rows in pixels.chunks(row * block) {
        for start in (0..row).step_by(block * 4) {
            let (mut sums, mut count) = ([0u32; 4], 0u32);
            for line in rows.chunks_exact(row) {
                for pixel in line[start..(start + block * 4).min(row)].chunks_exact(4) {
                    sums.iter_mut().zip(pixel).for_each(|(sum, part)| *sum += u32::from(*part));
                    count += 1;
                }
            }
            small.extend(sums.map(|sum| ((sum + count / 2) / count.max(1)) as u8));
        }
    }
    small
}

fn backdrop_box_radius(fractional_scale: f64) -> i32 {
    glide_paint::css_blur_box_radius((BACKDROP_BLUR_SIGMA * 2.0 * fractional_scale) as f32)
}

fn push_wallpaper_elements(
    gles_renderer: &mut GlesRenderer, surface: &mut SurfaceData, buffer_size: (i32, i32), logical_size: (i32, i32),
    backdrop_t: f64, elements: &mut Vec<GlideRenderElements>,
) {
    use smithay::backend::renderer::element::{Kind, memory::MemoryRenderBufferRenderElement};

    let (buf_w, buf_h) = buffer_size;
    let (log_w, log_h) = logical_size;
    let zoom = 1.0 + (OVERVIEW_WALLPAPER_ZOOM - 1.0) * backdrop_t.clamp(0.0, 1.0);

    let zoomed_w = (f64::from(log_w) * zoom).round() as i32;
    let zoomed_h = (f64::from(log_h) * zoom).round() as i32;
    let origin = (f64::from(log_w - zoomed_w) / 2.0, f64::from(log_h - zoomed_h) / 2.0);
    let size: Option<smithay::utils::Size<i32, Logical>> = Some((zoomed_w, zoomed_h).into());
    let src = Some(smithay::utils::Rectangle::from_size(smithay::utils::Size::<f64, Logical>::from((
        f64::from(buf_w),
        f64::from(buf_h),
    ))));

    let fade = glide_theme::motion::t3();
    if surface.wallpaper_old.as_ref().is_some_and(|old| fade.is_zero() || glide_ui::clock::since(old.since) >= fade) {
        surface.wallpaper_old = None;
    }
    if let Some(old) = surface.wallpaper_old.as_ref() {
        let left = wallpaper_fade_left(old.since);
        if let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
            gles_renderer,
            origin,
            &old.sharp,
            Some(left),
            src,
            size,
            Kind::Unspecified,
        ) {
            elements.push(GlideRenderElements::Memory(element));
        }
    }

    let blur_alpha = backdrop_t.clamp(0.0, 1.0) as f32;
    if blur_alpha > 0.0
        && let Some(buffer) = surface.wallpaper_blur_buf.as_mut()
        && let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
            gles_renderer,
            origin,
            buffer,
            Some(blur_alpha),
            src.map(|src| src.downscale(f64::from(BLUR_SHRINK))),
            size,
            Kind::Unspecified,
        )
    {
        elements.push(GlideRenderElements::Memory(element));
    }

    if let Some(buffer) = surface.wallpaper_buf.as_mut()
        && let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
            gles_renderer,
            origin,
            buffer,
            Some(1.0),
            src,
            size,
            Kind::Unspecified,
        )
    {
        elements.push(GlideRenderElements::Memory(element));
    }
}

fn window_alone(
    gles_renderer: &mut GlesRenderer, window: &GlideWindow, is_locked: bool, scale: Scale<f64>, fractional: f64,
) -> (Vec<GlideWindowRenderElement<GlesRenderer>>, (i32, i32)) {
    let geometry = window.geometry();
    let header = window.header_height();
    let frame = smithay::utils::Size::<i32, Logical>::from((geometry.size.w, geometry.size.h + header));
    let physical = frame.to_f64().to_physical(fractional).to_i32_ceil::<i32>();
    let location = Point::<i32, Logical>::from((-geometry.loc.x, header - geometry.loc.y))
        .to_f64()
        .to_physical(fractional)
        .to_i32_round();
    let (clip, _radius) = crate::shot::window_capture_radius(is_locked, window);
    let shape = crate::window::PreviewShape { radius: clip, scale: 1.0, shadow_alpha: 0.0 };
    (window.preview_render_elements(gles_renderer, location, scale, 1.0, shape), (physical.w, physical.h))
}

fn capture_window_frame(
    gles_renderer: &mut GlesRenderer, capture: &mut Capture, window: &GlideWindow, is_locked: bool, scale: Scale<f64>,
    fractional: f64,
) -> Option<glide_shell::image::Image> {
    let (alone, size) = window_alone(gles_renderer, window, is_locked, scale, fractional);
    capture.changed_image(gles_renderer, &alone, size, fractional, [0.0; 4])
}

fn window_elements_on(
    gles_renderer: &mut GlesRenderer, space: &Space<GlideWindow>, windows: &[GlideWindow],
    output_geometry: Rectangle<i32, Logical>, scale: Scale<f64>,
) -> Vec<GlideRenderElements> {
    let mut drawn = Vec::new();
    for window in windows {
        let Some(loc) = space.element_location(window) else {
            continue;
        };
        let render_loc = loc - window.geometry().loc;
        let bbox = Rectangle::new(loc - window.geometry().loc + window.bbox().loc, window.bbox().size);
        if !output_geometry.overlaps(bbox) {
            continue;
        }
        let physical_loc = (render_loc - output_geometry.loc).to_physical_precise_round(scale);
        let elements: Vec<GlideRenderElements> =
            AsRenderElements::render_elements(window, gles_renderer, physical_loc, scale, 1.0);
        drawn.extend(elements);
    }
    drawn
}

fn stable_ids(ids: &mut Vec<Id>, wanted: usize) -> impl Iterator<Item = Id> {
    ids.resize_with(ids.len().max(wanted), Id::new);
    ids.iter().take(wanted).cloned()
}

fn mask_covers(
    ids: &mut Vec<Id>, masks: &[Rectangle<i32, Logical>], palette: (glide_theme::Appearance, glide_theme::Accent),
    output_geometry: Rectangle<i32, Logical>, scale: Scale<f64>,
) -> Vec<GlideRenderElements> {
    let [r, g, b, a] = glide_theme::Tokens::new(palette.0, palette.1).island_bg.0;
    let color = [r * a, g * a, b * a, a];
    let shade = color.iter().fold(0, |shade, part| (shade << 8) | (part * 255.0).round() as usize);
    stable_ids(ids, masks.len())
        .zip(masks)
        .map(|(id, rect)| {
            let local = Rectangle::new(rect.loc - output_geometry.loc, rect.size);
            GlideRenderElements::LockBackdrop(SolidColorRenderElement::new(
                id,
                local.to_f64().to_physical(scale).to_i32_round(),
                smithay::backend::renderer::utils::CommitCounter::from(shade),
                color,
                Kind::Unspecified,
            ))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)] // filtered desktop capture aggregates layers, masks, geometry, and rendering targets
fn capture_filtered_desktop(
    gles_renderer: &mut GlesRenderer, capture: &mut Capture, surface: &mut SurfaceData, space: &Space<GlideWindow>,
    windows: &[GlideWindow], cursor: bool, pointer_element: &mut PointerElement,
    local_pointer: Option<Point<f64, Logical>>, cursor_hotspot: Point<f64, Logical>, magnify: f64,
    covers: Vec<GlideRenderElements>, output_geometry: Rectangle<i32, Logical>, output_mode: (i32, i32),
    logical_size: (i32, i32), buffer_size: (i32, i32), scale: Scale<f64>, fractional: f64,
) -> Option<glide_shell::image::Image> {
    let mut filtered_elements: Vec<GlideRenderElements> = Vec::new();
    if cursor && let Some(local) = local_pointer {
        filtered_elements.extend(cursor_elements(
            gles_renderer,
            pointer_element,
            local,
            cursor_hotspot,
            scale,
            magnify,
        ));
    }
    filtered_elements.extend(covers);

    let space_windows: Vec<GlideWindow> = space.elements().rev().cloned().collect();
    let selected = crate::screen_share::filter_desktop_windows(&space_windows, windows);
    filtered_elements.extend(window_elements_on(gles_renderer, space, &selected, output_geometry, scale));

    push_wallpaper_elements(gles_renderer, surface, buffer_size, logical_size, 0.0, &mut filtered_elements);

    capture.changed_image(gles_renderer, &filtered_elements, output_mode, fractional, OPAQUE_BLACK)
}

fn capture_multi_window(
    gles_renderer: &mut GlesRenderer, capture: &mut Capture, windows: &[GlideWindow],
    is_locked: impl Fn(&GlideWindow) -> bool, canvas: impl FnOnce(&[(u32, u32)]) -> (u32, u32), scale: Scale<f64>,
    fractional: f64,
) -> Option<glide_shell::image::Image> {
    const BACKGROUND: [f32; 4] = [26.0 / 255.0, 26.0 / 255.0, 28.0 / 255.0, 1.0];
    let drawn: Vec<_> = windows
        .iter()
        .map(|window| window_alone(gles_renderer, window, is_locked(window), scale, fractional))
        .filter(|(elements, _)| !elements.is_empty())
        .collect();
    if drawn.is_empty() {
        return None;
    }
    let sizes: Vec<(u32, u32)> = drawn.iter().map(|(_, size)| (size.0.max(1) as u32, size.1.max(1) as u32)).collect();
    let canvas = canvas(&sizes);
    let slots = crate::screen_share::multi_window_slots(canvas, &sizes);
    let placed: Vec<_> = drawn
        .into_iter()
        .zip(sizes.iter().zip(&slots))
        .flat_map(|((elements, _), (size, slot))| {
            let factor = Scale::from((slot.size.w / f64::from(size.0), slot.size.h / f64::from(size.1)));
            let offset = Point::<f64, smithay::utils::Physical>::from((slot.loc.x, slot.loc.y)).to_i32_round();
            elements.into_iter().map(move |element| {
                relocate(RescaleRenderElement::from_element(element, (0, 0).into(), factor), offset)
            })
        })
        .collect();
    let size = (i32::try_from(canvas.0).ok()?, i32::try_from(canvas.1).ok()?);
    capture.changed_image(gles_renderer, &placed, size, fractional, BACKGROUND)
}

#[allow(clippy::too_many_arguments)] // one overview pass needs the renderer, its output, the icons, the wallpaper fit and both window lookups
fn overview_elements<'a>(
    gles_renderer: &mut GlesRenderer, overview: &mut crate::overview::OverviewUi, icons: &mut crate::icon::IconLoader,
    scale: Scale<f64>, output: &Output, output_geometry: smithay::utils::Rectangle<i32, Logical>,
    wallpaper: crate::overview::Wallpaper<'_>,
    (lookup, window): (
        impl FnMut(glide_layout::WindowId) -> Option<crate::overview::TileInfo>,
        impl Fn(glide_layout::WindowId) -> Option<&'a GlideWindow>,
    ),
) -> Vec<GlideRenderElements> {
    let mut elements: Vec<GlideRenderElements> = Vec::new();

    elements.extend(layer_elements(gles_renderer, output, scale, true));

    let painter = crate::paint::current();
    let output_scale = output.current_scale().integer_scale();
    let origin = output_geometry.loc.to_f64().to_physical(scale).to_i32_round::<i32>();
    let offset = Point::<i32, smithay::utils::Physical>::from((-origin.x, -origin.y));
    let frame = crate::overview::Frame { scale, output_scale, painter: &painter, icons, wallpaper, lookup };
    elements.extend(
        crate::overview::render(overview, gles_renderer, frame, window)
            .into_iter()
            .map(|element| GlideRenderElements::RelocatedOverview(relocate(element, offset))),
    );

    elements.extend(layer_elements(gles_renderer, output, scale, false));
    elements
}

fn build_render_elements(
    gles_renderer: &mut GlesRenderer, space: &Space<GlideWindow>, output: &Output, hidden: &[GlideWindow],
) -> Option<Vec<GlideRenderElements>> {
    if !hidden.is_empty() {
        return Some(render_elements_without(gles_renderer, space, output, hidden));
    }
    match space_render_elements(gles_renderer, [space], output, 1.0) {
        Ok(space_elements) => Some(space_elements.into_iter().map(GlideRenderElements::Space).collect()),
        Err(err) => {
            tracing::error!(?err, "failed to collect render elements");
            None
        }
    }
}

fn render_elements_without(
    gles_renderer: &mut GlesRenderer, space: &Space<GlideWindow>, output: &Output, hidden: &[GlideWindow],
) -> Vec<GlideRenderElements> {
    let scale = Scale::from(output.current_scale().fractional_scale());
    let Some(output_geometry) = space.output_geometry(output) else {
        return Vec::new();
    };
    let mut elements = layer_elements(gles_renderer, output, scale, true);
    for window in space.elements().rev().filter(|window| !hidden.contains(window)) {
        if !space.element_bbox(window).is_some_and(|bbox| bbox.overlaps(output_geometry)) {
            continue;
        }
        let Some(location) = space.element_location(window) else {
            continue;
        };
        let at = (location - window.geometry().loc - output_geometry.loc).to_physical_precise_round(scale);
        let window_elements: Vec<GlideWindowRenderElement<GlesRenderer>> =
            AsRenderElements::render_elements(window, gles_renderer, at, scale, 1.0);
        elements.extend(window_elements.into_iter().map(GlideRenderElements::Window));
    }
    elements.extend(layer_elements(gles_renderer, output, scale, false));
    elements
}

fn is_window_element(element: &GlideRenderElements) -> bool {
    matches!(
        element,
        GlideRenderElements::Space(SpaceRenderElements::Element(_))
            | GlideRenderElements::Overview(_)
            | GlideRenderElements::RelocatedOverview(_)
            | GlideRenderElements::Window(_)
    )
}

fn leading_layer_count(elements: &[GlideRenderElements]) -> usize {
    elements
        .iter()
        .take_while(|element| matches!(element, GlideRenderElements::Space(SpaceRenderElements::Surface(_))))
        .count()
}

fn above_windows_index(elements: &[GlideRenderElements]) -> usize {
    elements.iter().position(is_window_element).unwrap_or_else(|| leading_layer_count(elements))
}

fn below_windows_index(elements: &[GlideRenderElements]) -> usize {
    elements.iter().rposition(is_window_element).map_or_else(|| leading_layer_count(elements), |index| index + 1)
}

const CURSOR_EXTENT: i32 = 128;

fn pointer_on_output(
    pointer_location: Point<f64, Logical>, output_geometry: Rectangle<i32, Logical>,
) -> Option<Point<f64, Logical>> {
    pointer_within(pointer_location, output_geometry, 1.0)
}

fn pointer_within(
    pointer_location: Point<f64, Logical>, output_geometry: Rectangle<i32, Logical>, magnify: f64,
) -> Option<Point<f64, Logical>> {
    let extent = (f64::from(CURSOR_EXTENT) * magnify.max(1.0)).ceil() as i32;
    let origin = pointer_location.to_i32_floor() - Point::from((extent, extent));
    let reach = Rectangle::new(origin, smithay::utils::Size::from((extent * 2, extent * 2)));
    reach.overlaps(output_geometry).then(|| pointer_location - output_geometry.loc.to_f64())
}

fn cursor_origin(
    pointer_location: Point<f64, Logical>, cursor_hotspot: Point<f64, Logical>, scale: Scale<f64>,
) -> Point<i32, Physical> {
    (pointer_location - cursor_hotspot).to_physical(scale).to_i32_round()
}

fn cursor_elements(
    gles_renderer: &mut GlesRenderer, pointer_element: &mut PointerElement, pointer_location: Point<f64, Logical>,
    cursor_hotspot: Point<f64, Logical>, scale: Scale<f64>, magnify: f64,
) -> Vec<GlideRenderElements> {
    let position = cursor_origin(pointer_location, cursor_hotspot, scale);
    let elements =
        pointer_element.render_elements::<PointerRenderElement<GlesRenderer>>(gles_renderer, position, scale, 1.0);
    if magnify <= 1.0 + 1e-3 {
        return elements.into_iter().map(GlideRenderElements::Pointer).collect();
    }
    let origin = pointer_location.to_physical(scale).to_i32_round();
    elements
        .into_iter()
        .map(|element| {
            GlideRenderElements::MagnifiedPointer(RescaleRenderElement::from_element(element, origin, magnify))
        })
        .collect()
}

fn dnd_icon_elements(
    gles_renderer: &mut GlesRenderer, icon: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    pointer_location: Point<f64, Logical>, scale: Scale<f64>,
) -> Vec<GlideRenderElements> {
    let position = pointer_location.to_physical(scale).to_i32_round();
    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
        gles_renderer,
        icon,
        position,
        scale,
        1.0,
        Kind::Unspecified,
    )
    .into_iter()
    .map(GlideRenderElements::Surface)
    .collect()
}

impl GlideState {
    pub fn device_added(&mut self) -> anyhow::Result<()> {
        let path = self.backend_data.primary_gpu_path.clone();
        let node = self.backend_data.primary_gpu;

        tracing::info!(?path, ?node, "opening primary gpu");

        let fd = self
            .backend_data
            .session
            .open(&path, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)
            .with_context(|| format!("failed to open {}", path.display()))?;
        let fd = DrmDeviceFd::new(DeviceFd::from(fd));

        let (drm_device, drm_notifier) =
            DrmDevice::new(fd.clone(), true).context("failed to initialize the DRM device")?;
        let gbm_device = GbmDevice::new(fd).context("failed to initialize the GBM device")?;

        self.loop_handle
            .insert_source(drm_notifier, move |event, metadata, state| match event {
                DrmEvent::VBlank(crtc) => state.frame_finish(crtc, metadata),
                DrmEvent::Error(err) => state.handle_drm_error(&err),
            })
            .context("failed to register the DRM event source")?;

        // SAFETY: the GBM device is a live handle the backend keeps for as long as the display exists.
        let egl_display = unsafe { EGLDisplay::new(gbm_device.clone()) }
            .context("failed to create an EGL display for the GBM device")?;
        let egl_context = EGLContext::new(&egl_display).context("failed to create an EGL context")?;
        // SAFETY: the context is fresh and owned by this renderer alone, which only the main thread uses.
        let mut gles_renderer =
            unsafe { GlesRenderer::new(egl_context) }.context("failed to create the GLES renderer")?;

        let dmabuf_formats = gles_renderer.dmabuf_formats();
        let default_dmabuf_feedback = DmabufFeedbackBuilder::new(node.dev_id(), dmabuf_formats.clone())
            .build()
            .context("failed to build the default dmabuf feedback")?;
        let mut dmabuf_state = DmabufState::new();
        let dmabuf_global = dmabuf_state
            .create_global_with_default_feedback::<GlideState>(&self.display_handle, &default_dmabuf_feedback);
        self.backend_data.dmabuf_state = Some((dmabuf_state, dmabuf_global));
        tracing::info!(formats = dmabuf_formats.indexset().len(), "dmabuf global created");

        let allocator = GbmAllocator::new(gbm_device.clone(), GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
        let framebuffer_exporter = GbmFramebufferExporter::new(gbm_device.clone(), node.into());
        let render_formats = gles_renderer.egl_context().dmabuf_render_formats().iter().copied().collect::<Vec<_>>();

        let drm_output_manager = DrmOutputManager::new(
            drm_device,
            allocator,
            framebuffer_exporter,
            Some(gbm_device),
            SUPPORTED_FORMATS.iter().copied(),
            render_formats,
        );

        let import_device = drm_output_manager.device().device_fd().clone();
        let explicit_sync = supports_syncobj_eventfd(&import_device);
        self.backend_data.syncobj_state =
            explicit_sync.then(|| DrmSyncobjState::new::<GlideState>(&self.display_handle, import_device.clone()));
        crate::gpu_log::log_device(&import_device, &mut gles_renderer, explicit_sync, dmabuf_formats.indexset().len());

        self.backend_data.device = Some(DeviceData {
            drm_output_manager,
            drm_scanner: DrmScanner::new(),
            surfaces: HashMap::new(),
            gles_renderer,
            cursor: Cursor::load(),
            cursor_buffers: Vec::new(),
            pointer_element: PointerElement::default(),
            drm_errors: crate::gpu_log::Throttle::default(),
        });

        self.scan_connectors()
    }

    fn handle_drm_error(&mut self, err: &DrmError) {
        if !self.backend_data.session.is_active() || matches!(err, DrmError::DeviceInactive) {
            tracing::debug!(target: "glide::gpu", ?err, "ignoring DRM event error while session is inactive");
            return;
        }
        if let DrmError::Access(access) = err
            && matches!(access.source.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted)
        {
            tracing::debug!(target: "glide::gpu", ?err, "transient DRM event error");
            return;
        }

        let now = std::time::Instant::now();
        let crtcs_to_repaint = {
            let Some(device) = self.backend_data.device.as_mut() else {
                tracing::error!(target: "glide::gpu", ?err, "DRM event error without active device");
                return;
            };
            match device.drm_errors.hit(now) {
                crate::gpu_log::Report::First => {
                    tracing::error!(target: "glide::gpu", ?err, "DRM event error; resetting active outputs");
                }
                crate::gpu_log::Report::Summary(count) => {
                    tracing::error!(target: "glide::gpu", count, ?err, "DRM event errors keep occurring");
                }
                crate::gpu_log::Report::Quiet => {}
            }
            let DeviceData { surfaces, gles_renderer, .. } = device;
            let mut crtcs = Vec::new();
            for (&crtc, surface) in surfaces.iter_mut() {
                if surface.switched_off {
                    continue;
                }
                recover_output_surface(surface, gles_renderer, "drm_event_error");
                crtcs.push(crtc);
            }
            crtcs
        };

        if !self.outputs_blanked {
            for crtc in crtcs_to_repaint {
                self.schedule_repaint_at(crtc, now + FLIP_WAIT);
            }
        }
    }

    fn scan_connectors(&mut self) -> anyhow::Result<()> {
        let events: Vec<_> = {
            let device = self
                .backend_data
                .device
                .as_mut()
                .expect("device_added() always sets backend_data.device before calling this");
            device
                .drm_scanner
                .scan_connectors(device.drm_output_manager.device())
                .context("failed to scan DRM connectors")?
                .into_iter()
                .collect()
        };

        let mut last_error = None;
        let mut initialized = 0usize;
        for event in events {
            if let DrmScanEvent::Connected { connector, crtc: Some(crtc) } = event {
                tracing::info!(?crtc, interface = ?connector.interface(), "connector connected");
                match self.connector_connected(&connector, crtc) {
                    Ok(()) => initialized += 1,
                    Err(err) => {
                        tracing::error!(?err, interface = ?connector.interface(), "failed to initialize connector, skipping it");
                        last_error = Some(err);
                    }
                }
            }
        }

        match last_error {
            Some(err) if initialized == 0 => Err(err.context("no connected output could be initialized")),
            _ => Ok(()),
        }
    }

    fn device_changed(&mut self) {
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };

        let events: Vec<_> = match device.drm_scanner.scan_connectors(device.drm_output_manager.device()) {
            Ok(result) => result.into_iter().collect(),
            Err(err) => {
                tracing::warn!(?err, "failed to rescan DRM connectors");
                return;
            }
        };

        for event in events {
            match event {
                DrmScanEvent::Connected { connector, crtc: Some(crtc) } => {
                    tracing::info!(?crtc, interface = ?connector.interface(), "connector connected");
                    if let Err(err) = self.connector_connected(&connector, crtc) {
                        tracing::error!(?err, "failed to initialize newly connected connector");
                    }
                }
                DrmScanEvent::Disconnected { connector, crtc: Some(crtc) } => {
                    tracing::info!(?crtc, interface = ?connector.interface(), "connector disconnected");
                    self.connector_disconnected(crtc);
                }
                _ => {}
            }
        }
    }

    fn connector_disconnected(&mut self, crtc: crtc::Handle) {
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        let Some(surface) = device.surfaces.remove(&crtc) else {
            return;
        };

        self.space.unmap_output(&surface.output);
        self.screencopy.fail_for(&surface.output);
        if self.session.recording.as_ref().is_some_and(|r| r.output() == &surface.output) {
            self.stop_recording();
        }
        self.stop_screen_shares_for_output(&surface.output);
        if self.session.shot_preview.as_ref().is_some_and(|p| p.output == surface.output) {
            self.session.shot_preview = None;
        }
        {
            let mut map = smithay::desktop::layer_map_for_output(&surface.output);
            let layers: Vec<_> = map.layers().cloned().collect();
            for layer in layers {
                layer.layer_surface().send_close();
                map.unmap_layer(&layer);
            }
        }
        if let Some(lock) = self.session_lock.as_mut() {
            lock.forget_output(&surface.output);
            lock.confirm_if_all_presented(self.space.outputs());
        }

        self.sync_layout_outputs();
        self.reconcile_space();
        self.session.lid_hidden.retain(|panel| panel != &surface.output);
        self.session.mirrors.retain(|mirror| mirror != &surface.output);
        if !self.apply_lid() {
            self.apply_output_configs();
        }

        let Some(global) = surface.global else {
            return;
        };
        let global_for_removal = global.clone();
        self.display_handle.disable_global::<GlideState>(global);
        let _ = self.loop_handle.insert_source(Timer::from_duration(Duration::from_secs(5)), move |_, (), state| {
            state.display_handle.remove_global::<GlideState>(global_for_removal.clone());
            TimeoutAction::Drop
        });
    }

    fn connector_connected(&mut self, connector: &connector::Info, crtc: crtc::Handle) -> anyhow::Result<()> {
        let output_name = format!("{}-{}", connector.interface().as_str(), connector.interface_id());
        let drm_modes = connector.modes().to_vec();
        let (phys_w, phys_h) = connector.size().unwrap_or((0, 0));

        let device = self.backend_data.device.as_ref();
        let info = device.and_then(|device| display_info_for(device.drm_output_manager.device(), connector.handle()));
        let field =
            |read: fn(&Info) -> Option<String>| info.as_ref().and_then(read).unwrap_or_else(|| "Unknown".into());
        let (make, model, serial_number) = (field(Info::make), field(Info::model), field(Info::serial));
        let identity = crate::config::OutputIdentity {
            name: output_name.clone(),
            make: make.clone(),
            model: model.clone(),
            serial: serial_number.clone(),
        };
        let (preferred_id, mode_id) = self.initial_mode(&identity, &drm_modes);
        let drm_mode = *drm_modes
            .get(mode_id)
            .ok_or_else(|| anyhow!("connector {:?} advertises no modes at all", connector.interface()))?;
        let wl_mode = WlMode::from(drm_mode);

        let output = Output::new(
            output_name,
            PhysicalProperties {
                size: (phys_w.cast_signed(), phys_h.cast_signed()).into(),
                subpixel: connector.subpixel().into(),
                make,
                model,
                serial_number,
            },
        );
        advertise_modes(&output, &drm_modes, preferred_id);
        output.change_current_state(Some(wl_mode), None, None, Some((0, 0).into()));

        let device = self
            .backend_data
            .device
            .as_mut()
            .expect("device_added() always sets backend_data.device before calling this");

        let drm_output = device
            .drm_output_manager
            .lock()
            .initialize_output::<_, GlideRenderElements>(
                crtc,
                drm_mode,
                &[connector.handle()],
                &output,
                None,
                &mut device.gles_renderer,
                &DrmOutputRenderElements::default(),
            )
            .map_err(|err| anyhow!("failed to initialize DRM output: {err}"))?;
        let modifiers = drm_output.with_compositor(|compositor| compositor.modifiers().to_vec());
        crate::gpu_log::log_output(&output.name(), drm_output.format(), &modifiers);

        device.surfaces.insert(
            crtc,
            SurfaceData {
                output: output.clone(),
                global: Some(output.create_global::<GlideState>(&self.display_handle)),
                drm_output,
                modes: drm_modes,
                pending_repaint: None,
                redraw_queued: false,
                debt: RedrawDebt { owed: false, settle: true },
                flip_stall: FlipStallTracker::default(),
                switched_off: false,
                wallpaper_buf: None,
                wallpaper_blur_buf: None,
                wallpaper_blur_rgba: None,
                wallpaper_key: None,
                wallpaper_wanted: None,
                wallpaper_old: None,
                cover_ids: CoverIds::default(),
                lock_backdrop: SolidColorBuffer::default(),
                screenshot_flash: SolidColorBuffer::default(),
                power_scrim: SolidColorBuffer::default(),
                blank_scrim: SolidColorBuffer::default(),
                power_blur: None,
                stats: frame_stats_enabled().then(FrameStats::default),
                origin: Origin::Idle,
                frame_clock: FrameClock::default(),
                estimated_vblank: None,
                repaint_deadline: None,
                render_errors: crate::gpu_log::Throttle::default(),
                flip_stalls: crate::gpu_log::Throttle::default(),
                recovery_logs: crate::gpu_log::Throttle::default(),
            },
        );

        self.space.map_output(&output, (0, 0));
        self.sync_layout_outputs();
        self.apply_output_configs();
        self.apply_lid();
        if let Some(pointer) = self.seat.get_pointer()
            && pointer.current_location() == Point::default()
            && let Some(screen) = self.space.outputs().next().and_then(|o| self.space.output_geometry(o))
        {
            pointer.set_location((screen.loc + screen.size.downscale(2).to_point()).to_f64());
        }

        self.loop_handle.insert_idle(move |state| {
            state.paint_night_light();
            state.render_surface(crtc);
        });

        Ok(())
    }

    fn frame_finish(&mut self, crtc: crtc::Handle, metadata: &mut Option<DrmEventMetadata>) {
        let owed = {
            let Some(device) = self.backend_data.device.as_mut() else {
                return;
            };
            device.drm_errors.clear();
            let Some(surface) = device.surfaces.get_mut(&crtc) else {
                return;
            };
            let output = surface.output.clone();
            surface.flip_stall.on_vblank();
            surface.flip_stalls.clear();
            surface.recovery_logs.clear();
            surface.frame_clock.presented(vblank_instant(metadata.as_ref(), &self.clock));
            if let Some(stats) = surface.stats.as_mut() {
                stats.presented(metadata.as_ref().map_or(0, |metadata| metadata.sequence));
            }

            match surface.drm_output.frame_submitted() {
                Ok(user_data) => {
                    if let Some(feedback) = user_data.flatten() {
                        present_feedback(&output, feedback, metadata.as_ref(), &self.clock);
                    }
                }
                Err(err) => {
                    tracing::error!("failed to mark frame submitted: {:?}", err);
                    surface.debt.owed = true;
                }
            }
            if surface.debt.owed {
                surface.origin = Origin::Vblank;
            }

            if let Some(lock) = self.session_lock.as_mut() {
                lock.frame_presented(&output, self.space.outputs());
            }
            surface.debt.owed
        };

        if owed {
            self.render_surface(crtc);
        }
    }

    fn wallpaper_composed(&mut self, crtc: crtc::Handle, composed: Composed) {
        let surface = self.backend_data.device.as_mut().and_then(|device| device.surfaces.get_mut(&crtc));
        let Some(surface) = surface.filter(|surface| surface.wallpaper_wanted == Some(composed.key)) else {
            return;
        };
        surface.show_wallpaper(composed);
        let output = surface.output.clone();
        self.queue_redraw_output(&output);
    }

    #[must_use]
    pub fn wallpaper_fading(&self) -> bool {
        self.backend_data
            .device
            .as_ref()
            .is_some_and(|device| device.surfaces.values().any(|surface| surface.wallpaper_old.is_some()))
    }

    #[must_use]
    pub fn gamma_size(&self, output: &Output) -> Option<u32> {
        use smithay::reexports::drm::control::Device as ControlDevice;
        let device = self.backend_data.device.as_ref()?;
        let crtc = self.crtc_for_output(output)?;
        let info = device.drm_output_manager.device().get_crtc(crtc).ok()?;
        Some(info.gamma_length())
    }

    fn crtc_for_output(&self, output: &Output) -> Option<crtc::Handle> {
        let device = self.backend_data.device.as_ref()?;
        device.surfaces.iter().find(|(_, surface)| &surface.output == output).map(|(crtc, _)| *crtc)
    }

    pub fn apply_gamma(&mut self, output: &Output, ramp: &[u16]) -> bool {
        use smithay::reexports::drm::control::Device as ControlDevice;
        let Some(crtc) = self.crtc_for_output(output) else {
            return false;
        };
        let Some(device) = self.backend_data.device.as_mut() else {
            return false;
        };
        let size = ramp.len() / 3;
        let (red, rest) = ramp.split_at(size);
        let (green, blue) = rest.split_at(size);
        let started = std::time::Instant::now();
        let result = device.drm_output_manager.device().set_gamma(crtc, red, green, blue);
        if let Some(stats) = device.surfaces.get_mut(&crtc).and_then(|surface| surface.stats.as_mut()) {
            let now = std::time::Instant::now();
            stats.gamma(now - started, now);
        }
        match result {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(?err, "failed to set the gamma ramp");
                false
            }
        }
    }

    pub fn reset_gamma(&mut self, output: &Output) {
        let Some(size) = self.gamma_size(output).map(|size| size as usize) else {
            return;
        };
        if size < 2 {
            return;
        }
        let mut ramp = vec![0u16; size * 3];
        for index in 0..size {
            let value = ((index as f64 / (size as f64 - 1.0)) * f64::from(u16::MAX)).round() as u16;
            ramp[index] = value;
            ramp[size + index] = value;
            ramp[size * 2 + index] = value;
        }
        self.apply_gamma(output, &ramp);
    }

    fn initial_mode(
        &self, identity: &crate::config::OutputIdentity, modes: &[smithay::reexports::drm::control::Mode],
    ) -> (usize, usize) {
        let preferred = modes.iter().position(|mode| mode.mode_type().contains(ModeTypeFlags::PREFERRED)).unwrap_or(0);
        let chosen = crate::config::output_config(&self.output_configs, identity)
            .and_then(crate::config::OutputConfig::mode_spec)
            .and_then(|spec| spec.pick(&mode_candidates(modes)))
            .unwrap_or(preferred);
        (preferred, chosen)
    }

    pub fn apply_output_modes(&mut self) {
        let configs = self.output_configs.clone();
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        let mut switched = Vec::new();
        for (crtc, surface) in &mut device.surfaces {
            if self.space.output_geometry(&surface.output).is_none() {
                continue;
            }
            let identity = crate::config::OutputIdentity::of(&surface.output);
            let candidates = mode_candidates(&surface.modes);
            let wanted = crate::config::output_config(&configs, &identity)
                .and_then(crate::config::OutputConfig::mode_spec)
                .and_then(|spec| spec.pick(&candidates))
                .or_else(|| candidates.iter().position(|mode| mode.3));
            let Some(drm_mode) = wanted.and_then(|index| surface.modes.get(index).copied()) else {
                continue;
            };
            if surface.output.current_mode() == Some(WlMode::from(drm_mode)) {
                continue;
            }
            if switch_mode(surface, &mut device.gles_renderer, drm_mode) {
                switched.push(*crtc);
            }
        }
        for crtc in switched {
            self.loop_handle.insert_idle(move |state| state.render_surface(crtc));
        }
    }

    pub fn set_output_mode(&mut self, output: &Output, mode: WlMode) -> bool {
        let Some(device) = self.backend_data.device.as_mut() else {
            return false;
        };
        let Some((&crtc, surface)) = device.surfaces.iter_mut().find(|(_, surface)| &surface.output == output) else {
            return false;
        };
        if surface.output.current_mode() == Some(mode) {
            return true;
        }
        let Some(drm_mode) = surface.modes.iter().copied().find(|candidate| WlMode::from(*candidate) == mode) else {
            return false;
        };
        if !switch_mode(surface, &mut device.gles_renderer, drm_mode) {
            return false;
        }
        self.loop_handle.insert_idle(move |state| state.render_surface(crtc));
        true
    }

    pub fn reload_cursor_theme(&mut self) {
        if let Some(device) = self.backend_data.device.as_mut() {
            device.cursor = Cursor::load();
            device.cursor_buffers.clear();
        }
        self.queue_redraw();
    }

    #[must_use]
    pub fn connected_outputs(&self) -> Vec<Output> {
        self.backend_data
            .device
            .as_ref()
            .map(|device| device.surfaces.values().map(|surface| surface.output.clone()).collect())
            .unwrap_or_default()
    }

    pub fn set_outputs_blanked(&mut self, blanked: bool) {
        if self.outputs_blanked == blanked {
            return;
        }
        self.outputs_blanked = blanked;
        if blanked {
            self.stop_face_unlock(true);
        }
        self.protocols.wlr_output_power_state.broadcast_mode(blanked);

        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        if blanked {
            for surface in device.surfaces.values_mut() {
                if let Err(err) =
                    surface.drm_output.with_compositor(smithay::backend::drm::compositor::DrmCompositor::clear)
                {
                    tracing::error!(?err, "failed to blank an output");
                }
                for token in [surface.pending_repaint.take(), surface.estimated_vblank.take()].into_iter().flatten() {
                    self.loop_handle.remove(token);
                }
                surface.redraw_queued = false;
                surface.flip_stall.reset();
            }
        } else {
            let crtcs: Vec<crtc::Handle> = device.surfaces.keys().copied().collect();
            for surface in device.surfaces.values_mut() {
                surface.debt.settle = true;
            }
            self.resume_clock();
            for crtc in crtcs {
                self.render_surface(crtc);
            }
        }
    }

    pub fn queue_redraw(&mut self) {
        self.queue_passes(|_| true, true);
    }

    pub fn queue_redraw_output(&mut self, output: &Output) {
        let mirrors = self.mirrors_of(output);
        self.queue_passes(|shown| shown == output || mirrors.contains(shown), true);
    }

    pub fn queue_content_redraw(&mut self, output: &Output) {
        let mirrors = self.mirrors_of(output);
        self.queue_passes(|shown| shown == output || mirrors.contains(shown), false);
    }

    fn mirrors_of(&self, output: &Output) -> Vec<Output> {
        if self.space.outputs().next() == Some(output) { self.session.mirrors.clone() } else { Vec::new() }
    }

    fn queue_passes(&mut self, wanted: impl Fn(&Output) -> bool, settle: bool) {
        if self.outputs_blanked {
            return;
        }
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        for (&crtc, surface) in device.surfaces.iter_mut().filter(|(_, surface)| wanted(&surface.output)) {
            surface.debt.settle |= settle;
            if !std::mem::replace(&mut surface.redraw_queued, true) {
                self.loop_handle.insert_idle(move |state| state.render_surface(crtc));
            }
        }
    }

    fn enter_frame_pass(&mut self, crtc: crtc::Handle) -> Option<glide_ui::clock::FramePass> {
        let surface = self.backend_data.device.as_mut()?.surfaces.get_mut(&crtc)?;
        if let Some(mode) = surface.output.current_mode() {
            surface.frame_clock.set_refresh(mode.refresh);
        }
        Some(glide_ui::clock::FramePass::enter(surface.frame_clock.target(std::time::Instant::now())))
    }

    fn begin_pass(&mut self, crtc: crtc::Handle) -> Option<Origin> {
        let DeviceData { surfaces, gles_renderer, .. } = self.backend_data.device.as_mut()?;
        let surface = surfaces.get_mut(&crtc)?;
        if let Some(token) = surface.pending_repaint.take() {
            self.loop_handle.remove(token);
        }

        let source = std::mem::replace(&mut surface.origin, Origin::Idle);
        surface.debt.owed = true;
        let now = std::time::Instant::now();
        match surface.flip_stall.check(now) {
            FlipGuardAction::Ready => {}
            FlipGuardAction::Wait => {
                surface.redraw_queued = false;
                if let Some(stats) = surface.stats.as_mut() {
                    stats.flip_blocked();
                }
                return None;
            }
            FlipGuardAction::TimedOut { consecutive, waited } => {
                surface.redraw_queued = false;
                match surface.flip_stalls.hit(now) {
                    crate::gpu_log::Report::First => tracing::warn!(
                        target: "glide::gpu",
                        output = %surface.output.name(),
                        consecutive,
                        ?waited,
                        "no page-flip event within the flip wait; deferring render"
                    ),
                    crate::gpu_log::Report::Summary(count) => tracing::warn!(
                        target: "glide::gpu",
                        output = %surface.output.name(),
                        count,
                        consecutive,
                        ?waited,
                        "page flips keep timing out"
                    ),
                    crate::gpu_log::Report::Quiet => {}
                }
                if let Some(stats) = surface.stats.as_mut() {
                    stats.flip_blocked();
                }
                self.schedule_repaint_at(crtc, now + FLIP_WAIT);
                return None;
            }
            FlipGuardAction::Recover { consecutive, waited } => {
                match surface.recovery_logs.hit(now) {
                    crate::gpu_log::Report::First => tracing::error!(
                        target: "glide::gpu",
                        output = %surface.output.name(),
                        ?crtc,
                        consecutive,
                        ?waited,
                        "page-flip stalled past threshold; resetting DRM output state"
                    ),
                    crate::gpu_log::Report::Summary(count) => tracing::error!(
                        target: "glide::gpu",
                        output = %surface.output.name(),
                        ?crtc,
                        count,
                        consecutive,
                        ?waited,
                        "DRM output keeps stalling and resetting"
                    ),
                    crate::gpu_log::Report::Quiet => {}
                }
                recover_output_surface(surface, gles_renderer, "flip_stall");
            }
        }
        surface.debt.owed = false;
        Some(source)
    }

    #[profiling::function]
    fn render_surface(&mut self, crtc: crtc::Handle) {
        if !self.backend_data.session.is_active() || self.outputs_blanked {
            return;
        }
        let Some(source) = self.begin_pass(crtc) else {
            return;
        };
        let _pass = self.enter_frame_pass(crtc);
        let surface_output = self
            .backend_data
            .device
            .as_ref()
            .and_then(|device| device.surfaces.get(&crtc))
            .map(|surface| surface.output.clone());
        if let Some(output) = &surface_output {
            self.tick_smooth_wheel_on(output);
            self.tick_momentum_on(output);
        }
        self.place_settling_workspace_swipe();

        self.reset_dead_cursor_surface();
        self.sync_topbar_home();

        let blank_alpha = self.blank_fade_alpha();
        let pointer_location = self.seat.get_pointer().map(|pointer| pointer.current_location()).unwrap_or_default();
        let cursor_status = self.cursor_status.clone();
        let elapsed = glide_ui::clock::since(self.start_time);
        let dock_area = self.dock_area();
        let launcher_area = self.launcher_area();
        let fullscreen_center = self.focused_fullscreen_center();
        let topbar_popup_open = self.topbar.has_open_popup();
        let dock_suppressed = self.dock_suppressed();
        let overview_apps = self.overview_apps();
        let strangers = surface_output.as_ref().map(|output| self.sliding_strangers(output)).unwrap_or_default();
        let shown_in_shares = surface_output.as_ref().map(|output| self.shown_in_shares(output));
        let stage_cast = surface_output.as_ref().and_then(|output| self.stage_cast(output));

        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        let DeviceData { surfaces, gles_renderer, cursor, cursor_buffers, pointer_element, .. } = device;
        let walls = if stage_cast.is_some() { stage_walls(surfaces.values(), &self.space) } else { HashMap::new() };
        let Some(surface) = surfaces.get_mut(&crtc) else {
            return;
        };
        surface.redraw_queued = false;
        let started = std::time::Instant::now();
        let late = match source {
            Origin::Vblank => surface.frame_clock.last_vblank().map(|at| started.saturating_duration_since(at)),
            Origin::Timer | Origin::Estimated => {
                surface.repaint_deadline.take().map(|at| started.saturating_duration_since(at))
            }
            Origin::Idle => None,
        };

        let target = surface.output.clone();
        let mirroring = self.session.mirrors.contains(&target);
        let output = if mirroring {
            self.space.outputs().next().cloned().unwrap_or_else(|| target.clone())
        } else {
            target.clone()
        };
        if self.space.output_geometry(&output).is_none() {
            if !surface.switched_off {
                if let Err(err) =
                    surface.drm_output.with_compositor(smithay::backend::drm::compositor::DrmCompositor::clear)
                {
                    tracing::warn!(output = %output.name(), ?err, "failed to switch off a disabled output");
                }
                self.screencopy.fail_for(&output);
                surface.switched_off = true;
                self.loop_handle.insert_idle(move |state| {
                    if state.session.recording.as_ref().is_some_and(|recording| recording.output() == &output) {
                        state.stop_recording();
                    }
                    state.stop_screen_shares_for_output(&output);
                });
            }
            return;
        }
        surface.switched_off = false;
        let fractional = output.current_scale().fractional_scale();
        let integer_scale = output.current_scale().integer_scale();
        let scale = Scale::from(fractional);
        let painter = crate::paint::current();

        let icon = match &cursor_status {
            CursorImageStatus::Named(icon) => *icon,
            _ => CursorIcon::Default,
        };
        let magnify = self.session.find_cursor.scale(glide_ui::clock::now());
        let magnified = magnify > 1.0 + 1e-3;
        let (cursor_buffer, named, cursor_view) = if magnified {
            let (buffer, hotspot, view) =
                resolve_magnified_cursor(cursor, cursor_buffers, icon, integer_scale.cast_unsigned(), elapsed);
            (buffer, hotspot, Some(view))
        } else {
            let (buffer, hotspot) =
                resolve_cursor_buffer(cursor, cursor_buffers, icon, integer_scale.cast_unsigned(), elapsed);
            (buffer, hotspot, None)
        };
        let cursor_hotspot = cursor_hotspot(&cursor_status, named);
        pointer_element.set_buffer(cursor_buffer, cursor_view);
        pointer_element.set_kind(if magnified { Kind::Unspecified } else { Kind::Cursor });
        pointer_element.set_status(cursor_status);

        let transform = output.current_transform();
        let panel_mode = output.current_mode().map_or((1920, 1080), |m| (m.size.w, m.size.h));
        let output_mode = super::screenshot::upright_size(panel_mode, transform);
        let (phys_w, phys_h) = output_mode;
        let wallpaper_fit = self.wallpaper_fit;
        let picture = self.session.wallpapers.on(&output.name());
        let wallpaper_key = (phys_w, phys_h, wallpaper_fit, picture.generation, fractional.to_bits());
        if surface.wallpaper_key == Some(wallpaper_key) {
            surface.wallpaper_wanted = None;
        } else if !same_screen(surface.wallpaper_key, wallpaper_key)
            || (surface.wallpaper_wanted.replace(wallpaper_key) != Some(wallpaper_key)
                && !compose_wallpaper_later(&self.loop_handle, crtc, picture.clone(), wallpaper_key))
        {
            surface.show_wallpaper(compose_wallpaper(&picture, wallpaper_key));
        }

        let logical_size =
            ((f64::from(phys_w) / fractional).round() as i32, (f64::from(phys_h) / fractional).round() as i32);
        let output_geometry =
            self.space.output_geometry(&output).unwrap_or_else(|| Rectangle::from_size(logical_size.into()));
        let primary = self.space.outputs().next() == Some(&output);
        if primary
            && self.greeter.as_ref().is_none_or(crate::greeter::GreeterUi::is_lock)
            && let Some((width, height, fit, generation, _)) = surface.wallpaper_key
        {
            let blurred = self.session.config.general.blur_lock_background;
            let size = if blurred { blurred_size((width, height)) } else { (width, height) };
            let left = crate::wallpapers::Left { generation, fit, size, ground: self.background_color.0, blurred };
            self.session.wallpapers.leave_for_login(left, || {
                if blurred {
                    return surface.wallpaper_blur_rgba.clone();
                }
                surface.wallpaper_buf.as_ref().map(|buffer| std::sync::Arc::new(pixels_of(buffer)))
            });
        }
        let origin = output_geometry.loc.to_f64().to_physical(scale).to_i32_round::<i32>();
        let shell_offset = Point::<i32, smithay::utils::Physical>::from((-origin.x, -origin.y));
        let popup_here = topbar_popup_open && self.topbar.is_home(output_geometry);
        let staged = stage_cast.is_some();
        let topbar_hidden = !popup_here && !staged && fullscreen_center.is_some_and(|c| output_geometry.contains(c));
        let dock_hidden_here = !primary || dock_suppressed;

        let backdrop_t = self
            .overview
            .as_ref()
            .filter(|overview| overview.place().output == output_geometry)
            .map_or(0.0, crate::overview::OverviewUi::backdrop_progress);

        let unlocking = self.greeter.as_ref().is_some_and(|greeter| greeter.is_lock() && greeter.is_translucent());
        let mut elements = Vec::new();
        let mut blur_patches: Vec<Rectangle<i32, Logical>> = Vec::new();
        if let Some(greeter) = self.greeter.as_mut().filter(|_| !unlocking) {
            let area = Rectangle::new(output_geometry.loc, logical_size.into());
            let drawn = greeter.render(gles_renderer, &painter, area, scale, integer_scale, primary);
            elements.extend(drawn.into_iter().map(GlideRenderElements::Memory));
            let (sharp_old, sharp) = if greeter.is_lock() {
                let sharp = !self.session.config.general.blur_lock_background;
                (sharp, sharp)
            } else {
                (surface.wallpaper_old.as_ref().is_some_and(|old| old.sharp_login), surface.sharp_login())
            };
            elements.extend(surface.leaving_cover(gles_renderer, sharp_old, output_mode, logical_size));
            elements.extend(surface.cover(gles_renderer, sharp, 1.0, output_mode, logical_size));
        } else if let Some(lock) = self.session_lock.as_ref() {
            if let Some(surface) = lock.surfaces.get(&output) {
                elements.extend(
                    smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                        gles_renderer,
                        surface.wl_surface(),
                        (0, 0),
                        scale,
                        1.0,
                        Kind::Unspecified,
                    )
                    .into_iter()
                    .map(GlideRenderElements::Surface),
                );
            }
            surface.lock_backdrop.update((logical_size.0, logical_size.1), [0.0, 0.0, 0.0, 1.0]);
            elements.push(GlideRenderElements::LockBackdrop(SolidColorRenderElement::from_buffer(
                &surface.lock_backdrop,
                (0, 0),
                scale,
                1.0,
                Kind::Unspecified,
            )));
        } else if let Some(overview) =
            self.overview.as_mut().filter(|overview| overview.place().output == output_geometry)
        {
            profiling::scope!("overview");
            let window_map = &self.window_map;
            elements.extend(overview_elements(
                gles_renderer,
                overview,
                &mut self.launcher_icons,
                scale,
                &output,
                output_geometry,
                crate::overview::Wallpaper {
                    fit: wallpaper_fit,
                    generation: picture.generation,
                    draw: &|buf: &mut [u8], w, h, fit| picture.draw(buf, w, h, fit),
                },
                (
                    |id| {
                        window_map.get(&id).map(|window| crate::overview::TileInfo {
                            title: window.display_name(),
                            app: overview_apps.get(&id).cloned(),
                        })
                    },
                    |id| window_map.get(&id),
                ),
            ));
        } else {
            let Some(space_elements) = build_render_elements(gles_renderer, &self.space, &output, &strangers) else {
                return;
            };
            elements.extend(space_elements);
            blur_patches = crate::background_effect::blur_rects(&self.space, output_geometry);
            if let Some(preview) = self.snap_preview.as_mut()
                && output_geometry.overlaps(preview.rect)
            {
                use smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement;
                let (appearance, accent) = self.shell_palette;
                let tokens = glide_theme::Tokens::new(appearance, accent);
                let shown = preview.shown();
                let position = (shown.loc - output_geometry.loc).to_f64().to_physical(scale);
                let alpha = preview.alpha();
                if let Some(buffer) = preview.buffer(tokens.acc_soft, tokens.acc_bg, integer_scale)
                    && let Ok(element) = MemoryRenderBufferRenderElement::from_buffer(
                        gles_renderer,
                        position,
                        buffer,
                        Some(alpha),
                        None,
                        Some(shown.size),
                        Kind::Unspecified,
                    )
                {
                    let index = below_windows_index(&elements);
                    elements.insert(index, GlideRenderElements::Memory(element));
                }
            }
        }

        let locked = self.session_lock.is_some() || (self.greeter.is_some() && !unlocking);
        if self.snapshots.is_animating() && !locked {
            let snapshots = self.snapshots.render_elements(gles_renderer, scale, output_geometry);
            let index = above_windows_index(&elements);
            elements.splice(index..index, snapshots.into_iter().map(GlideRenderElements::Snapshot));
        }
        let launcher_openness = self.launcher.as_ref().map_or(0.0, crate::launcher::Launcher::backdrop_openness);
        if let Some(launcher) = self.launcher.as_mut().filter(|_| !locked && primary) {
            profiling::scope!("launcher");
            let grid = crate::launcher::render(
                launcher,
                gles_renderer,
                &mut self.launcher_icons,
                &painter,
                &self.launcher_theme,
                launcher_area,
                scale,
                integer_scale,
            );
            let mut ordered: Vec<GlideRenderElements> = grid
                .into_iter()
                .map(|element| GlideRenderElements::RelocatedLauncher(relocate(element, shell_offset)))
                .collect();
            let alpha = launcher.backdrop_blur_alpha(self.launcher_theme.background.0[3]);
            if let Some(buffer) = surface.wallpaper_blur_buf.as_ref().filter(|_| alpha > 0.0) {
                ordered.extend(backdrop_element(gles_renderer, buffer, alpha, output_mode, logical_size));
            }
            prepend(&mut elements, ordered);
        }

        let blur_pixels = surface.wallpaper_blur_rgba.clone();
        let backdrop_size = blurred_size(output_mode);
        let dock_backdrop =
            blur_pixels.as_ref().zip(surface.wallpaper_key).map(|(pixels, key)| crate::dock::Backdrop {
                pixels: pixels.as_slice(),
                width: backdrop_size.0,
                height: backdrop_size.1,
                fractional_scale: fractional / f64::from(BLUR_SHRINK),
                generation: key.3,
            });
        let dock_hidden = backdrop_t.max(launcher_openness).max(self.dock.autohide_level()).clamp(0.0, 1.0);
        let dock = if locked || dock_hidden_here {
            Vec::new()
        } else {
            profiling::scope!("dock");
            crate::dock::render(
                &mut self.dock,
                gles_renderer,
                &painter,
                dock_area,
                scale,
                integer_scale,
                dock_hidden,
                dock_backdrop.as_ref(),
            )
        };
        prepend(
            &mut elements,
            dock.into_iter().map(|element| GlideRenderElements::RelocatedMemory(relocate(element, shell_offset))),
        );
        if !locked && !dock_hidden_here && dock_hidden <= 0.0 {
            let mut group = Vec::new();
            if let Some((preview, theme, layout, revision)) = self.dock.preview_parts(dock_area) {
                let drawn = crate::dock_preview::render(
                    preview,
                    gles_renderer,
                    &painter,
                    theme,
                    &layout,
                    (scale, integer_scale, revision),
                );
                let memory = |element| GlideRenderElements::RelocatedMemory(relocate(element, shell_offset));
                group.extend(drawn.top.into_iter().map(memory));
                for live in drawn.live {
                    let id = glide_layout::WindowId::from_u64(live.id);
                    let (Some(window), Some(state)) = (self.window_map.get(&id), self.layout.window_state(id)) else {
                        continue;
                    };
                    let frame = state.frame_geometry().size;
                    group.extend(dock_thumbnail(
                        gles_renderer,
                        window,
                        (frame.width, live),
                        scale,
                        output_geometry.loc,
                    ));
                }
                group.extend(drawn.base.into_iter().map(memory));
            }
            prepend(&mut elements, group);
        }

        let output_rect = Rectangle::from_size(logical_size.into());
        let topbar_home = self.topbar.is_home(output_geometry);
        let slid = self.topbar.slide_away(output_geometry, topbar_hidden);
        let sliding = slid > 0.0 && slid < 1.0;
        let mut stage_title = None;
        if let Some((left_out, running, names_app)) = stage_cast.as_ref().filter(|_| !locked)
            && let Some(open) = self.session.share_picker.as_mut()
        {
            profiling::scope!("share stage");
            let tokens = glide_theme::Tokens::new(self.shell_palette.0, self.shell_palette.1);
            let look = glide_share::render::Look {
                painter: &painter,
                tokens: &tokens,
                icons: &mut self.launcher_icons,
                theme: self.launcher_theme.revision(),
                scale: integer_scale,
            };
            if let Some(scene) = glide_share::render::scene(&mut open.cache, &open.picker, look, output_rect.size) {
                let dock = (!dock_suppressed).then(|| self.dock.for_viewers(open.dock.take(), running));
                open.dock = dock;
                let layout = &self.layout;
                let frame =
                    |id| layout.window_state(id).map(|state| crate::state::logical_rect(state.frame_geometry()));
                let mut stage = super::stage::Stage {
                    renderer: gles_renderer,
                    set: super::stage::Set {
                        windows: &self.window_map,
                        frame: &frame,
                        left_out,
                        hidden: open.picker.hidden(),
                        screens: open.picker.screens(),
                        walls: &walls,
                    },
                    shell: super::stage::Shell {
                        topbar: &mut self.topbar,
                        dock: open.dock.as_mut().map(|dock| (dock, dock_area)),
                        icons: &mut self.dock.icons,
                        painter: &painter,
                        names_app: *names_app,
                    },
                    scale,
                    output_scale: integer_scale,
                };
                let mut ordered: Vec<_> =
                    stage.compose(scene.layers).into_iter().map(GlideRenderElements::Stage).collect();
                stage_title = scene.title.map(|title| stage.compose(vec![title]));
                let [r, g, b, a] = scene.glass.0;
                open.glass.update(logical_size, [r * a, g * a, b * a, a]);
                ordered.push(GlideRenderElements::LockBackdrop(SolidColorRenderElement::from_buffer(
                    &open.glass,
                    (0, 0),
                    scale,
                    1.0,
                    Kind::Unspecified,
                )));
                if let Some(buffer) = surface.wallpaper_blur_buf.as_ref() {
                    ordered.extend(backdrop_element(gles_renderer, buffer, scene.wall, output_mode, logical_size));
                }
                prepend(&mut elements, ordered);
            }
        }

        let mut shared_bar = None;
        if !locked && (sliding || !topbar_hidden || (topbar_home && self.topbar.floats())) {
            profiling::scope!("topbar");
            let topbar = crate::topbar::render(
                &mut self.topbar,
                gles_renderer,
                &painter,
                &mut self.dock.icons,
                output_geometry,
                scale,
                integer_scale,
                (dock_backdrop.as_ref(), topbar_hidden && !sliding),
            );
            let named = stage_title.is_none();
            let (topbar, parts): (Vec<_>, Vec<_>) = topbar
                .into_iter()
                .zip(self.topbar.parts().to_vec())
                .filter(|(_, part)| part.shown(named, true))
                .unzip();
            let rise = if sliding { (f64::from(crate::topbar::HEIGHT) * slid * scale.y).round() as i32 } else { 0 };
            let offset = shell_offset + Point::<i32, smithay::utils::Physical>::from((0, -rise));
            let before = elements.len();
            prepend(
                &mut elements,
                topbar.into_iter().map(|element| GlideRenderElements::RelocatedMemory(relocate(element, offset))),
            );
            shared_bar = Some((before, elements.len(), parts));
        }
        prepend(&mut elements, stage_title.into_iter().flatten().map(GlideRenderElements::Stage));

        if let Some(switcher) = self.switcher.as_mut().filter(|_| !locked && primary) {
            profiling::scope!("switcher");
            let panel = crate::switcher::render(
                switcher,
                gles_renderer,
                &mut self.launcher_icons,
                &painter,
                &self.launcher_theme,
                launcher_area,
                scale,
                integer_scale,
                dock_backdrop.as_ref(),
            );
            prepend(
                &mut elements,
                panel
                    .into_iter()
                    .map(|element| GlideRenderElements::RelocatedSwitcher(relocate(element, shell_offset))),
            );
        }

        if let Some(dialog) = self.power_dialog.as_mut().filter(|_| !locked) {
            let openness = dialog.openness();
            let tokens = glide_theme::Tokens::new(glide_theme::Appearance::Dark, self.shell_palette.1);
            let content = crate::power_dialog::render(
                dialog,
                gles_renderer,
                &mut self.launcher_icons,
                &painter,
                self.launcher_theme.revision(),
                &crate::power_dialog::Palette::from_tokens(&tokens),
                output_rect,
                scale,
                integer_scale,
            );
            if openness > 0.0 {
                let mut ordered: Vec<GlideRenderElements> =
                    content.into_iter().map(GlideRenderElements::Switcher).collect();
                let alpha = openness.clamp(0.0, 1.0) as f32;
                surface.power_scrim.update(logical_size, crate::power_dialog::scrim_color());
                ordered.push(GlideRenderElements::LockBackdrop(SolidColorRenderElement::from_buffer(
                    &surface.power_scrim,
                    (0, 0),
                    scale,
                    alpha,
                    Kind::Unspecified,
                )));
                if surface.power_blur.as_ref().is_none_or(|(key, _)| Some(*key) != surface.wallpaper_key) {
                    surface.power_blur =
                        surface.wallpaper_key.zip(surface.wallpaper_blur_rgba.as_ref()).map(|(key, pixels)| {
                            let buffer = MemoryRenderBuffer::from_slice(
                                pixels,
                                Fourcc::Argb8888,
                                blurred_size(output_mode),
                                1,
                                Transform::Normal,
                                None,
                            );
                            (key, buffer)
                        });
                }
                if let Some((_, buffer)) = surface.power_blur.as_ref() {
                    ordered.extend(backdrop_element(gles_renderer, buffer, alpha, output_mode, logical_size));
                }
                prepend(&mut elements, ordered);
            }
        } else {
            surface.power_blur = None;
        }

        if let Some(session) = self.session.shot.as_mut().filter(|session| session.shows_on(&output)) {
            let tokens = glide_theme::Tokens::new(self.shell_palette.0, self.shell_palette.1);
            let palette = crate::shot::render::Palette::from_tokens(&tokens);
            session.refresh_sprites(&painter);
            let mut cache = std::mem::take(&mut session.cache);
            let pieces = session.scene().map_or_else(Vec::new, |scene| {
                crate::shot::render::render(
                    &mut cache,
                    &scene,
                    gles_renderer,
                    &painter,
                    &palette,
                    self.launcher_theme.revision(),
                    integer_scale,
                )
            });
            session.cache = cache;
            let overlay: Vec<GlideRenderElements> = pieces
                .into_iter()
                .map(|piece| match piece {
                    crate::shot::render::Piece::Memory(element) => GlideRenderElements::Memory(element),
                    crate::shot::render::Piece::Solid(element) => GlideRenderElements::LockBackdrop(element),
                })
                .collect();
            prepend(&mut elements, overlay);
        }

        if let Some(preview) = self.session.shot_preview.as_mut().filter(|p| p.output == output) {
            let tokens = glide_theme::Tokens::new(self.shell_palette.0, self.shell_palette.1);
            let palette = crate::shot::render::Palette::from_tokens(&tokens);
            let work_area = output_rect.to_f64();
            let mut cache = std::mem::take(&mut preview.cache);
            let pieces = crate::shot::preview::render_preview(
                &mut cache,
                &preview.model,
                gles_renderer,
                &painter,
                &palette,
                work_area,
                fractional,
                self.launcher_theme.revision(),
                integer_scale,
            );
            preview.cache = cache;
            let overlay: Vec<GlideRenderElements> = pieces
                .into_iter()
                .map(|piece| match piece {
                    crate::shot::render::Piece::Memory(element) => GlideRenderElements::Memory(element),
                    crate::shot::render::Piece::Solid(element) => GlideRenderElements::LockBackdrop(element),
                })
                .collect();
            prepend(&mut elements, overlay);
        }

        let now = glide_ui::clock::now();
        let osd_alpha = self.session.osd.alpha(now);
        if osd_alpha > 0.0 && primary {
            let tokens = glide_theme::Tokens::new(self.shell_palette.0, self.shell_palette.1);
            let area = crate::osd::Osd::rect(output_rect);
            let mut location = area.loc.to_f64();
            location.y += self.session.osd.offset_y(now);
            if let Some(buffer) = self.session.osd.buffer(&painter, &mut self.launcher_icons, &tokens, integer_scale)
                && let Ok(element) =
                    smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement::from_buffer(
                        gles_renderer,
                        location.to_physical(scale),
                        buffer,
                        Some(osd_alpha),
                        None,
                        None,
                        Kind::Unspecified,
                    )
            {
                prepend(&mut elements, std::iter::once(GlideRenderElements::Memory(element)));
            }
        }
        if primary && self.session.osd.layout.alpha(now) > 0.0 {
            let tokens = glide_theme::Tokens::new(self.shell_palette.0, self.shell_palette.1);
            let pieces = self.session.osd.layout.pieces(output_rect, &painter, &tokens, integer_scale, now);
            let layout: Vec<GlideRenderElements> = pieces
                .into_iter()
                .filter_map(|piece| {
                    smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement::from_buffer(
                        gles_renderer,
                        piece.at.to_physical(scale),
                        &piece.buffer,
                        Some(piece.alpha),
                        piece.src,
                        piece.size,
                        Kind::Unspecified,
                    )
                    .ok()
                    .map(GlideRenderElements::Memory)
                })
                .collect();
            prepend(&mut elements, layout);
        }

        let local_pointer = pointer_on_output(pointer_location, output_geometry);
        if !locked
            && self.greeter.is_none()
            && let Some(((x, y), at, presenter_output)) = self.session.presenter.as_ref()
            && *presenter_output == output
            && at.elapsed() < std::time::Duration::from_millis(500)
        {
            let center = ((*x * f64::from(logical_size.0)) as i32, (*y * f64::from(logical_size.1)) as i32);
            let spans = [(2, 0, 8, 1), (1, 1, 10, 1), (0, 2, 12, 8), (1, 10, 10, 1), (2, 11, 8, 1)];
            let dot =
                stable_ids(&mut surface.cover_ids.dot, spans.len()).zip(spans).map(|(id, (x, y, width, height))| {
                    let rect = Rectangle::<i32, Logical>::new(
                        (center.0 + x - 6, center.1 + y - 6).into(),
                        (width, height).into(),
                    );
                    GlideRenderElements::LockBackdrop(SolidColorRenderElement::new(
                        id,
                        rect.to_f64().to_physical(scale).to_i32_round(),
                        smithay::backend::renderer::utils::CommitCounter::default(),
                        [1.0, 0.0, 0.0, 1.0],
                        Kind::Unspecified,
                    ))
                });
            prepend(&mut elements, dot);
        }
        let magnified_pointer =
            if magnified { pointer_within(pointer_location, output_geometry, magnify) } else { None };
        let mut ordered = magnified_pointer.or(local_pointer).map_or_else(Vec::new, |local| {
            cursor_elements(gles_renderer, pointer_element, local, cursor_hotspot, scale, magnify)
        });
        let mut cursor_count = ordered.len();
        let icon_at = self.drag.touch_at.map_or(local_pointer, |at| pointer_on_output(at, output_geometry));
        if let Some(icon) = self.drag.icon.as_ref().filter(|icon| IsAlive::alive(*icon))
            && let Some(local) = icon_at
        {
            let corner = local + self.drag.icon_offset().to_f64();
            ordered.extend(dnd_icon_elements(gles_renderer, icon, corner, scale));
        }
        prepend(&mut elements, ordered);

        if let Some(greeter) = self.greeter.as_mut().filter(|_| unlocking) {
            let area = Rectangle::new(output_geometry.loc, logical_size.into());
            let drawn = greeter.render(gles_renderer, &painter, area, scale, integer_scale, primary);
            let mut cover: Vec<GlideRenderElements> = drawn.into_iter().map(GlideRenderElements::Memory).collect();
            let sharp = !self.session.config.general.blur_lock_background;
            let alpha = greeter.cover_alpha() as f32;
            cover.extend(surface.cover(gles_renderer, sharp, alpha, output_mode, logical_size));
            elements.splice(cursor_count..cursor_count, cover);
        }

        if let Some(handoff) = self.handoff.as_mut() {
            let drawn = handoff.cover.render(
                gles_renderer,
                &painter,
                logical_size.into(),
                scale,
                integer_scale,
                handoff.alpha(),
            );
            let covered: Vec<GlideRenderElements> = drawn.into_iter().map(GlideRenderElements::Memory).collect();
            handoff.mark_frame();
            cursor_count += covered.len();
            prepend(&mut elements, covered);
        }

        if let Some(alpha) = blank_alpha {
            surface.blank_scrim.update(logical_size, [0.0, 0.0, 0.0, 1.0]);
            let scrim = GlideRenderElements::LockBackdrop(SolidColorRenderElement::from_buffer(
                &surface.blank_scrim,
                (0, 0),
                scale,
                alpha,
                Kind::Unspecified,
            ));
            elements.splice(cursor_count..cursor_count, [scrim]);
        }

        let above_backdrop = elements.len();
        if let Some(buffer) = surface.wallpaper_blur_buf.as_mut() {
            for rect in blur_patches {
                let local = Rectangle::new(rect.loc - output_geometry.loc, rect.size);
                let src = local.to_f64().upscale(fractional / f64::from(BLUR_SHRINK));
                if let Ok(element) =
                    smithay::backend::renderer::element::memory::MemoryRenderBufferRenderElement::from_buffer(
                        gles_renderer,
                        local.loc.to_f64().to_physical(scale),
                        buffer,
                        Some(1.0),
                        Some(src),
                        Some(local.size),
                        Kind::Unspecified,
                    )
                {
                    elements.push(GlideRenderElements::Memory(element));
                }
            }
        }
        let wallpaper_at = elements.len();
        push_wallpaper_elements(gles_renderer, surface, (phys_w, phys_h), logical_size, backdrop_t, &mut elements);

        if mirroring {
            let target_mode = target.current_mode().map_or(output_mode, |mode| {
                super::screenshot::upright_size((mode.size.w, mode.size.h), target.current_transform())
            });
            let (factor, offset) = crate::mirror::fit(output_mode, target_mode);
            let copied: Vec<_> = elements
                .into_iter()
                .map(|element| relocate(RescaleRenderElement::from_element(element, (0, 0).into(), factor), offset))
                .collect();
            let outcome = match surface.drm_output.render_frame(gles_renderer, &copied, OPAQUE_BLACK, frame_flags()) {
                Ok(result) if !result.is_empty => {
                    if result.needs_sync()
                        && let PrimaryPlaneElement::Swapchain(ref element) = result.primary_element
                    {
                        wait_for_sync(&element.sync, &target.name());
                    }
                    drop(result.primary_element);
                    match surface.drm_output.queue_frame(None) {
                        Ok(()) => {
                            surface.flip_stall.on_queued(std::time::Instant::now());
                            FrameOutcome::Queued
                        }
                        Err(err) => {
                            let exhausted = matches!(err, FrameError::NoFreeSlotsError);
                            report_frame_error(&mut surface.render_errors, &target.name(), "mirror_queue", &err);
                            if exhausted {
                                tracing::warn!(
                                    target: "glide::gpu",
                                    output = %target.name(),
                                    "swapchain exhausted while queueing mirrored frame; resetting DRM output state"
                                );
                                recover_output_surface(surface, gles_renderer, "no_free_slots");
                            }
                            FrameOutcome::Failed
                        }
                    }
                }
                Ok(_) => FrameOutcome::NoDamage,
                Err(err) => {
                    let exhausted = matches!(err, RenderFrameError::PrepareFrame(FrameError::NoFreeSlotsError));
                    tracing::error!(target: "glide::gpu", output = %target.name(), ?err, "failed to render a mirrored frame");
                    if exhausted {
                        recover_output_surface(surface, gles_renderer, "no_free_slots");
                    }
                    FrameOutcome::Failed
                }
            };
            surface.debt.finished(outcome);
            if outcome == FrameOutcome::Failed {
                self.schedule_repaint(crtc);
            }
            return;
        }

        let masks = if topbar_home { self.topbar.capture_mask(output_geometry) } else { Vec::new() };
        let covers = mask_covers(&mut surface.cover_ids.masks, &masks, self.shell_palette, output_geometry, scale);
        elements.splice(cursor_count..cursor_count, covers);
        let capture_frame = |renderer: &mut GlesRenderer, elements: &[GlideRenderElements]| {
            super::screenshot::capture_frame(renderer, elements, panel_mode, fractional, transform)
        };
        if self.pending_screenshot.as_ref() == Some(&output) {
            self.pending_screenshot = None;
            let upright = output_mode;
            match super::screenshot::capture_frame(
                gles_renderer,
                &elements[cursor_count..],
                upright,
                fractional,
                Transform::Normal,
            ) {
                Ok(pixels) => {
                    if let Some(capture) = self.session.capture.take_if(|capture| capture.output == output) {
                        self.loop_handle.insert_idle(move |state| {
                            state.deliver_capture(&capture, &pixels, upright, fractional);
                        });
                    } else if let Some(scan) = self.session.qr_scan.take_if(|scan| scan.output == output) {
                        crate::qr_scan::deliver(scan, pixels, upright);
                    } else if self.session.shot.as_ref().is_some_and(|session| session.awaiting_freeze(&output)) {
                        let frozen = output.clone();
                        self.loop_handle.insert_idle(move |state| {
                            state.shot_frozen(&frozen, pixels, upright, fractional);
                        });
                    } else {
                        self.screenshot_flash.start(
                            output.clone(),
                            std::time::Instant::now(),
                            glide_theme::motion::t2(),
                        );
                        crate::screenshot_ui::save_in_background(&self.loop_handle, pixels, upright);
                    }
                }
                Err(err) => {
                    tracing::error!(?err, "failed to capture screenshot");
                    let failed = output.clone();
                    let message = format!("{err:#}");
                    self.loop_handle.insert_idle(move |state| state.capture_failed(&failed, &message));
                }
            }
        }

        if let Some(capture) = self.session.window_capture.take_if(|capture| capture.output == output) {
            let window = &capture.window;
            let geometry = window.geometry();
            let header = window.header_height();
            let frame = smithay::utils::Size::<i32, Logical>::from((geometry.size.w, geometry.size.h + header));
            let physical = frame.to_f64().to_physical(fractional).to_i32_ceil::<i32>();
            let location = Point::<i32, Logical>::from((-geometry.loc.x, header - geometry.loc.y))
                .to_f64()
                .to_physical(fractional)
                .to_i32_round();
            let shape = crate::window::PreviewShape { radius: capture.clip, scale: 1.0, shadow_alpha: 0.0 };
            let alone = window.preview_render_elements(gles_renderer, location, scale, 1.0, shape);
            match super::screenshot::capture_elements(
                gles_renderer,
                &alone,
                (physical.w, physical.h),
                fractional,
                Transform::Normal,
                [0.0; 4],
            ) {
                Ok(pixels) => {
                    let size = (physical.w, physical.h);
                    self.loop_handle
                        .insert_idle(move |state| state.window_captured(&capture, pixels, size, fractional));
                }
                Err(err) => {
                    tracing::error!(?err, "failed to capture the window");
                    self.loop_handle.insert_idle(move |state| state.window_capture_failed(&capture));
                }
            }
        }

        if let Some(recording) = self.session.recording.as_mut().filter(|recording| recording.output() == &output) {
            recording.missed = !recording.needs_frame(&output, now);
        }
        if let Some(recording) = self.session.recording.as_mut().filter(|recording| recording.needs_frame(&output, now))
        {
            let (target, options) = (recording.target.clone(), recording.options);
            let first_size = recording.first_frame.as_ref().map(|frame| (frame.width, frame.height));
            let mut capture = std::mem::take(&mut recording.capture);
            if first_size.is_none() {
                capture = Capture::default();
            }
            let captured_image = match target {
                crate::recording::Target::Window { ref window, .. } => {
                    let is_locked = self
                        .window_to_id
                        .get(window)
                        .and_then(|id| self.layout.window_state(*id))
                        .is_some_and(|state| state.maximized || state.fullscreen);
                    capture_multi_window(
                        gles_renderer,
                        &mut capture,
                        std::slice::from_ref(window),
                        |_| is_locked,
                        |sizes| first_size.unwrap_or(sizes[0]),
                        scale,
                        fractional,
                    )
                }
                crate::recording::Target::FilteredDesktop { ref windows, .. } => {
                    let covers =
                        mask_covers(&mut surface.cover_ids.masks, &masks, self.shell_palette, output_geometry, scale);
                    capture_filtered_desktop(
                        gles_renderer,
                        &mut capture,
                        surface,
                        &self.space,
                        windows,
                        options.cursor,
                        pointer_element,
                        local_pointer,
                        cursor_hotspot,
                        magnify,
                        covers,
                        output_geometry,
                        output_mode,
                        logical_size,
                        (phys_w, phys_h),
                        scale,
                        fractional,
                    )
                }
                crate::recording::Target::Area { area, .. } => {
                    let shown = &elements[if options.cursor { 0 } else { cursor_count }..];
                    capture.changed_image(gles_renderer, shown, output_mode, fractional, OPAQUE_BLACK).and_then(
                        |full| {
                            let region = crate::shot::crop_region(area, fractional, (full.width, full.height));
                            region.and_then(|region| full.crop(region))
                        },
                    )
                }
                crate::recording::Target::Screen(_) => {
                    let shown = &elements[if options.cursor { 0 } else { cursor_count }..];
                    capture.changed_image(gles_renderer, shown, output_mode, fractional, OPAQUE_BLACK)
                }
            };
            if let Some(recording) = self.session.recording.as_mut() {
                recording.capture = capture;
                if let Some(image) = captured_image {
                    recording.deliver(image, now, self.session.recording_report.as_ref());
                }
            }
        }

        for stream in &mut self.session.screen_shares {
            stream.note_pass(&output, now);
        }
        let share_indices: Vec<usize> = self
            .session
            .screen_shares
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.needs_frame(&output, now).then_some(i))
            .collect();
        for idx in share_indices {
            let (target, cursor, mut capture) = {
                let stream = &mut self.session.screen_shares[idx];
                let capture = std::mem::take(&mut stream.capture);
                let started = stream.last_frame.is_some();
                (stream.target.clone(), stream.options.cursor, if started { capture } else { Capture::default() })
            };
            let captured_image = match target {
                crate::screen_share::ShareTarget::Window { ref window, .. } => {
                    let is_locked = self
                        .window_to_id
                        .get(window)
                        .and_then(|id| self.layout.window_state(*id))
                        .is_some_and(|state| state.maximized || state.fullscreen);
                    capture_window_frame(gles_renderer, &mut capture, window, is_locked, scale, fractional)
                }
                crate::screen_share::ShareTarget::Screen { hidden: Some(_), .. } if !locked => {
                    let stream_id = self.session.screen_shares[idx].id;
                    let Some(shown) = shown_in_shares.as_ref().and_then(|all| all.get(&stream_id)) else {
                        continue;
                    };
                    let windows =
                        window_elements_on(gles_renderer, &self.space, &shown.windows, output_geometry, scale);
                    let mut dock = Vec::new();
                    if !dock_hidden_here {
                        let stream = &mut self.session.screen_shares[idx];
                        let copy = self.dock.for_viewers(stream.dock.take(), &shown.running);
                        let copy = stream.dock.insert(copy);
                        let drawn = crate::dock::render(
                            copy,
                            gles_renderer,
                            &painter,
                            dock_area,
                            scale,
                            integer_scale,
                            dock_hidden,
                            dock_backdrop.as_ref(),
                        );
                        dock.extend(
                            drawn
                                .into_iter()
                                .map(|part| GlideRenderElements::RelocatedMemory(relocate(part, shell_offset))),
                        );
                    }
                    let front = cursor_count + masks.len();
                    let above = above_backdrop + masks.len();
                    let mut frame: Vec<&GlideRenderElements> = Vec::new();
                    frame.extend(&elements[if cursor { 0 } else { cursor_count }..front]);
                    if let Some((from, to, parts)) = &shared_bar {
                        let bar = elements[above - to..above - from].iter().zip(parts);
                        frame
                            .extend(bar.filter(|(_, part)| part.shown(shown.names_app, false)).map(|(layer, _)| layer));
                    }
                    frame.extend(&dock);
                    frame.extend(&windows);
                    frame.extend(&elements[wallpaper_at + masks.len()..]);
                    capture.changed_image(gles_renderer, &frame, output_mode, fractional, OPAQUE_BLACK)
                }
                crate::screen_share::ShareTarget::MultiWindow { ref windows, .. } => {
                    let is_locked = |w: &GlideWindow| {
                        self.window_to_id
                            .get(w)
                            .and_then(|id| self.layout.window_state(*id))
                            .is_some_and(|state| state.maximized || state.fullscreen)
                    };
                    let limit = (output_mode.0.max(0) as u32 * 2, output_mode.1.max(0) as u32 * 2);
                    let canvas = |sizes: &[(u32, u32)]| crate::screen_share::multi_window_canvas(sizes, limit);
                    capture_multi_window(gles_renderer, &mut capture, windows, is_locked, canvas, scale, fractional)
                }
                crate::screen_share::ShareTarget::Screen { .. } => {
                    let shown = &elements[if cursor { 0 } else { cursor_count }..];
                    capture.changed_image(gles_renderer, shown, output_mode, fractional, OPAQUE_BLACK)
                }
            };
            if let Some(stream) = self.session.screen_shares.get_mut(idx) {
                stream.capture = capture;
                if let Some(image) = captured_image {
                    stream.deliver(image, now, self.session.share_report.as_ref());
                }
            }
        }

        for cursor in [true, false] {
            self.screencopy.find_changes(&output, cursor, &elements[if cursor { 0 } else { cursor_count }..]);
        }
        let mut capture_for = |cursor: bool| {
            let shown = &elements[if cursor { 0 } else { cursor_count }..];
            self.screencopy.has_due_for(&output, cursor).then(|| match capture_frame(gles_renderer, shown) {
                Ok(pixels) => Some(pixels),
                Err(err) => {
                    tracing::error!(?err, "screen capture failed");
                    None
                }
            })
        };
        let captured = capture_for(true);
        let captured_bare = capture_for(false);

        if let Some(mut capture) = self.session.cast.begin_frame(&output) {
            let format = Fourcc::Argb8888;
            match capture.changed_pixels(gles_renderer, &elements, output_mode, fractional, OPAQUE_BLACK, format) {
                Ok(pixels) => self.session.cast.push_frame(pixels, capture),
                Err(err) => tracing::warn!(?err, "could not capture a mirrored frame"),
            }
        }
        elements.drain(cursor_count..cursor_count + masks.len());

        let flash = self.screenshot_flash.alpha_on(&output, glide_ui::clock::now());
        if flash > 0.0 {
            surface.screenshot_flash.update((logical_size.0, logical_size.1), [flash, flash, flash, flash]);
            elements.insert(
                cursor_count.min(elements.len()),
                GlideRenderElements::LockBackdrop(SolidColorRenderElement::from_buffer(
                    &surface.screenshot_flash,
                    (0, 0),
                    scale,
                    1.0,
                    Kind::Unspecified,
                )),
            );
        }

        let clear_color = self.background_color.0;

        let built = std::time::Instant::now();
        let render_result = surface.drm_output.render_frame(gles_renderer, &elements, clear_color, frame_flags());

        let states = render_result.as_ref().map(|res| states_by_surface(&res.states)).ok();
        if let Some(states) = &states {
            note_primary_outputs(&self.space, &output, states);
        }
        let outcome = match render_result {
            Ok(res) if res.is_empty => FrameOutcome::NoDamage,
            Ok(res) => {
                if res.needs_sync()
                    && let PrimaryPlaneElement::Swapchain(ref element) = res.primary_element
                {
                    wait_for_sync(&element.sync, &output.name());
                }
                let feedback = states.map(|states| take_presentation_feedback(&output, &self.space, &states));
                drop(res.primary_element);
                match surface.drm_output.queue_frame(feedback) {
                    Ok(()) => {
                        static FIRST_FRAME: std::sync::Once = std::sync::Once::new();
                        FIRST_FRAME.call_once(|| {
                            let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
                            let uptime = uptime.split_whitespace().next().unwrap_or("?");
                            tracing::info!(target: "glide::startup", output = %output.name(), "first frame queued at {uptime}s since boot");
                        });
                        surface.flip_stall.on_queued(std::time::Instant::now());
                        if let Some(stats) = surface.stats.as_mut() {
                            stats.queued(source);
                        }
                        FrameOutcome::Queued
                    }
                    Err(err) => {
                        let exhausted = matches!(err, FrameError::NoFreeSlotsError);
                        report_frame_error(&mut surface.render_errors, &output.name(), "queue", &err);
                        if exhausted {
                            tracing::warn!(
                                target: "glide::gpu",
                                output = %output.name(),
                                "swapchain exhausted while queueing frame; resetting DRM output state"
                            );
                            recover_output_surface(surface, gles_renderer, "no_free_slots");
                        }
                        FrameOutcome::Failed
                    }
                }
            }
            Err(err) => {
                let exhausted = matches!(err, RenderFrameError::PrepareFrame(FrameError::NoFreeSlotsError));
                report_frame_error(&mut surface.render_errors, &output.name(), "render", &err);
                if exhausted {
                    tracing::warn!(
                        target: "glide::gpu",
                        output = %output.name(),
                        "swapchain exhausted while rendering frame; resetting DRM output state"
                    );
                    recover_output_surface(surface, gles_renderer, "no_free_slots");
                }
                FrameOutcome::Failed
            }
        };
        surface.debt.finished(outcome);
        if outcome != FrameOutcome::Failed {
            surface.render_errors.clear();
        }

        if let Some(stats) = surface.stats.as_mut() {
            let now = std::time::Instant::now();
            if outcome == FrameOutcome::NoDamage {
                stats.no_damage();
            }
            stats.rendered(source, late, built - started, now - built, now);
            stats.report(&output.name(), now);
        }

        if outcome == FrameOutcome::Queued
            && let Some(lock) = self.session_lock.as_mut()
        {
            lock.frame_queued(&output);
        }

        if captured.is_some() || captured_bare.is_some() {
            let presented = self.clock.now().into();
            let pixels = (captured.flatten(), captured_bare.flatten());
            self.serve_screencopy(&output, (pixels.0.as_deref(), pixels.1.as_deref()), panel_mode.into(), presented);
        }

        self.finish_frame(outcome, crtc, &output);
    }

    fn finish_frame(&mut self, outcome: FrameOutcome, crtc: crtc::Handle, output: &Output) {
        match outcome {
            FrameOutcome::Queued => {
                if let Some(token) = self
                    .backend_data
                    .device
                    .as_mut()
                    .and_then(|device| device.surfaces.get_mut(&crtc))
                    .and_then(|surface| surface.estimated_vblank.take())
                {
                    self.loop_handle.remove(token);
                }
                self.send_frame_callbacks(output);
            }
            FrameOutcome::NoDamage => self.defer_frame_callbacks(crtc),
            FrameOutcome::Failed => self.schedule_repaint(crtc),
        }
    }

    fn send_frame_callbacks(&self, output: &Output) {
        use smithay::desktop::{layer_map_for_output, utils::send_frames_surface_tree};

        let now = self.start_time.elapsed();
        let throttle = Some(Duration::ZERO);
        let windows = self.space.elements_for_output(output).filter(|_| self.session_lock.is_none());
        let seen_apart = self.session.share_picker.is_some()
            || self.session.recording.is_some()
            || !self.session.screen_shares.is_empty();
        windows.for_each(|window| {
            let seen =
                seen_apart || has_primary_output(window, output) || self.space.outputs_for_element(window).len() > 1;
            let throttle = if seen { throttle } else { Some(HIDDEN_FRAME_THROTTLE) };
            window.send_frame(output, now, throttle, |_, _| seen.then(|| output.clone()));
        });
        let overview_here = self
            .overview
            .as_ref()
            .filter(|overview| self.space.output_geometry(output) == Some(overview.place().output));
        if let Some(overview) = overview_here {
            for window in overview.windows().filter_map(|id| self.window_map.get(&id)) {
                if self.space.element_location(window).is_none() {
                    window.send_frame(output, now, throttle, |_, _| Some(output.clone()));
                }
            }
        }
        for stream in self.session.screen_shares.iter().filter(|stream| stream.output() == output) {
            for window in stream.windows().iter().filter(|window| self.space.element_location(window).is_none()) {
                window.send_frame(output, now, throttle, |_, _| Some(output.clone()));
            }
        }
        for layer in layer_map_for_output(output).layers() {
            layer.send_frame(output, now, throttle, |_, _| Some(output.clone()));
        }
        if let Some(lock_surface) = self.session_lock.as_ref().and_then(|lock| lock.surfaces.get(output)) {
            send_frames_surface_tree(lock_surface.wl_surface(), output, now, throttle, |_, _| Some(output.clone()));
        }
        if let CursorImageStatus::Surface(surface) = &self.cursor_status
            && surface.alive()
        {
            send_frames_surface_tree(surface, output, now, throttle, |_, _| Some(output.clone()));
        }
        if let Some(icon) = self.drag.icon.as_ref().filter(|icon| IsAlive::alive(*icon)) {
            send_frames_surface_tree(icon, output, now, throttle, |_, _| Some(output.clone()));
        }
    }

    pub fn queue_animation_redraw(&mut self) {
        if self.outputs_blanked {
            return;
        }
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        let now = std::time::Instant::now();
        let pending: Vec<crtc::Handle> = device
            .surfaces
            .iter_mut()
            .filter_map(|(&crtc, surface)| {
                surface.debt.settle = true;
                let flipping = surface.flip_stall.is_blocking_redraw(now);
                surface.debt.owed |= flipping;
                (surface.pending_repaint.is_none() && !surface.redraw_queued && !flipping).then_some(crtc)
            })
            .collect();
        for crtc in pending {
            self.schedule_repaint(crtc);
        }
    }

    pub fn redraw_at_next_vblank(&mut self, output: &Output) {
        if let Some(crtc) = self.crtc_for_output(output) {
            self.schedule_repaint(crtc);
        }
    }

    fn defer_frame_callbacks(&mut self, crtc: crtc::Handle) {
        let Some(surface) = self.backend_data.device.as_mut().and_then(|device| device.surfaces.get_mut(&crtc)) else {
            return;
        };
        if surface.estimated_vblank.is_some() {
            return;
        }
        let deadline = surface.frame_clock.target(std::time::Instant::now());
        let token = self.loop_handle.insert_source(Timer::from_deadline(deadline), move |_, (), state| {
            let output =
                state.backend_data.device.as_mut().and_then(|device| device.surfaces.get_mut(&crtc)).map(|surface| {
                    surface.estimated_vblank = None;
                    surface.output.clone()
                });
            if let Some(output) = output {
                state.send_frame_callbacks(&output);
            }
            TimeoutAction::Drop
        });
        match token {
            Ok(token) => surface.estimated_vblank = Some(token),
            Err(err) => tracing::warn!(?err, "failed to arm the estimated vblank"),
        }
    }

    pub fn next_cursor_frame(&mut self) -> Option<Duration> {
        if self.outputs_blanked {
            return None;
        }
        let icon = match &self.cursor_status {
            CursorImageStatus::Named(icon) => *icon,
            _ => return None,
        };
        let elapsed = self.start_time.elapsed();
        let scale = self
            .space
            .outputs()
            .map(|output| output.current_scale().integer_scale().cast_unsigned())
            .max()
            .unwrap_or(1);
        let device = self.backend_data.device.as_mut()?;
        device.cursor.time_to_next_frame(icon, scale, elapsed)
    }

    fn reset_dead_cursor_surface(&mut self) {
        if let CursorImageStatus::Surface(surface) = &self.cursor_status
            && !surface.alive()
        {
            self.cursor_status = CursorImageStatus::default_named();
        }
    }

    fn schedule_repaint(&mut self, crtc: crtc::Handle) {
        let Some(deadline) = self
            .backend_data
            .device
            .as_ref()
            .and_then(|device| device.surfaces.get(&crtc))
            .map(|surface| surface.frame_clock.next_vblank(std::time::Instant::now()))
        else {
            return;
        };
        self.schedule_repaint_at(crtc, deadline);
    }

    fn schedule_repaint_at(&mut self, crtc: crtc::Handle, deadline: std::time::Instant) {
        let Some(device) = self.backend_data.device.as_mut() else {
            return;
        };
        let Some(surface) = device.surfaces.get_mut(&crtc) else {
            return;
        };
        if surface.pending_repaint.is_some() {
            return;
        }

        surface.repaint_deadline = Some(deadline);
        let token = self
            .loop_handle
            .insert_source(Timer::from_deadline(deadline), move |_, (), state| {
                if let Some(device) = state.backend_data.device.as_mut()
                    && let Some(surface) = device.surfaces.get_mut(&crtc)
                {
                    surface.pending_repaint = None;
                    surface.origin = Origin::Timer;
                }
                state.render_surface(crtc);
                TimeoutAction::Drop
            })
            .ok();

        surface.pending_repaint = token;
    }
}

impl DrmSyncobjHandler for GlideState {
    fn drm_syncobj_state(&mut self) -> Option<&mut DrmSyncobjState> {
        self.backend_data.syncobj_state.as_mut()
    }
}

impl DmabufHandler for GlideState {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self
            .backend_data
            .dmabuf_state
            .as_mut()
            .expect("device_added() always sets backend_data.dmabuf_state before calling this")
            .0
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, dmabuf: Dmabuf, notifier: ImportNotifier) {
        let Some(device) = self.backend_data.device.as_mut() else {
            notifier.failed();
            return;
        };

        match device.gles_renderer.import_dmabuf(&dmabuf, None) {
            Ok(_texture) => {
                let _ = notifier.successful::<GlideState>();
            }
            Err(err) => {
                tracing::warn!(?err, "failed to import client dmabuf");
                notifier.failed();
            }
        }
    }
}

#[cfg(test)]
mod scanout_tests {
    use super::*;

    #[test]
    fn a_shell_frame_is_followed_by_one_more_and_a_window_frame_is_not() {
        let mut debt = RedrawDebt { owed: false, settle: true };
        debt.finished(FrameOutcome::Failed);
        assert!(debt.settle && !debt.owed, "a failed frame is tried again by its own timer");
        debt.finished(FrameOutcome::Queued);
        assert!(debt.owed && !debt.settle);
        debt.owed = false;
        debt.finished(FrameOutcome::Queued);
        assert!(!debt.owed, "the follow-up and a frame of a window owe nothing");
        debt.settle = true;
        debt.finished(FrameOutcome::NoDamage);
        assert!(!debt.owed && !debt.settle, "nothing changed, so nothing is left to settle");
    }

    #[test]
    fn a_surface_drawn_in_several_parts_counts_once_and_is_seen_if_any_part_is() {
        let state = |visible_area, presentation_state| RenderElementState {
            visible_area,
            presentation_state,
            needs_capture: false,
        };
        let rendering = RenderElementPresentationState::Rendering { reason: None };
        let (seen, covered) = (Id::new(), Id::new());
        let states = RenderElementStates {
            states: HashMap::from([
                (seen.namespaced(1), state(0, RenderElementPresentationState::Skipped)),
                (seen.namespaced(2), state(400, rendering)),
                (seen.namespaced(3), state(100, rendering)),
                (covered.namespaced(1), state(0, RenderElementPresentationState::Skipped)),
            ]),
        };
        let merged = states_by_surface(&states);
        assert_eq!(merged.element_render_state(seen.clone()).map(|state| state.visible_area), Some(400));
        assert!(merged.element_was_presented(seen) && !merged.element_was_presented(covered));
    }

    #[test]
    fn overlay_planes_stay_off_unless_asked_for() {
        let flags = scanout_flags(false);
        assert!(!flags.contains(FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT));
        assert!(flags.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT), "fullscreen windows still scan out");
        assert!(!flags.contains(FrameFlags::ALLOW_PRIMARY_PLANE_SCANOUT_ANY), "only in the swapchain's format");
        assert!(flags.contains(FrameFlags::ALLOW_CURSOR_PLANE_SCANOUT));
        assert!(scanout_flags(true).contains(FrameFlags::ALLOW_OVERLAY_PLANE_SCANOUT));
    }

    #[test]
    fn the_swapchain_prefers_opaque_eight_bit_formats() {
        assert_eq!(SUPPORTED_FORMATS[0], Fourcc::Xrgb8888);
        assert!(SUPPORTED_FORMATS.iter().all(|format| !matches!(format, Fourcc::Argb2101010 | Fourcc::Abgr2101010)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_cursor_buffer_threads_the_requested_icon_through() {
        let mut cursor = Cursor::load();
        let mut cache = Vec::new();
        let _ = resolve_cursor_buffer(&mut cursor, &mut cache, CursorIcon::NwResize, 1, Duration::ZERO);
        assert_eq!(cache.len(), 1);
    }

    fn text_beam(scale: u32) -> xcursor::parser::Image {
        let size = 24 * scale;
        xcursor::parser::Image {
            size,
            width: size,
            height: size,
            xhot: 11 * scale,
            yhot: 12 * scale,
            delay: 0,
            pixels_rgba: Vec::new(),
            pixels_argb: Vec::new(),
        }
    }

    #[test]
    fn a_magnified_cursor_draws_the_large_image_at_the_normal_size_before_rescaling() {
        for scale in [1, 2] {
            let large = text_beam(3 * scale);
            let (hotspot, view) = magnified_geometry(&text_beam(scale), &large, scale);
            assert_eq!(hotspot, named_hotspot(&text_beam(scale), scale), "the hotspot stays where it was");
            assert_eq!(view.size, smithay::utils::Size::from((24, 24)));
            let sampled = view.src.to_buffer(f64::from(scale), Transform::Normal, &view.size.to_f64());
            assert_eq!(
                sampled,
                Rectangle::from_size(smithay::utils::Size::from((f64::from(large.width), f64::from(large.height)))),
                "the whole large image is sampled, not the corner the normal size covers"
            );
        }
    }

    #[test]
    fn a_magnified_cursor_reaches_further_outputs() {
        let neighbour = Rectangle::new(Point::from((1920, 0)), smithay::utils::Size::from((1920, 1080)));
        let near_seam = Point::from((1920.0 - 200.0, 300.0));
        assert_eq!(pointer_on_output(near_seam, neighbour), None);
        assert!(pointer_within(near_seam, neighbour, 3.0).is_some());
    }

    #[test]
    fn a_themed_cursor_hotspot_is_in_logical_pixels() {
        assert_eq!(named_hotspot(&text_beam(1), 1), Point::from((11.0, 12.0)));
        assert_eq!(named_hotspot(&text_beam(2), 2), Point::from((11.0, 12.0)));
        assert_eq!(named_hotspot(&text_beam(1), 0), Point::from((11.0, 12.0)));
    }

    #[test]
    fn a_named_cursor_puts_its_hotspot_on_the_pointer() {
        let hotspot = cursor_hotspot(&CursorImageStatus::Named(CursorIcon::Text), named_hotspot(&text_beam(1), 1));
        assert_eq!(cursor_origin(Point::from((100.0, 100.0)), hotspot, Scale::from(1.0)), Point::from((89, 88)));
        assert_eq!(cursor_origin(Point::from((100.0, 100.0)), hotspot, Scale::from(1.5)), Point::from((134, 132)));
    }

    #[test]
    fn a_hidden_cursor_has_no_hotspot() {
        assert_eq!(cursor_hotspot(&CursorImageStatus::Hidden, Point::from((11.0, 12.0))), Point::default());
    }

    #[test]
    fn pointer_is_drawn_in_output_local_coordinates() {
        let secondary = Rectangle::new(Point::from((1920, 0)), (2560, 1440).into());
        let local = pointer_on_output(Point::from((2000.0, 300.0)), secondary);
        assert_eq!(local, Some(Point::from((80.0, 300.0))));
    }

    #[test]
    fn pointer_is_skipped_on_outputs_it_is_far_from() {
        let primary = Rectangle::new(Point::from((0, 0)), (1920, 1080).into());
        assert_eq!(pointer_on_output(Point::from((3000.0, 500.0)), primary), None);
        assert!(pointer_on_output(Point::from((1930.0, 500.0)), primary).is_some());
    }

    #[test]
    fn resolve_cursor_buffer_reuses_the_cache_for_a_repeated_request() {
        let mut cursor = Cursor::load();
        let mut cache = Vec::new();
        let _ = resolve_cursor_buffer(&mut cursor, &mut cache, CursorIcon::Default, 1, Duration::ZERO);
        let _ = resolve_cursor_buffer(&mut cursor, &mut cache, CursorIcon::Default, 1, Duration::ZERO);
        assert_eq!(cache.len(), 1, "identical icon/scale/time must not grow the cache");
    }

    #[test]
    fn resolve_cursor_buffer_caches_separately_per_scale() {
        let mut cursor = Cursor::load();
        let mut cache = Vec::new();
        let _ = resolve_cursor_buffer(&mut cursor, &mut cache, CursorIcon::Default, 1, Duration::ZERO);
        let _ = resolve_cursor_buffer(&mut cursor, &mut cache, CursorIcon::Default, 2, Duration::ZERO);
        assert_eq!(cache.len(), 2);
    }

    #[test]
    fn flip_stall_tracker_defers_and_escalates_to_recovery_at_threshold() {
        let t0 = std::time::Instant::now();
        let mut tracker = FlipStallTracker::default();
        assert_eq!(tracker.check(t0), FlipGuardAction::Ready);
        assert!(!tracker.is_blocking_redraw(t0));

        tracker.on_queued(t0);
        assert!(tracker.is_blocking_redraw(t0 + Duration::from_millis(50)));
        assert_eq!(tracker.check(t0 + Duration::from_millis(50)), FlipGuardAction::Wait);

        let t1 = t0 + FLIP_WAIT;
        assert!(!tracker.is_blocking_redraw(t1));
        assert_eq!(tracker.check(t1), FlipGuardAction::TimedOut { consecutive: 1, waited: FLIP_WAIT });
        assert!(tracker.is_blocking_redraw(t1 + Duration::from_millis(10)));
        assert_eq!(tracker.check(t1 + Duration::from_millis(10)), FlipGuardAction::Wait);

        let t2 = t1 + FLIP_WAIT;
        assert_eq!(tracker.check(t2), FlipGuardAction::TimedOut { consecutive: 2, waited: FLIP_WAIT * 2 });

        let t3 = t2 + FLIP_WAIT;
        assert_eq!(
            tracker.check(t3),
            FlipGuardAction::Recover { consecutive: FLIP_RECOVERY_THRESHOLD, waited: FLIP_WAIT * 3 }
        );

        tracker.reset();
        assert_eq!(tracker.check(t3), FlipGuardAction::Ready);
        assert!(!tracker.is_blocking_redraw(t3));
    }

    #[test]
    fn flip_stall_tracker_resets_consecutive_timeouts_on_vblank() {
        let t0 = std::time::Instant::now();
        let mut tracker = FlipStallTracker::default();
        tracker.on_queued(t0);
        assert_eq!(tracker.check(t0 + FLIP_WAIT), FlipGuardAction::TimedOut { consecutive: 1, waited: FLIP_WAIT });

        tracker.on_vblank();
        assert_eq!(tracker.check(t0 + FLIP_WAIT), FlipGuardAction::Ready);

        let t_next = t0 + FLIP_WAIT * 2;
        tracker.on_queued(t_next);
        assert_eq!(
            tracker.check(t_next + FLIP_WAIT),
            FlipGuardAction::TimedOut { consecutive: 1, waited: FLIP_WAIT },
            "a real vblank must clear prior timeout streak"
        );
    }

    #[test]
    fn the_blurred_wallpaper_is_kept_small_and_keeps_its_colours() {
        let (width, height) = (6, 5);
        let pixels: Vec<u8> =
            (0..width * height).flat_map(|at| [if at % 6 < 4 { 40 } else { 200 }, 0, 0, 255]).collect();
        let small = shrunk(&pixels, width);
        assert_eq!(blurred_size((6, 5)), (2, 2));
        assert_eq!(small, [40, 0, 0, 255, 200, 0, 0, 255].repeat(2));
        assert_eq!(blurred_size((2560, 1600)), (640, 400));
        assert!(shrunk(&[], 0).is_empty());
    }
}
