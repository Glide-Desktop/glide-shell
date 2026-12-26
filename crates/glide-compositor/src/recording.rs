use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::output::Output;

use crate::window::GlideWindow;

const FRAME_INTERVAL: Duration = Duration::from_micros(1_000_000 / 60);

#[derive(Debug, Clone)]
pub enum Target {
    Screen(Output),
    FilteredDesktop { output: Output, windows: Vec<GlideWindow> },
    Area { output: Output, area: crate::shot::model::Area },
    Window { window: GlideWindow, output: Output },
}

impl Target {
    #[must_use]
    pub fn output(&self) -> &Output {
        match self {
            Self::Screen(output)
            | Self::FilteredDesktop { output, .. }
            | Self::Area { output, .. }
            | Self::Window { output, .. } => output,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub audio: bool,
    pub cursor: bool,
}

#[derive(Debug, Clone)]
pub struct SavedRecording {
    pub path: PathBuf,
    pub duration: Duration,
    pub preview: Option<Arc<glide_shell::image::Image>>,
}

pub trait RecorderSink: Send {
    fn push_frame(&mut self, image: &Arc<glide_shell::image::Image>, at: Instant) -> Result<(), String>;
    fn finish(self: Box<Self>, at: Instant);
}

#[derive(Debug)]
pub struct Finished {
    pub path: PathBuf,
    pub result: Result<(), String>,
}

pub type Report = Arc<dyn Fn(Finished) + Send + Sync>;

struct FileSink(glide_cast::record::Recorder<crate::screen_share::Bytes>);

impl RecorderSink for FileSink {
    fn push_frame(&mut self, image: &Arc<glide_shell::image::Image>, at: Instant) -> Result<(), String> {
        self.0.push(Arc::new(crate::screen_share::Bytes(Arc::clone(image))), (image.width, image.height), at)
    }

    fn finish(self: Box<Self>, at: Instant) {
        self.0.finish(at);
    }
}

pub fn parse_user_dirs_videos(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("XDG_VIDEOS_DIR=").map(|value| value.trim().trim_matches('"')))?;
    if let Some(rest) = value.strip_prefix("$HOME") {
        let rest = rest.trim_start_matches('/');
        return Some(if rest.is_empty() { home.to_path_buf() } else { home.join(rest) });
    }
    value.starts_with('/').then(|| PathBuf::from(value))
}

pub fn pick_videos_dir_from(home: &Path, videos_override: Option<&Path>) -> PathBuf {
    let videos = videos_override.map_or_else(|| home.join("Videos"), Path::to_path_buf);
    if !videos.is_dir()
        && let Err(err) = std::fs::create_dir_all(&videos)
    {
        tracing::warn!(?err, dir = %videos.display(), "could not create the videos folder, saving into home");
    }
    if videos.is_dir() { videos } else { home.to_path_buf() }
}

pub fn pick_videos_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    let videos_override = std::env::var_os("XDG_VIDEOS_DIR").map(PathBuf::from).or_else(|| {
        let user_dirs = glide_config::xdg_path("", "user-dirs.dirs")?;
        parse_user_dirs_videos(&std::fs::read_to_string(user_dirs).ok()?, &home)
    });
    pick_videos_dir_from(&home, videos_override.as_deref())
}

pub fn next_recording_path() -> PathBuf {
    let dir = pick_videos_dir();
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    dir.join(format!("glide-recording-{timestamp}.mp4"))
}

pub struct Session {
    pub started: Instant,
    pub target: Target,
    pub options: Options,
    pub path: PathBuf,
    pub first_frame: Option<Arc<glide_shell::image::Image>>,
    pub last_capture: Option<Instant>,
    pub missed: bool,
    pub skipped: u32,
    pub capture: crate::backend::screenshot::Capture,
    pub sink: Option<Box<dyn RecorderSink>>,
}

impl Session {
    pub fn new(target: Target, options: Options, now: Instant) -> Self {
        Self {
            started: now,
            target,
            options,
            path: next_recording_path(),
            first_frame: None,
            last_capture: None,
            missed: false,
            skipped: 0,
            capture: crate::backend::screenshot::Capture::default(),
            sink: None,
        }
    }

    #[must_use]
    pub fn with_sink(mut self, sink: Box<dyn RecorderSink>) -> Self {
        self.sink = Some(sink);
        self
    }

    #[must_use]
    pub fn output(&self) -> &Output {
        self.target.output()
    }

    #[must_use]
    pub fn elapsed(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    #[must_use]
    pub fn needs_frame(&self, output: &Output, now: Instant) -> bool {
        if self.output() != output {
            return false;
        }
        if self.first_frame.is_none() {
            return true;
        }
        self.sink.is_some()
            && self.last_capture.is_none_or(|last| now.saturating_duration_since(last) >= FRAME_INTERVAL * 4 / 5)
    }

    #[must_use]
    pub fn next_wake(&self) -> Option<Instant> {
        self.missed.then_some(self.last_capture? + FRAME_INTERVAL)
    }

    pub fn deliver(&mut self, image: glide_shell::image::Image, now: Instant, report: Option<&Report>) {
        if self.first_frame.is_none()
            && let Some(report) = report
        {
            let (path, done) = (self.path.clone(), Arc::clone(report));
            let finished = move |result| done(Finished { path, result });
            match glide_cast::record::Recorder::start(self.path.clone(), self.options.audio, finished) {
                Ok(recorder) => self.sink = Some(Box::new(FileSink(recorder))),
                Err(reason) => report(Finished { path: self.path.clone(), result: Err(reason) }),
            }
        }
        self.accept_frame(&Arc::new(image), now);
    }

    pub fn accept_frame(&mut self, frame: &Arc<glide_shell::image::Image>, now: Instant) {
        if self.first_frame.is_none() {
            self.first_frame = Some(Arc::clone(frame));
        }
        self.last_capture = Some(now);
        self.missed = false;
        if let Some(sink) = self.sink.as_mut()
            && let Err(err) = sink.push_frame(frame, now)
        {
            self.skipped += 1;
            tracing::debug!(%err, "a recorded frame was skipped");
        }
    }

    #[must_use]
    pub fn uses_window(&self, window: &GlideWindow) -> bool {
        match &self.target {
            Target::Window { window: target_window, .. } => target_window == window,
            Target::FilteredDesktop { windows, .. } => windows.iter().any(|w| w == window),
            _ => false,
        }
    }

    pub fn on_window_closed(&mut self, window: &GlideWindow) -> bool {
        match &mut self.target {
            Target::Window { window: target_window, .. } => target_window != window,
            Target::FilteredDesktop { windows, .. } => {
                windows.retain(|w| w != window);
                true
            }
            Target::Screen(_) | Target::Area { .. } => true,
        }
    }

    pub fn finish(mut self, now: Instant) -> SavedRecording {
        let duration = self.elapsed(now);
        if self.skipped > 0 {
            tracing::warn!(skipped = self.skipped, "the recording is missing frames");
        }
        if let Some(sink) = self.sink.take() {
            sink.finish(now);
        }
        SavedRecording { path: self.path, duration, preview: self.first_frame }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::output::{Mode, PhysicalProperties, Subpixel};
    use smithay::utils::{Point, Rectangle, Size};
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
        finished: Arc<AtomicBool>,
    }

    impl RecorderSink for MockSink {
        fn push_frame(&mut self, _image: &Arc<glide_shell::image::Image>, _at: Instant) -> Result<(), String> {
            self.frames.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn finish(self: Box<Self>, _at: Instant) {
            self.finished.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn parse_user_dirs_videos_supports_dollar_home_and_absolute_paths() {
        let home = Path::new("/home/test");
        let text = "XDG_VIDEOS_DIR=\"$HOME/Відео\"\nXDG_MUSIC_DIR=\"$HOME/Музика\"\n";
        assert_eq!(parse_user_dirs_videos(text, home), Some(PathBuf::from("/home/test/Відео")));
        assert_eq!(
            parse_user_dirs_videos("XDG_VIDEOS_DIR=\"/mnt/media/videos\"", home),
            Some(PathBuf::from("/mnt/media/videos"))
        );
        assert_eq!(parse_user_dirs_videos("XDG_PICTURES_DIR=\"$HOME/Pics\"", home), None);
    }

    #[test]
    fn next_recording_path_generates_mp4_extension() {
        let path = next_recording_path();
        assert_eq!(path.extension().and_then(|s| s.to_str()), Some("mp4"));
        assert!(path.file_name().and_then(|s| s.to_str()).unwrap().starts_with("glide-recording-"));
    }

    #[test]
    fn session_lifecycle_elapsed_and_finish() {
        let output = make_output("DP-1");
        let target = Target::Screen(output.clone());
        let options = Options { audio: true, cursor: false };
        let now = Instant::now();
        let session = Session::new(target, options, now);

        assert_eq!(session.output(), &output);
        assert_eq!(session.options, options);
        assert_eq!(session.first_frame, None);
        let future = now + Duration::from_secs(3);
        assert_eq!(session.elapsed(future), Duration::from_secs(3));

        let saved = session.finish(future);
        assert_eq!(saved.duration, Duration::from_secs(3));
        assert!(saved.preview.is_none());
    }

    #[test]
    fn session_needs_frame_and_accept_frame_captures_first_frame_and_notifies_sink() {
        let output1 = make_output("DP-1");
        let output2 = make_output("DP-2");
        let target = Target::Screen(output1.clone());
        let options = Options { audio: false, cursor: true };
        let now = Instant::now();

        let frames_count = Arc::new(AtomicUsize::new(0));
        let finished_flag = Arc::new(AtomicBool::new(false));
        let mock_sink = Box::new(MockSink { frames: Arc::clone(&frames_count), finished: Arc::clone(&finished_flag) });

        let mut session = Session::new(target, options, now).with_sink(mock_sink);

        assert!(!session.needs_frame(&output2, now));
        assert!(session.needs_frame(&output1, now));

        let image = Arc::new(glide_shell::image::Image::new(100, 100).expect("image creation"));
        session.accept_frame(&image, now);

        assert!(session.first_frame.is_some());
        assert_eq!(frames_count.load(Ordering::SeqCst), 1);

        let immediate = now + Duration::from_millis(5);
        assert!(!session.needs_frame(&output1, immediate));
        assert_eq!(session.next_wake(), None);
        session.missed = true;
        assert!(session.next_wake().is_some_and(|at| at > immediate));

        let later = now + Duration::from_millis(20);
        assert!(session.needs_frame(&output1, later));

        let saved = session.finish(later);
        assert!(finished_flag.load(Ordering::SeqCst));
        assert!(saved.preview.is_some());
    }

    #[test]
    fn target_output_and_area_extraction() {
        let output = make_output("HDMI-A-1");
        let area = Rectangle::new(Point::from((10.0, 20.0)), Size::from((400.0, 300.0)));
        let target = Target::Area { output: output.clone(), area };
        assert_eq!(target.output(), &output);
    }
}
