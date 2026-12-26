use std::io::Read;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use smithay::input::keyboard::{Keysym, ModifiersState};
use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll};
use smithay::wayland::selection::SelectionSource;
use smithay::wayland::selection::data_device::request_data_device_client_selection;

use crate::clipboard::{Owned, PASSWORD_HINT, PNG_MIME, TEXT_MIMES};
use crate::i18n::{Key, t};
use crate::input::KeyAction;
use crate::launcher::field::CaretMove;
use crate::passwords_applet::PwKey;
use crate::state::GlideState;
use crate::topbar::clipboard::{Control, File, HTML, Kind, Offers, Opened, PLAIN, Picture, Record, offer};
use crate::topbar::{COPIED_FOR, FieldKey, OpenPopup, TopbarAction};

const URIS: &str = "text/uri-list";
const GNOME_FILES: &str = "x-special/gnome-copied-files";
const IMAGES: [(&str, &str); 3] = [(PNG_MIME, "png"), ("image/jpeg", "jpg"), ("image/webp", "webp")];
const TEXT_LIMIT: usize = 1024 * 1024;
const IMAGE_LIMIT: usize = 32 * 1024 * 1024;
const TITLE_CHARS: usize = 300;
const PATIENCE: Duration = Duration::from_secs(2);
const MAX_WAITING: usize = 16;
const SHOT: &str = "glide-screenshot";
const PINS: &str = "glide/clipboard-pins";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Origin {
    app: String,
    source: String,
    mono: bool,
    at: u64,
}

#[derive(Serialize, Deserialize)]
struct Saved {
    origin: Origin,
    offers: Vec<(String, usize)>,
}

type Forms = Vec<(String, Vec<u8>)>;
type Job = Box<dyn FnOnce() -> Option<Event> + Send>;

#[derive(Debug)]
pub enum Event {
    Captured(Option<Record>),
    Restored(Vec<Record>),
}

#[derive(Debug, Default)]
pub struct Session {
    worker: Option<Sender<Job>>,
    taken: u64,
    waiting: usize,
    restored: bool,
}

pub fn start(state: &mut GlideState, report: impl Fn(Event) + Send + 'static) {
    let (sender, jobs) = channel::<Job>();
    let work = move || {
        for job in jobs {
            if let Some(event) = job() {
                report(event);
            }
        }
    };
    if let Err(err) = std::thread::Builder::new().name("glide-history".into()).spawn(work) {
        tracing::warn!(%err, "the clipboard history is unavailable");
        return;
    }
    let _ = sender.send(Box::new(|| match std::fs::read(pins_path()?) {
        Ok(saved) => Some(Event::Restored(unpacked(&saved))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Some(Event::Restored(Vec::new())),
        Err(err) => {
            tracing::warn!(%err, "could not read the pinned clipboard records, new pins will not be saved");
            None
        }
    }));
    state.session.clipboard.worker = Some(sender);
}

fn pins_path() -> Option<PathBuf> {
    Some(glide_config::state_home()?.join(PINS))
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

fn drain(mut reader: std::io::PipeReader, limit: usize, until: Instant) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let left = until.checked_duration_since(Instant::now())?;
        let wait = Timespec { tv_sec: left.as_secs() as i64, tv_nsec: i64::from(left.subsec_nanos()) };
        if poll(&mut [PollFd::new(&reader, PollFlags::IN)], Some(&wait)).ok()? == 0 {
            return None;
        }
        match reader.read(&mut chunk).ok()? {
            0 => return Some(bytes),
            read if bytes.len() + read > limit => return None,
            read => bytes.extend_from_slice(&chunk[..read]),
        }
    }
}

fn title_of(text: &str) -> String {
    let mut title = String::new();
    for word in text.split_whitespace() {
        if !title.is_empty() {
            title.push(' ');
        }
        title.push_str(word);
        if title.chars().count() >= TITLE_CHARS {
            break;
        }
    }
    title.chars().take(TITLE_CHARS).collect()
}

fn text_kind(text: &str) -> (Kind, String) {
    let text = text.trim();
    let bare = text.strip_prefix("https://").or_else(|| text.strip_prefix("http://"));
    if let Some(bare) = bare.filter(|bare| !bare.is_empty() && !bare.contains(char::is_whitespace)) {
        return (Kind::Link, title_of(bare.trim_end_matches('/')));
    }
    let colour = Some(text).filter(|text| text.len() == 7).and_then(glide_theme::Color::from_hex);
    (colour.map_or(Kind::Text, Kind::Colour), title_of(text))
}

fn copied_files(list: &str) -> Option<(Vec<File>, String, Forms)> {
    let files: Vec<File> = crate::dock_drop::local_paths(list)
        .into_iter()
        .map(|path| {
            let size = std::fs::metadata(&path).ok().filter(std::fs::Metadata::is_file).map(|meta| meta.len());
            File { path, size }
        })
        .collect();
    let first = files.first()?.name();
    let title = match files.len() - 1 {
        0 => first,
        more => t(Key::ClipAndMore).replace("{name}", &first).replace("{n}", &more.to_string()),
    };
    let uris: Vec<&str> = list.lines().map(str::trim).filter(|line| line.starts_with("file://")).collect();
    let paths: Vec<String> = files.iter().map(|file| file.path.to_string_lossy().into_owned()).collect();
    let offers = vec![
        (URIS.to_string(), uris.iter().flat_map(|uri| [uri, "\r\n"]).collect::<String>().into_bytes()),
        (GNOME_FILES.to_string(), format!("copy\n{}", uris.join("\n")).into_bytes()),
        (PLAIN.to_string(), paths.join("\n").into_bytes()),
    ];
    Some((files, title, offers))
}

fn picture(bytes: &[u8]) -> Option<Picture> {
    let image = crate::paint::decode_wallpaper(bytes)?;
    let mut pixels = image.data().to_vec();
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Picture::new((image.width(), image.height()), &pixels))
}

fn recorded(origin: Origin, mut read: Forms) -> Option<Record> {
    let files = offer(&read, URIS).and_then(|list| copied_files(&String::from_utf8_lossy(list)));
    let (kind, title, offers) = if let Some((files, title, offers)) = files {
        (Kind::Files(files), title, offers)
    } else if let Some(text) = offer(&read, PLAIN) {
        let text = std::str::from_utf8(text).ok().filter(|text| !text.trim().is_empty())?;
        let (kind, title) = text_kind(text);
        read.retain(|(mime, _)| mime == PLAIN || mime == HTML);
        read.sort_by_key(|(mime, _)| mime != PLAIN);
        (kind, title, read)
    } else {
        read.retain(|(mime, _)| IMAGES.iter().any(|(known, _)| mime == known));
        let shot = origin.app == SHOT;
        let title = t(if shot { Key::ClipShot } else { Key::ClipPicture });
        (Kind::Image(picture(&read.first()?.1)?), title.to_string(), read)
    };
    Some(Record {
        id: 0,
        mono: origin.mono && kind == Kind::Text,
        kind,
        title,
        offers: Offers::from(offers),
        app: origin.app,
        source: origin.source,
        pinned: false,
        at: origin.at,
        opened: None,
        lowered: std::cell::OnceCell::new(),
    })
}

fn packed(pins: &[(Origin, Offers)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (origin, offers) in pins {
        let sizes = offers.iter().map(|(mime, bytes)| (mime.clone(), bytes.len())).collect();
        let Ok(header) = serde_json::to_vec(&Saved { origin: origin.clone(), offers: sizes }) else {
            continue;
        };
        out.extend(header);
        out.push(b'\n');
        out.extend(offers.iter().flat_map(|(_, bytes)| bytes));
    }
    out
}

fn unpacked(mut saved: &[u8]) -> Vec<Record> {
    let mut records = Vec::new();
    while let Some(end) = saved.iter().position(|byte| *byte == b'\n') {
        let Ok(header) = serde_json::from_slice::<Saved>(&saved[..end]) else {
            tracing::warn!("the saved clipboard pins are damaged, keeping what was read");
            break;
        };
        saved = &saved[end + 1..];
        let mut read = Vec::new();
        for (mime, size) in header.offers {
            let Some((bytes, rest)) = saved.split_at_checked(size) else {
                return records;
            };
            read.push((mime, bytes.to_vec()));
            saved = rest;
        }
        records.extend(recorded(header.origin, read));
    }
    records
}

#[must_use]
pub fn shortcut(modifiers: &ModifiersState, raw_syms: &[Keysym], modified_sym: Keysym) -> Option<KeyAction> {
    match crate::passwords_applet::shortcut(modifiers, raw_syms, modified_sym)? {
        PwKey::Activate if modifiers.shift => Some(KeyAction::Shell(TopbarAction::Clipboard(Control::Also))),
        key => Some(KeyAction::Clipboard(key)),
    }
}

impl GlideState {
    fn clipboard_origin(&self) -> Origin {
        let at = now_unix();
        let Some(app) = self.layout.focused_window().and_then(|id| self.dock_key(id)) else {
            return Origin { at, ..Origin::default() };
        };
        let index = self.app_directory.index();
        let command = index.and_then(|index| index.get(&app)).map_or(app.as_str(), |entry| entry.command.as_str());
        let program = glide_config::terminal::program_name(command);
        let mono = !glide_config::terminal::known_installed(|name| name == program).is_empty();
        let source = crate::topbar::application_name(&app, index.and_then(|index| index.name(&app)));
        Origin { app, source, mono, at }
    }

    fn history_job(&mut self, job: impl FnOnce() -> Option<Event> + Send + 'static) -> bool {
        self.session.clipboard.worker.as_ref().is_some_and(|worker| worker.send(Box::new(job)).is_ok())
    }

    fn remember_copy(&mut self, origin: Origin, read: impl FnOnce() -> Option<Forms> + Send + 'static) {
        if self.topbar.clipboard().paused || self.session.clipboard.waiting >= MAX_WAITING {
            return;
        }
        if self.history_job(move || Some(Event::Captured(read().and_then(|read| recorded(origin, read))))) {
            self.session.clipboard.waiting += 1;
        }
    }

    pub(crate) fn remember_text(&mut self, text: &str) {
        let origin = Origin { source: "Glide".into(), at: now_unix(), ..Origin::default() };
        let bytes = text.as_bytes().to_vec();
        self.remember_copy(origin, move || Some(vec![(PLAIN.to_string(), bytes)]));
    }

    pub(crate) fn remember_screenshot(&mut self, png: Arc<[u8]>) {
        let source = t(Key::ClipShot).to_string();
        let origin = Origin { app: SHOT.into(), source, at: now_unix(), ..Origin::default() };
        self.remember_copy(origin, move || Some(vec![(PNG_MIME.to_string(), png.to_vec())]));
    }

    pub(crate) fn clipboard_taken(&mut self, source: Option<&SelectionSource>) {
        self.session.clipboard.taken += 1;
        let taken = self.session.clipboard.taken;
        let mimes = source.map(SelectionSource::mime_types).unwrap_or_default();
        if mimes.is_empty() || mimes.iter().any(|mime| mime == PASSWORD_HINT) {
            return;
        }
        let origin = self.clipboard_origin();
        self.loop_handle.insert_idle(move |state| {
            if state.session.clipboard.taken == taken {
                state.capture_clipboard(origin, &mimes);
            }
        });
    }

    fn capture_clipboard(&mut self, origin: Origin, mimes: &[String]) {
        if self.topbar.clipboard().paused || self.session.clipboard.worker.is_none() {
            return;
        }
        let has = |wanted: &str| mimes.iter().any(|mime| mime == wanted);
        let text = TEXT_MIMES.into_iter().find(|mime| has(mime));
        let mut wanted: Vec<(&str, &str, usize)> = Vec::new();
        wanted.extend(has(URIS).then_some((URIS, URIS, TEXT_LIMIT)));
        wanted.extend(text.map(|mime| (PLAIN, mime, TEXT_LIMIT)));
        wanted.extend((text.is_some() && has(HTML)).then_some((HTML, HTML, TEXT_LIMIT)));
        if text.is_none() {
            wanted.extend(IMAGES.iter().find(|(mime, _)| has(mime)).map(|(mime, _)| (*mime, *mime, IMAGE_LIMIT)));
        }
        let mut pipes = Vec::new();
        for (name, mime, limit) in wanted {
            let Ok((reader, writer)) = std::io::pipe() else {
                return;
            };
            if let Err(err) = request_data_device_client_selection(&self.seat, mime.to_string(), writer.into()) {
                tracing::debug!(?err, mime, "the clipboard was not offered to the history");
                continue;
            }
            pipes.push((name.to_string(), reader, limit));
        }
        if pipes.is_empty() {
            return;
        }
        self.remember_copy(origin, move || {
            let until = Instant::now() + PATIENCE;
            Some(pipes.into_iter().filter_map(|(name, pipe, limit)| Some((name, drain(pipe, limit, until)?))).collect())
        });
    }

    pub(crate) fn handle_clipboard_history(&mut self, event: Event) {
        match event {
            Event::Captured(record) => {
                self.session.clipboard.waiting = self.session.clipboard.waiting.saturating_sub(1);
                let Some(record) = record else {
                    return;
                };
                self.topbar.clipboard_mut().add(record);
            }
            Event::Restored(records) => {
                self.topbar.clipboard_mut().restore(records);
                self.session.clipboard.restored = true;
            }
        }
        if self.topbar.open_popup() == Some(OpenPopup::Clipboard) {
            self.queue_redraw();
        }
    }

    fn save_pins(&mut self) {
        if !self.session.clipboard.restored {
            return;
        }
        let pins: Vec<(Origin, Offers)> = self
            .topbar
            .clipboard()
            .pinned()
            .map(|record| {
                let (app, source) = (record.app.clone(), record.source.clone());
                (Origin { app, source, mono: record.mono, at: record.at }, record.offers.clone())
            })
            .collect();
        self.history_job(move || {
            let path = pins_path()?;
            if let Err(err) = glide_config::write_private(&path, &packed(&pins)) {
                tracing::warn!(%err, "could not save the pinned clipboard records");
            }
            None
        });
    }

    fn put_back(&mut self, plain: bool) {
        let Some(record) = self.topbar.clipboard().current() else {
            return;
        };
        let offers = if plain {
            Offers::from(vec![(PLAIN.to_string(), record.text().as_bytes().to_vec())])
        } else {
            record.offers.clone()
        };
        self.set_clipboard(Owned::Offers(offers));
        let history = self.topbar.clipboard_mut();
        history.used(now_unix());
        history.copied = Some(glide_ui::clock::now() + COPIED_FOR);
        self.topbar.close_popup();
    }

    fn open_copied(&mut self) {
        let position = self.topbar.clipboard().selected;
        let Some(record) = self.topbar.clipboard_mut().at_mut(position) else {
            return;
        };
        let target = match &record.kind {
            Kind::Text if record.formatted() => return self.put_back(true),
            Kind::Text | Kind::Colour(_) => return,
            Kind::Files(files) => {
                let Some(path) = files.first().map(|file| file.path.clone()) else {
                    return;
                };
                self.topbar.close_popup();
                self.show_file_in_folder(&path);
                return;
            }
            Kind::Link => record.text().trim().into(),
            Kind::Image(_) => match exported(record) {
                Some(path) => path.into_os_string(),
                None => return,
            },
        };
        self.topbar.close_popup();
        let mut command = std::process::Command::new("xdg-open");
        command.arg(target);
        if let Err(err) = self.spawn_user_process(command) {
            tracing::warn!(%err, "could not open the copied record");
        }
    }

    pub(crate) fn run_clipboard_control(&mut self, control: Control) {
        let history = self.topbar.clipboard_mut();
        match control {
            Control::Toggle => {
                self.topbar.toggle_popup(OpenPopup::Clipboard);
                if self.topbar.open_popup() == Some(OpenPopup::Clipboard) {
                    self.topbar.clipboard_mut().open();
                }
            }
            Control::Field => {}
            Control::Wipe => {
                history.field.clear();
                history.search();
            }
            Control::Filter(filter) => {
                history.filter = filter;
                history.search();
            }
            Control::Row(index) => {
                history.selected = usize::from(index);
                self.put_back(false);
            }
            Control::Copy => self.put_back(false),
            Control::Also => self.open_copied(),
            Control::Pin(index) => {
                history.toggle_pin(usize::from(index));
                self.save_pins();
            }
            Control::Drop(index) => {
                if history.remove(usize::from(index)) {
                    self.save_pins();
                }
            }
            Control::Pause => history.paused = !history.paused,
            Control::Clear => {
                history.asking = true;
                history.peek = false;
            }
            Control::Keep => history.asking = false,
            Control::Erase => history.clear(),
        }
        self.queue_redraw();
    }

    pub(crate) fn run_clipboard_key(&mut self, key: PwKey) {
        let history = self.topbar.clipboard_mut();
        let at_end = history.field.selection().is_none() && history.field.caret() >= history.field.text().len();
        match key {
            PwKey::Escape if history.asking => history.asking = false,
            PwKey::Escape => {
                self.topbar.close_popup();
            }
            PwKey::Activate if history.asking => history.clear(),
            PwKey::Activate => self.put_back(false),
            PwKey::Step(delta) => history.step(delta as isize),
            PwKey::Right if at_end => history.peek = true,
            PwKey::Right => {
                history.field.move_caret(CaretMove::Right);
            }
            PwKey::Left if at_end && history.peek => history.peek = false,
            PwKey::Left => {
                history.field.move_caret(CaretMove::Left);
            }
            PwKey::Field(FieldKey::Delete) if at_end => {
                let selected = u16::try_from(history.selected).unwrap_or(u16::MAX);
                self.run_clipboard_control(Control::Drop(selected));
            }
            PwKey::Field(key) => {
                let before = history.field.text().to_string();
                key.edit(&mut history.field);
                if history.field.text() != before {
                    history.search();
                }
            }
        }
        self.queue_redraw();
    }
}

fn exported(record: &mut Record) -> Option<PathBuf> {
    if let Some(Opened(path)) = &record.opened {
        return Some(path.clone());
    }
    let (mime, bytes) = record.offers.first()?;
    let (_, extension) = IMAGES.iter().find(|(known, _)| known == mime)?;
    let path = glide_config::runtime_dir()?.join(format!("glide-clipboard-{}.{extension}", record.id));
    if let Err(err) = glide_config::write_private(&path, bytes) {
        tracing::warn!(%err, "could not write the copied image out");
        return None;
    }
    record.opened = Some(Opened(path.clone()));
    Some(path)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    fn text(text: &str) -> Forms {
        vec![(PLAIN.to_string(), text.as_bytes().to_vec())]
    }

    fn origin() -> Origin {
        Origin { app: "org.example.App".into(), source: "Example".into(), mono: true, at: 42 }
    }

    #[test]
    fn text_is_told_apart_from_links_and_colours() {
        let kind = |value: &str| recorded(origin(), text(value)).map(|record| (record.kind, record.title));
        assert_eq!(kind("  two\n\twords "), Some((Kind::Text, "two words".into())));
        assert_eq!(kind("https://glide.example/docs/"), Some((Kind::Link, "glide.example/docs".into())));
        assert_eq!(kind("https://a.example and more").map(|found| found.0), Some(Kind::Text));
        assert_eq!(kind("https://").map(|found| found.0), Some(Kind::Text));
        assert!(matches!(kind("#2F6FD0"), Some((Kind::Colour(_), title)) if title == "#2F6FD0"));
        assert_eq!(kind("#issue1").map(|found| found.0), Some(Kind::Text));
        assert_eq!(kind(" \n "), None, "blank text is not worth a record");
        assert!(recorded(origin(), vec![(PLAIN.into(), vec![0xff, 0xfe])]).is_none());
    }

    #[test]
    fn only_plain_text_from_a_terminal_is_monospaced() {
        assert!(recorded(origin(), text("ls -la")).is_some_and(|record| record.mono));
        assert!(!recorded(origin(), text("https://glide.example")).is_some_and(|record| record.mono));
    }

    #[test]
    fn copied_files_come_back_in_every_form_a_file_manager_reads() {
        let list = b"# comment\r\nfile:///tmp/a%20b.txt\r\nfile:///tmp/c.txt\r\n".to_vec();
        let record = recorded(origin(), vec![(URIS.into(), list), (PLAIN.into(), b"ignored".to_vec())]).expect("files");
        let Kind::Files(files) = &record.kind else {
            panic!("{:?}", record.kind);
        };
        assert_eq!(files.len(), 2);
        assert_eq!(record.text(), "/tmp/a b.txt\n/tmp/c.txt");
        let form = |mime| offer(&record.offers, mime).map(<[u8]>::to_vec).unwrap_or_default();
        assert_eq!(form(URIS), b"file:///tmp/a%20b.txt\r\nfile:///tmp/c.txt\r\n");
        assert_eq!(form(GNOME_FILES), b"copy\nfile:///tmp/a%20b.txt\nfile:///tmp/c.txt");
    }

    #[test]
    fn a_list_of_web_addresses_is_not_files() {
        let mut read = text("https://glide.example");
        read.push((URIS.into(), b"https://glide.example\r\n".to_vec()));
        assert_eq!(recorded(origin(), read).map(|record| record.kind), Some(Kind::Link));
        let png = tiny_skia::Pixmap::new(2, 3).and_then(|image| image.encode_png().ok()).expect("png");
        let read = vec![(URIS.into(), b"https://glide.example/a.png\r\n".to_vec()), (PNG_MIME.into(), png.clone())];
        let record = recorded(origin(), read).expect("the picture behind the address");
        assert!(matches!(&record.kind, Kind::Image(picture) if picture.size == (2, 3)));
        assert_eq!(record.offers[..], [(PNG_MIME.to_string(), png)]);
    }

    #[test]
    fn pins_survive_a_round_trip_and_a_cut_file_keeps_the_whole_ones() {
        let mut formatted = text("line one\nline two");
        formatted.push((HTML.into(), b"<b>line\n</b>".to_vec()));
        let pins = [(origin(), Offers::from(formatted)), (origin(), Offers::from(text("second")))];
        let saved = packed(&pins);
        let records = unpacked(&saved);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].offers, pins[0].1);
        assert_eq!((records[1].text(), records[1].source.as_str(), records[1].at), ("second", "Example", 42));
        assert_eq!(unpacked(&saved[..saved.len() - 1]).len(), 1);
        assert!(unpacked(b"garbage\n").is_empty());
    }

    #[test]
    fn a_slow_or_endless_source_is_given_up() {
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(b"half").expect("write");
        let soon = Instant::now() + Duration::from_millis(30);
        assert_eq!(drain(reader, 64, soon), None, "the writer never finished");
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(b"12345").expect("write");
        drop(writer);
        assert_eq!(drain(reader, 4, Instant::now() + PATIENCE), None, "over the limit");
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(b"1234").expect("write");
        drop(writer);
        assert_eq!(drain(reader, 4, Instant::now() + PATIENCE).as_deref(), Some(&b"1234"[..]));
    }
}
