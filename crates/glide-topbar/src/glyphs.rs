use super::LocalRect;
use crate::raster::Canvas;
use glide_theme::Color;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Glyph {
    Bell,
    Quiet,
    Play,
    Pause,
    Previous,
    Next,
    Collapse,
    Close,
    Moon,
    Back,
    Forward,
    Cup,
    Search,
    SpeakerSilent,
    SpeakerLow,
    SpeakerHigh,
    SpeakerMuted,
    Bluetooth,
    Shield,
    Send,
    Headphones,
    Phone,
    StopRecording,
    ShareScreen,
}

const SPEAKER: &str = "<path d=\"M3 6.6h2.6L9 3.6v10.8L5.6 11.4H3z\"/>";
const NEAR_WAVE: &str = "<path d=\"M11.6 6.8a3.3 3.3 0 010 4.6\"/>";
const FAR_WAVE: &str = "<path d=\"M13.8 4.6a6.4 6.4 0 010 9\"/>";

impl Glyph {
    #[cfg(test)]
    pub(super) const ALL: [Self; 24] = [
        Self::Bell,
        Self::Quiet,
        Self::Play,
        Self::Pause,
        Self::Previous,
        Self::Next,
        Self::Collapse,
        Self::Close,
        Self::Moon,
        Self::Back,
        Self::Forward,
        Self::Cup,
        Self::Search,
        Self::SpeakerSilent,
        Self::SpeakerLow,
        Self::SpeakerHigh,
        Self::SpeakerMuted,
        Self::Bluetooth,
        Self::Shield,
        Self::Send,
        Self::Headphones,
        Self::Phone,
        Self::StopRecording,
        Self::ShareScreen,
    ];

    fn body(self) -> String {
        let fixed = match self {
            Self::Bell => {
                "<path d=\"M8 2.5a4 4 0 00-4 4v3l-1.5 2h11L12 9.5v-3a4 4 0 00-4-4zM6.5 13.5a1.5 1.5 0 003 0\"/>"
            }
            Self::Quiet => {
                "<path d=\"M8 3a3.5 3.5 0 00-3.5 3.5v2.5L3 11h10l-1.5-2V6.5A3.5 3.5 0 008 3z\"/><path d=\"M6.5 13a1.5 1.5 0 003 0\"/>"
            }
            Self::Play => "<path d=\"M4.5 3v10l8-5z\"/>",
            Self::Pause => "<path d=\"M5 3h2v10H5zM9 3h2v10H9z\"/>",
            Self::Previous => "<path d=\"M5 3h1.5v10H5zM12 3v10l-6-5z\"/>",
            Self::Next => "<path d=\"M11 3h-1.5v10H11zM4 3v10l6-5z\"/>",
            Self::Collapse => "<path d=\"M4 10l4-4 4 4\"/>",
            Self::Close => "<path d=\"M4 4l8 8M12 4l-8 8\"/>",
            Self::Moon => "<path d=\"M14.2 10.4A5.8 5.8 0 017.6 3.8a5.8 5.8 0 106.6 6.6z\"/>",
            Self::Back => "<path d=\"M10 4l-4 4 4 4\"/>",
            Self::Forward => "<path d=\"M6 4l4 4-4 4\"/>",
            Self::Cup => {
                "<path d=\"M3 6.2h8.4v3.6a3 3 0 01-3 3H6a3 3 0 01-3-3z\"/><path d=\"M11.6 7.2h1.2a1.6 1.6 0 010 3.2h-1.2\"/><path d=\"M5.4 3.4v1.2M8 2.8v1.8M10.6 3.4v1.2\"/>"
            }
            Self::Search => "<circle cx=\"7\" cy=\"7\" r=\"4.3\"/><path d=\"M10.3 10.3l2.9 2.9\"/>",
            Self::SpeakerSilent => SPEAKER,
            Self::SpeakerLow => return format!("{SPEAKER}{NEAR_WAVE}"),
            Self::SpeakerHigh => return format!("{SPEAKER}{NEAR_WAVE}{FAR_WAVE}"),
            Self::SpeakerMuted => return format!("{SPEAKER}<path d=\"M12.2 6.2l3.4 5.6M15.6 6.2l-3.4 5.6\"/>"),
            Self::Bluetooth => "<path d=\"M5 5.4l6 5.2-3 2.6V2.8l3 2.6-6 5.2\"/>",
            Self::Shield => "<path d=\"M8 2.2l4.8 1.8v3.6c0 3-2 5.2-4.8 6.2-2.8-1-4.8-3.2-4.8-6.2V4z\"/>",
            Self::Send => "<path d=\"M8 13V3.5M4 7.5l4-4 4 4\"/>",
            Self::Headphones => {
                "<path d=\"M2.8 10.5V8a5.2 5.2 0 0110.4 0v2.5\"/><path d=\"M2.8 9.6h2.2v4H3.8a1 1 0 01-1-1zM13.2 9.6H11v4h1.2a1 1 0 001-1z\"/>"
            }
            Self::Phone => {
                "<rect x=\"4\" y=\"1.8\" width=\"8\" height=\"12.4\" rx=\"1.8\"/><path d=\"M6.8 3.8h2.4M6.7 12h2.6\"/>"
            }
            Self::ShareScreen => {
                "<rect x=\"1.8\" y=\"2.5\" width=\"12.4\" height=\"8.8\" rx=\"1.6\"/><path d=\"M5.2 14h5.6M8 9V5M6.2 6.6L8 4.8l1.8 1.8\"/>"
            }
            Self::StopRecording => {
                "<path d=\"M8 1.5A6.5 6.5 0 1 1 7.999 1.5ZM8 3A5 5 0 1 0 8.001 3ZM6.5 5.5h3a1 1 0 0 1 1 1v3a1 1 0 0 1-1 1h-3a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1Z\"/>"
            }
        };
        fixed.to_string()
    }

    const fn view(self) -> u8 {
        match self {
            Self::Moon | Self::SpeakerSilent | Self::SpeakerLow | Self::SpeakerHigh | Self::SpeakerMuted => 18,
            _ => 16,
        }
    }

    const fn stroke(self) -> Option<&'static str> {
        match self {
            Self::Play | Self::Pause | Self::Previous | Self::Next | Self::StopRecording => None,
            Self::Bell => Some("1.6"),
            Self::Quiet => Some("1.3"),
            Self::Collapse | Self::Close | Self::Send => Some("2.2"),
            Self::Back | Self::Forward => Some("1.8"),
            Self::SpeakerSilent | Self::SpeakerLow | Self::SpeakerHigh | Self::SpeakerMuted | Self::Bluetooth => {
                Some("1.4")
            }
            Self::Moon | Self::Cup | Self::Search | Self::Shield | Self::Headphones | Self::ShareScreen => Some("1.5"),
            Self::Phone => Some("1.65"),
        }
    }

    pub(super) fn svg(self) -> String {
        let view = self.view();
        let paint = self.stroke().map_or_else(
            || String::from("fill=\"#000\""),
            |width| {
                format!(
                    "fill=\"none\" stroke=\"#000\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\""
                )
            },
        );
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{view}\" height=\"{view}\" viewBox=\"0 0 {view} {view}\" {paint}>{}</svg>",
            self.body()
        )
    }
}

impl Glyph {
    const fn theme_name(self) -> &'static str {
        match self {
            Self::Bell | Self::Quiet => "notifications",
            Self::Play => "media-playback-start",
            Self::Pause => "media-playback-pause",
            Self::Previous => "media-skip-backward",
            Self::Next => "media-skip-forward",
            Self::Collapse => "pan-up",
            Self::Close => "window-close",
            Self::Moon => "notifications-disabled",
            Self::Back => "pan-start",
            Self::Forward => "pan-end",
            Self::Cup => "caffeine-cup-empty",
            Self::Search => "system-search",
            Self::SpeakerSilent | Self::SpeakerMuted => "audio-volume-muted",
            Self::SpeakerLow => "audio-volume-low",
            Self::SpeakerHigh => "audio-volume-high",
            Self::Bluetooth => "bluetooth",
            Self::Shield => "network-vpn",
            Self::Send => "go-up",
            Self::Headphones => "audio-headphones",
            Self::Phone => "phone",
            Self::StopRecording => "media-playback-stop",
            Self::ShareScreen => "screen-shared",
        }
    }
}

const fn centred(rect: LocalRect, side: i32) -> (i32, i32) {
    (rect.loc.x + (rect.size.w - side) / 2, rect.loc.y + (rect.size.h - side) / 2)
}

pub(super) fn glyph(c: &mut Canvas<'_>, glyph: Glyph, side: i32, rect: LocalRect, colour: Color) {
    if matches!(glyph, Glyph::Phone | Glyph::StopRecording | Glyph::ShareScreen)
        || !themed(c, glyph.theme_name(), side, rect, colour)
    {
        svg_glyph(c, &glyph.svg(), side, rect, colour);
    }
}

pub(super) fn themed(c: &mut Canvas<'_>, name: &str, side: i32, rect: LocalRect, colour: Color) -> bool {
    c.icon(name, side, centred(rect, side), colour)
}

pub(super) fn themed_on_ink(
    c: &mut Canvas<'_>, (name, anchor): (&str, &str), side: i32, rect: LocalRect, colour: Color,
) -> bool {
    let shift = ink_shift(c, anchor, side, colour).unwrap_or(0);
    let lifted = super::local_rect(rect.loc.x, rect.loc.y + shift, rect.size.w, rect.size.h);
    themed(c, name, side, lifted, colour)
}

const INK_ALPHA: u8 = 32;

fn ink_shift(c: &mut Canvas<'_>, name: &str, side: i32, colour: Color) -> Option<i32> {
    let scale = c.scale;
    let px = usize::try_from(side * scale).ok().filter(|px| *px > 0)?;
    let pixels = c.icons.as_deref_mut()?.load_symbolic(name, side * scale, colour)?;
    let (top, bottom) = ink_rows(pixels, px)?;
    let slack = (px - 1 - bottom) as f32 - top as f32;
    Some((slack / 2.0 / scale as f32).round() as i32)
}

fn ink_rows(pixels: &[u8], px: usize) -> Option<(usize, usize)> {
    let mut inked = pixels
        .chunks_exact(px * 4)
        .enumerate()
        .filter(|(_, row)| row.chunks_exact(4).any(|pixel| pixel[3] >= INK_ALPHA))
        .map(|(y, _)| y);
    let top = inked.next()?;
    Some((top, inked.next_back().unwrap_or(top)))
}

pub(super) fn svg_glyph(c: &mut Canvas<'_>, svg: &str, side: i32, rect: LocalRect, colour: Color) {
    let at = centred(rect, side);
    if let Some(pixels) = crate::paint::render_svg_tinted(svg.as_bytes(), side * c.scale, colour) {
        crate::paint::blit_square_over(&mut c.buf, c.w, c.h, &pixels, side, at.0, at.1, c.scale);
    }
}

#[must_use]
pub(super) fn wifi_bars(level: u8) -> String {
    use std::fmt::Write;
    let mut bars = String::new();
    for (index, height) in [3.0_f32, 5.5, 8.0, 11.0].into_iter().enumerate() {
        let x = 0.75 + index as f32 * 4.0;
        let opacity = if usize::from(level) > index { 1.0 } else { 0.26 };
        let _ = write!(
            bars,
            "<rect x=\"{x}\" y=\"{y}\" width=\"2.5\" height=\"{height}\" rx=\"1\" fill-opacity=\"{opacity}\"/>",
            y = 13.5 - height
        );
    }
    format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"16\" height=\"16\" viewBox=\"0 0 16 16\" fill=\"#000\">{bars}</svg>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_glyph_is_valid_svg() {
        for glyph in Glyph::ALL {
            assert!(crate::paint::render_svg(glyph.svg().as_bytes(), 24).is_some(), "{glyph:?}");
        }
        for level in 0..=4 {
            assert!(crate::paint::render_svg(wifi_bars(level).as_bytes(), 24).is_some(), "{level}");
        }
    }

    #[test]
    fn ink_rows_find_the_first_and_last_painted_row() {
        let side = 4;
        let mut pixels = vec![0_u8; side * side * 4];
        pixels[(side + 2) * 4 + 3] = 255;
        pixels[(3 * side + 1) * 4 + 3] = 200;
        pixels[3] = INK_ALPHA - 1;
        assert_eq!(ink_rows(&pixels, side), Some((1, 3)));
        assert_eq!(ink_rows(&vec![0_u8; side * side * 4], side), None);
    }
}
