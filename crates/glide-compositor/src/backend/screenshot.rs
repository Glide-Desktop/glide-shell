use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use smithay::{
    backend::allocator::Fourcc,
    backend::renderer::{
        Bind, ExportMem, Offscreen,
        damage::OutputDamageTracker,
        gles::{GlesRenderer, GlesTarget, GlesTexture},
    },
    utils::{Buffer, Rectangle, Transform},
};

use super::tty::GlideRenderElements;

pub struct Saved {
    pub path: Option<PathBuf>,
    pub png: Vec<u8>,
    pub preview: Option<Vec<u8>>,
    pub image: Option<Arc<glide_shell::image::Image>>,
}

pub fn save(mut pixels: Vec<u8>, width: i32, height: i32) -> anyhow::Result<Saved> {
    let img = glide_shell::image::Image::from_bgra(width.max(0) as u32, height.max(0) as u32, pixels.clone());
    bgra_to_rgba_in_place(&mut pixels);
    let (width, height) = (u32::try_from(width)?, u32::try_from(height)?);
    let mut saved = save_rgba(&pixels, width, height, true)?;
    saved.image = img.map(Arc::new);
    Ok(saved)
}

pub fn save_rgba(rgba: &[u8], width: u32, height: u32, write: bool) -> anyhow::Result<Saved> {
    let png = glide_shell::image::encode_png(width, height, rgba).context("failed to encode the screenshot")?;
    let preview = glide_paint::render_rgba_rounded(rgba, width, height, 96, 8.0);
    if !write {
        return Ok(Saved { path: None, png, preview, image: None });
    }
    let path = screenshot_path().context("failed to determine where to save the screenshot")?;
    std::fs::write(&path, &png).with_context(|| format!("failed to write the screenshot to {}", path.display()))?;
    Ok(Saved { path: Some(path), png, preview, image: None })
}

struct Kept {
    tracker: OutputDamageTracker,
    texture: GlesTexture,
    size: (i32, i32),
    scale: f64,
}

#[derive(Default)]
pub struct Capture {
    kept: Option<Kept>,
}

impl Capture {
    pub(super) fn changed_pixels<E>(
        &mut self, renderer: &mut GlesRenderer, elements: &[E], size: (i32, i32), scale: f64, clear: [f32; 4],
        format: Fourcc,
    ) -> anyhow::Result<Option<Vec<u8>>>
    where
        E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
    {
        let kept = self.kept.take().filter(|kept| (kept.size, kept.scale) == (size, scale));
        let age = usize::from(kept.is_some());
        let mut kept = match kept {
            Some(kept) => kept,
            None => Kept {
                tracker: OutputDamageTracker::new(size, scale, Transform::Normal),
                texture: offscreen(renderer, size)?,
                size,
                scale,
            },
        };
        let mut target = renderer.bind(&mut kept.texture).context("failed to bind the offscreen capture buffer")?;
        let changed = kept
            .tracker
            .render_output(renderer, &mut target, age, elements, clear)
            .map_err(|err| anyhow!("failed to render the frame: {err:?}"))?
            .damage
            .is_some();
        let pixels = if changed { Some(read_back(renderer, &target, size, format)?) } else { None };
        drop(target);
        self.kept = Some(kept);
        Ok(pixels)
    }

    pub(super) fn changed_image<E>(
        &mut self, renderer: &mut GlesRenderer, elements: &[E], size: (i32, i32), scale: f64, clear: [f32; 4],
    ) -> Option<glide_shell::image::Image>
    where
        E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
    {
        match self.changed_pixels(renderer, elements, size, scale, clear, Fourcc::Abgr8888) {
            Ok(data) => Some(glide_shell::image::Image {
                width: u32::try_from(size.0).ok()?,
                height: u32::try_from(size.1).ok()?,
                data: data?,
            }),
            Err(err) => {
                tracing::error!(?err, "failed to capture a shared or recorded frame");
                None
            }
        }
    }
}

fn offscreen(renderer: &mut GlesRenderer, (width, height): (i32, i32)) -> anyhow::Result<GlesTexture> {
    if width <= 0 || height <= 0 {
        return Err(anyhow!("output has no usable size ({width}x{height}), nothing to capture"));
    }
    renderer
        .create_buffer(Fourcc::Abgr8888, (width, height).into())
        .context("failed to allocate an offscreen capture buffer")
}

fn read_back(
    renderer: &mut GlesRenderer, target: &GlesTarget<'_>, size: (i32, i32), format: Fourcc,
) -> anyhow::Result<Vec<u8>> {
    let other = if format == Fourcc::Argb8888 { Fourcc::Abgr8888 } else { Fourcc::Argb8888 };
    let region = Rectangle::<i32, Buffer>::from_size(size.into());
    let (mapping, swizzle) = match renderer.copy_framebuffer(target, region, format) {
        Ok(mapping) => (mapping, false),
        Err(err) => {
            tracing::debug!(?err, ?format, ?other, "the driver refused a readback format, reading the other one");
            let mapping = renderer
                .copy_framebuffer(target, region, other)
                .context("failed to read back the offscreen capture buffer")?;
            (mapping, true)
        }
    };
    let data = renderer.map_texture(&mapping).context("failed to map the offscreen capture buffer")?;
    let mut pixels = data.to_vec();
    if swizzle {
        bgra_to_rgba_in_place(&mut pixels);
    }
    Ok(pixels)
}

pub(super) fn capture_frame(
    renderer: &mut GlesRenderer, elements: &[GlideRenderElements], size: (i32, i32), scale: f64, transform: Transform,
) -> anyhow::Result<Vec<u8>> {
    capture_elements(renderer, elements, size, scale, transform, [0.0, 0.0, 0.0, 1.0])
}

pub(super) fn capture_elements<E>(
    renderer: &mut GlesRenderer, elements: &[E], size: (i32, i32), scale: f64, transform: Transform, clear: [f32; 4],
) -> anyhow::Result<Vec<u8>>
where
    E: smithay::backend::renderer::element::RenderElement<GlesRenderer>,
{
    let mut texture = offscreen(renderer, size)?;
    let mut target = renderer.bind(&mut texture).context("failed to bind the offscreen capture buffer")?;

    let mut tracker = OutputDamageTracker::new(size, scale, transform);
    tracker
        .render_output(renderer, &mut target, 0, elements, clear)
        .map_err(|err| anyhow!("failed to render the frame: {err:?}"))?;

    read_back(renderer, &target, size, Fourcc::Argb8888)
}

#[must_use]
pub fn upright_size(mode: (i32, i32), transform: Transform) -> (i32, i32) {
    let size = transform.transform_size(smithay::utils::Size::<i32, Buffer>::from(mode));
    (size.w, size.h)
}

fn bgra_to_rgba_in_place(pixels: &mut [u8]) {
    for pixel in pixels.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
}

fn pick_screenshot_dir(home: &Path, pictures_override: Option<&Path>) -> PathBuf {
    let pictures = pictures_override.map_or_else(|| home.join("Pictures"), Path::to_path_buf);
    if !pictures.is_dir()
        && let Err(err) = std::fs::create_dir_all(&pictures)
    {
        tracing::warn!(?err, dir = %pictures.display(), "could not create the pictures folder, saving into home");
    }
    if pictures.is_dir() { pictures } else { home.to_path_buf() }
}

fn parse_user_dirs_pictures(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("XDG_PICTURES_DIR=").map(|value| value.trim().trim_matches('"')))?;
    if let Some(rest) = value.strip_prefix("$HOME") {
        let rest = rest.trim_start_matches('/');
        return Some(if rest.is_empty() { home.to_path_buf() } else { home.join(rest) });
    }
    value.starts_with('/').then(|| PathBuf::from(value))
}

fn screenshot_dir() -> anyhow::Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| anyhow!("HOME is not set"))?;
    let pictures_override = std::env::var_os("XDG_PICTURES_DIR").map(PathBuf::from).or_else(|| {
        let user_dirs = glide_config::xdg_path("", "user-dirs.dirs")?;
        parse_user_dirs_pictures(&std::fs::read_to_string(user_dirs).ok()?, &home)
    });
    Ok(pick_screenshot_dir(&home, pictures_override.as_deref()))
}

fn screenshot_path() -> anyhow::Result<PathBuf> {
    let dir = screenshot_dir()?;
    let timestamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    Ok(dir.join(format!("glide-screenshot-{timestamp}.png")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn localised_pictures_dir_is_read_from_user_dirs() {
        let home = Path::new("/home/u");
        let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Стільниця\"\nXDG_PICTURES_DIR=\"$HOME/Зображення\"\n";
        assert_eq!(parse_user_dirs_pictures(text, home), Some(PathBuf::from("/home/u/Зображення")));
        assert_eq!(
            parse_user_dirs_pictures("XDG_PICTURES_DIR=\"/data/pics\"", home),
            Some(PathBuf::from("/data/pics"))
        );
        assert_eq!(parse_user_dirs_pictures("XDG_PICTURES_DIR=\"$HOME/\"", home), Some(PathBuf::from("/home/u")));
        assert_eq!(parse_user_dirs_pictures("XDG_MUSIC_DIR=\"$HOME/M\"", home), None);
    }

    fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("glide-screenshot-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn argb8888_readback_is_swizzled_to_png_rgba_order() {
        let mut pixels = vec![10, 20, 30, 40, 1, 2, 3, 4];
        bgra_to_rgba_in_place(&mut pixels);
        assert_eq!(pixels, vec![30, 20, 10, 40, 3, 2, 1, 4]);
    }

    #[test]
    fn prefers_an_existing_pictures_override_over_home() {
        let home = test_dir("override-exists");
        let pictures = home.join("Pics");
        std::fs::create_dir_all(&pictures).unwrap();
        assert_eq!(pick_screenshot_dir(&home, Some(&pictures)), pictures, "an existing override must win");
    }

    #[test]
    fn falls_back_to_home_pictures_when_no_override_is_given() {
        let home = test_dir("default-pictures");
        let pictures = home.join("Pictures");
        std::fs::create_dir_all(&pictures).unwrap();
        assert_eq!(pick_screenshot_dir(&home, None), pictures);
    }

    #[test]
    fn a_missing_pictures_dir_is_created_before_home_is_used() {
        let home = test_dir("no-pictures-anywhere");
        assert_eq!(pick_screenshot_dir(&home, None), home.join("Pictures"));
        assert!(home.join("Pictures").is_dir());
        let localised = home.join("Зображення");
        assert_eq!(pick_screenshot_dir(&home, Some(&localised)), localised);
        assert!(localised.is_dir());
    }

    #[test]
    fn falls_back_to_home_when_the_pictures_dir_cannot_be_created() {
        let home = test_dir("pictures-blocked");
        let blocker = home.join("file");
        std::fs::write(&blocker, b"").unwrap();
        assert_eq!(pick_screenshot_dir(&home, Some(&blocker.join("Pictures"))), home);
    }

    #[test]
    fn a_rotated_output_is_captured_in_its_upright_size() {
        assert_eq!(upright_size((1920, 1080), Transform::Normal), (1920, 1080));
        assert_eq!(upright_size((1920, 1080), Transform::_90), (1080, 1920));
        assert_eq!(upright_size((1920, 1080), Transform::Flipped270), (1080, 1920));
        assert_eq!(upright_size((1920, 1080), Transform::_180), (1920, 1080));
    }
}
