use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;

use crate::pipeline::{element_exists, from_sound};

const BACKLOG_BYTES: usize = 512 << 20;
const KEEPALIVE: Duration = Duration::from_millis(250);
const FINISH_WAIT: gst::ClockTime = gst::ClockTime::from_seconds(60);
const COLORIMETRY: &str = "1:1:7:1";

const VIDEO: &str = "appsrc name=video is-live=true format=time block=false max-buffers=4 ! \
    x264enc name=encoder pass=quant quantizer=0 speed-preset=ultrafast key-int-max=300 \
    option-string=\"repeat-headers=0\" ! \
    video/x-h264,stream-format=avc,alignment=au ! queue ! mux.video_0 \
    mp4mux name=mux fragment-duration=1000 fragment-mode=first-moov-then-finalise ! filesink name=file";

const SOUND: &str = "pipewiresrc name=sound_source do-timestamp=true \
    stream-properties=\"props,stream.capture.sink=(string)true\" ! \
    queue name=sound_queue max-size-buffers=0 max-size-bytes=0 max-size-time=30000000000 ! \
    audioconvert name=sound_convert ! audioresample name=sound_resample ! \
    capsfilter name=sound_raw caps=\"audio/x-raw,format=S32LE,rate=48000,channels=2\" ! \
    avenc_alac name=sound_alac ! mux.audio_0";

const REQUIRED: &[(&str, &str)] =
    &[("appsrc", "gst-plugins-base"), ("x264enc", "gst-plugins-ugly"), ("mp4mux", "gst-plugins-good")];
const REQUIRED_SOUND: &[(&str, &str)] = &[("pipewiresrc", "gst-plugin-pipewire"), ("avenc_alac", "gst-libav")];

type Timed<T> = (Arc<T>, (u32, u32), Instant);

pub struct Recorder<T> {
    frames: mpsc::Sender<Timed<T>>,
    waiting: Arc<AtomicUsize>,
    last: Option<(Arc<T>, (u32, u32))>,
}

fn planar_stride(width: usize) -> usize {
    width.next_multiple_of(4)
}

fn planes(rgbx: &[u8], (width, height): (u32, u32)) -> Option<Vec<u8>> {
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || rgbx.len() != width * height * 4 {
        return None;
    }
    let stride = planar_stride(width);
    let mut out = vec![0; stride * height * 3];
    let (green, rest) = out.split_at_mut(stride * height);
    let (blue, red) = rest.split_at_mut(stride * height);
    let rows = green.chunks_exact_mut(stride).zip(blue.chunks_exact_mut(stride)).zip(red.chunks_exact_mut(stride));
    for (((green, blue), red), row) in rows.zip(rgbx.chunks_exact(width * 4)) {
        for (((green, blue), red), pixel) in green.iter_mut().zip(blue).zip(red).zip(row.chunks_exact(4)) {
            (*red, *green, *blue) = (pixel[0], pixel[1], pixel[2]);
        }
    }
    Some(out)
}

fn unescaped(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &byte in nal {
        zeros = match byte {
            3 if zeros >= 2 => 0,
            _ => {
                out.push(byte);
                if byte == 0 { zeros + 1 } else { 0 }
            }
        };
    }
    out
}

fn escaped(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + 4);
    let mut zeros = 0;
    for &byte in raw {
        if zeros == 2 && byte <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    out
}

fn marked_as_rgb(sps: &[u8]) -> Option<Vec<u8>> {
    const BITS: usize = 30;
    const BT709: u64 = 0x3501_0101;
    const RGB: u64 = 0x3701_0d00;
    let mut raw = unescaped(sps);
    let bit = |raw: &[u8], at: usize| u64::from(raw[at / 8] >> (7 - at % 8) & 1);
    let start = (0..(raw.len() * 8).checked_sub(BITS)?)
        .find(|start| (0..BITS).fold(0, |word, at| word << 1 | bit(&raw, start + at)) == BT709)?;
    for at in 0..BITS {
        let mask = 1 << (7 - (start + at) % 8);
        if RGB >> (BITS - 1 - at) & 1 == 1 {
            raw[(start + at) / 8] |= mask;
        } else {
            raw[(start + at) / 8] &= !mask;
        }
    }
    Some(escaped(&raw))
}

fn rgb_header(header: &[u8]) -> Option<Vec<u8>> {
    let length = usize::from(u16::from_be_bytes([*header.get(6)?, *header.get(7)?]));
    let sps = marked_as_rgb(header.get(8..8 + length)?)?;
    let mut out = header[..6].to_vec();
    out.extend(u16::try_from(sps.len()).ok()?.to_be_bytes());
    out.extend(sps);
    out.extend(&header[8 + length..]);
    Some(out)
}

fn rgb_caps(caps: &gst::CapsRef) -> Option<gst::Caps> {
    let header = caps.structure(0)?.get::<gst::Buffer>("codec_data").ok()?;
    let header = rgb_header(&header.map_readable().ok()?)?;
    let mut caps = caps.to_owned();
    let fields = caps.make_mut().structure_mut(0)?;
    fields.set("codec_data", gst::Buffer::from_mut_slice(header));
    fields.set("colorimetry", COLORIMETRY);
    Some(caps)
}

fn mark_as_rgb(encoder: &gst::Element) -> Option<()> {
    encoder.static_pad("src")?.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_, info| {
        let caps = info.event().and_then(|event| match event.view() {
            gst::EventView::Caps(caps) => Some(rgb_caps(caps.caps())),
            _ => None,
        });
        match caps {
            None => gst::PadProbeReturn::Ok,
            Some(Some(caps)) => {
                info.data = Some(gst::PadProbeData::Event(gst::event::Caps::new(&caps)));
                gst::PadProbeReturn::Ok
            }
            Some(None) => gst::PadProbeReturn::Drop,
        }
    })?;
    Some(())
}

struct Writer {
    pipeline: gst::Pipeline,
    video: gst_app::AppSrc,
    bus: gst::Bus,
    size: (u32, u32),
    started: Instant,
    last_pts: Option<Duration>,
    last: Option<gst::Buffer>,
}

impl Writer {
    fn open(path: &std::path::Path, size: (u32, u32), audio: bool, started: Instant) -> Result<Self, String> {
        let needed = REQUIRED.iter().chain(if audio { REQUIRED_SOUND } else { &[] });
        if let Some((name, package)) = needed.into_iter().find(|(name, _)| !element_exists(name)) {
            return Err(format!("GStreamer has no {name} element; install {package}"));
        }
        let text = if audio { format!("{VIDEO} {SOUND}") } else { VIDEO.to_string() };
        let pipeline = gst::parse::launch(&text)
            .map_err(|err| err.to_string())?
            .downcast::<gst::Pipeline>()
            .map_err(|_| "the recording pipeline is not a pipeline")?;
        let video = pipeline
            .by_name("video")
            .and_then(|element| element.downcast::<gst_app::AppSrc>().ok())
            .ok_or("the recording pipeline has no source")?;
        let bus = pipeline.bus().ok_or("the recording pipeline has no bus")?;
        pipeline.by_name("file").ok_or("the recording pipeline has no file")?.set_property("location", path);
        pipeline.by_name("encoder").and_then(|encoder| mark_as_rgb(&encoder)).ok_or("the encoder has no output")?;
        video.set_caps(Some(
            &gst::Caps::builder("video/x-raw")
                .field("format", "Y444")
                .field("width", i32::try_from(size.0).map_err(|err| err.to_string())?)
                .field("height", i32::try_from(size.1).map_err(|err| err.to_string())?)
                .field("framerate", gst::Fraction::new(0, 1))
                .field("pixel-aspect-ratio", gst::Fraction::new(1, 1))
                .field("colorimetry", "bt709")
                .build(),
        ));
        let clock = gst::SystemClock::obtain();
        pipeline.use_clock(Some(&clock));
        pipeline.set_start_time(gst::ClockTime::NONE);
        let age = gst::ClockTime::try_from(started.elapsed()).map_err(|err| err.to_string())?;
        pipeline.set_base_time(clock.time().saturating_sub(age));
        let writer = Self { pipeline, video, bus, size, started, last_pts: None, last: None };
        writer.pipeline.set_state(gst::State::Playing).map_err(|err| writer.failure().unwrap_or(err.to_string()))?;
        Ok(writer)
    }

    fn failure(&self) -> Option<String> {
        self.failure_within(gst::ClockTime::ZERO)
    }

    fn failure_within(&self, wait: gst::ClockTime) -> Option<String> {
        let message = self.bus.timed_pop_filtered(wait, &[gst::MessageType::Error])?;
        let gst::MessageView::Error(error) = message.view() else {
            return None;
        };
        if from_sound(message.src()) {
            self.end_sound();
            return None;
        }
        Some(error.error().to_string())
    }

    fn end_sound(&self) {
        if let Some(pad) = self.pipeline.by_name("mux").and_then(|mux| mux.static_pad("audio_0")) {
            pad.send_event(gst::event::Eos::new());
        }
    }

    fn write(&mut self, changed: Option<&[u8]>, at: Instant) -> Result<(), String> {
        while self.video.current_level_bytes() > 0 {
            if let Some(reason) = self.failure_within(gst::ClockTime::from_mseconds(2)) {
                return Err(reason);
            }
        }
        if let Some(reason) = self.failure() {
            return Err(reason);
        }
        let mut pts = at.saturating_duration_since(self.started);
        if let Some(last) = self.last_pts {
            pts = pts.max(last + Duration::from_millis(1));
        }
        self.last_pts = Some(pts);
        if let Some(rgbx) = changed {
            let pixels = planes(rgbx, self.size).ok_or("the recorded frame has the wrong size")?;
            self.last = Some(gst::Buffer::from_slice(pixels));
        }
        let mut buffer = self.last.as_ref().ok_or("nothing was recorded")?.copy();
        if let Some(buffer) = buffer.get_mut() {
            buffer.set_pts(gst::ClockTime::try_from(pts).ok());
        }
        self.video.push_buffer(buffer).map(|_| ()).map_err(|err| self.failure().unwrap_or(err.to_string()))
    }

    fn finish(self) -> Result<(), String> {
        let _ = self.video.end_of_stream();
        if let Some(sound) = self.pipeline.by_name("sound_source") {
            sound.send_event(gst::event::Eos::new());
        }
        loop {
            let message = self
                .bus
                .timed_pop_filtered(FINISH_WAIT, &[gst::MessageType::Eos, gst::MessageType::Error])
                .ok_or("the recording could not be finished in time")?;
            match message.view() {
                gst::MessageView::Error(_) if from_sound(message.src()) => self.end_sound(),
                gst::MessageView::Error(error) => return Err(error.error().to_string()),
                _ => return Ok(()),
            }
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn write_all<T: AsRef<[u8]>>(
    path: &std::path::Path, audio: bool, frames: &mpsc::Receiver<Timed<T>>, waiting: &AtomicUsize,
) -> Result<(), String> {
    gst::init().map_err(|err| err.to_string())?;
    let (mut frame, size, mut at) = frames.recv().map_err(|_| "nothing was recorded")?;
    let mut writer = Writer::open(path, size, audio, at)?;
    let mut queued = true;
    loop {
        writer.write(queued.then(|| (*frame).as_ref()), at)?;
        if queued {
            waiting.fetch_sub((*frame).as_ref().len(), Ordering::Relaxed);
        }
        match frames.recv_timeout(KEEPALIVE) {
            Ok((_, new_size, _)) if new_size != size => break,
            Ok((next, _, taken)) => (frame, at, queued) = (next, taken, true),
            Err(RecvTimeoutError::Timeout) => (at, queued) = (Instant::now(), false),
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    writer.finish()
}

impl<T: AsRef<[u8]> + Send + Sync + 'static> Recorder<T> {
    pub fn start(
        path: PathBuf, audio: bool, report: impl FnOnce(Result<(), String>) + Send + 'static,
    ) -> Result<Self, String> {
        let (frames, receiver) = mpsc::channel();
        let waiting = Arc::new(AtomicUsize::new(0));
        let taken = Arc::clone(&waiting);
        std::thread::Builder::new()
            .name("glide-record".into())
            .spawn(move || {
                let outcome = write_all::<T>(&path, audio, &receiver, &taken);
                drop(receiver);
                report(outcome);
            })
            .map_err(|err| err.to_string())?;
        Ok(Self { frames, waiting, last: None })
    }

    pub fn push(&mut self, pixels: Arc<T>, size: (u32, u32), at: Instant) -> Result<(), String> {
        let bytes = (*pixels).as_ref().len();
        self.last = Some((Arc::clone(&pixels), size));
        let waiting = self.waiting.load(Ordering::Relaxed);
        if waiting > 0 && waiting + bytes > BACKLOG_BYTES {
            return Err("the encoder is too slow, a frame was left out".into());
        }
        self.waiting.fetch_add(bytes, Ordering::Relaxed);
        self.frames.send((pixels, size, at)).map_err(|_| "the recording has already ended".to_string())
    }

    pub fn finish(mut self, at: Instant) {
        if let Some((pixels, size)) = self.last.take() {
            let _ = self.frames.send((pixels, size, at));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture((width, height): (u32, u32), seed: u32) -> Vec<u8> {
        (0..width * height)
            .flat_map(|at| {
                let mixed = (at + seed * 977).wrapping_mul(2_654_435_761);
                [(mixed >> 24) as u8, (mixed >> 13) as u8, (at % 256) as u8, 255]
            })
            .collect()
    }

    #[test]
    fn escaping_a_header_can_be_undone() {
        let raw = [0x67, 0, 0, 1, 0, 0, 0, 0, 3, 9, 0, 0, 3];
        assert_eq!(escaped(&raw), [0x67, 0, 0, 3, 1, 0, 0, 3, 0, 0, 3, 3, 9, 0, 0, 3, 3]);
        assert_eq!(unescaped(&escaped(&raw)), raw);
    }

    #[test]
    fn a_recording_gives_back_every_pixel_and_lasts_until_the_stop() {
        let size = (321, 203);
        let path = std::env::temp_dir().join(format!("glide record {}.mp4", std::process::id()));
        let (send, outcome) = mpsc::channel();
        let mut recorder = Recorder::start(path.clone(), false, move |result| {
            let _ = send.send(result);
        })
        .expect("recorder");
        let start = Instant::now();
        let pictures: Vec<_> = (0..12).map(|seed| picture(size, seed)).collect();
        for (at, pixels) in (0_u32..).zip(&pictures) {
            recorder.push(Arc::new(pixels.clone()), size, start + Duration::from_millis(17) * at).expect("push");
        }
        recorder.finish(start + Duration::from_secs(1));
        assert_eq!(outcome.recv_timeout(Duration::from_secs(20)), Ok(Ok(())));

        let reader = gst::parse::launch(
            "filesrc name=file ! qtdemux ! h264parse ! avdec_h264 ! appsink name=out sync=false max-buffers=0",
        )
        .expect("reader")
        .downcast::<gst::Pipeline>()
        .expect("pipeline");
        reader.by_name("file").expect("file").set_property("location", &path);
        let out = reader.by_name("out").expect("out").downcast::<gst_app::AppSink>().expect("appsink");
        reader.set_state(gst::State::Playing).expect("playing");
        let mut seen = Vec::new();
        while let Ok(sample) = out.pull_sample() {
            let caps = sample.caps().expect("caps").structure(0).expect("structure").to_owned();
            assert_eq!(caps.get::<&str>("format"), Ok("GBR"));
            let buffer = sample.buffer().expect("buffer");
            seen.push(buffer.map_readable().expect("map").to_vec());
        }
        let length = reader.query_duration::<gst::ClockTime>().expect("duration");
        let _ = reader.set_state(gst::State::Null);
        if std::env::var_os("GLIDE_KEEP_RECORDING").is_none() {
            let _ = std::fs::remove_file(&path);
        }
        assert_eq!(seen.len(), pictures.len());
        for (pixels, seen) in pictures.iter().zip(&seen) {
            let wanted = planes(pixels, size).expect("planes");
            let mut rows = wanted.chunks_exact(324).zip(seen.chunks_exact(324));
            assert_eq!(wanted.len(), seen.len());
            assert!(rows.all(|(wanted, seen)| wanted[..321] == seen[..321]), "a frame changed");
        }
        assert_eq!(length.mseconds(), 1000);
    }

    #[test]
    #[ignore = "needs a running PipeWire"]
    fn a_recording_with_sound_has_both_tracks() {
        let path = std::env::temp_dir().join(format!("glide-record-sound-{}.mp4", std::process::id()));
        let (send, outcome) = mpsc::channel();
        let mut recorder = Recorder::start(path.clone(), true, move |result| {
            let _ = send.send(result);
        })
        .expect("recorder");
        recorder.push(Arc::new(picture((640, 360), 0)), (640, 360), Instant::now()).expect("push");
        std::thread::sleep(Duration::from_secs(3));
        recorder.finish(Instant::now());
        assert_eq!(outcome.recv_timeout(Duration::from_secs(20)), Ok(Ok(())));
        let written = std::fs::read(&path).expect("file");
        if std::env::var_os("GLIDE_KEEP_RECORDING").is_none() {
            let _ = std::fs::remove_file(&path);
        }
        assert!(written.windows(4).any(|word| word == b"alac"));
    }

    #[test]
    #[ignore = "measures this computer, run it in release"]
    fn full_hd_at_sixty_frames_keeps_up() {
        let size = (1920, 1080);
        let path = std::env::temp_dir().join(format!("glide-record-speed-{}.mp4", std::process::id()));
        let (send, outcome) = mpsc::channel();
        let mut recorder = Recorder::start(path.clone(), false, move |result| {
            let _ = send.send(result);
        })
        .expect("recorder");
        let pictures: Vec<_> = (0..8).map(|seed| Arc::new(picture(size, seed))).collect();
        let start = Instant::now();
        for at in 0..600_u32 {
            let due = start + Duration::from_micros(16_667) * at;
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            recorder.push(Arc::clone(&pictures[at as usize % pictures.len()]), size, due).expect("kept up");
        }
        let backlog = recorder.waiting.load(Ordering::Relaxed) >> 20;
        recorder.finish(Instant::now());
        assert_eq!(outcome.recv_timeout(Duration::from_mins(1)), Ok(Ok(())));
        let written = std::fs::metadata(&path).map_or(0, |file| file.len()) >> 20;
        let _ = std::fs::remove_file(&path);
        println!("backlog {backlog} MiB, file {written} MiB");
        assert!(backlog < 100, "the encoder fell {backlog} MiB behind");
    }
}
