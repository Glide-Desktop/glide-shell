use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use smithay::{output::Output, reexports::calloop::channel};
use tiny_skia::Pixmap;

use crate::{
    GlideState,
    config::{FileStamp, GeneralConfig, OutputIdentity, WallpaperFit},
};

pub const BUILTIN: &str = "builtin";
const OWN_GENERATION: u64 = 1 << 63;

#[derive(Clone)]
pub struct Picture {
    pub generation: u64,
    own: Option<Arc<Pixmap>>,
}

impl Picture {
    pub fn draw(&self, buf: &mut [u8], w: i32, h: i32, fit: WallpaperFit) {
        match self.own.as_deref() {
            Some(source) => glide_paint::compose_wallpaper(buf, w, h, source, fit),
            None => glide_paint::draw_wallpaper_into(buf, w, h, fit),
        }
    }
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
}

impl Wallpapers {
    #[must_use]
    pub fn on(&mut self, output: &str) -> Picture {
        if let Some((generation, picture)) = self.own.get(output).and_then(|own| own.picture.clone()) {
            return Picture { generation, own: Some(picture) };
        }
        self.finish_first();
        Picture { generation: glide_paint::wallpaper_generation(), own: None }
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
