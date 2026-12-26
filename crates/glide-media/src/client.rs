use std::{
    collections::HashMap,
    sync::{
        Arc,
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

use zbus::{ObjectPath, OwnedVariant, Variant};

use crate::art::ArtFetcher;
use crate::model::{
    Command, MediaEvent, OBJECT_PATH, PLAYER_INTERFACE, Playback, Track, artists_to_line, better_candidate,
    identity_from_bus, identity_or_bus, is_mirror_bus, is_player_bus, is_relay_bus, seek_target,
};

pub type Sink = Arc<dyn Fn(MediaEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Request {
    Command(Command),
    Seek(f32),
    SeekBy(i64),
    PauseAll,
    Watch(bool),
    Refresh,
    Stop,
}

#[derive(Debug)]
pub struct MediaHandle {
    requests: mpsc::Sender<Request>,
    watched: bool,
}

impl Drop for MediaHandle {
    fn drop(&mut self) {
        let _ = self.requests.send(Request::Stop);
    }
}

impl MediaHandle {
    pub fn send(&self, command: Command) {
        self.request(Request::Command(command));
    }

    pub fn seek(&self, fraction: f32) {
        self.request(Request::Seek(fraction));
    }

    pub fn seek_by(&self, offset: Duration, forward: bool) {
        let micros = i64::try_from(offset.as_micros()).unwrap_or(i64::MAX);
        self.request(Request::SeekBy(if forward { micros } else { -micros }));
    }

    pub fn pause_all(&self) {
        self.request(Request::PauseAll);
    }

    pub fn watch(&mut self, watched: bool) {
        if self.watched != watched {
            self.watched = watched;
            self.request(Request::Watch(watched));
        }
    }

    fn request(&self, request: Request) {
        if self.requests.send(request).is_err() {
            tracing::debug!("media worker has stopped; dropping {request:?}");
        }
    }
}

fn coalesce(requests: Vec<Request>) -> Vec<Request> {
    let last_seek = requests.iter().rposition(|request| matches!(request, Request::Seek(_)));
    requests
        .into_iter()
        .enumerate()
        .filter(|(index, request)| !matches!(request, Request::Seek(_)) || Some(*index) == last_seek)
        .map(|(_, request)| request)
        .collect()
}

fn seek_arguments(track: &Track, fraction: f32) -> Option<(ObjectPath<'static>, i64)> {
    if !fraction.is_finite() || track.track_id.is_empty() {
        return None;
    }
    let target = seek_target(track.length, fraction)?;
    let path = ObjectPath::try_from(track.track_id.clone()).ok()?;
    let micros = i64::try_from(target.as_micros()).ok()?;
    Some((path, micros))
}

fn player_call<'a>(bus: &'a str, method: &'a str) -> zbus::message::Builder<'a> {
    zbus::message::Message::method_call(OBJECT_PATH, method).destination(bus).interface(PLAYER_INTERFACE)
}

fn deliver(connection: &glide_bus::Connection, method: &str, message: zbus::Result<zbus::message::Message>) {
    match message {
        Ok(message) => {
            if let Err(err) = connection.send(&message) {
                tracing::debug!("failed to send {method}: {err}");
            }
        }
        Err(err) => tracing::debug!("failed to build {method}: {err}"),
    }
}

fn playing(players: impl IntoIterator<Item = (String, Playback)>) -> Vec<String> {
    players.into_iter().filter(|(_, status)| *status == Playback::Playing).map(|(bus, _)| bus).collect()
}

fn pausable(players: Vec<String>) -> Vec<String> {
    players.into_iter().filter(|bus| !is_relay_bus(bus)).collect()
}

fn playback_status(connection: &glide_bus::Connection, bus: &str) -> Playback {
    connection
        .call_method(
            Some(bus),
            OBJECT_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(PLAYER_INTERFACE, "PlaybackStatus"),
        )
        .ok()
        .and_then(|reply| reply.body().deserialize::<OwnedVariant>().ok())
        .and_then(|value| String::try_from(value).ok())
        .map_or(Playback::Stopped, |status| Playback::from_wire(&status))
}

fn pause_all(connection: &glide_bus::Connection) {
    let statuses = pausable(list_players(connection)).into_iter().map(|bus| {
        let status = playback_status(connection, &bus);
        (bus, status)
    });
    for bus in playing(statuses) {
        deliver(connection, "Pause", player_call(&bus, "Pause").build(&()));
    }
}

fn command_bus<'a>(current: Option<&'a Track>, remembered: Option<&'a str>, request: Request) -> Option<&'a str> {
    if let Some(track) = current.filter(|track| track.can_control) {
        return match request {
            Request::Seek(_) | Request::SeekBy(_) if !track.can_seek => None,
            _ => Some(track.bus.as_str()),
        };
    }
    match request {
        Request::Command(Command::Play | Command::PlayPause) => remembered,
        _ => None,
    }
}

fn perform(connection: &glide_bus::Connection, current: Option<&Track>, remembered: Option<&str>, request: Request) {
    if request == Request::PauseAll {
        pause_all(connection);
        return;
    }
    let Some(bus) = command_bus(current, remembered, request) else {
        tracing::debug!(?request, "no player takes this request");
        return;
    };
    match request {
        Request::PauseAll | Request::Watch(_) | Request::Refresh | Request::Stop => {}
        Request::Command(command) => {
            let method = format!("{command:?}");
            deliver(connection, &method, player_call(bus, &method).build(&()));
        }
        Request::Seek(fraction) => {
            let Some(arguments) = current.and_then(|track| seek_arguments(track, fraction)) else {
                return;
            };
            deliver(connection, "SetPosition", player_call(bus, "SetPosition").build(&arguments));
        }
        Request::SeekBy(offset) => {
            deliver(connection, "Seek", player_call(bus, "Seek").build(&(offset,)));
        }
    }
}

fn string_of(map: &HashMap<String, OwnedVariant>, key: &str) -> String {
    map.get(key).and_then(|value| String::try_from(value.clone()).ok()).unwrap_or_default()
}

fn micros_of(map: &HashMap<String, OwnedVariant>, key: &str) -> Option<Duration> {
    let micros = match &**map.get(key)? {
        Variant::I64(inner) => u64::try_from(*inner).ok()?,
        Variant::U64(inner) => *inner,
        Variant::I32(inner) => u64::try_from(*inner).ok()?,
        Variant::U32(inner) => u64::from(*inner),
        _ => return None,
    };
    Some(Duration::from_micros(micros))
}

fn artists_of(map: &HashMap<String, OwnedVariant>) -> String {
    let Some(value) = map.get("xesam:artist") else {
        return String::new();
    };
    if let Ok(list) = Vec::<String>::try_from(value.clone()) {
        return artists_to_line(&list);
    }
    String::try_from(value.clone()).unwrap_or_default()
}

const ROOT_INTERFACE: &str = "org.mpris.MediaPlayer2";

type Properties = HashMap<String, OwnedVariant>;

fn properties(connection: &glide_bus::Connection, bus: &str, interface: &str) -> Option<Properties> {
    connection
        .call_method(Some(bus), OBJECT_PATH, Some("org.freedesktop.DBus.Properties"), "GetAll", &(interface,))
        .ok()?
        .body()
        .deserialize()
        .ok()
}

enum Reading {
    Track(Box<Track>),
    Empty,
    Unreachable,
}

struct Scan {
    track: Option<Track>,
    listed: Vec<String>,
    unanswered: bool,
}

fn read_track(connection: &glide_bus::Connection, bus: &str) -> Reading {
    let Some(player) = properties(connection, bus, PLAYER_INTERFACE) else {
        return Reading::Unreachable;
    };
    track_from(bus, &player).map_or(Reading::Empty, |track| Reading::Track(Box::new(track)))
}

fn track_from(bus: &str, player: &Properties) -> Option<Track> {
    let metadata = Properties::try_from(player.get("Metadata")?.try_clone().ok()?).ok()?;
    let flag = |key: &str| player.get(key).and_then(|value| bool::try_from(value).ok()).unwrap_or(false);
    Some(Track {
        bus: bus.to_string(),
        identity: identity_from_bus(bus),
        desktop_entry: String::new(),
        track_id: metadata
            .get("mpris:trackid")
            .and_then(|value| {
                ObjectPath::try_from(value.clone())
                    .map(|path| path.as_str().to_string())
                    .ok()
                    .or_else(|| String::try_from(value.clone()).ok())
            })
            .unwrap_or_default(),
        title: string_of(&metadata, "xesam:title"),
        artist: artists_of(&metadata),
        album: string_of(&metadata, "xesam:album"),
        art_url: string_of(&metadata, "mpris:artUrl"),
        length: micros_of(&metadata, "mpris:length"),
        position: micros_of(player, "Position"),
        status: Playback::from_wire(&string_of(player, "PlaybackStatus")),
        can_go_next: flag("CanGoNext"),
        can_go_previous: flag("CanGoPrevious"),
        can_seek: flag("CanSeek"),
        can_control: player.get("CanControl").and_then(|value| bool::try_from(value).ok()).unwrap_or(true),
    })
}

fn already_described<'a>(last: Option<&'a Track>, bus: &str, described: Option<&str>) -> Option<&'a Track> {
    last.filter(|last| last.bus == bus && described == Some(bus))
}

fn describe(
    connection: &glide_bus::Connection, track: &mut Track, last: Option<&Track>, described: &mut Option<String>,
) {
    if let Some(last) = already_described(last, &track.bus, described.as_deref()) {
        track.identity.clone_from(&last.identity);
        track.desktop_entry.clone_from(&last.desktop_entry);
        return;
    }
    if let Some(root) = properties(connection, &track.bus, ROOT_INTERFACE) {
        track.identity = identity_or_bus(&string_of(&root, "Identity"), &track.bus);
        track.desktop_entry = string_of(&root, "DesktopEntry");
        *described = Some(track.bus.clone());
    }
}

fn list_players(connection: &glide_bus::Connection) -> Vec<String> {
    let names =
        glide_bus::fdo::DBusProxy::new(connection).ok().and_then(|proxy| proxy.list_names().ok()).unwrap_or_default();
    names.into_iter().filter(|name| is_player_bus(name.as_str())).map(|name| name.as_str().to_string()).collect()
}

fn select_track(tracks: impl IntoIterator<Item = Track>, preferred: Option<&str>) -> Option<Track> {
    tracks.into_iter().filter(|track| track.status.is_active()).fold(None, |best, track| {
        let keep_current = preferred == Some(track.bus.as_str())
            && best.as_ref().is_some_and(|best: &Track| best.status == track.status);
        if keep_current || better_candidate(best.as_ref(), &track) { Some(track) } else { best }
    })
}

fn choose(connection: &glide_bus::Connection, last: Option<&Track>) -> Scan {
    let listed = list_players(connection);
    let mut unanswered = false;
    let tracks: Vec<Track> = listed
        .iter()
        .filter(|bus| !is_mirror_bus(bus))
        .filter_map(|bus| match read_track(connection, bus) {
            Reading::Track(track) => Some(*track),
            Reading::Unreachable => {
                unanswered = true;
                last.filter(|last| last.bus == *bus).cloned()
            }
            Reading::Empty => None,
        })
        .collect();
    Scan { track: select_track(tracks, last.map(|track| track.bus.as_str())), listed, unanswered }
}

fn remembered_bus<'a>(remembered: Option<&'a str>, listed: &[String]) -> Option<&'a str> {
    remembered.filter(|bus| listed.iter().any(|name| name == bus))
}

const SCAN_INTERVAL: Duration = Duration::from_millis(500);
const RETRY_SCAN: Duration = Duration::from_secs(5);
const IDLE_SCAN: Duration = Duration::from_secs(30);
const REFRESH_SPACING: Duration = Duration::from_millis(150);
const SETTLE_DELAY: Duration = Duration::from_millis(100);
const METHOD_TIMEOUT: Duration = Duration::from_millis(300);

const SIGNAL_RULES: [&str; 3] = [
    "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',\
     arg0namespace='org.mpris.MediaPlayer2'",
    "type='signal',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',\
     path='/org/mpris/MediaPlayer2'",
    "type='signal',interface='org.mpris.MediaPlayer2.Player',member='Seeked',path='/org/mpris/MediaPlayer2'",
];

fn scan_wait(moving: bool, hooked: bool, unanswered: bool) -> Duration {
    match (moving || !hooked, unanswered) {
        (true, _) => SCAN_INTERVAL,
        (false, true) => RETRY_SCAN,
        (false, false) => IDLE_SCAN,
    }
}

fn refresh_delay(since_published: Duration) -> Option<Duration> {
    REFRESH_SPACING.checked_sub(since_published).filter(|left| !left.is_zero())
}

fn watch_signals(connection: &glide_bus::Connection, requests: mpsc::Sender<Request>) -> anyhow::Result<()> {
    let bus = glide_bus::fdo::DBusProxy::new(connection)?;
    for rule in SIGNAL_RULES {
        bus.add_match_rule(zbus::MatchRule::try_from(rule)?)?;
    }
    let messages = glide_bus::MessageIterator::from(connection);
    std::thread::Builder::new().name("glide-mpris-signals".to_string()).spawn(move || {
        for message in messages.map_while(Result::ok) {
            let signal = message.header().message_type() == zbus::message::Type::Signal;
            if signal && requests.send(Request::Refresh).is_err() {
                return;
            }
        }
    })?;
    Ok(())
}

pub fn start(sink: Sink) -> anyhow::Result<MediaHandle> {
    let connection = glide_bus::connection::Builder::session()?.method_timeout(METHOD_TIMEOUT).build()?;
    let (requests, inbox) = mpsc::channel();
    let hooked = watch_signals(&connection, requests.clone())
        .inspect_err(|err| tracing::info!("player signals are unavailable ({err}); players stay polled"))
        .is_ok();

    std::thread::Builder::new().name("glide-mpris".to_string()).spawn({
        let refresh = requests.clone();
        move || Worker::new(&connection, &sink, hooked, refresh).run(&inbox)
    })?;

    Ok(MediaHandle { requests, watched: false })
}

struct Worker<'a> {
    connection: &'a glide_bus::Connection,
    sink: &'a Sink,
    art: ArtFetcher,
    last: Option<Track>,
    remembered: Option<String>,
    listed: Vec<String>,
    described: Option<String>,
    hooked: bool,
    watched: bool,
    unanswered: bool,
    published: std::time::Instant,
}

impl<'a> Worker<'a> {
    fn new(
        connection: &'a glide_bus::Connection, sink: &'a Sink, hooked: bool, refresh: mpsc::Sender<Request>,
    ) -> Self {
        Self {
            connection,
            sink,
            art: ArtFetcher::start(move || {
                let _ = refresh.send(Request::Refresh);
            }),
            last: None,
            remembered: None,
            listed: Vec::new(),
            described: None,
            hooked,
            watched: false,
            unanswered: false,
            published: std::time::Instant::now(),
        }
    }

    fn idle_wait(&self) -> Duration {
        let playing = self.last.as_ref().is_some_and(|track| track.status == Playback::Playing);
        scan_wait(self.watched && playing, self.hooked, self.unanswered)
    }

    fn run(mut self, inbox: &mpsc::Receiver<Request>) {
        self.publish();
        let mut wait = self.idle_wait();
        loop {
            let first = match inbox.recv_timeout(wait) {
                Ok(request) => Some(request),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            let pending = coalesce(first.into_iter().chain(inbox.try_iter()).collect());
            if pending.contains(&Request::Stop) {
                return;
            }
            let mut commands = Vec::new();
            for request in &pending {
                match request {
                    Request::Watch(watched) => self.watched = *watched,
                    Request::Refresh => {}
                    command => commands.push(*command),
                }
            }
            if commands.is_empty()
                && !pending.is_empty()
                && let Some(left) = refresh_delay(self.published.elapsed())
            {
                wait = left;
                continue;
            }
            for request in &commands {
                let remembered = remembered_bus(self.remembered.as_deref(), &self.listed);
                perform(self.connection, self.last.as_ref(), remembered, *request);
            }
            self.publish();
            wait = if commands.is_empty() { self.idle_wait() } else { SETTLE_DELAY };
        }
    }

    fn publish(&mut self) {
        self.published = std::time::Instant::now();
        let Scan { track, listed, unanswered } = choose(self.connection, self.last.as_ref());
        let track = track.map(|mut track| {
            describe(self.connection, &mut track, self.last.as_ref(), &mut self.described);
            self.art.localise(&mut track.art_url);
            track
        });
        if let Some(track) = track.as_ref().filter(|track| track.can_control) {
            self.remembered = Some(track.bus.clone());
        }
        if let Some(event) = update_for(self.last.as_ref(), track.as_ref()) {
            (self.sink)(event);
        }
        self.last = track;
        self.listed = listed;
        self.unanswered = unanswered;
    }
}

fn update_for(previous: Option<&Track>, track: Option<&Track>) -> Option<MediaEvent> {
    match (previous, track) {
        (None, None) => None,
        (Some(_), None) => Some(MediaEvent::Gone),
        (Some(previous), Some(track)) if *previous == Track { position: previous.position, ..track.clone() } => {
            (previous.progress() != track.progress()).then(|| MediaEvent::Progress(track.progress()))
        }
        (_, Some(track)) => Some(MediaEvent::Changed(Box::new(track.clone()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_player_without_a_desktop_entry_is_described_once_not_on_every_scan() {
        let last = seekable_track();
        assert!(last.desktop_entry.is_empty());
        assert!(already_described(Some(&last), &last.bus, Some(&last.bus)).is_some());
        assert!(already_described(Some(&last), &last.bus, None).is_none(), "the root was never read");
        assert!(already_described(Some(&last), "org.mpris.MediaPlayer2.other", Some(&last.bus)).is_none());
        assert!(already_described(None, &last.bus, Some(&last.bus)).is_none());
    }

    fn seekable_track() -> Track {
        Track {
            bus: "org.mpris.MediaPlayer2.test".to_string(),
            track_id: "/org/glide/track/1".to_string(),
            length: Some(Duration::from_secs(200)),
            ..Track::default()
        }
    }

    #[test]
    fn handle_calls_only_enqueue_requests_for_the_worker() {
        let (requests, inbox) = mpsc::channel();
        let handle = MediaHandle { requests, watched: false };
        handle.send(Command::PlayPause);
        handle.seek(0.5);
        let received: Vec<Request> = inbox.try_iter().collect();
        assert_eq!(received, vec![Request::Command(Command::PlayPause), Request::Seek(0.5)]);
    }

    #[test]
    fn the_worker_hears_only_about_a_change_of_the_media_card() {
        let (requests, inbox) = mpsc::channel();
        let mut handle = MediaHandle { requests, watched: false };
        for open in [false, true, true, false] {
            handle.watch(open);
        }
        assert_eq!(inbox.try_iter().collect::<Vec<_>>(), vec![Request::Watch(true), Request::Watch(false)]);
    }

    #[test]
    fn players_are_polled_only_while_the_card_shows_one_play_or_their_signals_cannot_be_heard() {
        assert_eq!(scan_wait(true, true, false), SCAN_INTERVAL, "the scrubber moves without any signal");
        assert_eq!(scan_wait(false, true, false), IDLE_SCAN, "signals say when any other player changes");
        assert_eq!(scan_wait(false, true, true), RETRY_SCAN, "a player that did not answer is asked again");
        assert_eq!(scan_wait(false, false, false), SCAN_INTERVAL, "without signals the old polling stays");
        for rule in SIGNAL_RULES {
            assert!(zbus::MatchRule::try_from(rule).is_ok(), "{rule}");
        }
    }

    #[test]
    fn a_burst_of_player_signals_is_read_once_per_spacing() {
        assert_eq!(refresh_delay(Duration::ZERO), Some(REFRESH_SPACING));
        assert_eq!(refresh_delay(REFRESH_SPACING / 3), Some(REFRESH_SPACING / 3 * 2));
        assert_eq!(refresh_delay(REFRESH_SPACING), None);
        assert_eq!(refresh_delay(IDLE_SCAN), None);
    }

    #[test]
    fn dropping_the_handle_stops_the_worker_even_while_the_signal_thread_holds_a_sender() {
        let (requests, inbox) = mpsc::channel();
        let listener = requests.clone();
        drop(MediaHandle { requests, watched: false });
        assert_eq!(inbox.try_iter().collect::<Vec<_>>(), vec![Request::Stop]);
        assert!(listener.send(Request::Refresh).is_ok(), "the channel itself stays open");
    }

    #[test]
    fn selection_keeps_the_current_player_when_bus_order_changes() {
        let current = Track { bus: "current".into(), status: Playback::Playing, ..Track::default() };
        let other = Track { bus: "other".into(), ..current.clone() };
        for tracks in [[current.clone(), other.clone()], [other.clone(), current.clone()]] {
            assert_eq!(select_track(tracks, Some("current")), Some(current.clone()));
        }
        let paused = Track { status: Playback::Paused, ..current };
        assert_eq!(select_track([other.clone(), paused.clone()], Some("current")), Some(other.clone()));
        assert_eq!(select_track([paused, other.clone()], Some("current")), Some(other.clone()));
        assert_eq!(select_track([other.clone()], Some("current")), Some(other));
    }

    #[test]
    fn relative_seeks_carry_a_signed_offset_and_pausing_everything_is_one_request() {
        let (requests, inbox) = mpsc::channel();
        let handle = MediaHandle { requests, watched: false };
        handle.seek_by(Duration::from_secs(10), true);
        handle.seek_by(Duration::from_secs(10), false);
        handle.pause_all();
        let received: Vec<Request> = inbox.try_iter().collect();
        assert_eq!(received, vec![Request::SeekBy(10_000_000), Request::SeekBy(-10_000_000), Request::PauseAll]);
        assert_eq!(coalesce(received.clone()), received, "relative seeks add up, so none is dropped");
    }

    #[test]
    fn pausing_everything_reaches_every_playing_player_and_nothing_else() {
        let players = [
            ("org.mpris.MediaPlayer2.spotify".to_string(), Playback::Playing),
            ("org.mpris.MediaPlayer2.firefox".to_string(), Playback::Paused),
            ("org.mpris.MediaPlayer2.chromium".to_string(), Playback::Playing),
            ("org.mpris.MediaPlayer2.vlc".to_string(), Playback::Stopped),
        ];
        assert_eq!(playing(players), ["org.mpris.MediaPlayer2.spotify", "org.mpris.MediaPlayer2.chromium"]);
    }

    #[test]
    fn unplugging_headphones_pauses_only_local_players() {
        let names = [
            "org.mpris.MediaPlayer2.spotify",
            "org.mpris.MediaPlayer2.playerctld",
            "org.mpris.MediaPlayer2.kdeconnect.mpris_000001",
            "org.mpris.MediaPlayer2.plasma-browser-integration",
            "org.mpris.MediaPlayer2.firefox.instance_1_23",
        ];
        assert_eq!(
            pausable(names.iter().map(ToString::to_string).collect()),
            ["org.mpris.MediaPlayer2.spotify", "org.mpris.MediaPlayer2.firefox.instance_1_23"]
        );
    }

    #[test]
    fn play_still_reaches_a_stopped_player_while_it_is_on_the_bus() {
        let listed = vec!["org.mpris.MediaPlayer2.vlc".to_string()];
        let remembered = remembered_bus(Some("org.mpris.MediaPlayer2.vlc"), &listed);
        assert_eq!(remembered, Some("org.mpris.MediaPlayer2.vlc"));
        assert_eq!(remembered_bus(Some("org.mpris.MediaPlayer2.gone"), &listed), None);
        for command in [Command::Play, Command::PlayPause] {
            assert_eq!(command_bus(None, remembered, Request::Command(command)), remembered, "{command:?}");
        }
        for request in [Request::Command(Command::Next), Request::Command(Command::Stop), Request::Seek(0.5)] {
            assert_eq!(command_bus(None, remembered, request), None, "{request:?}");
        }
    }

    #[test]
    fn a_player_that_cannot_be_controlled_or_sought_is_not_sent_those_requests() {
        let able = Track { can_control: true, can_seek: true, ..seekable_track() };
        let bus = Some(able.bus.as_str());
        assert_eq!(command_bus(Some(&able), None, Request::Seek(0.5)), bus);
        assert_eq!(command_bus(Some(&able), None, Request::SeekBy(5)), bus);
        let fixed = Track { can_seek: false, ..able.clone() };
        assert_eq!(command_bus(Some(&fixed), None, Request::Seek(0.5)), None);
        assert_eq!(command_bus(Some(&fixed), None, Request::SeekBy(5)), None);
        assert_eq!(command_bus(Some(&fixed), None, Request::Command(Command::Next)), bus);
        let blind = Track { can_control: false, ..able };
        assert_eq!(command_bus(Some(&blind), None, Request::Command(Command::Next)), None);
        assert_eq!(command_bus(Some(&blind), Some("other"), Request::Command(Command::PlayPause)), Some("other"));
    }

    fn empty_metadata() -> OwnedVariant {
        OwnedVariant::try_from(Variant::from(HashMap::<String, Variant<'static>>::new())).expect("owned")
    }

    #[test]
    fn capabilities_are_read_from_the_player_properties() {
        let player = HashMap::from([
            ("Metadata".to_string(), empty_metadata()),
            ("CanSeek".to_string(), OwnedVariant::from(true)),
            ("CanControl".to_string(), OwnedVariant::from(false)),
        ]);
        let track = track_from("org.mpris.MediaPlayer2.io.bassi.Amberol", &player).expect("track");
        assert!(track.can_seek && !track.can_control);
        assert_eq!(track.identity, "Amberol");
        let lenient = HashMap::from([("Metadata".to_string(), empty_metadata())]);
        let track = track_from("org.mpris.MediaPlayer2.vlc", &lenient).expect("track");
        assert!(track.can_control && !track.can_seek, "a player that omits CanControl is still controlled");
    }

    #[test]
    fn mpris_method_names_are_the_command_names() {
        let names: Vec<String> =
            [Command::PlayPause, Command::Play, Command::Pause, Command::Stop, Command::Next, Command::Previous]
                .iter()
                .map(|command| format!("{command:?}"))
                .collect();
        assert_eq!(names, ["PlayPause", "Play", "Pause", "Stop", "Next", "Previous"]);
    }

    #[test]
    fn a_burst_of_seeks_collapses_to_the_last_one_and_commands_keep_their_order() {
        let pending = vec![
            Request::Seek(0.1),
            Request::Command(Command::Next),
            Request::Seek(0.2),
            Request::Command(Command::PlayPause),
            Request::Seek(0.3),
        ];
        assert_eq!(
            coalesce(pending),
            vec![Request::Command(Command::Next), Request::Command(Command::PlayPause), Request::Seek(0.3),]
        );
        assert!(coalesce(Vec::new()).is_empty());
    }

    #[test]
    fn a_seek_uses_the_cached_track_length_and_id() {
        let (path, micros) = seek_arguments(&seekable_track(), 0.25).expect("seekable");
        assert_eq!(path.as_str(), "/org/glide/track/1");
        assert_eq!(micros, 50_000_000);
    }

    #[test]
    fn a_seek_without_a_usable_track_is_dropped() {
        let no_id = Track { track_id: String::new(), ..seekable_track() };
        assert!(seek_arguments(&no_id, 0.5).is_none());

        let bad_id = Track { track_id: "not a path".to_string(), ..seekable_track() };
        assert!(seek_arguments(&bad_id, 0.5).is_none());

        let no_length = Track { length: None, ..seekable_track() };
        assert!(seek_arguments(&no_length, 0.5).is_none());

        assert!(seek_arguments(&seekable_track(), f32::NAN).is_none());
    }

    #[test]
    fn only_a_moved_position_is_a_progress_update_and_any_other_field_is_a_change() {
        let first = Track { position: Some(Duration::from_secs(20)), ..seekable_track() };
        assert_eq!(update_for(None, None), None);
        assert_eq!(update_for(Some(&first), None), Some(MediaEvent::Gone));
        assert_eq!(update_for(None, Some(&first)), Some(MediaEvent::Changed(Box::new(first.clone()))));
        assert_eq!(update_for(Some(&first), Some(&first)), None);

        let moved = Track { position: Some(Duration::from_secs(50)), ..first.clone() };
        assert_eq!(update_for(Some(&first), Some(&moved)), Some(MediaEvent::Progress(Some(0.25))));

        let changes = [
            Track { length: Some(Duration::from_mins(5)), ..first.clone() },
            Track { track_id: "/org/glide/track/2".to_string(), ..first.clone() },
            Track { album: "Other".to_string(), ..first.clone() },
            Track { can_go_next: !first.can_go_next, ..first.clone() },
            Track { can_go_previous: !first.can_go_previous, ..first.clone() },
            Track { can_seek: !first.can_seek, ..first.clone() },
            Track { desktop_entry: "other".to_string(), ..first.clone() },
            Track { identity: "Other".to_string(), ..first.clone() },
            Track { status: Playback::Paused, ..first.clone() },
        ];
        for changed in changes {
            assert_eq!(
                update_for(Some(&first), Some(&changed)),
                Some(MediaEvent::Changed(Box::new(changed.clone()))),
                "{changed:?}"
            );
        }
    }

    fn map(key: &str, value: Variant<'_>) -> HashMap<String, OwnedVariant> {
        HashMap::from([(key.to_string(), OwnedVariant::try_from(value).expect("owned"))])
    }

    #[test]
    fn metadata_is_read_leniently() {
        let length = |value| micros_of(&map("mpris:length", value), "mpris:length");
        assert_eq!(length(Variant::I64(2_000_000)), Some(Duration::from_secs(2)));
        assert_eq!(length(Variant::U32(3_000_000)), Some(Duration::from_secs(3)));
        assert_eq!(length(Variant::I64(-5)), None, "negative never wraps");
        assert_eq!(artists_of(&map("xesam:artist", Variant::Str("Solo".into()))), "Solo");
        assert_eq!(string_of(&map("xesam:title", Variant::I32(7)), "xesam:title"), "");
        assert_eq!(artists_of(&HashMap::new()), "");
    }
}
