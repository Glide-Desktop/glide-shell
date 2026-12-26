use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use pipewire::context::ContextRc;
use pipewire::loop_::Timeout;
use pipewire::main_loop::MainLoopRc;
use pipewire::properties::properties;
use pipewire::spa::param::ParamType;
use pipewire::spa::param::format::{FormatProperties, MediaSubtype, MediaType};
use pipewire::spa::param::video::{VideoFormat, VideoInfoRaw};
use pipewire::spa::pod::serialize::PodSerializer;
use pipewire::spa::pod::{ChoiceValue, Object, Pod, Property, Value, object, property};
use pipewire::spa::sys;
use pipewire::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Direction, Fraction, Rectangle, SpaTypes};
use pipewire::stream::{Stream, StreamFlags, StreamRc, StreamState};

const KEEPALIVE: Duration = Duration::from_secs(1);
const RETRY: Duration = Duration::from_millis(16);
const MAX_FRAMERATE: Fraction = Fraction { num: 60, denom: 1 };

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Ready(u32),
    Rate(u32),
    Running(bool),
    Failed(String),
}

enum Message<T> {
    Frame(Arc<T>, (u32, u32)),
    Stop,
}

pub struct Share<T: 'static> {
    messages: pipewire::channel::Sender<Message<T>>,
}

type Agreed = ((u32, u32), VideoFormat, u32);

struct Shown<T> {
    frame: Option<(Arc<T>, (u32, u32))>,
    offered: (u32, u32),
    agreed: Option<Agreed>,
    ready: bool,
    streaming: bool,
    retry: Duration,
    due: Option<Instant>,
    stopped: bool,
    failure: Option<String>,
}

impl<T> Shown<T> {
    const fn new(offered: (u32, u32)) -> Self {
        Self {
            frame: None,
            offered,
            agreed: None,
            ready: false,
            streaming: false,
            retry: RETRY,
            due: None,
            stopped: false,
            failure: None,
        }
    }

    fn paused(&mut self, node: u32) -> Event {
        (self.streaming, self.due) = (false, None);
        if std::mem::replace(&mut self.ready, true) { Event::Running(false) } else { Event::Ready(node) }
    }

    fn started(&mut self, now: Instant) {
        (self.streaming, self.due) = (true, Some(now + RETRY));
    }

    fn agree(&mut self, agreed: Option<Agreed>, now: Instant) {
        self.agreed = agreed;
        if self.streaming {
            self.due = Some(now + RETRY);
        }
    }

    fn sent(&mut self, starved: bool, now: Instant) {
        let wait = if starved { self.retry } else { KEEPALIVE };
        self.retry = if starved { (self.retry * 2).min(KEEPALIVE) } else { RETRY };
        self.due = self.streaming.then(|| now + wait);
    }

    fn take_due(&mut self, now: Instant) -> bool {
        let due = self.due.is_some_and(|at| at <= now);
        if due {
            self.due = Some(now + KEEPALIVE);
        }
        due
    }

    fn wait(&self, now: Instant) -> Timeout {
        self.due.map_or(Timeout::Infinite, |at| {
            Timeout::Finite(at.saturating_duration_since(now) + Duration::from_millis(1))
        })
    }
}

fn bytes(object: Object) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(object))
        .map(|(cursor, _)| cursor.into_inner())
        .map_err(|err| err.to_string())
}

fn format((width, height): (u32, u32)) -> Result<Vec<u8>, String> {
    bytes(object!(
        SpaTypes::ObjectParamFormat,
        ParamType::EnumFormat,
        property!(FormatProperties::MediaType, Id, MediaType::Video),
        property!(FormatProperties::MediaSubtype, Id, MediaSubtype::Raw),
        property!(
            FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::RGBx,
            VideoFormat::RGBx,
            VideoFormat::BGRx,
            VideoFormat::RGBA,
            VideoFormat::BGRA
        ),
        property!(FormatProperties::VideoSize, Rectangle, Rectangle { width, height }),
        property!(FormatProperties::VideoFramerate, Fraction, Fraction { num: 0, denom: 1 }),
        property!(
            FormatProperties::VideoMaxFramerate,
            Choice,
            Range,
            Fraction,
            MAX_FRAMERATE,
            Fraction { num: 1, denom: 1 },
            MAX_FRAMERATE
        ),
    ))
}

fn buffers((width, height): (u32, u32)) -> Result<Vec<u8>, String> {
    let stride = i32::try_from(width * 4).map_err(|err| err.to_string())?;
    let size = i32::try_from(u64::from(width) * u64::from(height) * 4).map_err(|err| err.to_string())?;
    let choice = |choice| Value::Choice(ChoiceValue::Int(Choice(ChoiceFlags::empty(), choice)));
    let memory = 1 << sys::SPA_DATA_MemFd;
    bytes(Object {
        type_: SpaTypes::ObjectParamBuffers.as_raw(),
        id: ParamType::Buffers.as_raw(),
        properties: vec![
            Property::new(sys::SPA_PARAM_BUFFERS_buffers, choice(ChoiceEnum::Range { default: 4, min: 2, max: 8 })),
            Property::new(sys::SPA_PARAM_BUFFERS_blocks, Value::Int(1)),
            Property::new(sys::SPA_PARAM_BUFFERS_size, Value::Int(size)),
            Property::new(sys::SPA_PARAM_BUFFERS_stride, Value::Int(stride)),
            Property::new(
                sys::SPA_PARAM_BUFFERS_dataType,
                choice(ChoiceEnum::Flags { default: memory, flags: vec![memory] }),
            ),
        ],
    })
}

fn offer(stream: &Stream, param: Result<Vec<u8>, String>) -> Result<(), String> {
    let param = param?;
    let pod = Pod::from_bytes(&param).ok_or("a PipeWire parameter could not be built")?;
    stream.update_params(&mut [pod]).map_err(|err| err.to_string())
}

fn copy(pixels: &[u8], out: &mut [u8], format: VideoFormat) {
    if format == VideoFormat::BGRx || format == VideoFormat::BGRA {
        for (from, to) in pixels.chunks_exact(4).zip(out.chunks_exact_mut(4)) {
            to.copy_from_slice(&[from[2], from[1], from[0], from[3]]);
        }
    } else {
        out[..pixels.len()].copy_from_slice(pixels);
    }
}

fn send<T: AsRef<[u8]>>(stream: &Stream, shown: &Shown<T>) -> bool {
    let (Some((pixels, size)), Some((agreed, format, _))) = (&shown.frame, shown.agreed) else {
        return false;
    };
    let pixels = (**pixels).as_ref();
    if *size != agreed || pixels.len() as u64 != u64::from(size.0) * u64::from(size.1) * 4 {
        return false;
    }
    let Some(mut buffer) = stream.dequeue_buffer() else {
        return true;
    };
    let Some(data) = buffer.datas_mut().first_mut() else {
        return false;
    };
    let mut written = 0;
    if let Some(out) = data.data()
        && out.len() >= pixels.len()
    {
        copy(pixels, out, format);
        written = pixels.len();
    }
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = i32::try_from(size.0 * 4).unwrap_or(0);
    *chunk.size_mut() = u32::try_from(written).unwrap_or(0);
    false
}

fn agreed(param: &Pod) -> Option<Agreed> {
    let mut info = VideoInfoRaw::new();
    info.parse(param).ok()?;
    Some(((info.size().width, info.size().height), info.format(), frames_a_second(info.max_framerate())))
}

fn frames_a_second(most: Fraction) -> u32 {
    if most.num == 0 || most.denom == 0 {
        return MAX_FRAMERATE.num;
    }
    most.num.div_ceil(most.denom).clamp(1, MAX_FRAMERATE.num)
}

fn serve<T: AsRef<[u8]> + Send + Sync + 'static>(
    messages: pipewire::channel::Receiver<Message<T>>, name: &str, size: (u32, u32),
    report: &Rc<impl Fn(Event) + 'static>,
) -> Result<(), String> {
    pipewire::init();
    let error = |err: pipewire::Error| err.to_string();
    let main_loop = MainLoopRc::new(None).map_err(error)?;
    let context = ContextRc::new(&main_loop, None).map_err(error)?;
    let core = context.connect_rc(None).map_err(error)?;
    let stream = StreamRc::new(
        core,
        name,
        properties! {
            *pipewire::keys::NODE_NAME => name,
            *pipewire::keys::NODE_DESCRIPTION => "Glide",
            *pipewire::keys::MEDIA_CLASS => "Video/Source",
            *pipewire::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(error)?;
    let shown = Rc::new(RefCell::new(Shown::new(size)));

    let fail = {
        let shown = Rc::clone(&shown);
        move |reason: String| {
            let mut shown = shown.borrow_mut();
            shown.failure.get_or_insert(reason);
            shown.stopped = true;
        }
    };
    let _listener = stream
        .add_local_listener_with_user_data(())
        .state_changed({
            let (shown, report, fail) = (Rc::clone(&shown), Rc::clone(report), fail.clone());
            move |stream, (), _, state| match state {
                StreamState::Error(reason) => fail(reason),
                StreamState::Unconnected => fail("the PipeWire connection was lost".into()),
                StreamState::Connecting => {}
                StreamState::Paused => {
                    let event = shown.borrow_mut().paused(stream.node_id());
                    report(event);
                }
                StreamState::Streaming => {
                    shown.borrow_mut().started(Instant::now());
                    report(Event::Running(true));
                    let _ = stream.trigger_process();
                }
            }
        })
        .param_changed({
            let (shown, report, fail) = (Rc::clone(&shown), Rc::clone(report), fail.clone());
            move |stream, (), id, param| {
                if id != ParamType::Format.as_raw() {
                    return;
                }
                let agreed = param.and_then(agreed);
                shown.borrow_mut().agree(agreed, Instant::now());
                let Some((size, _, rate)) = agreed else {
                    return;
                };
                report(Event::Rate(rate));
                if let Err(reason) = offer(stream, buffers(size)) {
                    fail(reason);
                }
            }
        })
        .process({
            let shown = Rc::clone(&shown);
            move |stream, ()| {
                let starved = send(stream, &shown.borrow());
                shown.borrow_mut().sent(starved, Instant::now());
            }
        })
        .register()
        .map_err(error)?;

    let first = format(size)?;
    let mut params = [Pod::from_bytes(&first).ok_or("a PipeWire parameter could not be built")?];
    stream
        .connect(Direction::Output, None, StreamFlags::DRIVER | StreamFlags::MAP_BUFFERS, &mut params)
        .map_err(error)?;

    let _messages = messages.attach(main_loop.loop_(), {
        let (shown, stream) = (Rc::clone(&shown), stream.clone());
        move |message| {
            let Message::Frame(pixels, size) = message else {
                shown.borrow_mut().stopped = true;
                return;
            };
            let (resized, streaming) = {
                let mut shown = shown.borrow_mut();
                shown.frame = Some((pixels, size));
                shown.due = shown.streaming.then(|| Instant::now() + RETRY);
                (std::mem::replace(&mut shown.offered, size) != size, shown.streaming)
            };
            if !resized {
                if streaming {
                    let _ = stream.trigger_process();
                }
            } else if let Err(reason) = offer(&stream, format(size)) {
                fail(reason);
            }
        }
    });
    run(&main_loop, &stream, &shown);
    let failure = shown.borrow_mut().failure.take();
    failure.map_or(Ok(()), Err)
}

fn run<T>(main_loop: &MainLoopRc, stream: &Stream, shown: &RefCell<Shown<T>>) {
    let driver = main_loop.loop_();
    // SAFETY: paired with the leave below, on the same thread. The loop has to stay entered between
    // iterations: PipeWire's data thread runs `process` itself while no thread owns the loop.
    unsafe { driver.enter() };
    while !shown.borrow().stopped {
        let wait = shown.borrow().wait(Instant::now());
        // SAFETY: the loop is entered from just above until the leave below.
        unsafe { driver.iterate_unguarded(wait) };
        let due = shown.borrow_mut().take_due(Instant::now());
        if due {
            let _ = stream.trigger_process();
        }
    }
    // SAFETY: paired with the enter above.
    unsafe { driver.leave() };
}

impl<T: AsRef<[u8]> + Send + Sync + 'static> Share<T> {
    pub fn start(name: String, size: (u32, u32), report: impl Fn(Event) + Send + 'static) -> Result<Self, String> {
        let (messages, receiver) = pipewire::channel::channel();
        std::thread::Builder::new()
            .name("glide-share".into())
            .spawn(move || {
                let report = Rc::new(report);
                if let Err(reason) = serve(receiver, &name, size, &report) {
                    report(Event::Failed(reason));
                }
            })
            .map_err(|err| err.to_string())?;
        Ok(Self { messages })
    }

    pub fn push(&self, pixels: Arc<T>, size: (u32, u32)) {
        let _ = self.messages.send(Message::Frame(pixels, size));
    }
}

impl<T> Drop for Share<T> {
    fn drop(&mut self) {
        let _ = self.messages.send(Message::Stop);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;

    fn picture((width, height): (u32, u32), seed: u32) -> Vec<u8> {
        (0..width * height)
            .flat_map(|at| {
                let [first, second, third, _] = (at + seed).wrapping_mul(2_654_435_761).to_le_bytes();
                [first, second, third, 255]
            })
            .collect()
    }

    #[test]
    fn a_swapped_format_keeps_every_channel() {
        let mut out = [0; 8];
        copy(&[1, 2, 3, 4, 5, 6, 7, 8], &mut out, VideoFormat::BGRx);
        assert_eq!(out, [3, 2, 1, 4, 7, 6, 5, 8]);
        copy(&[1, 2, 3, 4, 5, 6, 7, 8], &mut out, VideoFormat::RGBx);
        assert_eq!(out, [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn a_still_share_repeats_slowly_and_a_missing_buffer_is_tried_again_soon() {
        let now = Instant::now();
        let mut shown = Shown::<Vec<u8>>::new((1, 1));
        shown.sent(false, now);
        assert_eq!(shown.due, None, "nobody is watching, so nothing is woken");
        shown.streaming = true;
        shown.sent(false, now);
        assert_eq!(shown.due, Some(now + KEEPALIVE));
        assert!(!shown.take_due(now));
        assert!(shown.take_due(now + KEEPALIVE));
        assert_eq!(shown.due, Some(now + KEEPALIVE * 2), "it does not spin if nothing is sent");
        shown.sent(true, now);
        assert_eq!(shown.due, Some(now + RETRY));
        shown.sent(true, now);
        assert_eq!(shown.due, Some(now + RETRY * 2), "a viewer that holds every buffer is asked less and less");
        shown.sent(false, now);
        shown.sent(true, now);
        assert_eq!(shown.due, Some(now + RETRY));
    }

    #[test]
    fn the_rate_the_viewer_asked_for_is_kept_within_the_offer() {
        assert_eq!(frames_a_second(Fraction { num: 30, denom: 1 }), 30);
        assert_eq!(frames_a_second(Fraction { num: 30_000, denom: 1_001 }), 30);
        assert_eq!(frames_a_second(Fraction { num: 0, denom: 1 }), 60);
        assert_eq!(frames_a_second(Fraction { num: 144, denom: 1 }), 60);
        assert_eq!(frames_a_second(Fraction { num: 1, denom: 5 }), 1);
    }

    #[test]
    #[ignore = "needs a running PipeWire"]
    fn shared_frames_arrive_pixel_for_pixel_even_after_a_resize() {
        gst::init().expect("gstreamer");
        for format in ["RGBx", "BGRx"] {
            let sizes = [(641, 363), (1920, 1080), (300, 200)];
            let name = format!("glide-share-test-{format}-{}", std::process::id());
            let (sender, events) = std::sync::mpsc::channel();
            let share = Share::start(name, sizes[0], move |event| {
                let _ = sender.send(event);
            })
            .expect("share");
            share.push(Arc::new(picture(sizes[0], 0)), sizes[0]);
            let node = match events.recv_timeout(Duration::from_secs(5)) {
                Ok(Event::Ready(node)) => node,
                other => panic!("no node: {other:?}"),
            };
            let client = gst::parse::launch(&format!(
                "pipewiresrc path={node} ! video/x-raw,format={format} ! appsink name=out sync=false max-buffers=1 drop=true"
            ))
            .expect("client")
            .downcast::<gst::Pipeline>()
            .expect("pipeline");
            client.set_state(gst::State::Playing).expect("playing");
            let out = client.by_name("out").expect("sink").downcast::<gst_app::AppSink>().expect("appsink");
            for (seed, size) in (0..).zip(sizes) {
                let sent = picture(size, seed);
                share.push(Arc::new(sent.clone()), size);
                let mut wanted = vec![0; sent.len()];
                copy(&sent, &mut wanted, if format == "BGRx" { VideoFormat::BGRx } else { VideoFormat::RGBx });
                let arrived = (0..50).any(|_| {
                    out.try_pull_sample(gst::ClockTime::from_mseconds(200)).is_some_and(|sample| {
                        sample.buffer().and_then(|buffer| buffer.map_readable().ok()).is_some_and(|map| *map == *wanted)
                    })
                });
                assert!(arrived, "{format} {size:?} did not arrive unchanged");
            }
            let _ = client.set_state(gst::State::Null);
        }
    }
}
