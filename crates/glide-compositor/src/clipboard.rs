use std::sync::Arc;

use crate::topbar::clipboard::{Offers, PLAIN, offer};

pub const PNG_MIME: &str = "image/png";
pub const PASSWORD_HINT: &str = "x-kde-passwordManagerHint";
pub const TEXT_MIMES: [&str; 5] = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING", "TEXT", "STRING"];

#[derive(Clone, PartialEq, Eq)]
pub enum Owned {
    Text(Arc<str>),
    Secret(Arc<str>),
    Png(Arc<[u8]>),
    Offers(Offers),
}

impl std::fmt::Debug for Owned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Text(text) => f.debug_tuple("Text").field(text).finish(),
            Self::Secret(text) => write!(f, "Secret({} bytes)", text.len()),
            Self::Png(png) => write!(f, "Png({} bytes)", png.len()),
            Self::Offers(offers) => write!(f, "Offers({})", offers.len()),
        }
    }
}

impl Owned {
    #[must_use]
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text(text) | Self::Secret(text) => Some(text),
            Self::Png(_) => None,
            Self::Offers(offers) => offer(offers, PLAIN).and_then(|bytes| std::str::from_utf8(bytes).ok()),
        }
    }

    #[must_use]
    pub fn mimes(&self) -> Vec<String> {
        let texts = || TEXT_MIMES.iter().map(ToString::to_string);
        match self {
            Self::Text(_) => texts().collect(),
            Self::Secret(_) => texts().chain([PASSWORD_HINT.to_string()]).collect(),
            Self::Png(_) => vec![PNG_MIME.to_string()],
            Self::Offers(offers) => {
                let rest = offers.iter().map(|(mime, _)| mime.clone()).filter(|mime| mime != PLAIN);
                rest.chain(texts().filter(|_| offer(offers, PLAIN).is_some())).collect()
            }
        }
    }

    #[must_use]
    pub fn bytes(&self, mime: &str) -> &[u8] {
        match self {
            Self::Secret(_) if mime == PASSWORD_HINT => b"secret",
            Self::Text(text) | Self::Secret(text) => text.as_bytes(),
            Self::Png(png) => png,
            Self::Offers(offers) => offer(offers, mime).or_else(|| offer(offers, PLAIN)).unwrap_or_default(),
        }
    }
}

const MAX_WRITERS: usize = 64;
const READER_PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

fn write_patiently(mut file: &std::fs::File, mut bytes: &[u8], patience: std::time::Duration) -> std::io::Result<()> {
    use smithay::reexports::rustix::event::{PollFd, PollFlags, Timespec, poll};
    use std::io::{ErrorKind, Write};
    smithay::reexports::rustix::io::ioctl_fionbio(file, true)?;
    let limit = Timespec::try_from(patience).map_err(std::io::Error::other)?;
    while !bytes.is_empty() {
        match file.write(bytes) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(written) => bytes = &bytes[written..],
            Err(err) if err.kind() == ErrorKind::Interrupted => {}
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                if poll(&mut [PollFd::new(file, PollFlags::OUT)], Some(&limit))? == 0 {
                    return Err(ErrorKind::TimedOut.into());
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

pub fn write(selection: Owned, mime: String, fd: std::os::fd::OwnedFd) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static WRITERS: AtomicUsize = AtomicUsize::new(0);
    if WRITERS.fetch_add(1, Ordering::Relaxed) >= MAX_WRITERS {
        WRITERS.fetch_sub(1, Ordering::Relaxed);
        tracing::warn!("too many unfinished clipboard transfers, refusing another");
        return;
    }
    let work = move || {
        let file = std::fs::File::from(fd);
        if let Err(err) = write_patiently(&file, selection.bytes(&mime), READER_PATIENCE) {
            tracing::debug!(?err, "a clipboard reader went away mid-transfer");
        }
        drop(file);
        WRITERS.fetch_sub(1, Ordering::Relaxed);
    };
    if let Err(err) = std::thread::Builder::new().name("glide-clipboard".into()).spawn(work) {
        WRITERS.fetch_sub(1, Ordering::Relaxed);
        tracing::warn!(?err, "could not start a clipboard transfer");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_text_selection_can_be_pasted_as_text() {
        let text = Owned::Text(Arc::from("hi"));
        let png = Owned::Png(Arc::from(&b"\x89PNG"[..]));
        assert_eq!(text.text(), Some("hi"));
        assert_eq!(png.text(), None);
    }

    #[test]
    fn a_reader_receives_the_exact_bytes() {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        let png: Arc<[u8]> = Arc::from(&b"\x89PNG\r\n\x1a\n"[..]);
        write(Owned::Png(png.clone()), PNG_MIME.into(), writer.into());
        let mut received = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut received).expect("read");
        assert_eq!(received.as_slice(), &*png);
    }

    #[test]
    fn a_slow_reader_with_a_non_blocking_pipe_still_receives_everything() {
        let (mut reader, writer) = std::io::pipe().expect("pipe");
        smithay::reexports::rustix::io::ioctl_fionbio(&writer, true).expect("non-blocking");
        let png: Arc<[u8]> = (0..300_000_u32).map(|n| n.to_le_bytes()[0]).collect();
        write(Owned::Png(png.clone()), PNG_MIME.into(), writer.into());
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut received = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut received).expect("read");
        assert!(received.as_slice() == &*png, "got {} bytes", received.len());
    }

    #[test]
    fn a_reader_that_never_reads_is_given_up() {
        let (_reader, writer) = std::io::pipe().expect("pipe");
        let file = std::fs::File::from(std::os::fd::OwnedFd::from(writer));
        let result = write_patiently(&file, &vec![0; 300_000], std::time::Duration::from_millis(20));
        assert_eq!(result.expect_err("nobody reads").kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn a_record_from_the_history_answers_in_each_of_its_forms() {
        let form = |mime: &str, bytes: &[u8]| (mime.to_string(), bytes.to_vec());
        let rich = Owned::Offers(Offers::from(vec![form(PLAIN, b"hi"), form("text/html", b"<b>hi</b>")]));
        assert_eq!(rich.bytes("text/html"), b"<b>hi</b>");
        assert_eq!(rich.bytes("UTF8_STRING"), b"hi");
        assert_eq!(rich.text(), Some("hi"));
        assert!(TEXT_MIMES.iter().all(|mime| rich.mimes().iter().filter(|offered| offered == mime).count() == 1));
        let image = Owned::Offers(Offers::from(vec![form("image/jpeg", b"jpeg")]));
        assert_eq!(image.mimes(), ["image/jpeg"]);
        assert_eq!(image.text(), None);
    }

    #[test]
    fn a_secret_tells_clipboard_managers_to_skip_it_and_never_prints() {
        let secret = Owned::Secret(Arc::from("hunter2"));
        assert_eq!(secret.bytes("text/plain;charset=utf-8"), b"hunter2");
        assert_eq!(secret.bytes(PASSWORD_HINT), b"secret");
        assert_eq!(secret.text(), Some("hunter2"));
        assert!(!format!("{secret:?}").contains("hunter2"));
    }
}
