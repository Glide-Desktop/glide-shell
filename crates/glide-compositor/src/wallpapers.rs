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

struct Own {
    stamp: FileStamp,
    generation: u64,
    picture: Option<Arc<Pixmap>>,
}

#[derive(Default)]
pub struct Wallpapers {
    own: HashMap<String, Own>,
    loads: u64,
    slide: Option<(PathBuf, u64)>,
}

impl Wallpapers {
    #[must_use]
    pub fn on(&self, output: &str) -> Picture {
        match self.own.get(output).and_then(|own| Some((own.generation, own.picture.clone()?))) {
            Some((generation, picture)) => Picture { generation, own: Some(picture) },
            None => Picture { generation: glide_paint::wallpaper_generation(), own: None },
        }
    }

    fn expect(&mut self, output: &str, stamp: FileStamp) -> Option<u64> {
        if self.own.get(output).is_some_and(|own| own.stamp == stamp) {
            return None;
        }
        self.loads += 1;
        let generation = OWN_GENERATION | self.loads;
        self.own.insert(output.to_string(), Own { stamp, generation, picture: None });
        Some(generation)
    }

    fn loaded(&mut self, output: &str, generation: u64, picture: Option<Pixmap>) {
        if let Some(own) = self.own.get_mut(output).filter(|own| own.generation == generation) {
            own.picture = picture.map(Arc::new);
        }
    }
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
            show(general.wallpaper.clone(), self.redraw_when_loaded());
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

    fn load_slide(&self, step: u64) {
        let Some((folder, _)) = self.session.wallpapers.slide.as_ref() else {
            return;
        };
        let (folder, fallback) = (folder.clone(), self.session.config.general.wallpaper.clone());
        let sender = self.redraw_when_loaded();
        let work = move || show(slide(pictures_in(&folder), step).or(fallback), sender);
        if let Err(err) = std::thread::Builder::new().name("glide-slideshow".into()).spawn(work) {
            tracing::warn!(%err, "could not start the next wallpaper");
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
        let Some(generation) = self.session.wallpapers.expect(&name, FileStamp::of(&path)) else {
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
            let _ = sender.send(read(&path));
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
        let first = wallpapers.expect("DP-1", stamp("/nowhere/a.png")).expect("a load");
        assert_eq!(wallpapers.expect("DP-1", stamp("/nowhere/a.png")), None, "the same file is not read twice");
        assert!(wallpapers.on("DP-1").own.is_none());
        let second = wallpapers.expect("DP-1", stamp("/nowhere/b.png")).expect("a load");
        wallpapers.loaded("DP-1", first, Pixmap::new(1, 1));
        assert!(wallpapers.on("DP-1").own.is_none(), "a late picture loses to a newer choice");
        wallpapers.loaded("DP-1", second, Pixmap::new(1, 1));
        assert_eq!(wallpapers.on("DP-1").generation, second);
        assert!(wallpapers.on("eDP-1").own.is_none());
    }
}
