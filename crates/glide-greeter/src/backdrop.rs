use std::{
    fs,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub const DIR: &str = "/var/lib/glide-shell/backdrops";
const MAGIC: &[u8; 8] = b"GLIDEBD1";
const HEADER: usize = 20;
const MAX_SIDE: u32 = 4096;
const MAX_PIXELS: u32 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backdrop {
    pub width: u32,
    pub height: u32,
    pub blurred: bool,
    pub rgb: Vec<u8>,
}

fn rgb_len(width: u32, height: u32) -> Option<usize> {
    let sides = 1..=MAX_SIDE;
    let pixels = width.checked_mul(height).filter(|pixels| *pixels <= MAX_PIXELS)?;
    (sides.contains(&width) && sides.contains(&height)).then_some(pixels as usize * 3)
}

#[must_use]
pub fn fitting_size((width, height): (i32, i32)) -> (i32, i32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let side = f64::from(MAX_SIDE) / w.max(h);
    let area = (f64::from(MAX_PIXELS) / (w * h)).sqrt();
    let scale = side.min(area);
    if scale >= 1.0 {
        return (width, height);
    }
    let shrunk = |side: f64| ((side * scale) as i32).max(1);
    (shrunk(w), shrunk(h))
}

impl Backdrop {
    #[must_use]
    pub fn from_bgra(pixels: &[u8], (width, height): (i32, i32), ground: [f32; 3], blurred: bool) -> Option<Self> {
        let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
        let len = rgb_len(width, height)?;
        if pixels.len() != len / 3 * 4 {
            return None;
        }
        let mut rgb = Vec::with_capacity(len);
        for pixel in pixels.chunks_exact(4) {
            let missing = f32::from(255 - pixel[3]);
            let over = |value: u8, ground: f32| (f32::from(value) + ground * missing).round().clamp(0.0, 255.0) as u8;
            rgb.extend([over(pixel[2], ground[0]), over(pixel[1], ground[1]), over(pixel[0], ground[2])]);
        }
        Some(Self { width, height, blurred, rgb })
    }

    fn to_bytes(&self) -> Vec<u8> {
        let (width, height) = (self.width.to_le_bytes(), self.height.to_le_bytes());
        let blurred = u32::from(self.blurred).to_le_bytes();
        [MAGIC, &width[..], &height[..], &blurred[..], &self.rgb[..]].concat()
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (header, rgb) = bytes.split_at_checked(HEADER)?;
        let number = |at: usize| Some(u32::from_le_bytes(header.get(at..at + 4)?.try_into().ok()?));
        let (width, height) = (number(8)?, number(12)?);
        let blurred = match number(16)? {
            0 => false,
            1 => true,
            _ => return None,
        };
        (header.starts_with(MAGIC) && rgb_len(width, height) == Some(rgb.len())).then(|| Self {
            width,
            height,
            blurred,
            rgb: rgb.to_vec(),
        })
    }

    pub fn save(&self, dir: &Path, uid: u32) -> io::Result<()> {
        let bytes = self.to_bytes();
        let path = dir.join(uid.to_string());
        if read(&path, uid).is_ok_and(|old| old == bytes) {
            return Ok(());
        }
        let draft = dir.join(format!(".{uid}-{}", std::process::id()));
        let _ = fs::remove_file(&draft);
        let written = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o640)
            .open(&draft)
            .and_then(|mut file| file.write_all(&bytes))
            .and_then(|()| fs::rename(&draft, &path));
        if written.is_err() {
            let _ = fs::remove_file(&draft);
        }
        written
    }

    #[must_use]
    pub fn load(dir: &Path, uid: u32) -> Option<Self> {
        let path = dir.join(uid.to_string());
        let bytes = read(&path, uid)
            .inspect_err(|err| tracing::debug!(%err, path = %path.display(), "no wallpaper for the login screen"))
            .ok()?;
        let picture = Self::from_bytes(&bytes);
        if picture.is_none() {
            tracing::warn!(path = %path.display(), "the wallpaper for the login screen is damaged");
        }
        picture
    }
}

fn read(path: &Path, uid: u32) -> io::Result<Vec<u8>> {
    let limit = HEADER as u64 + u64::from(MAX_PIXELS) * 3;
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    let about = file.metadata()?;
    if !about.is_file() || about.uid() != uid || about.len() > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "not a file this user left"));
    }
    let mut bytes = Vec::with_capacity(about.len() as usize);
    file.take(limit).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(std::path::PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("glide-backdrop-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("a directory");
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn me() -> u32 {
        // SAFETY: `getuid` cannot fail.
        unsafe { libc::getuid() }
    }

    fn picture(shade: u8) -> Backdrop {
        Backdrop { width: 2, height: 1, blurred: true, rgb: vec![shade, 2, 3, 4, 5, 6] }
    }

    #[test]
    fn a_picture_comes_back_as_it_was_left_and_a_newer_one_replaces_it() {
        let dir = Dir::new("round");
        assert_eq!(Backdrop::load(&dir.0, me()), None, "nothing was left yet");
        for shade in [1, 1, 9] {
            picture(shade).save(&dir.0, me()).expect("saved");
            assert_eq!(Backdrop::load(&dir.0, me()), Some(picture(shade)));
        }
        let files: Vec<_> = fs::read_dir(&dir.0).expect("files").flatten().collect();
        assert_eq!(files.len(), 1, "no draft stays behind");
        assert_eq!(files[0].metadata().expect("metadata").mode() & 0o007, 0, "other users cannot read it");
    }

    #[test]
    fn a_file_of_another_user_a_link_or_a_pipe_is_refused() {
        let dir = Dir::new("foreign");
        picture(1).save(&dir.0, me()).expect("saved");
        let named = |uid: u32| dir.0.join(uid.to_string());
        fs::rename(named(me()), named(me() + 1)).expect("renamed");
        assert_eq!(Backdrop::load(&dir.0, me() + 1), None, "the owner is not the user it is named after");
        std::os::unix::fs::symlink(named(me() + 1), named(me())).expect("a link");
        assert_eq!(Backdrop::load(&dir.0, me()), None, "links are not followed");
        fs::remove_file(named(me())).expect("removed");
        let pipe = std::ffi::CString::new(named(me()).to_string_lossy().as_bytes()).expect("a path");
        // SAFETY: `pipe` is a valid C string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert_eq!(Backdrop::load(&dir.0, me()), None, "a pipe does not hang the login screen");
    }

    #[test]
    fn damaged_or_oversized_pictures_are_refused() {
        let good = picture(1).to_bytes();
        assert_eq!(Backdrop::from_bytes(&good), Some(picture(1)));
        assert_eq!(Backdrop::from_bytes(&good[..good.len() - 1]), None);
        assert_eq!(Backdrop::from_bytes(&good[..7]), None);
        assert_eq!(Backdrop::from_bytes(&[b"NOTGLIDE", &good[8..]].concat()), None);
        let mut odd = good;
        odd[16] = 2;
        assert_eq!(Backdrop::from_bytes(&odd), None, "neither blurred nor sharp");
        let sized = |w: u32, h: u32| [MAGIC, &w.to_le_bytes()[..], &h.to_le_bytes()[..], &[0; 4][..]].concat();
        for (w, h) in [(0, 0), (u32::MAX, u32::MAX), (MAX_SIDE, MAX_SIDE), (MAX_SIDE + 1, 1)] {
            assert_eq!(Backdrop::from_bytes(&sized(w, h)), None, "{w}x{h}");
        }
    }

    #[test]
    fn a_sharp_picture_and_a_blurred_one_are_told_apart() {
        let dir = Dir::new("flag");
        for blurred in [true, false] {
            let left = Backdrop { blurred, ..picture(1) };
            left.save(&dir.0, me()).expect("saved");
            assert_eq!(Backdrop::load(&dir.0, me()), Some(left), "the same pixels are written again with the new flag");
        }
    }

    #[test]
    fn a_large_screen_is_shrunk_to_what_the_login_screen_takes() {
        assert_eq!(fitting_size((1920, 1080)), (1920, 1080), "small enough as it is");
        assert_eq!(fitting_size((2560, 1600)), (2560, 1600), "a laptop's screen stays pixel for pixel");
        for (w, h) in [(2560, 1600), (3840, 2160), (5120, 1440), (1440, 5120), (7680, 4320)] {
            let (small_w, small_h) = fitting_size((w, h));
            assert!(rgb_len(small_w as u32, small_h as u32).is_some(), "{w}x{h} gives {small_w}x{small_h}");
            let (shape, small_shape) = (f64::from(w) / f64::from(h), f64::from(small_w) / f64::from(small_h));
            assert!((shape / small_shape - 1.0).abs() < 0.002, "{w}x{h} keeps its shape");
        }
    }

    #[test]
    fn see_through_pixels_show_the_ground_colour() {
        let pixels = [30, 20, 10, 255, 0, 0, 0, 0];
        let flat = Backdrop::from_bgra(&pixels, (2, 1), [1.0, 0.5, 0.0], false).expect("a picture");
        assert_eq!(flat.rgb, [10, 20, 30, 255, 128, 0]);
        assert_eq!(Backdrop::from_bgra(&pixels, (3, 1), [0.0; 3], false), None, "the size has to match");
    }
}
