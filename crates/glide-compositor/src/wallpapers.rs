use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use glide_greeter::backdrop::{self, Backdrop};
use smithay::{output::Output, reexports::calloop::channel};
use tiny_skia::{Pixmap, PremultipliedColorU8};

use crate::{
    GlideState,
    config::{FileStamp, GeneralConfig, OutputIdentity, WallpaperFit},
};

pub const BUILTIN: &str = "builtin";
const OWN_GENERATION: u64 = 1 << 63;
const SHARP_LOGIN: u64 = 1 << 62;

#[must_use]
pub const fn is_sharp_login(generation: u64) -> bool {
    generation & SHARP_LOGIN != 0
}

#[derive(Clone)]
pub struct Picture {
    pub generation: u64,
    own: Option<Arc<Pixmap>>,
    pub blurred: bool,
}

impl Picture {
    pub fn draw(&self, buf: &mut [u8], w: i32, h: i32, fit: WallpaperFit) {
        match self.own.as_deref() {
            Some(source) => glide_paint::compose_wallpaper(buf, w, h, source, fit),
            None => glide_paint::draw_wallpaper_into(buf, w, h, fit),
        }
    }
}

#[derive(Clone)]
struct Login {
    generation: u64,
    picture: Arc<Pixmap>,
    blurred: bool,
}

type Target = Option<(i32, i32)>;

struct Own {
    stamp: FileStamp,
    target: Target,
    generation: u64,
    picture: Option<(u64, Arc<Pixmap>)>,
}

#[derive(Default)]
pub struct Wallpapers {
    own: HashMap<String, Own>,
    loads: u64,
    slide: Option<(PathBuf, u64)>,
    first: Option<std::thread::JoinHandle<()>>,
    login: Option<Login>,
    left: Option<Left>,
    leaving: Option<std::thread::JoinHandle<()>>,
}

impl Wallpapers {
    #[must_use]
    pub fn on(&mut self, output: &str) -> Picture {
        if let Some(Login { generation, picture, blurred }) = self.login.clone() {
            return Picture { generation, own: Some(picture), blurred };
        }
        if let Some((generation, picture)) = self.own.get(output).and_then(|own| own.picture.clone()) {
            return Picture { generation, own: Some(picture), blurred: false };
        }
        self.finish_first();
        Picture { generation: glide_paint::wallpaper_generation(), own: None, blurred: false }
    }

    pub fn show_for_login(&mut self, dir: &Path, uid: Option<u32>) {
        self.loads += 1;
        let generation = OWN_GENERATION | self.loads;
        let left = uid.and_then(|uid| Backdrop::load(dir, uid));
        self.login = left.and_then(|left| {
            let sharp = if left.blurred { 0 } else { SHARP_LOGIN };
            Some(Login { generation: generation | sharp, picture: Arc::new(pixmap(&left)?), blurred: left.blurred })
        });
    }

    pub fn leave_for_login(&mut self, left: Left, pixels: impl FnOnce() -> Option<Arc<Vec<u8>>>) {
        if self.left == Some(left) {
            return;
        }
        self.left = Some(left);
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        if glide_greeter::system::is_login_uid(uid)
            && let Some(pixels) = pixels()
        {
            self.leave_in(Path::new(backdrop::DIR), uid, left, pixels);
        }
    }

    fn leave_in(&mut self, dir: &Path, uid: u32, left: Left, pixels: Arc<Vec<u8>>) {
        let (dir, earlier) = (dir.to_path_buf(), self.leaving.take());
        let work = move || {
            if let Some(earlier) = earlier {
                let _ = earlier.join();
            }
            let Some(picture) = left.backdrop(&pixels) else {
                return;
            };
            if let Err(err) = picture.save(&dir, uid) {
                tracing::debug!(%err, "could not leave the wallpaper for the login screen");
            }
        };
        match std::thread::Builder::new().name("glide-backdrop".into()).spawn(work) {
            Ok(leaving) => self.leaving = Some(leaving),
            Err(err) => tracing::warn!(%err, "could not leave the wallpaper for the login screen"),
        }
    }

    fn finish_first(&mut self) {
        if self.first.take().is_some_and(|loading| loading.join().is_err()) {
            tracing::error!("the first wallpaper could not be prepared");
        }
    }

    fn expect(&mut self, output: &str, stamp: FileStamp, target: Target) -> Option<u64> {
        if self.own.get(output).is_some_and(|own| own.stamp == stamp && own.target == target) {
            return None;
        }
        self.loads += 1;
        let generation = OWN_GENERATION | self.loads;
        let picture = self.own.remove(output).and_then(|own| own.picture);
        self.own.insert(output.to_string(), Own { stamp, target, generation, picture });
        Some(generation)
    }

    fn loaded(&mut self, output: &str, generation: u64, picture: Option<Pixmap>) {
        if let Some(own) = self.own.get_mut(output).filter(|own| own.generation == generation) {
            own.picture = picture.map(|picture| (generation, Arc::new(picture)));
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Left {
    pub generation: u64,
    pub fit: WallpaperFit,
    pub size: (i32, i32),
    pub ground: [f32; 4],
    pub blurred: bool,
}

impl Left {
    fn backdrop(&self, pixels: &[u8]) -> Option<Backdrop> {
        let [red, green, blue, _] = self.ground;
        let size = backdrop::fitting_size(self.size);
        let small = (size != self.size).then(|| shrunk_to(pixels, self.size, size));
        let pixels = match &small {
            Some(small) => small.as_deref()?,
            None => pixels,
        };
        Backdrop::from_bgra(pixels, size, [red, green, blue], self.blurred)
    }
}

fn shrunk_to(pixels: &[u8], (from_w, from_h): (i32, i32), (width, height): (i32, i32)) -> Option<Vec<u8>> {
    let size = tiny_skia::IntSize::from_wh(u32::try_from(from_w).ok()?, u32::try_from(from_h).ok()?)?;
    let source = Pixmap::from_vec(pixels.to_vec(), size)?;
    let mut small = vec![0; usize::try_from(width).ok()? * usize::try_from(height).ok()? * 4];
    glide_paint::compose_wallpaper(&mut small, width, height, &source, WallpaperFit::Cover);
    small.chunks_exact_mut(4).for_each(|pixel| pixel.swap(0, 2));
    Some(small)
}

fn pixmap(backdrop: &Backdrop) -> Option<Pixmap> {
    let mut picture = Pixmap::new(backdrop.width, backdrop.height)?;
    for (pixel, rgb) in picture.pixels_mut().iter_mut().zip(backdrop.rgb.chunks_exact(3)) {
        *pixel = PremultipliedColorU8::from_rgba(rgb[0], rgb[1], rgb[2], 255)?;
    }
    Some(picture)
}

const WORTH_SHRINKING: f32 = 0.75;

fn fitted(picture: Pixmap, target: Target) -> Pixmap {
    let Some((width, height)) = target else {
        return picture;
    };
    let from = (picture.width() as f32, picture.height() as f32);
    let (scale, ..) = glide_paint::fit_transform(WallpaperFit::Cover, from.0, from.1, width as f32, height as f32);
    if scale > WORTH_SHRINKING {
        return picture;
    }
    let side = |length: f32, screen: i32| {
        let scaled = (length * scale).round().max(1.0) as i32;
        scaled + (scaled - screen).rem_euclid(2)
    };
    let (width, height) = (side(from.0, width), side(from.1, height));
    let Some(mut small) =
        u32::try_from(width).ok().zip(u32::try_from(height).ok()).and_then(|(w, h)| Pixmap::new(w, h))
    else {
        return picture;
    };
    glide_paint::compose_wallpaper(small.data_mut(), width, height, &picture, WallpaperFit::Cover);
    small
}

fn target(output: &Output, fit: WallpaperFit) -> Target {
    if matches!(fit, WallpaperFit::Tile | WallpaperFit::Center) {
        return None;
    }
    let sizes = output.modes().into_iter().chain(output.current_mode()).map(|mode| (mode.size.w, mode.size.h));
    let largest = sizes.reduce(|most, size| (most.0.max(size.0), most.1.max(size.1)))?;
    Some(crate::backend::screenshot::upright_size(largest, output.current_transform()))
}

fn read(path: &Path) -> Option<Pixmap> {
    if path == Path::new(BUILTIN) {
        return glide_paint::decode_wallpaper(glide_paint::embedded_wallpaper_bytes());
    }
    let bytes = std::fs::read(path)
        .inspect_err(|err| tracing::warn!(path = %path.display(), %err, "failed to read a monitor's wallpaper"))
        .ok()?;
    let picture = glide_paint::decode_wallpaper(&bytes);
    if picture.is_none() {
        tracing::warn!(path = %path.display(), "a monitor's wallpaper is not a picture");
    }
    picture
}

fn is_picture(path: &Path) -> bool {
    path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| {
        matches!(extension.to_ascii_lowercase().as_str(), "jpg" | "jpeg" | "jfif" | "png" | "webp")
    })
}

fn slide(mut pictures: Vec<PathBuf>, step: u64) -> Option<PathBuf> {
    pictures.sort();
    let count = u64::try_from(pictures.len()).ok().filter(|count| *count > 0)?;
    let index = usize::try_from(step % count).ok()?;
    Some(pictures.swap_remove(index))
}

fn pictures_in(folder: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(folder)
        .inspect_err(|err| tracing::warn!(folder = %folder.display(), %err, "failed to read the slideshow folder"));
    let paths = entries.into_iter().flatten().flatten().map(|entry| entry.path());
    paths.filter(|path| is_picture(path) && path.is_file()).collect()
}

fn step(now: SystemTime, minutes: u32) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs()) / 60 / u64::from(minutes.max(1))
}

fn show(path: Option<PathBuf>, sender: channel::Sender<()>) {
    let shown = path.as_ref().map(|path| path.display().to_string()).unwrap_or_default();
    glide_paint::load_wallpaper(path, move |error| {
        if let Some(err) = error {
            tracing::warn!(path = %shown, "failed to read wallpaper: {err}");
        }
        let _ = sender.send(());
    });
}

impl GlideState {
    fn redraw_when_loaded(&self) -> channel::Sender<()> {
        let (sender, receiver) = channel::channel::<()>();
        let _ = self.loop_handle.insert_source(receiver, |_, (), state| state.queue_redraw());
        sender
    }

    pub fn show_wallpaper(&mut self, general: &GeneralConfig) {
        let Some(folder) = general.wallpaper_folder.clone() else {
            self.session.wallpapers.slide = None;
            let (path, sender) = (general.wallpaper.clone(), self.redraw_when_loaded());
            self.session.wallpapers.finish_first();
            if glide_paint::wallpaper_generation() > 0 {
                show(path, sender);
                return;
            }
            let work = {
                let (path, sender) = (path.clone(), sender.clone());
                move || show(path, sender)
            };
            match std::thread::Builder::new().name("glide-wallpaper".into()).spawn(work) {
                Ok(loading) => self.session.wallpapers.first = Some(loading),
                Err(_) => show(path, sender),
            }
            return;
        };
        let step = step(SystemTime::now(), general.wallpaper_interval_minutes);
        self.session.wallpapers.slide = Some((folder, step));
        self.load_slide(step);
    }

    pub fn tick_wallpaper(&mut self) {
        let general = &self.session.config.general;
        let step = step(SystemTime::now(), general.wallpaper_interval_minutes);
        let Some((_, shown)) = self.session.wallpapers.slide.as_mut().filter(|(_, shown)| *shown != step) else {
            return;
        };
        *shown = step;
        self.load_slide(step);
    }

    fn load_slide(&mut self, step: u64) {
        self.session.wallpapers.finish_first();
        let Some((folder, _)) = self.session.wallpapers.slide.as_ref() else {
            return;
        };
        let (folder, fallback) = (folder.clone(), self.session.config.general.wallpaper.clone());
        let sender = self.redraw_when_loaded();
        let work = move || show(slide(pictures_in(&folder), step).or(fallback), sender);
        let first = glide_paint::wallpaper_generation() == 0;
        match std::thread::Builder::new().name("glide-slideshow".into()).spawn(work) {
            Ok(loading) => self.session.wallpapers.first = first.then_some(loading),
            Err(err) => tracing::warn!(%err, "could not start the next wallpaper"),
        }
    }

    pub fn load_output_wallpaper(&mut self, output: &Output) {
        let identity = OutputIdentity::of(output);
        let wanted = crate::config::output_config(&self.output_configs, &identity)
            .and_then(|config| config.wallpaper.clone())
            .filter(|path| !path.as_os_str().is_empty());
        let name = identity.name;
        let Some(path) = wanted else {
            if self.session.wallpapers.own.remove(&name).is_some() {
                self.queue_redraw();
            }
            return;
        };
        let target = target(output, self.wallpaper_fit);
        let Some(generation) = self.session.wallpapers.expect(&name, FileStamp::of(&path), target) else {
            return;
        };
        let (sender, receiver) = channel::channel();
        let inserted = self.loop_handle.insert_source(receiver, move |event, (), state| {
            if let channel::Event::Msg(picture) = event {
                state.session.wallpapers.loaded(&name, generation, picture);
                state.queue_redraw();
            }
        });
        if let Err(err) = inserted {
            tracing::warn!(?err, "could not wait for a monitor's wallpaper");
            return;
        }
        let work = move || {
            let _ = sender.send(read(&path).map(|picture| fitted(picture, target)));
        };
        if let Err(err) = std::thread::Builder::new().name("glide-wallpaper".into()).spawn(work) {
            tracing::warn!(%err, "could not load a monitor's wallpaper");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_slideshow_walks_the_folder_by_name_and_starts_over() {
        let files = || ["c.png", "a.png", "b.png"].map(PathBuf::from).to_vec();
        let shown: Vec<_> = (0..4).filter_map(|step| slide(files(), step)).collect();
        assert_eq!(shown, ["a.png", "b.png", "c.png", "a.png"].map(PathBuf::from));
        assert_eq!(slide(Vec::new(), 7), None);
    }

    #[test]
    fn a_step_lasts_the_whole_interval() {
        let at = |minutes: u64| UNIX_EPOCH + std::time::Duration::from_secs(minutes * 60);
        assert_eq!(step(at(59), 30), 1);
        assert_eq!(step(at(60), 30), 2);
        assert_eq!(step(at(5), 0), 5, "a zero interval counts as a minute");
    }

    #[test]
    fn a_monitor_keeps_the_shared_picture_until_its_own_is_read() {
        let mut wallpapers = Wallpapers::default();
        let stamp = |path: &str| FileStamp::of(Path::new(path));
        let first = wallpapers.expect("DP-1", stamp("/nowhere/a.png"), None).expect("a load");
        assert_eq!(wallpapers.expect("DP-1", stamp("/nowhere/a.png"), None), None, "the same file is not read twice");
        assert!(wallpapers.on("DP-1").own.is_none());
        let second = wallpapers.expect("DP-1", stamp("/nowhere/b.png"), None).expect("a load");
        wallpapers.loaded("DP-1", first, Pixmap::new(1, 1));
        assert!(wallpapers.on("DP-1").own.is_none(), "a late picture loses to a newer choice");
        wallpapers.loaded("DP-1", second, Pixmap::new(1, 1));
        assert_eq!(wallpapers.on("DP-1").generation, second);
        assert!(wallpapers.on("eDP-1").own.is_none());
        let larger = wallpapers.expect("DP-1", stamp("/nowhere/b.png"), Some((8, 8))).expect("a load");
        assert_eq!(wallpapers.on("DP-1").generation, second, "the shown picture stays until the new one is ready");
        wallpapers.loaded("DP-1", larger, Pixmap::new(1, 1));
        assert_eq!(wallpapers.on("DP-1").generation, larger);
    }

    #[test]
    fn the_login_screen_shows_the_picked_users_picture_or_the_usual_one() {
        let dir = std::env::temp_dir().join(format!("glide-login-wallpaper-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let picture = Backdrop { width: 1, height: 1, blurred: true, rgb: vec![10, 20, 30] };
        picture.save(&dir, uid).expect("saved");

        let mut wallpapers = Wallpapers::default();
        wallpapers.show_for_login(&dir, Some(uid));
        let shown = wallpapers.on("eDP-1");
        let mut pixels = vec![0; 2 * 2 * 4];
        shown.draw(&mut pixels, 2, 2, WallpaperFit::Cover);
        assert!(shown.blurred && !is_sharp_login(shown.generation), "it is not blurred twice");
        assert_eq!(pixels, [30, 20, 10, 255].repeat(4));

        Backdrop { blurred: false, ..picture }.save(&dir, uid).expect("saved");
        wallpapers.show_for_login(&dir, Some(uid));
        let sharp = wallpapers.on("eDP-1");
        assert!(is_sharp_login(sharp.generation) && !sharp.blurred, "the user turned the blur off");

        wallpapers.show_for_login(&dir, Some(uid + 1));
        let usual = wallpapers.on("eDP-1");
        assert!(
            !usual.blurred && !is_sharp_login(usual.generation) && usual.own.is_none(),
            "a user who left nothing gets Glide's own wallpaper"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn what_a_session_leaves_is_what_the_login_screen_shows_blurred_or_sharp() {
        let dir = std::env::temp_dir().join(format!("glide-login-handover-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a directory");
        // SAFETY: `getuid` cannot fail.
        let uid = unsafe { libc::getuid() };
        let (mut session, mut login) = (Wallpapers::default(), Wallpapers::default());
        let sides =
            [(true, (2, 1), [30, 20, 10, 255]), (false, (4, 2), [90, 80, 70, 255]), (true, (2, 1), [3, 2, 1, 255])];
        for (blurred, size, pixel) in sides {
            let left = Left { generation: 1, fit: WallpaperFit::Cover, size, ground: [0.0; 4], blurred };
            let pixels = pixel.repeat((size.0 * size.1) as usize);
            session.leave_in(&dir, uid, left, Arc::new(pixels));
            session.leaving.take().expect("a thread").join().expect("left");

            login.show_for_login(&dir, Some(uid));
            let shown = login.on("eDP-1");
            assert_eq!(
                (shown.blurred, is_sharp_login(shown.generation)),
                (blurred, !blurred),
                "switching rewrites the file"
            );
            let mut drawn = vec![0; 8 * 4 * 4];
            shown.draw(&mut drawn, 8, 4, WallpaperFit::Cover);
            assert_eq!(drawn, pixel.repeat(8 * 4), "the colours arrive as they were");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_too_large_for_the_login_screen_is_shrunk_and_keeps_its_colours() {
        let size = (3000, 2000);
        let left = Left { generation: 1, fit: WallpaperFit::Cover, size, ground: [0.0; 4], blurred: false };
        let backdrop = left.backdrop(&[30, 20, 10, 255].repeat(3000 * 2000)).expect("a picture");
        assert!(!backdrop.blurred && backdrop.width < 3000);
        assert!(backdrop.rgb.chunks_exact(3).all(|pixel| pixel == [10, 20, 30]), "red stays red");
        assert_ne!(left, Left { blurred: true, ..left }, "turning the switch leaves the picture again");
    }

    #[test]
    fn a_monitors_own_picture_is_kept_no_larger_than_the_monitor_needs() {
        let size = |target| {
            let small = fitted(Pixmap::new(600, 400).expect("a picture"), target);
            (small.width(), small.height())
        };
        assert_eq!(size(Some((256, 160))), (256, 172), "enough to switch between Contain and Cover, and centred");
        assert_eq!(size(Some((500, 300))), (600, 400), "too little to gain");
        assert_eq!(size(Some((2000, 1000))), (600, 400), "never enlarged");
        assert_eq!(size(None), (600, 400), "a tiled picture keeps its size");
    }
}
