use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime},
};

const RATES_URL: &str = "https://bank.gov.ua/NBUStatService/v1/statdirectory/exchange?json";
const RATES_MAX_BYTES: u64 = 1024 * 1024;
const RATES_FRESH: Duration = Duration::from_hours(12);
const RETRY_AFTER: Duration = Duration::from_mins(1);
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const SEPARATORS: [&str; 8] = ["to", "in", "into", "as", "в", "у", "до", "="];
const ENDING: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Length,
    Mass,
    Volume,
    Area,
    Speed,
    Time,
    Data,
    Energy,
    Power,
    Pressure,
}

struct Unit {
    kind: Kind,
    factor: f64,
    symbol: &'static str,
    names: &'static [&'static str],
}

const fn unit(kind: Kind, factor: f64, symbol: &'static str, names: &'static [&'static str]) -> Unit {
    Unit { kind, factor, symbol, names }
}

const UNITS: &[Unit] = &[
    unit(Kind::Length, 1e-6, "µm", &["um", "мкм", "micrometer*", "micrometre*", "micron*", "мікрон*", "мікрометр*"]),
    unit(Kind::Length, 1e-3, "mm", &["мм", "millimeter*", "millimetre*", "міліметр*"]),
    unit(Kind::Length, 1e-2, "cm", &["см", "centimeter*", "centimetre*", "сантиметр*"]),
    unit(Kind::Length, 1.0, "m", &["м", "meter*", "metre*", "метр*"]),
    unit(Kind::Length, 1e3, "km", &["км", "kilometer*", "kilometre*", "кілометр*"]),
    unit(Kind::Length, 0.0254, "in", &["\"", "inch*", "дюйм*"]),
    unit(Kind::Length, 0.3048, "ft", &["'", "foot", "feet", "фут*"]),
    unit(Kind::Length, 0.9144, "yd", &["yard*", "ярд*"]),
    unit(Kind::Length, 1609.344, "mi", &["mile*", "мил*"]),
    unit(Kind::Length, 1852.0, "nmi", &["nautical mile*", "морськ* мил*"]),
    unit(Kind::Mass, 1e-6, "mg", &["мг", "milligram*", "міліграм*"]),
    unit(Kind::Mass, 1e-3, "g", &["г", "gram*", "грам*"]),
    unit(Kind::Mass, 1.0, "kg", &["кг", "kilo", "kilos", "kilogram*", "кілограм*", "кіло"]),
    unit(Kind::Mass, 1e3, "t", &["т", "ton", "tons", "tonne*", "тонн*"]),
    unit(Kind::Mass, 0.028_349_523_125, "oz", &["ounce*", "унці*"]),
    unit(Kind::Mass, 0.453_592_37, "lb", &["lbs", "pound*", "фунт*"]),
    unit(Kind::Mass, 6.350_293_18, "st", &["stone*", "стоун*"]),
    unit(Kind::Volume, 1e-3, "ml", &["мл", "milliliter*", "millilitre*", "мілілітр*"]),
    unit(Kind::Volume, 1.0, "l", &["л", "liter*", "litre*", "літр*"]),
    unit(Kind::Volume, 1e3, "m³", &["m3", "м3", "м³", "cubic meter*", "cubic metre*", "кубічн* метр*", "куб*"]),
    unit(Kind::Volume, 3.785_411_784, "gal", &["gallon*", "галон*"]),
    unit(Kind::Volume, 0.473_176_473, "pt", &["pint*", "пінт*"]),
    unit(Kind::Volume, 0.236_588_236_5, "cup", &["cups"]),
    unit(Kind::Volume, 0.029_573_529_562_5, "fl oz", &["fluid ounce*"]),
    unit(Kind::Volume, 0.014_786_764_781_25, "tbsp", &["tablespoon*"]),
    unit(Kind::Volume, 0.004_928_921_593_75, "tsp", &["teaspoon*"]),
    unit(Kind::Area, 1e-4, "cm²", &["cm2", "см2", "см²"]),
    unit(
        Kind::Area,
        1.0,
        "m²",
        &["m2", "sq m", "м2", "м²", "кв м", "square meter*", "square metre*", "квадратн* метр*"],
    ),
    unit(Kind::Area, 1e6, "km²", &["km2", "sq km", "км2", "км²", "кв км", "square kilomet*", "квадратн* кілометр*"]),
    unit(Kind::Area, 100.0, "a", &["ар", "сот*"]),
    unit(Kind::Area, 1e4, "ha", &["га", "hectare*", "гектар*"]),
    unit(Kind::Area, 4_046.856_422_4, "ac", &["acre*", "акр*"]),
    unit(Kind::Area, 0.092_903_04, "ft²", &["ft2", "sq ft", "square foot", "square feet", "квадратн* фут*"]),
    unit(Kind::Speed, 1.0, "m/s", &["mps", "м/с", "метр* на секунд*", "meters per second"]),
    unit(Kind::Speed, 1.0 / 3.6, "km/h", &["kmh", "kph", "км/г", "км/год", "kilometers per hour"]),
    unit(Kind::Speed, 0.447_04, "mph", &["mi/h", "miles per hour", "мил* на годин*"]),
    unit(Kind::Speed, 1852.0 / 3600.0, "kn", &["knot*", "вузл*", "вузол"]),
    unit(Kind::Time, 1e-3, "ms", &["мс", "millisecond*", "мілісекунд*"]),
    unit(Kind::Time, 1.0, "s", &["с", "sec", "сек", "second*", "секунд*"]),
    unit(Kind::Time, 60.0, "min", &["хв", "minute*", "хвилин*"]),
    unit(Kind::Time, 3600.0, "h", &["год", "hr", "hrs", "hour*", "годин*"]),
    unit(Kind::Time, 86_400.0, "d", &["day*", "день", "дн*", "діб", "доб*"]),
    unit(Kind::Time, 604_800.0, "wk", &["week*", "тиж*"]),
    unit(Kind::Time, 31_557_600.0, "yr", &["year*", "рік", "рок*"]),
    unit(Kind::Data, 0.125, "bit", &["bits", "біт*"]),
    unit(Kind::Data, 1.0, "B", &["b", "byte*", "байт*"]),
    unit(Kind::Data, 1e3, "KB", &["кб", "kilobyte*", "кілобайт*"]),
    unit(Kind::Data, 1e6, "MB", &["мб", "megabyte*", "мегабайт*"]),
    unit(Kind::Data, 1e9, "GB", &["гб", "gigabyte*", "гігабайт*"]),
    unit(Kind::Data, 1e12, "TB", &["тб", "terabyte*", "терабайт*"]),
    unit(Kind::Data, 1024.0, "KiB", &["kibibyte*"]),
    unit(Kind::Data, 1_048_576.0, "MiB", &["mebibyte*"]),
    unit(Kind::Data, 1_073_741_824.0, "GiB", &["gibibyte*"]),
    unit(Kind::Data, 1_099_511_627_776.0, "TiB", &["tebibyte*"]),
    unit(Kind::Energy, 1.0, "J", &["дж", "joule*", "джоул*"]),
    unit(Kind::Energy, 1e3, "kJ", &["кдж", "kilojoule*", "кілоджоул*"]),
    unit(Kind::Energy, 4.184, "cal", &["кал", "calori*", "калорі*"]),
    unit(Kind::Energy, 4184.0, "kcal", &["ккал", "kilocalori*", "кілокалорі*"]),
    unit(Kind::Energy, 3.6e6, "kWh", &["квт·год", "квтг", "кіловат-годин*"]),
    unit(Kind::Power, 1.0, "W", &["вт", "watt*", "ват", "ватт*", "ват*"]),
    unit(Kind::Power, 1e3, "kW", &["квт", "kilowatt*", "кіловат*"]),
    unit(Kind::Power, 735.498_75, "hp", &["кс", "к.с.", "horsepower", "кінськ* сил*"]),
    unit(Kind::Pressure, 1.0, "Pa", &["па", "pascal*", "паскал*"]),
    unit(Kind::Pressure, 1e3, "kPa", &["кпа", "kilopascal*", "кілопаскал*"]),
    unit(Kind::Pressure, 1e5, "bar", &["bars", "бар*"]),
    unit(Kind::Pressure, 101_325.0, "atm", &["атм", "atmosphere*", "атмосфер*"]),
    unit(Kind::Pressure, 6_894.757_293_168, "psi", &[]),
    unit(Kind::Pressure, 133.322_387_415, "mmHg", &["мм рт ст", "мм рт. ст."]),
];

struct Degrees {
    symbol: &'static str,
    names: &'static [&'static str],
    zero: f64,
    size: f64,
}

const DEGREES: [Degrees; 3] = [
    Degrees {
        symbol: "°C", names: &["c", "с", "celsius", "цельсі*", "градус* цельсі*"], zero: 273.15, size: 1.0
    },
    Degrees {
        symbol: "°F",
        names: &["f", "ф", "fahrenheit", "фаренгейт*", "градус* фаренгейт*"],
        zero: 459.67 * 5.0 / 9.0,
        size: 5.0 / 9.0,
    },
    Degrees { symbol: "K", names: &["k", "к", "kelvin*", "кельвін*"], zero: 0.0, size: 1.0 },
];

const MONEY: [(&str, &[&str]); 7] = [
    ("UAH", &["₴", "грн", "гривн*", "гривень", "hryvnia*"]),
    ("USD", &["$", "dollar*", "buck*", "долар*"]),
    ("EUR", &["€", "euro*", "євро"]),
    ("GBP", &["£", "pound*", "фунт*"]),
    ("PLN", &["zł", "zloty*", "злот*"]),
    ("JPY", &["¥", "yen", "єн*", "ієн*"]),
    ("CHF", &["franc*", "франк*"]),
];

fn word_fits(word: &str, pattern: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(stem) => word.strip_prefix(stem).is_some_and(|ending| ending.chars().count() <= ENDING),
        None => word == pattern,
    }
}

fn fits(text: &str, pattern: &str) -> bool {
    let (words, patterns) = (text.split(' '), pattern.split(' '));
    words.clone().count() == patterns.clone().count()
        && words.zip(patterns).all(|(word, pattern)| word_fits(word, pattern))
}

fn named(text: &str, symbol: &str, names: &[&str]) -> bool {
    text == symbol.to_lowercase() || names.iter().any(|name| fits(text, name))
}

fn units(from: &str, to: &str) -> Option<(f64, &'static str)> {
    UNITS.iter().filter(|unit| named(from, unit.symbol, unit.names)).find_map(|source| {
        let target = UNITS.iter().find(|unit| unit.kind == source.kind && named(to, unit.symbol, unit.names))?;
        Some((source.factor / target.factor, target.symbol))
    })
}

fn degrees(text: &str) -> Option<&'static Degrees> {
    let text = text.trim_start_matches('°').trim();
    DEGREES.iter().find(|degrees| named(text, degrees.symbol, degrees.names))
}

fn currency(text: &str) -> Option<String> {
    let known = MONEY.iter().find(|(code, names)| named(text, code, names)).map(|(code, _)| (*code).to_string());
    let code = || text.len() == 3 && text.bytes().all(|byte| byte.is_ascii_lowercase());
    known.or_else(|| code().then(|| text.to_uppercase()))
}

fn round(value: f64) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    let digits = (6 - value.abs().log10().ceil() as i32).clamp(0, 12);
    let scale = 10_f64.powi(digits);
    (value * scale).round() / scale
}

fn amount(query: &str) -> Option<(f64, &str)> {
    let sign = query.chars().next().filter(|first| "$€£₴¥".contains(*first));
    let rest = &query[sign.map_or(0, char::len_utf8)..];
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || c.is_whitespace() || ".,+-*/()%".contains(c)))
        .unwrap_or(rest.len());
    let value = super::calc::value(&rest[..end])?;
    Some((value, if sign.is_some() { query } else { &rest[end..] }))
}

fn sides(query: &str) -> Option<(f64, Vec<(String, String)>)> {
    let query = query.trim().to_lowercase().replace(['→', '='], " = ");
    let (value, rest) = amount(&query)?;
    let sign = rest.chars().next().filter(|first| "$€£₴¥".contains(*first)).filter(|_| rest.len() == query.len());
    let mut words: Vec<&str> = rest.split_whitespace().collect();
    let mut buffer = [0; 4];
    if let Some(sign) = sign {
        let first = words.iter().position(|word| SEPARATORS.contains(word))?;
        words.splice(..first, [&*sign.encode_utf8(&mut buffer)]);
    }
    let last = words.len().checked_sub(1)?;
    let pairs = (1..last)
        .filter(|&at| SEPARATORS.contains(&words[at]))
        .map(|at| (words[..at].join(" "), words[at + 1..].join(" ")))
        .collect();
    Some((value, pairs))
}

fn converted(query: &str, rate: &dyn Fn(&str) -> Option<f64>) -> Option<String> {
    let (value, pairs) = sides(query)?;
    let comma = query.contains(',') && !query.contains('.');
    let shown = |value: f64, symbol: &str| format!("{} {symbol}", super::calc::format_number(round(value), comma));
    pairs.iter().find_map(|(from, to)| {
        if let (Some(from), Some(to)) = (degrees(from), degrees(to)) {
            let kelvin = value * from.size + from.zero;
            return (kelvin >= 0.0).then(|| shown((kelvin - to.zero) / to.size, to.symbol));
        }
        if let Some((factor, symbol)) = units(from, to) {
            return Some(shown(value * factor, symbol));
        }
        let (from, to) = (currency(from)?, currency(to)?);
        let exchanged = value * rate(&from)? / rate(&to)?;
        let cents = (exchanged * 100.0).round() / 100.0;
        Some(if cents.abs() >= 1.0 {
            format!("{} {to}", super::calc::format_number(cents, comma))
        } else {
            shown(exchanged, &to)
        })
    })
}

#[must_use]
pub fn conversion(query: &str) -> Option<String> {
    converted(query, &rate)
}

type Changed = Box<dyn Fn() + Send + Sync>;

static CHANGED: OnceLock<Changed> = OnceLock::new();
static RATES: Mutex<Rates> = Mutex::new(Rates { table: None, read: None, asked: None });

struct Rates {
    table: Option<HashMap<String, f64>>,
    read: Option<SystemTime>,
    asked: Option<Instant>,
}

pub fn on_new_rates(changed: impl Fn() + Send + Sync + 'static) {
    let _ = CHANGED.set(Box::new(changed));
}

fn rate(code: &str) -> Option<f64> {
    let changed = CHANGED.get()?;
    let path = glide_config::cache_home()?.join("glide/exchange-rates.json");
    let mut rates = RATES.lock().unwrap_or_else(PoisonError::into_inner);
    if rates.table.is_none() {
        rates.read = std::fs::metadata(&path).and_then(|meta| meta.modified()).ok();
        rates.table = std::fs::read_to_string(&path).ok().and_then(|text| parse_rates(&text));
    }
    let fresh = rates.table.is_some() && rates.read.is_some_and(|at| at.elapsed().is_ok_and(|age| age < RATES_FRESH));
    if !fresh && rates.asked.is_none_or(|at| at.elapsed() >= RETRY_AFTER) {
        rates.asked = Some(Instant::now());
        let spawned = std::thread::Builder::new().name("glide-rates".into()).spawn(move || refresh(&path, changed));
        if let Err(err) = spawned {
            tracing::warn!(%err, "could not start the exchange rate download");
        }
    }
    rates.table.as_ref()?.get(code).copied()
}

fn refresh(path: &Path, changed: &Changed) {
    let table = match download() {
        Ok(text) => parse_rates(&text).inspect(|_| {
            let written = std::fs::create_dir_all(path.parent().unwrap_or(&PathBuf::new()))
                .and_then(|()| glide_config::write_atomic(path, text.as_bytes(), 0o644));
            if let Err(err) = written {
                tracing::warn!(%err, "could not keep the exchange rates");
            }
        }),
        Err(err) => {
            tracing::warn!(%err, "could not download the exchange rates");
            return;
        }
    };
    if table.is_none() {
        tracing::warn!("the exchange rates could not be read");
        return;
    }
    let mut rates = RATES.lock().unwrap_or_else(PoisonError::into_inner);
    rates.table = table;
    rates.read = Some(SystemTime::now());
    drop(rates);
    changed();
}

fn download() -> Result<String, ureq::Error> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(FETCH_TIMEOUT))
        .user_agent(concat!("glide/", env!("CARGO_PKG_VERSION")))
        .build()
        .into();
    agent.get(RATES_URL).call()?.body_mut().with_config().limit(RATES_MAX_BYTES).read_to_string()
}

fn parse_rates(text: &str) -> Option<HashMap<String, f64>> {
    let rows: Vec<serde_json::Value> = serde_json::from_str(text).ok()?;
    let mut table: HashMap<String, f64> = rows
        .iter()
        .filter_map(|row| Some((row.get("cc")?.as_str()?.to_string(), row.get("rate")?.as_f64()?)))
        .filter(|(_, rate)| rate.is_finite() && *rate > 0.0)
        .collect();
    if table.is_empty() {
        return None;
    }
    table.insert("UAH".to_string(), 1.0);
    Some(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn convert(query: &str) -> Option<String> {
        let table = parse_rates(
            r#"[{"cc":"USD","rate":40.0},{"cc":"EUR","rate":50},{"cc":"GBP","rate":60},{"cc":"XXX","rate":0}]"#,
        );
        converted(query, &|code| table.as_ref()?.get(code).copied())
    }

    fn gives(query: &str, want: &str) {
        assert_eq!(convert(query).as_deref(), Some(want), "{query}");
    }

    #[test]
    fn units_convert_in_both_languages() {
        gives("10 km to miles", "6.21371 mi");
        gives("10км в милі", "6.21371 mi");
        gives("5 кілометрів у метри", "5000 m");
        gives("10 in to cm", "25.4 cm");
        gives("10 in in cm", "25.4 cm");
        gives("2,5 кг у грами", "2500 g");
        gives("100 km/h = m/s", "27.7778 m/s");
        gives("3 square meters to sq ft", "32.2917 ft²");
        gives("(2+3)*2 год у хвилини", "600 min");
        gives("1 GiB to MB", "1073.74 MB");
        gives("0.000001 km to mm", "1 mm");
    }

    #[test]
    fn temperatures_have_their_own_zero() {
        gives("100 C to F", "212 °F");
        gives("-40 °f to °c", "-40 °C");
        gives("0 цельсія в кельвіни", "273.15 K");
        assert_eq!(convert("-300 c to f"), None, "colder than absolute zero");
    }

    #[test]
    fn money_goes_through_the_hryvnia() {
        gives("100 usd to uah", "4000 UAH");
        gives("$100 in eur", "80 EUR");
        gives("100 доларів у гривні", "4000 UAH");
        gives("1 грн в євро", "0.02 EUR");
        assert_eq!(convert("5 usd to xxx"), None, "a zero rate is dropped");
    }

    #[test]
    fn a_pound_is_a_weight_or_money_depending_on_the_other_side() {
        gives("1 pound to kg", "0.453592 kg");
        gives("1 pound to usd", "1.5 USD");
        gives("2 фунти в кілограми", "0.907185 kg");
    }

    #[test]
    fn other_queries_are_left_alone() {
        for query in
            ["", "10 km", "10 km to kg", "firefox to go", "to", "10 to 5", "km to mi", "2+2", "$", "10 in", "$5"]
        {
            assert_eq!(convert(query), None, "{query:?}");
        }
    }

    #[test]
    #[ignore = "asks the National Bank of Ukraine for today's rates"]
    fn todays_rates_are_readable() {
        let table = parse_rates(&download().expect("the rates download")).expect("the rates parse");
        assert!(table["USD"] > 1.0 && table["EUR"] > 1.0);
    }
}
