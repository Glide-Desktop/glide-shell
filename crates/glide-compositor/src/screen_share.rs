use std::collections::HashSet;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use glide_layout::WindowId;
use smithay::output::Output;

use crate::window::GlideWindow;

#[derive(Debug, Clone)]
pub struct Hidden<W = GlideWindow> {
    pub windows: Vec<W>,
    pub apps: HashSet<String>,
    pub pids: HashSet<i32>,
    pub allowed: HashSet<WindowId>,
}

impl<W> Hidden<W> {
    #[must_use]
    pub fn takes(&self, id: WindowId, app: Option<&str>, pid: Option<i32>) -> bool {
        let unknown = app.is_none_or(|app| app.starts_with(crate::dock::WINDOW_KEY_PREFIX));
        let same_app = app.is_some_and(|app| self.apps.iter().any(|hidden| hidden.eq_ignore_ascii_case(app)));
        let same_process = pid.is_some_and(|pid| self.pids.contains(&pid));
        !self.allowed.contains(&id) && (unknown || same_app || same_process)
    }
}

#[derive(Debug, Clone)]
pub enum ShareTarget<W = GlideWindow> {
    Screen { output: Output, hidden: Option<Hidden<W>> },
    Window { window: W, output: Output },
    MultiWindow { windows: Vec<W>, output: Output },
}

impl<W> ShareTarget<W> {
    #[must_use]
    pub fn output(&self) -> &Output {
        match self {
            Self::Screen { output, .. } | Self::Window { output, .. } | Self::MultiWindow { output, .. } => output,
        }
    }

    pub fn on_window_closed(&mut self, window: &W) -> bool
    where
        W: PartialEq,
    {
        match self {
            Self::Window { window: target_window, .. } => target_window != window,
            Self::MultiWindow { windows, .. } => {
                windows.retain(|w| w != window);
                !windows.is_empty()
            }
            Self::Screen { hidden, .. } => {
                if let Some(hidden) = hidden {
                    hidden.windows.retain(|w| w != window);
                }
                true
            }
        }
    }
}

const REMEMBERED_GRANTS: usize = 16;

#[derive(Debug, Clone)]
pub struct Grant<W = GlideWindow> {
    pub id: u64,
    pub app_id: Option<String>,
    pub target: ShareTarget<W>,
    pub cursor: bool,
}

impl<W> Grant<W> {
    #[must_use]
    pub fn is_for(&self, id: u64, app_id: Option<&str>) -> bool {
        self.id == id && self.app_id.as_deref() == app_id
    }
}

pub fn remember<W>(grants: &mut Vec<Grant<W>>, grant: Grant<W>) {
    if grants.len() >= REMEMBERED_GRANTS {
        grants.remove(0);
    }
    grants.push(grant);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareOptions {
    pub app_id: Option<String>,
    pub cursor: bool,
    pub framerate: u32,
}

pub trait ShareSink: Send {
    fn push_frame(&mut self, image: &Arc<glide_shell::image::Image>, pts: Duration) -> Result<(), String>;
    fn stop(self: Box<Self>);
}

#[derive(Debug)]
pub struct Update {
    pub stream_id: u64,
    pub event: glide_cast::share::Event,
}

pub type Report = Arc<dyn Fn(Update) + Send + Sync>;

pub struct Bytes(pub Arc<glide_shell::image::Image>);

impl AsRef<[u8]> for Bytes {
    fn as_ref(&self) -> &[u8] {
        &self.0.data
    }
}

pub struct PipeWireSink(glide_cast::share::Share<Bytes>);

impl PipeWireSink {
    pub fn start(stream_id: u64, size: (u32, u32), report: Report) -> Result<Self, String> {
        let name = format!("glide-share-{}-{stream_id}", std::process::id());
        glide_cast::share::Share::start(name, size, move |event| report(Update { stream_id, event })).map(Self)
    }
}

impl ShareSink for PipeWireSink {
    fn push_frame(&mut self, image: &Arc<glide_shell::image::Image>, _pts: Duration) -> Result<(), String> {
        self.0.push(Arc::new(Bytes(Arc::clone(image))), (image.width, image.height));
        Ok(())
    }

    fn stop(self: Box<Self>) {}
}

#[derive(Debug)]
pub struct ShareWaiter {
    pub stream: UnixStream,
    pub app_id: Option<String>,
    pub cursor: Option<bool>,
}

#[must_use]
pub fn filter_desktop_windows<T: PartialEq + Clone>(space_windows: &[T], whitelist: &[T]) -> Vec<T> {
    space_windows.iter().filter(|w| whitelist.contains(w)).cloned().collect()
}

pub use glide_share::grid::{multi_window_canvas, multi_window_slots};

#[derive(Debug, Default)]
pub struct Waiters(pub Vec<UnixStream>);

impl Drop for Waiters {
    fn drop(&mut self) {
        for waiter in &self.0 {
            crate::shot::refuse(waiter, "sharing stopped");
        }
    }
}

pub struct Stream<W = GlideWindow> {
    pub id: u64,
    pub node_id: u32,
    pub target: ShareTarget<W>,
    pub options: ShareOptions,
    pub started: Instant,
    pub last_capture: Option<Instant>,
    pub last_frame: Option<Arc<glide_shell::image::Image>>,
    pub sink: Option<Box<dyn ShareSink>>,
    pub waiters: Waiters,
    pub missed: bool,
    pub running: bool,
    pub capture: crate::backend::screenshot::Capture,
    pub dock: Option<crate::dock::Dock>,
}

impl<W> Stream<W> {
    #[must_use]
    pub fn new(id: u64, node_id: u32, target: ShareTarget<W>, options: ShareOptions, now: Instant) -> Self {
        Self {
            id,
            node_id,
            target,
            options,
            started: now,
            last_capture: None,
            last_frame: None,
            sink: None,
            waiters: Waiters::default(),
            missed: false,
            running: true,
            capture: crate::backend::screenshot::Capture::default(),
            dock: None,
        }
    }

    #[must_use]
    pub fn with_sink(mut self, sink: Box<dyn ShareSink>) -> Self {
        self.sink = Some(sink);
        self
    }

    #[must_use]
    pub fn source_kind(&self) -> glide_ipc::ShareSourceKind {
        match &self.target {
            ShareTarget::Screen { hidden: None, .. } => glide_ipc::ShareSourceKind::Screen,
            ShareTarget::Screen { hidden: Some(_), .. } => glide_ipc::ShareSourceKind::FilteredDesktop,
            ShareTarget::Window { .. } => glide_ipc::ShareSourceKind::Window,
            ShareTarget::MultiWindow { .. } => glide_ipc::ShareSourceKind::MultiWindow,
        }
    }

    #[must_use]
    pub fn windows(&self) -> &[W] {
        match &self.target {
            ShareTarget::Screen { .. } => &[],
            ShareTarget::Window { window, .. } => std::slice::from_ref(window),
            ShareTarget::MultiWindow { windows, .. } => windows,
        }
    }

    #[must_use]
    pub fn window_count(&self) -> usize {
        match &self.target {
            ShareTarget::Screen { .. } => 0,
            ShareTarget::Window { .. } => 1,
            ShareTarget::MultiWindow { windows, .. } => windows.len(),
        }
    }

    #[must_use]
    pub fn info(&self, size: (u32, u32)) -> glide_ipc::ShareStreamInfo {
        glide_ipc::ShareStreamInfo {
            stream_id: self.id,
            node_id: self.node_id,
            source_kind: self.source_kind(),
            width: size.0,
            height: size.1,
            window_count: self.window_count(),
            app_id: self.options.app_id.clone(),
        }
    }

    #[must_use]
    pub fn output(&self) -> &Output {
        self.target.output()
    }

    #[must_use]
    pub fn needs_frame(&self, output: &Output, now: Instant) -> bool {
        if self.output() != output {
            return false;
        }
        if self.last_frame.is_none() {
            return true;
        }
        if !self.running {
            return false;
        }
        let interval = Duration::from_micros(1_000_000 / u64::from(self.options.framerate.max(1)));
        self.last_capture.is_none_or(|last| now.saturating_duration_since(last) >= interval * 4 / 5)
    }

    pub fn note_pass(&mut self, output: &Output, now: Instant) {
        if self.output() == output {
            self.missed = self.running && !self.needs_frame(output, now);
        }
    }

    #[must_use]
    pub fn next_wake(&self) -> Option<Instant> {
        let interval = Duration::from_micros(1_000_000 / u64::from(self.options.framerate.max(1)));
        self.missed.then_some(self.last_capture? + interval)
    }

    pub fn deliver(&mut self, image: glide_shell::image::Image, now: Instant, report: Option<&Report>) {
        if self.last_frame.is_none()
            && let Some(report) = report
        {
            match PipeWireSink::start(self.id, (image.width, image.height), Arc::clone(report)) {
                Ok(sink) => self.sink = Some(Box::new(sink)),
                Err(reason) => {
                    report(Update { stream_id: self.id, event: glide_cast::share::Event::Failed(reason) });
                }
            }
        }
        self.accept_frame(Arc::new(image), now);
    }

    pub fn accept_frame(&mut self, frame: Arc<glide_shell::image::Image>, now: Instant) {
        self.last_capture = Some(now);
        self.missed = false;
        let pts = now.saturating_duration_since(self.started);
        if let Some(sink) = self.sink.as_mut()
            && let Err(err) = sink.push_frame(&frame, pts)
        {
            tracing::error!(%err, "screen share sink push_frame failed");
        }
        self.last_frame = Some(frame);
    }

    pub fn on_window_closed(&mut self, window: &W) -> bool
    where
        W: PartialEq,
    {
        self.target.on_window_closed(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Subpixel};
    use smithay::utils::{Point, Size};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn make_output(name: &str) -> Output {
        let output = Output::new(
            name.to_string(),
            PhysicalProperties {
                size: (1920, 1080).into(),
                subpixel: Subpixel::Unknown,
                make: "Glide".into(),
                model: "Virtual".into(),
                serial_number: "0x00".into(),
            },
        );
        output.change_current_state(Some(Mode { size: (1920, 1080).into(), refresh: 60000 }), None, None, None);
        output
    }

    struct MockSink {
        frames: Arc<AtomicUsize>,
        stopped: Arc<AtomicBool>,
    }

    impl ShareSink for MockSink {
        fn push_frame(&mut self, _image: &Arc<glide_shell::image::Image>, _pts: Duration) -> Result<(), String> {
            self.frames.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn stop(self: Box<Self>) {
            self.stopped.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn filter_desktop_windows_preserves_space_z_order_while_filtering() {
        let space_windows = vec![10, 20, 30, 40, 50];
        let whitelist = vec![40, 20];
        let result = filter_desktop_windows(&space_windows, &whitelist);
        assert_eq!(result, vec![20, 40]);
    }

    #[test]
    fn multi_window_slots_one_window_centered_fit() {
        let canvas = (1920, 1080);
        let sizes = [(800, 600)];
        let slots = multi_window_slots(canvas, &sizes);
        assert_eq!(slots.len(), 1);
        let slot = slots[0];
        assert_eq!(slot.size, Size::from((800.0, 600.0)));
        assert_eq!(slot.loc, Point::from((560.0, 240.0)));
        let shrunk = multi_window_slots((400, 300), &sizes);
        assert_eq!(shrunk[0].size, Size::from((400.0, 300.0)));
    }

    #[test]
    fn multi_window_slots_two_windows_side_by_side() {
        let canvas = (1920, 1080);
        let sizes = [(800, 600), (800, 600)];
        let slots = multi_window_slots(canvas, &sizes);
        assert_eq!(slots.len(), 2);
        assert!(slots[0].loc.x < slots[1].loc.x);
        assert_eq!(slots[0].loc.y, slots[1].loc.y);
        assert!(slots[0].loc.x + slots[0].size.w <= slots[1].loc.x);
    }

    #[test]
    fn multi_window_slots_three_and_four_windows_grid() {
        let canvas = (1920, 1080);
        let sizes3 = [(800, 600), (800, 600), (800, 600)];
        let slots3 = multi_window_slots(canvas, &sizes3);
        assert_eq!(slots3.len(), 3);
        assert!(slots3[0].loc.x < slots3[1].loc.x);
        assert!(slots3[0].loc.y < slots3[2].loc.y);

        let sizes4 = [(800, 600), (800, 600), (800, 600), (800, 600)];
        let slots4 = multi_window_slots(canvas, &sizes4);
        assert_eq!(slots4.len(), 4);
        assert_eq!(slots4[0].loc.y, slots4[1].loc.y);
        assert_eq!(slots4[2].loc.y, slots4[3].loc.y);
        assert!(slots4[0].loc.y < slots4[2].loc.y);
    }

    #[test]
    fn shared_windows_keep_their_own_pixels() {
        let sizes = [(1920, 1080), (801, 601), (640, 480)];
        let canvas = multi_window_canvas(&sizes, (3840, 2160));
        assert_eq!(canvas, (3840, 2160), "too large for the limit");
        let canvas = multi_window_canvas(&sizes, (8000, 8000));
        assert_eq!(canvas, (2 * 1920 + 48, 2 * 1080 + 48));
        for (slot, size) in multi_window_slots(canvas, &sizes).iter().zip(sizes) {
            assert_eq!(slot.size, Size::from((f64::from(size.0), f64::from(size.1))));
            assert_eq!((slot.loc.x.fract(), slot.loc.y.fract()), (0.0, 0.0));
        }
    }

    #[test]
    fn stream_lifecycle_accept_frame_and_needs_frame() {
        let output = make_output("DP-1");
        let other_output = make_output("HDMI-A-1");
        let options = ShareOptions { app_id: Some("test.app".into()), cursor: true, framerate: 30 };
        let now = Instant::now();
        let target: ShareTarget = ShareTarget::Screen { output: output.clone(), hidden: None };

        let frames = Arc::new(AtomicUsize::new(0));
        let stopped = Arc::new(AtomicBool::new(false));
        let mock_sink = Box::new(MockSink { frames: Arc::clone(&frames), stopped: Arc::clone(&stopped) });

        let mut stream = Stream::new(1, 10, target, options, now).with_sink(mock_sink);

        assert_eq!(stream.source_kind(), glide_ipc::ShareSourceKind::Screen);
        assert_eq!(stream.window_count(), 0);
        assert_eq!(stream.output(), &output);
        assert!(!stream.needs_frame(&other_output, now));
        assert!(stream.needs_frame(&output, now));

        let frame = Arc::new(glide_shell::image::Image::new(100, 100).unwrap());
        stream.accept_frame(Arc::clone(&frame), now);

        assert_eq!(frames.load(Ordering::SeqCst), 1);
        assert!(stream.last_frame.is_some());

        let immediate = now + Duration::from_millis(10);
        assert!(!stream.needs_frame(&output, immediate));

        assert_eq!(stream.next_wake(), None, "nothing changed since the last frame");
        stream.running = false;
        assert!(!stream.needs_frame(&output, now + Duration::from_secs(5)), "nobody is watching");
        stream.note_pass(&output, immediate);
        assert_eq!(stream.next_wake(), None, "a paused viewer is not woken for");
        stream.running = true;
        stream.note_pass(&output, immediate);
        assert!(stream.next_wake().is_some(), "the change is taken once the interval has passed");
        stream.missed = true;
        assert!(stream.next_wake().is_some_and(|at| at > immediate));

        let later = now + Duration::from_millis(35);
        assert!(stream.needs_frame(&output, later));

        let info = stream.info((1920, 1080));
        assert_eq!(info.stream_id, 1);
        assert_eq!(info.node_id, 10);
        assert_eq!(info.source_kind, glide_ipc::ShareSourceKind::Screen);
        assert_eq!(info.width, 1920);
        assert_eq!(info.height, 1080);
        assert_eq!(info.window_count, 0);
        assert_eq!(info.app_id.as_deref(), Some("test.app"));

        let sink = stream.sink.take().unwrap();
        sink.stop();
        assert!(stopped.load(Ordering::SeqCst));
    }

    #[test]
    fn closed_windows_leave_a_share_and_end_it_when_none_is_left() {
        let output = make_output("DP-1");
        let options = ShareOptions { app_id: None, cursor: true, framerate: 30 };
        let now = Instant::now();

        let window_target = ShareTarget::Window { window: 100u32, output: output.clone() };
        let mut window_stream = Stream::new(1, 1, window_target, options.clone(), now);
        assert_eq!(window_stream.window_count(), 1);
        assert!(window_stream.on_window_closed(&999));
        assert!(!window_stream.on_window_closed(&100));

        let multi_target = ShareTarget::MultiWindow { windows: vec![10, 20, 30], output: output.clone() };
        let mut multi_stream = Stream::new(2, 2, multi_target, options.clone(), now);
        assert_eq!(multi_stream.window_count(), 3);
        assert!(multi_stream.on_window_closed(&20));
        assert_eq!(multi_stream.window_count(), 2);
        assert!(multi_stream.on_window_closed(&10));
        assert_eq!(multi_stream.window_count(), 1);
        assert!(!multi_stream.on_window_closed(&30));
        assert_eq!(multi_stream.window_count(), 0);

        let id = WindowId::from_u64;
        let hidden = Hidden {
            windows: vec![10],
            apps: HashSet::from(["org.telegram.desktop".into()]),
            pids: HashSet::from([4242]),
            allowed: HashSet::from([id(11)]),
        };
        let hiding = ShareTarget::Screen { hidden: Some(hidden), output: output.clone() };
        let mut hiding = Stream::new(3, 3, hiding, options.clone(), now);
        assert_eq!(hiding.source_kind(), glide_ipc::ShareSourceKind::FilteredDesktop);
        assert!(hiding.on_window_closed(&10));
        let ShareTarget::Screen { hidden: Some(hidden), .. } = &hiding.target else { panic!("still hiding") };
        assert!(hidden.windows.is_empty(), "the closing animation of a hidden window stays out");
        assert!(hidden.takes(id(12), Some("Org.Telegram.Desktop"), None), "a window opened later stays out too");
        assert!(hidden.takes(id(13), Some("another-id"), Some(4242)), "so does any window of the same process");
        assert!(hidden.takes(id(14), Some("window-14"), None), "and one whose app is not known yet");
        assert!(!hidden.takes(id(11), Some("org.telegram.desktop"), Some(4242)), "a window left visible stays visible");
        assert!(!hidden.takes(id(15), Some("firefox"), Some(7)), "other apps are shown");

        let screen_target = ShareTarget::Screen { output, hidden: None };
        let mut screen_stream = Stream::new(4, 4, screen_target, options, now);
        assert!(screen_stream.on_window_closed(&10));
    }

    #[test]
    fn a_grant_is_for_one_share_of_one_app_and_the_oldest_ones_are_forgotten() {
        let output = make_output("DP-1");
        let grant = |id| Grant {
            id,
            app_id: Some("google-chrome".into()),
            target: ShareTarget::Window { window: 100u32, output: output.clone() },
            cursor: true,
        };
        assert!(grant(3).is_for(3, Some("google-chrome")));
        assert!(!grant(3).is_for(4, Some("google-chrome")));
        assert!(!grant(3).is_for(3, Some("com.obsproject.Studio")));
        assert!(!grant(3).is_for(3, None));

        let mut grants = Vec::new();
        for id in 1..=20 {
            remember(&mut grants, grant(id));
        }
        let kept: Vec<u64> = grants.iter().map(|grant| grant.id).collect();
        assert_eq!(kept, (5..=20).collect::<Vec<u64>>());
    }
}
