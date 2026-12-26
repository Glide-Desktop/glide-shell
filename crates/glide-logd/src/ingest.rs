use std::{
    collections::HashMap,
    ffi::CString,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use glide_log_ipc::{
    CompositorEventLine, LogEntry, LogLevel, format_compact_utc, format_iso_utc, now_ms, parse_timestamp_ms,
    redact_sensitive,
};
use tokio::{io::unix::AsyncFd, sync::mpsc};

use crate::store::{ARCHIVED_PREFIX, LogStore};

const SETTLE: Duration = Duration::from_millis(200);
const MISSED_EVENT_CHECK: Duration = Duration::from_mins(1);
const UNWATCHED_POLL: Duration = Duration::from_secs(1);
const EVENT_HEADER: usize = std::mem::size_of::<libc::inotify_event>();

#[derive(Debug)]
pub struct Ingested {
    pub entry: LogEntry,
    pub cursor: Option<String>,
}

struct DirWatch(AsyncFd<File>);

impl DirWatch {
    fn new(dir: &Path) -> std::io::Result<Self> {
        // SAFETY: inotify_init1(2) takes a flags word and returns a new descriptor or -1.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: `fd` was just returned by inotify_init1 and is owned by nothing else.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: a `File` keeps one descriptor open for as long as it lives, and nothing takes it out of the `AsyncFd`.
        let watch = Self(unsafe { AsyncFd::register(File::from(fd)) }?);
        watch.follow(dir)?;
        Ok(watch)
    }

    fn follow(&self, dir: &Path) -> std::io::Result<()> {
        let dir = CString::new(dir.as_os_str().as_bytes())?;
        let events = libc::IN_MODIFY | libc::IN_CREATE | libc::IN_MOVED_TO;
        // SAFETY: the descriptor is this watch's own inotify instance and `dir` is a live NUL-terminated path.
        if unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), dir.as_ptr(), events) } < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }

    async fn changed(&self) -> std::io::Result<()> {
        let mut events = [0_u8; 4096];
        loop {
            let mut ready = self.0.readable().await?;
            if let Ok(read) = ready.try_io(|fd| fd.get_ref().read(&mut events))
                && names_a_log(&events[..read?])
            {
                return Ok(());
            }
        }
    }
}

fn names_a_log(mut events: &[u8]) -> bool {
    while let Some((header, rest)) = events.split_at_checked(EVENT_HEADER) {
        let word = |at: usize| u32::from_ne_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]]);
        let Some((name, next)) = usize::try_from(word(12)).ok().and_then(|len| rest.split_at_checked(len)) else {
            return true;
        };
        if word(4) & libc::IN_Q_OVERFLOW != 0 || name.starts_with(b"glide.") || name.starts_with(b"glide-greeter.") {
            return true;
        }
        events = next;
    }
    false
}

async fn wait_for_change(watch: &mut Option<DirWatch>, dir: &Path) {
    let Some(active) = watch.as_ref() else {
        tokio::time::sleep(UNWATCHED_POLL).await;
        *watch = DirWatch::new(dir).ok();
        return;
    };
    let waited = tokio::time::timeout(MISSED_EVENT_CHECK, active.changed()).await;
    match waited {
        Ok(Ok(())) => tokio::time::sleep(SETTLE).await,
        Ok(Err(_)) => *watch = None,
        Err(_) if active.follow(dir).is_err() => *watch = None,
        Err(_) => {}
    }
}

#[derive(Debug, Clone)]
struct WatchedFile {
    path: PathBuf,
    source: &'static str,
    is_jsonl: bool,
    inode: u64,
    offset: u64,
    session_id: String,
    archived_rotated: HashMap<PathBuf, (u64, i64)>,
}

impl WatchedFile {
    fn new(path: PathBuf, source: &'static str, is_jsonl: bool) -> Self {
        Self {
            path,
            source,
            is_jsonl,
            inode: 0,
            offset: 0,
            session_id: String::new(),
            archived_rotated: HashMap::new(),
        }
    }
}

pub fn spawn_file_ingester(state_dir: PathBuf, store: Arc<Mutex<LogStore>>, tx: mpsc::Sender<Ingested>) {
    tokio::spawn(async move {
        let mut watched = vec![
            WatchedFile::new(state_dir.join("glide.events.jsonl"), "compositor", true),
            WatchedFile::new(state_dir.join("glide-greeter.events.jsonl"), "greeter", true),
            WatchedFile::new(state_dir.join("glide.log"), "compositor-text", false),
            WatchedFile::new(state_dir.join("glide-greeter.log"), "greeter-text", false),
        ];

        if let Ok(guard) = store.lock() {
            for wf in &mut watched {
                let key = format!("offset:{}", wf.path.display());
                if let Ok(Some(saved)) = guard.get_meta(&key)
                    && let Some((ino_s, off_s)) = saved.split_once(':')
                    && let (Ok(ino), Ok(off)) = (ino_s.parse::<u64>(), off_s.parse::<u64>())
                {
                    wf.inode = ino;
                    wf.offset = off;
                }
            }
        }

        let mut watch = DirWatch::new(&state_dir)
            .inspect_err(|err| tracing::warn!(%err, "the log directory cannot be watched; it is polled"))
            .ok();
        loop {
            let (dir, shared) = (state_dir.clone(), Arc::clone(&store));
            let pass = tokio::task::spawn_blocking(move || {
                let batch = poll_files(&dir, &mut watched, &shared);
                (watched, batch)
            });
            let Ok((back, batch)) = pass.await else {
                return;
            };
            watched = back;

            for entry in batch {
                if tx.send(Ingested { entry, cursor: None }).await.is_err() {
                    return;
                }
            }

            wait_for_change(&mut watch, &state_dir).await;
        }
    });
}

fn poll_files(state_dir: &Path, watched: &mut [WatchedFile], store: &Arc<Mutex<LogStore>>) -> Vec<LogEntry> {
    let mut batch: Vec<LogEntry> = Vec::new();
    let jsonl_active = state_dir.join("glide.events.jsonl").is_file();
    let greeter_jsonl_active = state_dir.join("glide-greeter.events.jsonl").is_file();

    for wf in watched {
        archive_rotated_if_new(state_dir, wf, store);

        if !wf.is_jsonl
            && ((wf.source == "compositor-text" && jsonl_active)
                || (wf.source == "greeter-text" && greeter_jsonl_active))
        {
            continue;
        }

        if let Ok(entries) = poll_watched_file(wf) {
            if !entries.is_empty()
                && let Ok(guard) = store.lock()
            {
                let key = format!("offset:{}", wf.path.display());
                let _ = guard.set_meta(&key, &format!("{}:{}", wf.inode, wf.offset));
            }
            batch.extend(entries);
        }
    }
    batch
}

fn archive_rotated_if_new(state_dir: &Path, wf: &mut WatchedFile, store: &Arc<Mutex<LogStore>>) {
    let Some(base_name) = wf.path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let rotated = state_dir.join(format!("{base_name}.1"));
    let Ok(meta) = fs::metadata(&rotated) else {
        return;
    };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let ino = meta.ino();
    let stamp = (ino, meta.mtime());
    if wf.archived_rotated.get(&rotated) == Some(&stamp) {
        return;
    }
    let meta_key = format!("{ARCHIVED_PREFIX}{base_name}:{ino}:{}", stamp.1);
    let already = store.lock().ok().and_then(|g| g.get_meta(&meta_key).ok()).flatten().is_some();
    if already {
        wf.archived_rotated.insert(rotated, stamp);
        return;
    }

    let archive_name = format!("{base_name}-{}-ino{ino}", format_compact_utc(now_ms()));
    if let Ok(guard) = store.lock()
        && guard.archive_file(&rotated, &archive_name).is_ok()
    {
        let _ = guard.set_meta(&meta_key, &now_ms().to_string());
        wf.archived_rotated.insert(rotated, stamp);
    }
}

fn poll_watched_file(wf: &mut WatchedFile) -> std::io::Result<Vec<LogEntry>> {
    let meta = fs::metadata(&wf.path)?;
    if !meta.is_file() {
        return Ok(Vec::new());
    }
    let ino = meta.ino();
    let len = meta.len();

    if ino != wf.inode || len < wf.offset {
        wf.inode = ino;
        wf.offset = 0;
        wf.session_id = format!("{}-{}-ino{ino}", wf.source, format_compact_utc(now_ms()));
    }
    if len == wf.offset {
        return Ok(Vec::new());
    }
    if wf.session_id.is_empty() {
        wf.session_id = format!("{}-{}-ino{ino}", wf.source, format_compact_utc(now_ms()));
    }

    let mut file = File::open(&wf.path)?;
    file.seek(SeekFrom::Start(wf.offset))?;
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut entries = Vec::new();

    loop {
        line.clear();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            break;
        }
        if !line.ends_with('\n') {
            break;
        }
        wf.offset += u64::try_from(bytes).unwrap_or(0);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }

        let parsed = if wf.is_jsonl {
            parse_jsonl_line(trimmed, wf.source, &mut wf.session_id)
        } else {
            parse_plain_log_line(trimmed, wf.source, &wf.session_id)
        };
        if let Some(entry) = parsed {
            entries.push(entry);
        }
    }

    Ok(entries)
}

#[must_use]
pub fn parse_jsonl_line(line: &str, source: &str, current_session_id: &mut String) -> Option<LogEntry> {
    let raw: CompositorEventLine = serde_json::from_str(line).ok()?;
    if raw.message == "starting glide" {
        let prefix = if source == "greeter" { "greeter" } else { "session" };
        *current_session_id = format!("{prefix}-{}-pid{}", format_compact_utc(raw.ts_ms), raw.pid);
    } else if current_session_id.is_empty() {
        *current_session_id = format!("{source}-{}-pid{}", format_compact_utc(raw.ts_ms), raw.pid);
    }

    let mut fields = serde_json::Map::new();
    for (k, v) in raw.fields {
        let cleaned = match v {
            serde_json::Value::String(s) => serde_json::Value::String(redact_sensitive(&s)),
            other => other,
        };
        fields.insert(k, cleaned);
    }

    Some(LogEntry {
        id: 0,
        ts_ms: raw.ts_ms,
        ts_iso: if raw.ts_iso.is_empty() { format_iso_utc(raw.ts_ms) } else { raw.ts_iso },
        session_id: current_session_id.clone(),
        source: source.to_owned(),
        level: raw.level,
        target: raw.target,
        thread: raw.thread,
        pid: Some(raw.pid),
        message: redact_sensitive(&raw.message),
        fields,
    })
}

#[must_use]
pub fn parse_plain_log_line(line: &str, source: &str, session_id: &str) -> Option<LogEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut parts = trimmed.split_whitespace();
    let first = parts.next()?;
    let (ts_ms, ts_iso, rest) = if let Some(ms) = parse_timestamp_ms(first) {
        let rem = trimmed[first.len()..].trim_start();
        (ms, format_iso_utc(ms), rem)
    } else {
        let ms = now_ms();
        (ms, format_iso_utc(ms), trimmed)
    };

    let mut rest_parts = rest.split_whitespace();
    let maybe_level = rest_parts.next().and_then(LogLevel::parse_lossy);
    let (level, after_level) = if let Some(lvl) = maybe_level {
        let token = rest.split_whitespace().next().unwrap_or("");
        (lvl, rest[token.len()..].trim_start())
    } else {
        (LogLevel::Info, rest)
    };

    let (target, message) = if let Some((head, msg)) = after_level.split_once(": ") {
        let tgt = head.split_whitespace().last().unwrap_or(source);
        (tgt.to_owned(), msg.to_owned())
    } else {
        (source.to_owned(), after_level.to_owned())
    };

    Some(LogEntry {
        id: 0,
        ts_ms,
        ts_iso,
        session_id: session_id.to_owned(),
        source: source.to_owned(),
        level,
        target,
        thread: None,
        pid: None,
        message: redact_sensitive(&message),
        fields: serde_json::Map::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jsonl_and_updates_session_id_on_header() {
        let line = r#"{"ts_ms":1700000000000,"ts_iso":"2023-11-14T22:13:20.000Z","level":"INFO","target":"glide::logging","thread":"main","pid":777,"message":"starting glide","fields":{"version":"0.1.4"}}"#;
        let mut session = String::new();
        let entry = parse_jsonl_line(line, "compositor", &mut session).unwrap();
        assert_eq!(entry.level, LogLevel::Info);
        assert!(session.starts_with("session-"));
        assert!(session.ends_with("-pid777"));
        assert_eq!(entry.session_id, session);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glide-logd-{name}-{}-{}", std::process::id(), now_ms()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_rotated_log_that_reuses_an_inode_is_archived_again() {
        let dir = temp_dir("rotated");
        let store = Arc::new(Mutex::new(LogStore::open(&dir.join("logs")).unwrap()));
        let rotated = dir.join("glide.log.1");
        let mut watched = [WatchedFile::new(dir.join("glide.log"), "compositor-text", false)];
        let marks = |watched: &mut [WatchedFile], secs: u64| {
            let file = File::options().create(true).append(true).open(&rotated).unwrap();
            std::io::Write::write_all(&mut &file, b"a line\n").unwrap();
            file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
            let ino = file.metadata().unwrap().ino();
            for _ in 0..2 {
                poll_files(&dir, watched, &store);
            }
            let key = format!("{ARCHIVED_PREFIX}glide.log:{ino}:{secs}");
            store.lock().unwrap().get_meta(&key).unwrap()
        };
        assert!(marks(&mut watched, 1_000).is_some());
        assert!(marks(&mut watched, 2_000).is_some(), "the same inode with a later log is another log");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_write_to_a_log_is_noticed_and_other_files_are_not() {
        let dir = temp_dir("watch");
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            let watch = DirWatch::new(&dir).unwrap();
            fs::write(dir.join("files-view"), b"x").unwrap();
            let quiet = tokio::time::timeout(Duration::from_millis(100), watch.changed()).await;
            assert!(quiet.is_err(), "the state of another program is no log");
            fs::write(dir.join("glide.events.jsonl"), b"{}\n").unwrap();
            tokio::time::timeout(Duration::from_secs(5), watch.changed()).await.expect("noticed").unwrap();
            let again = tokio::time::timeout(Duration::from_millis(100), watch.changed()).await;
            assert!(again.is_err(), "a quiet directory wakes nothing");
        });
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn parses_plain_tracing_line() {
        let line = "2026-11-22T08:00:00.123456Z  WARN main glide::gpu: pageflip slow";
        let entry = parse_plain_log_line(line, "compositor-text", "sess-1").unwrap();
        assert_eq!(entry.level, LogLevel::Warn);
        assert_eq!(entry.target, "glide::gpu");
        assert_eq!(entry.message, "pageflip slow");
    }
}
