use std::path::{Path, PathBuf};

const HORIZON_DEGREES: f64 = -0.833;
const DAY: f64 = 24.0 * 60.0;

fn angle(text: &str) -> Option<f64> {
    let (sign, digits) = match text.split_at_checked(1)? {
        ("+", digits) => (1.0, digits),
        ("-", digits) => (-1.0, digits),
        _ => return None,
    };
    if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let degrees_len = match digits.len() {
        4 | 6 => 2,
        5 | 7 => 3,
        _ => return None,
    };
    let part = |range: std::ops::Range<usize>| digits.get(range).and_then(|part| part.parse::<f64>().ok());
    let minutes = part(degrees_len..degrees_len + 2)?;
    let seconds = part(degrees_len + 2..degrees_len + 4).unwrap_or(0.0);
    Some(sign * (part(0..degrees_len)? + minutes / 60.0 + seconds / 3600.0))
}

#[must_use]
pub fn coordinates(table: &str, zone: &str) -> Option<(f64, f64)> {
    let place = table.lines().filter(|line| !line.starts_with('#')).find_map(|line| {
        let mut fields = line.split('\t').skip(1);
        let place = fields.next()?;
        (fields.next()? == zone).then_some(place)
    })?;
    let split = place.char_indices().skip(1).find(|(_, c)| matches!(c, '+' | '-'))?.0;
    Some((angle(&place[..split])?, angle(&place[split..])?))
}

fn zone_name() -> Option<String> {
    let zone = std::env::var("TZ").ok().map(|zone| zone.trim_start_matches(':').to_string());
    if let Some(zone) = zone.filter(|zone| zone.contains('/') && !zone.starts_with('/')) {
        return Some(zone);
    }
    let link = std::fs::read_link("/etc/localtime").ok()?;
    link.to_str()?.split_once("zoneinfo/").map(|(_, zone)| zone.to_string())
}

fn located() -> Option<(f64, f64)> {
    let root = std::env::var_os("TZDIR").map_or_else(|| PathBuf::from("/usr/share/zoneinfo"), PathBuf::from);
    let zone = zone_name()?;
    ["zone.tab", "zone1970.tab"].iter().find_map(|table| {
        let table = std::fs::read_to_string(Path::new(&root).join(table)).ok()?;
        coordinates(&table, &zone)
    })
}

#[must_use]
pub fn night_at((latitude, longitude): (f64, f64), day_of_year: u16, offset_minutes: i32) -> Option<(u16, u16)> {
    let year = std::f64::consts::TAU / 365.0 * (f64::from(day_of_year) + 0.5);
    let equation = 229.18
        * (0.000_075 + 0.001_868 * year.cos()
            - 0.032_077 * year.sin()
            - 0.014_615 * (2.0 * year).cos()
            - 0.040_849 * (2.0 * year).sin());
    let declination = 0.006_918 - 0.399_912 * year.cos() + 0.070_257 * year.sin() - 0.006_758 * (2.0 * year).cos()
        + 0.000_907 * (2.0 * year).sin()
        - 0.002_697 * (3.0 * year).cos()
        + 0.001_48 * (3.0 * year).sin();
    let latitude = latitude.to_radians();
    let hour = (HORIZON_DEGREES.to_radians().sin() - latitude.sin() * declination.sin())
        / (latitude.cos() * declination.cos());
    if !(-1.0..=1.0).contains(&hour) {
        return None;
    }
    let half_day = 4.0 * hour.acos().to_degrees();
    let noon = DAY / 2.0 - 4.0 * longitude - equation + f64::from(offset_minutes);
    let minute = |at: f64| at.round().rem_euclid(DAY) as u16;
    Some((minute(noon + half_day), minute(noon - half_day)))
}

fn today() -> Option<(u16, i32)> {
    // SAFETY: `time` accepts a null pointer and then only returns the value.
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    // SAFETY: `tm` is a plain C struct of integers and a pointer for which all-zero bytes is a valid value.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers address locals that outlive the call.
    let filled = unsafe { libc::localtime_r(&raw const now, &raw mut tm) };
    if filled.is_null() {
        return None;
    }
    Some((u16::try_from(tm.tm_yday).ok()?, i32::try_from(tm.tm_gmtoff / 60).ok()?))
}

#[derive(Debug, Default)]
pub struct Sun {
    day: Option<(u16, i32)>,
    night: Option<(u16, u16)>,
}

impl Sun {
    pub fn night(&mut self) -> Option<(u16, u16)> {
        let today = today()?;
        if self.day != Some(today) {
            self.day = Some(today);
            self.night = located().and_then(|place| night_at(place, today.0, today.1));
        }
        self.night
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "# note\nUA\t+5026+03031\tEurope/Kyiv\tmost of Ukraine\nAR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\nAQ\t-690022+0393524\tAntarctica/Syowa\n";

    #[test]
    fn a_zone_has_the_coordinates_of_its_city() {
        let (latitude, longitude) = coordinates(TABLE, "Europe/Kyiv").expect("kyiv");
        assert!((latitude - 50.433).abs() < 0.01 && (longitude - 30.517).abs() < 0.01);
        let (latitude, longitude) = coordinates(TABLE, "Antarctica/Syowa").expect("syowa");
        assert!((latitude + 69.006).abs() < 0.01 && (longitude - 39.59).abs() < 0.01);
        assert_eq!(coordinates(TABLE, "Europe/Nowhere"), None);
    }

    #[test]
    fn kyiv_nights_follow_the_season() {
        let kyiv = (50.433, 30.517);
        let near = |got: u16, hour: u16, minute: u16| got.abs_diff(hour * 60 + minute) <= 4;
        let (set, rise) = night_at(kyiv, 354, 120).expect("december");
        assert!(near(set, 15, 56) && near(rise, 7, 56), "{set} {rise}");
        let (set, rise) = night_at(kyiv, 171, 180).expect("june");
        assert!(near(set, 21, 13) && near(rise, 4, 46), "{set} {rise}");
    }

    #[test]
    fn a_polar_day_has_no_sunset() {
        assert_eq!(night_at((78.2, 15.6), 171, 120), None);
    }
}
