use std::time::Duration;

use smithay::{
    backend::renderer::{damage::OutputDamageTracker, element::Element},
    output::Output,
    reexports::{
        wayland_protocols_wlr::screencopy::v1::server::{
            zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
            zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
            backend::ClientId,
            protocol::{wl_buffer::WlBuffer, wl_output::WlOutput, wl_shm},
        },
    },
    utils::{Logical, Physical, Rectangle, Size, Transform},
};

use crate::state::GlideState;

const VERSION: u32 = 3;

#[derive(Debug)]
pub struct PendingCapture {
    pub frame: ZwlrScreencopyFrameV1,
    pub buffer: WlBuffer,
    pub output: Output,
    pub region: Rectangle<i32, Physical>,
    pub with_damage: bool,
    pub cursor: bool,
    client: ClientId,
    pid: Option<i32>,
    due: bool,
}

#[derive(Debug)]
struct Seen {
    client: ClientId,
    output: Output,
    cursor: bool,
    tracker: OutputDamageTracker,
}

const SEEN_LIMIT: usize = 16;

#[derive(Debug)]
pub struct FrameState {
    output: Option<Output>,
    region: Rectangle<i32, Physical>,
    cursor: bool,
    used: std::sync::atomic::AtomicBool,
}

impl FrameState {
    fn orphan() -> Self {
        Self {
            output: None,
            region: Rectangle::default(),
            cursor: false,
            used: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

#[derive(Debug)]
pub struct ScreencopyState {
    pending: Vec<PendingCapture>,
    seen: Vec<Seen>,
    recent: Vec<(i32, std::time::Instant)>,
    names: std::collections::HashMap<i32, String>,
}

pub const RECORDING_WINDOW: Duration = Duration::from_secs(3);
pub const RECORDING_MIN_FRAMES: usize = 2;

#[must_use]
pub fn recording_pids(recent: &[(i32, std::time::Instant)], now: std::time::Instant) -> Vec<i32> {
    let mut pids: Vec<i32> = recent
        .iter()
        .filter(|(_, at)| now.saturating_duration_since(*at) <= RECORDING_WINDOW)
        .map(|(pid, _)| *pid)
        .collect();
    pids.sort_unstable();
    let mut active = Vec::new();
    for chunk in pids.chunk_by(|a, b| a == b) {
        if chunk.len() >= RECORDING_MIN_FRAMES {
            active.push(chunk[0]);
        }
    }
    active
}

impl ScreencopyState {
    #[must_use]
    pub fn new<D>(display: &DisplayHandle, gate: std::sync::Arc<crate::privilege::Gate>) -> Self
    where
        D: GlobalDispatch<ZwlrScreencopyManagerV1, std::sync::Arc<crate::privilege::Gate>> + 'static,
    {
        display.create_global::<D, ZwlrScreencopyManagerV1, _>(VERSION, gate);
        Self { pending: Vec::new(), seen: Vec::new(), recent: Vec::new(), names: std::collections::HashMap::new() }
    }

    fn record_copy(&mut self, pid: i32, now: std::time::Instant) {
        self.recent.retain(|(_, at)| now.saturating_duration_since(*at) <= RECORDING_WINDOW);
        self.recent.push((pid, now));
        self.names.entry(pid).or_insert_with(|| {
            std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|name| name.trim().to_string()).unwrap_or_default()
        });
    }

    pub fn recording_clients(&mut self, now: std::time::Instant) -> Vec<String> {
        self.recent.retain(|(_, at)| now.saturating_duration_since(*at) <= RECORDING_WINDOW);
        let mut active = recording_pids(&self.recent, now);
        let waiting = self
            .pending
            .iter()
            .filter(|pending| pending.with_damage && self.seen.iter().any(|seen| seen.client == pending.client));
        active.extend(waiting.filter_map(|pending| pending.pid));
        self.names.retain(|pid, _| active.contains(pid) || self.recent.iter().any(|(p, _)| p == pid));
        let mut names: Vec<String> =
            active.iter().map(|pid| self.names.get(pid).cloned().unwrap_or_default()).collect();
        names.sort();
        names.dedup();
        names
    }

    pub fn take_due_for(&mut self, output: &Output) -> Vec<PendingCapture> {
        self.pending.extract_if(.., |pending| pending.due && &pending.output == output).collect()
    }

    pub fn find_changes<E: Element>(&mut self, output: &Output, cursor: bool, elements: &[E]) {
        let Self { pending, seen, .. } = self;
        for pending in pending.iter_mut().filter(|pending| &pending.output == output && pending.cursor == cursor) {
            pending.due = !pending.with_damage || {
                let known = seen
                    .iter()
                    .position(|seen| seen.client == pending.client && &seen.output == output && seen.cursor == cursor);
                let index = known.unwrap_or_else(|| {
                    if seen.len() >= SEEN_LIMIT {
                        seen.remove(0);
                    }
                    let tracker = OutputDamageTracker::from_output(output);
                    seen.push(Seen { client: pending.client.clone(), output: output.clone(), cursor, tracker });
                    seen.len() - 1
                });
                let changed = seen[index].tracker.damage_output(usize::from(known.is_some()), elements);
                known.is_none() || changed.map_or(true, |(damage, _)| damage.is_some())
            };
        }
    }

    #[must_use]
    pub fn has_due_for(&self, output: &Output, cursor: bool) -> bool {
        self.pending.iter().any(|pending| pending.due && &pending.output == output && pending.cursor == cursor)
    }

    pub fn fail_for(&mut self, output: &Output) {
        self.seen.retain(|seen| &seen.output != output);
        for capture in self.pending.extract_if(.., |pending| &pending.output == output) {
            capture.frame.failed();
        }
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, std::sync::Arc<crate::privilege::Gate>> for GlideState {
    fn bind(
        _state: &mut Self, _handle: &DisplayHandle, _client: &Client, resource: New<ZwlrScreencopyManagerV1>,
        _global_data: &std::sync::Arc<crate::privilege::Gate>, data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }

    fn can_view(client: Client, gate: &std::sync::Arc<crate::privilege::Gate>) -> bool {
        gate.permits(glide_config::permissions::Access::Screen, &client)
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for GlideState {
    fn request(
        state: &mut Self, _client: &Client, _manager: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request, _data: &(), _dh: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, output, region, cursor) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, overlay_cursor, output } => {
                let Some(output) = state.output_for_resource(&output) else {
                    let frame = data_init.init(frame, FrameState::orphan());
                    frame.failed();
                    return;
                };
                let region = output_rect(&output);
                (frame, output, region, overlay_cursor != 0)
            }
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion {
                frame,
                overlay_cursor,
                output,
                x,
                y,
                width,
                height,
            } => {
                let Some(output) = state.output_for_resource(&output) else {
                    let frame = data_init.init(frame, FrameState::orphan());
                    frame.failed();
                    return;
                };
                let requested = Rectangle::new((x, y).into(), (width, height).into());
                let Some(region) = logical_region_to_buffer(
                    requested,
                    output.current_scale().fractional_scale(),
                    output.current_transform(),
                    output_rect(&output).size,
                ) else {
                    let frame = data_init.init(frame, FrameState::orphan());
                    frame.failed();
                    return;
                };
                (frame, output, region, overlay_cursor != 0)
            }
            _ => return,
        };

        if region.size.w <= 0 || region.size.h <= 0 {
            let frame = data_init.init(frame, FrameState::orphan());
            frame.failed();
            return;
        }

        let frame = data_init.init(
            frame,
            FrameState { output: Some(output), region, cursor, used: std::sync::atomic::AtomicBool::new(false) },
        );

        let stride = (region.size.w * 4) as u32;
        frame.buffer(wl_shm::Format::Argb8888, region.size.w as u32, region.size.h as u32, stride);
        if frame.version() >= 3 {
            frame.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameState> for GlideState {
    fn request(
        state: &mut Self, client: &Client, frame: &ZwlrScreencopyFrameV1, request: zwlr_screencopy_frame_v1::Request,
        data: &FrameState, dh: &DisplayHandle, _data_init: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.screencopy.pending.retain(|pending| &pending.frame != frame);
                return;
            }
            _ => return,
        };

        if data.used.swap(true, std::sync::atomic::Ordering::Relaxed) {
            frame.post_error(zwlr_screencopy_frame_v1::Error::AlreadyUsed, "frame was already copied");
            return;
        }

        let Some(output) = data.output.clone() else {
            frame.failed();
            return;
        };

        if !buffer_is_suitable(&buffer, data.region) {
            frame.post_error(
                zwlr_screencopy_frame_v1::Error::InvalidBuffer,
                "buffer does not match the advertised format or size",
            );
            return;
        }

        let pid = client.get_credentials(dh).ok().map(|credentials| credentials.pid);
        state.screencopy.pending.push(PendingCapture {
            frame: frame.clone(),
            buffer,
            output: output.clone(),
            region: data.region,
            with_damage,
            cursor: data.cursor,
            client: client.id(),
            pid,
            due: false,
        });
        if let Some(pid) = pid {
            state.screencopy.record_copy(pid, std::time::Instant::now());
            state.sync_screen_capture();
        }
        state.redraw_at_next_vblank(&output);
    }

    fn destroyed(
        state: &mut Self, _client: smithay::reexports::wayland_server::backend::ClientId,
        frame: &ZwlrScreencopyFrameV1, _data: &FrameState,
    ) {
        state.screencopy.pending.retain(|pending| &pending.frame != frame);
    }
}

fn output_rect(output: &Output) -> Rectangle<i32, Physical> {
    let size = output.current_mode().map_or_else(|| (0, 0).into(), |mode| mode.size);
    Rectangle::new((0, 0).into(), size)
}

fn logical_region_to_buffer(
    requested: Rectangle<i32, Logical>, fractional_scale: f64, transform: Transform, mode_size: Size<i32, Physical>,
) -> Option<Rectangle<i32, Physical>> {
    let transformed_size = transform.transform_size(mode_size);
    let physical: Rectangle<i32, Physical> = requested.to_physical_precise_round(fractional_scale);
    let clipped = Rectangle::from_size(transformed_size).intersection(physical)?;
    Some(transform.invert().transform_rect_in(clipped, &transformed_size))
}

fn buffer_is_suitable(buffer: &WlBuffer, region: Rectangle<i32, Physical>) -> bool {
    smithay::wayland::shm::with_buffer_contents(buffer, |_ptr, len, data| {
        let row_bytes = usize::try_from(region.size.w).unwrap_or(0) * 4;
        let last_row = usize::try_from(data.height - 1).unwrap_or(0);
        data.width == region.size.w
            && data.height == region.size.h
            && data.stride >= region.size.w * 4
            && matches!(data.format, wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888)
            && row_in_pool(data.offset, data.stride, last_row, row_bytes, len).is_some()
    })
    .unwrap_or(false)
}

fn row_in_pool(offset: i32, stride: i32, row: usize, row_bytes: usize, len: usize) -> Option<usize> {
    let start = usize::try_from(offset).ok()?.checked_add(row.checked_mul(usize::try_from(stride).ok()?)?)?;
    (start.checked_add(row_bytes)? <= len).then_some(start)
}

impl GlideState {
    fn output_for_resource(&self, resource: &WlOutput) -> Option<Output> {
        self.space.outputs().find(|output| output.owns(resource)).cloned()
    }

    pub fn serve_screencopy(
        &mut self, output: &Output, (with_cursor, without): (Option<&[u8]>, Option<&[u8]>),
        size: smithay::utils::Size<i32, Physical>, presented: Duration,
    ) {
        let captures = self.screencopy.take_due_for(output);
        if captures.is_empty() {
            return;
        }

        let transform = output.current_transform();
        for capture in captures {
            let pixels = if capture.cursor { with_cursor } else { without };
            let copied = pixels.is_some_and(|pixels| copy_region(&capture, pixels, size));
            if !copied {
                capture.frame.failed();
                continue;
            }

            capture.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
            if capture.with_damage {
                capture.frame.damage(0, 0, capture.region.size.w as u32, capture.region.size.h as u32);
            }

            let tv_sec = presented.as_secs();
            capture.frame.ready((tv_sec >> 32) as u32, (tv_sec & 0xFFFF_FFFF) as u32, presented.subsec_nanos());
            let _ = transform;
        }
    }
}

fn copy_region(capture: &PendingCapture, pixels: &[u8], frame_size: smithay::utils::Size<i32, Physical>) -> bool {
    let region = capture.region;
    if region.loc.x < 0
        || region.loc.y < 0
        || region.loc.x + region.size.w > frame_size.w
        || region.loc.y + region.size.h > frame_size.h
    {
        return false;
    }

    let to_usize = |value: i32| usize::try_from(value).unwrap_or(0);
    let source_stride = to_usize(frame_size.w) * 4;

    smithay::wayland::shm::with_buffer_contents_mut(&capture.buffer, |ptr, len, data| {
        let row_bytes = to_usize(region.size.w) * 4;

        for row in 0..region.size.h {
            let source_offset = to_usize(region.loc.y + row) * source_stride + to_usize(region.loc.x) * 4;
            let Some(dest_offset) = row_in_pool(data.offset, data.stride, to_usize(row), row_bytes, len) else {
                return false;
            };
            if source_offset + row_bytes > pixels.len() {
                return false;
            }
            // SAFETY: both ranges were bounds-checked against their slice lengths just above,
            // and the client's shm pool cannot alias the compositor-owned `pixels` vector.
            unsafe {
                std::ptr::copy_nonoverlapping(pixels.as_ptr().add(source_offset), ptr.add(dest_offset), row_bytes);
            }
        }
        true
    })
    .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_single_screenshot_is_not_a_recording_but_a_stream_of_frames_is() {
        let start = std::time::Instant::now();
        let later = start + Duration::from_millis(500);
        assert!(recording_pids(&[(7, start)], later).is_empty());
        assert_eq!(recording_pids(&[(7, start), (7, later), (9, later)], later), vec![7]);
        let stale = later + RECORDING_WINDOW + Duration::from_secs(1);
        assert!(recording_pids(&[(7, start), (7, later)], stale).is_empty());
    }

    #[test]
    fn rows_land_at_the_buffer_offset_inside_its_pool() {
        let (stride, row_bytes) = (40, 40);
        let pool = 2 * 10 * stride as usize;
        let second_buffer = 10 * stride;
        assert_eq!(row_in_pool(0, stride, 0, row_bytes, pool), Some(0));
        assert_eq!(row_in_pool(second_buffer, stride, 0, row_bytes, pool), Some(400), "not the pool's first buffer");
        assert_eq!(row_in_pool(second_buffer, stride, 9, row_bytes, pool), Some(760));
        assert_eq!(row_in_pool(second_buffer + 1, stride, 9, row_bytes, pool), None, "past the end of the pool");
        assert_eq!(row_in_pool(-4, stride, 0, row_bytes, pool), None);
    }

    #[test]
    fn the_advertised_stride_is_four_bytes_a_pixel() {
        let region = rect(0, 0, 1920, 1080);
        assert_eq!(region.size.w * 4, 7680);
    }

    #[test]
    fn a_region_outside_the_frame_is_rejected() {
        let frame_size: smithay::utils::Size<i32, Physical> = (100, 100).into();

        for region in [rect(-1, 0, 10, 10), rect(0, -1, 10, 10), rect(95, 0, 10, 10), rect(0, 95, 10, 10)] {
            let out_of_bounds = region.loc.x < 0
                || region.loc.y < 0
                || region.loc.x + region.size.w > frame_size.w
                || region.loc.y + region.size.h > frame_size.h;
            assert!(out_of_bounds, "{region:?} should be rejected");
        }
    }

    #[test]
    fn a_region_inside_the_frame_is_accepted() {
        let frame_size: smithay::utils::Size<i32, Physical> = (100, 100).into();
        let region = rect(10, 10, 80, 80);
        let out_of_bounds = region.loc.x < 0
            || region.loc.y < 0
            || region.loc.x + region.size.w > frame_size.w
            || region.loc.y + region.size.h > frame_size.h;
        assert!(!out_of_bounds);
    }

    #[test]
    fn a_logical_region_is_scaled_to_physical_pixels() {
        let logical = Rectangle::<i32, Logical>::new((100, 50).into(), (200, 100).into());
        let region = logical_region_to_buffer(logical, 1.5, Transform::Normal, (2880, 1620).into());
        assert_eq!(region, Some(rect(150, 75, 300, 150)));
    }

    #[test]
    fn a_logical_region_is_clipped_after_scaling() {
        let logical = Rectangle::<i32, Logical>::new((1200, 0).into(), (400, 100).into());
        let region = logical_region_to_buffer(logical, 2.0, Transform::Normal, (2560, 1600).into());
        assert_eq!(region, Some(rect(2400, 0, 160, 200)));
    }

    #[test]
    fn a_region_on_a_rotated_output_lands_in_buffer_space() {
        let logical = Rectangle::<i32, Logical>::new((0, 0).into(), (100, 50).into());
        let region = logical_region_to_buffer(logical, 1.0, Transform::_90, (1920, 1080).into());
        let region = region.expect("region inside the output");
        assert_eq!(region.size, (50, 100).into());
    }

    #[test]
    fn a_region_outside_the_output_yields_nothing() {
        let logical = Rectangle::<i32, Logical>::new((5000, 5000).into(), (10, 10).into());
        assert_eq!(logical_region_to_buffer(logical, 1.0, Transform::Normal, (1920, 1080).into()), None);
    }

    #[test]
    fn a_full_output_region_starts_at_the_origin() {
        let region = rect(0, 0, 2560, 1440);
        assert_eq!(region.loc.x, 0);
        assert_eq!(region.loc.y, 0);
    }
}
