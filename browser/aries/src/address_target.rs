//! What the address bar does with the text typed into it: turn it into a URL
//! (addresses, search keywords, the default search engine), map `aries://`
//! names to pages, and answer sums, unit and currency conversions.
//!
//! Pure functions (no GPUI) so they are easy to test. `browser.rs` calls them.

use std::{
    collections::HashMap,
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, SystemTime},
};

/// The address to load for `input`: a URL as typed, a search keyword
/// (`yt cats`), a host name, or a search with the default engine.
pub(crate) fn address_target(input: &str) -> Option<url::Url> {
    let input = input.trim();
    if input.is_empty() {
        return None;
    }
    if let Ok(url) = url::Url::parse(input)
        && matches!(url.scheme(), "http" | "https" | "about" | "data" | "file" | "aries")
    {
        return Some(url);
    }
    if let Some(url) = keyword_target(input) {
        return Some(url);
    }
    if !input.contains(char::is_whitespace) {
        let host = input.split('/').next().unwrap_or(input);
        let local = host == "localhost"
            || host.starts_with("localhost:")
            || host.starts_with("127.")
            || host.starts_with("[::1]");
        if (local || host.contains('.'))
            && let Ok(url) = url::Url::parse(&format!(
                "{}://{input}",
                if local { "http" } else { "https" }
            ))
        {
            return Some(url);
        }
    }
    let mut search = url::Url::parse(crate::settings::get().search_engine.search_url()).ok()?;
    search.query_pairs_mut().append_pair("q", input);
    Some(search)
}

// ---------------------------------------------------------------------------
// Search keywords
// ---------------------------------------------------------------------------

/// Built-in keywords. `%s` is replaced by the percent-encoded query.
const KEYWORDS: &[(&str, &str)] = &[
    ("g", "https://www.google.com/search?q=%s"),
    ("ddg", "https://duckduckgo.com/?q=%s"),
    ("b", "https://www.bing.com/search?q=%s"),
    ("yt", "https://www.youtube.com/results?search_query=%s"),
    ("w", "https://en.wikipedia.org/w/index.php?search=%s"),
    ("gh", "https://github.com/search?q=%s"),
    ("so", "https://stackoverflow.com/search?q=%s"),
    ("maps", "https://www.openstreetmap.org/search?query=%s"),
    ("npm", "https://www.npmjs.com/search?q=%s"),
    ("crates", "https://crates.io/search?q=%s"),
];

/// Keywords the person added: `search_keywords.json` in the config folder,
/// `{"kw": "https://example.com/?q=%s"}`. They win over the built-in ones.
fn user_keywords() -> HashMap<String, String> {
    fs::read(crate::settings::config_dir().join("search_keywords.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn percent_encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// `yt cats` -> the YouTube results URL. The keyword must be followed by a
/// query; a lone keyword is an ordinary word.
fn keyword_target(input: &str) -> Option<url::Url> {
    let (keyword, query) = input.split_once(char::is_whitespace)?;
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let keyword = keyword.to_lowercase();
    let template = user_keywords().get(&keyword).cloned().or_else(|| {
        KEYWORDS
            .iter()
            .find(|(name, _)| *name == keyword)
            .map(|(_, url)| (*url).to_owned())
    })?;
    if !template.contains("%s") {
        return None;
    }
    let url = url::Url::parse(&template.replace("%s", &percent_encode(query))).ok()?;
    matches!(url.scheme(), "http" | "https").then_some(url)
}

// ---------------------------------------------------------------------------
// aries:// names
// ---------------------------------------------------------------------------

/// Where an `aries://<name>` address that has no page of its own goes.
/// `None` when the name is served as it is (a name in `internal_pages::PAGES`)
/// or unknown. `Some("newtab")` asks for a new tab page.
pub(crate) fn internal_alias(address: &str) -> Option<String> {
    let rest = address.trim().get(..)?;
    let scheme_end = rest.find("://")?;
    if !rest[..scheme_end].eq_ignore_ascii_case("aries") {
        return None;
    }
    let after = &rest[scheme_end + 3..];
    let host = after.split(['/', '?', '#']).next()?.to_ascii_lowercase();
    if crate::internal_pages::PAGES.contains(&host.as_str()) {
        return None;
    }
    let section = |name: &str| Some(format!("aries://settings/#{name}"));
    match host.as_str() {
        "newtab" | "new-tab" | "start" => Some("newtab".to_owned()),
        "about" => section("about"),
        "shortcuts" | "keyboard" | "keymap" => section("shortcuts"),
        "profiles" | "profile" => section("profiles"),
        "privacy" | "permissions" | "site-data" | "sitedata" | "cookies" => {
            section("privacy")
        }
        "appearance" | "themes" => section("appearance"),
        "search" => section("search"),
        _ => None,
    }
}

/// The viewer address for a PDF link, when the PDF page is installed.
pub(crate) fn pdf_viewer_url(url: &url::Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https" | "file")
        || !crate::internal_pages::PAGES.contains(&"pdf")
        || !url.path().to_ascii_lowercase().ends_with(".pdf")
    {
        return None;
    }
    Some(format!("aries://pdf/#{}", percent_encode(url.as_str())))
}

// ---------------------------------------------------------------------------
// @ scopes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Bookmarks,
    History,
    Tabs,
    Actions,
}

/// `@history rust` -> (History, "rust"). A bare `@` lists the scopes.
pub(crate) fn parse_scope(input: &str) -> Option<(Scope, &str)> {
    let rest = input.trim_start().strip_prefix('@')?;
    let (name, query) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let scope = match name.to_ascii_lowercase().as_str() {
        "bookmarks" | "bookmark" | "b" => Scope::Bookmarks,
        "history" | "h" => Scope::History,
        "tabs" | "tab" | "t" => Scope::Tabs,
        "actions" | "action" | "commands" | "a" => Scope::Actions,
        _ => return None,
    };
    Some((scope, query.trim()))
}

/// Whether every word of `query` occurs in `text` (case-insensitive).
pub(crate) fn matches_words(text: &str, query: &str) -> bool {
    let text = text.to_lowercase();
    query
        .split_whitespace()
        .all(|word| text.contains(&word.to_lowercase()))
}

// ---------------------------------------------------------------------------
// Answers: calculator, units, currency
// ---------------------------------------------------------------------------

/// A computed answer for the suggestion list.
pub(crate) struct Answer {
    /// What the row shows, for example `12 km = 7.45 mi`.
    pub title: String,
    /// The number to put in the bar when the row is chosen.
    pub value: String,
}

pub(crate) fn smart_answer(input: &str) -> Option<Answer> {
    let input = input.trim();
    if input.is_empty() || input.starts_with('@') || input.len() > 120 {
        return None;
    }
    convert(input).or_else(|| calculate(input))
}

fn format_number(value: f64) -> String {
    if !value.is_finite() {
        return "undefined".to_owned();
    }
    if value != 0.0 && (value.abs() >= 1e15 || value.abs() < 1e-6) {
        return format!("{value:e}");
    }
    let text = format!("{value:.8}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() || text == "-" {
        "0".to_owned()
    } else {
        text.to_owned()
    }
}

// --- calculator ------------------------------------------------------------

struct Parser<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
}

impl Parser<'_> {
    fn space(&mut self) {
        while self.chars.peek().is_some_and(|ch| ch.is_whitespace()) {
            self.chars.next();
        }
    }

    fn eat(&mut self, wanted: char) -> bool {
        self.space();
        if self.chars.peek() == Some(&wanted) {
            self.chars.next();
            true
        } else {
            false
        }
    }

    fn expression(&mut self) -> Option<f64> {
        let mut value = self.term()?;
        loop {
            if self.eat('+') {
                value += self.term()?;
            } else if self.eat('-') {
                value -= self.term()?;
            } else {
                return Some(value);
            }
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut value = self.power()?;
        loop {
            if self.eat('*') || self.eat('×') || self.eat('x') {
                value *= self.power()?;
            } else if self.eat('/') || self.eat('÷') {
                value /= self.power()?;
            } else if self.eat('%') {
                // "10 % 3" is the remainder.
                value %= self.power()?;
            } else {
                return Some(value);
            }
        }
    }

    fn power(&mut self) -> Option<f64> {
        let base = self.unary()?;
        if self.eat('^') {
            // Right to left: 2^3^2 = 2^9.
            let exponent = self.power()?;
            return Some(base.powf(exponent));
        }
        Some(base)
    }

    fn unary(&mut self) -> Option<f64> {
        if self.eat('-') {
            return self.unary().map(|v| -v);
        }
        if self.eat('+') {
            return self.unary();
        }
        self.atom()
    }

    fn atom(&mut self) -> Option<f64> {
        self.space();
        let first = *self.chars.peek()?;
        if first == '(' {
            self.chars.next();
            let value = self.expression()?;
            return self.eat(')').then_some(value);
        }
        if first.is_ascii_digit() || first == '.' {
            let mut text = String::new();
            while let Some(&ch) = self.chars.peek() {
                if ch.is_ascii_digit() || ch == '.' {
                    text.push(ch);
                    self.chars.next();
                } else if ch == ',' {
                    // 1,000 style grouping.
                    self.chars.next();
                } else {
                    break;
                }
            }
            return text.parse().ok();
        }
        if first.is_ascii_alphabetic() {
            let mut name = String::new();
            while let Some(&ch) = self.chars.peek() {
                if ch.is_ascii_alphabetic() {
                    name.push(ch.to_ascii_lowercase());
                    self.chars.next();
                } else {
                    break;
                }
            }
            match name.as_str() {
                "pi" => return Some(std::f64::consts::PI),
                "e" => return Some(std::f64::consts::E),
                _ => {}
            }
            if !self.eat('(') {
                return None;
            }
            let argument = self.expression()?;
            if !self.eat(')') {
                return None;
            }
            return match name.as_str() {
                "sqrt" => Some(argument.sqrt()),
                "abs" => Some(argument.abs()),
                "sin" => Some(argument.to_radians().sin()),
                "cos" => Some(argument.to_radians().cos()),
                "tan" => Some(argument.to_radians().tan()),
                "ln" => Some(argument.ln()),
                "log" => Some(argument.log10()),
                "exp" => Some(argument.exp()),
                "round" => Some(argument.round()),
                "floor" => Some(argument.floor()),
                "ceil" => Some(argument.ceil()),
                _ => None,
            };
        }
        None
    }
}

fn calculate(input: &str) -> Option<Answer> {
    let text = input.trim_start_matches('=').trim_end_matches('=').trim();
    // Only text that looks like math: needs an operator or a function, and
    // nothing but math characters and known words.
    let has_operator = text
        .char_indices()
        .any(|(i, ch)| "+*/^%×÷".contains(ch) || (ch == '-' && i > 0) || ch == '(');
    let math_chars = text.chars().all(|ch| {
        ch.is_ascii_alphanumeric() || " +-*/^%().,×÷".contains(ch)
    });
    if !has_operator || !math_chars || !text.chars().any(|ch| ch.is_ascii_digit()) {
        return None;
    }
    // "2024-12-08" is a date, not a subtraction.
    let parts: Vec<&str> = text.split('-').collect();
    if (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|ch| ch.is_ascii_digit()))
        && parts[0].len() == 4
    {
        return None;
    }
    let mut parser = Parser {
        chars: text.chars().peekable(),
    };
    let value = parser.expression()?;
    parser.space();
    if parser.chars.peek().is_some() {
        return None;
    }
    let shown = format_number(value);
    Some(Answer {
        title: format!("{text} = {shown}"),
        value: shown,
    })
}

// --- units -----------------------------------------------------------------

#[derive(PartialEq, Clone, Copy)]
enum Dimension {
    Length,
    Mass,
    Volume,
    Speed,
    Time,
    Data,
    Area,
    Temperature,
}

/// (names, dimension, factor to the dimension's base unit). Temperature is
/// converted by formula and has factor 1 here.
const UNITS: &[(&[&str], Dimension, f64)] = &[
    (&["m", "meter", "meters", "metre", "metres"], Dimension::Length, 1.0),
    (&["km", "kilometer", "kilometers", "kilometre", "kilometres"], Dimension::Length, 1000.0),
    (&["cm", "centimeter", "centimeters"], Dimension::Length, 0.01),
    (&["mm", "millimeter", "millimeters"], Dimension::Length, 0.001),
    (&["mi", "mile", "miles"], Dimension::Length, 1609.344),
    (&["yd", "yard", "yards"], Dimension::Length, 0.9144),
    (&["ft", "foot", "feet"], Dimension::Length, 0.3048),
    (&["in", "inch", "inches"], Dimension::Length, 0.0254),
    (&["nmi", "nauticalmile", "nauticalmiles"], Dimension::Length, 1852.0),
    (&["kg", "kilogram", "kilograms", "kilo", "kilos"], Dimension::Mass, 1.0),
    (&["g", "gram", "grams"], Dimension::Mass, 0.001),
    (&["mg", "milligram", "milligrams"], Dimension::Mass, 0.000_001),
    (&["lb", "lbs", "pound", "pounds"], Dimension::Mass, 0.453_592_37),
    (&["oz", "ounce", "ounces"], Dimension::Mass, 0.028_349_523_125),
    (&["st", "stone"], Dimension::Mass, 6.350_293_18),
    (&["t", "tonne", "tonnes"], Dimension::Mass, 1000.0),
    (&["l", "liter", "liters", "litre", "litres"], Dimension::Volume, 1.0),
    (&["ml", "milliliter", "milliliters"], Dimension::Volume, 0.001),
    (&["gal", "gallon", "gallons"], Dimension::Volume, 3.785_411_784),
    (&["qt", "quart", "quarts"], Dimension::Volume, 0.946_352_946),
    (&["pt", "pint", "pints"], Dimension::Volume, 0.473_176_473),
    (&["cup", "cups"], Dimension::Volume, 0.236_588_236_5),
    (&["floz"], Dimension::Volume, 0.029_573_529_562_5),
    (&["tbsp"], Dimension::Volume, 0.014_786_764_781_25),
    (&["tsp"], Dimension::Volume, 0.004_928_921_593_75),
    (&["m/s", "mps"], Dimension::Speed, 1.0),
    (&["km/h", "kmh", "kph"], Dimension::Speed, 1.0 / 3.6),
    (&["mph"], Dimension::Speed, 0.447_04),
    (&["kn", "knot", "knots"], Dimension::Speed, 0.514_444_444),
    (&["s", "sec", "second", "seconds"], Dimension::Time, 1.0),
    (&["min", "minute", "minutes"], Dimension::Time, 60.0),
    (&["h", "hr", "hour", "hours"], Dimension::Time, 3600.0),
    (&["d", "day", "days"], Dimension::Time, 86_400.0),
    (&["wk", "week", "weeks"], Dimension::Time, 604_800.0),
    (&["yr", "year", "years"], Dimension::Time, 31_557_600.0),
    (&["b", "byte", "bytes"], Dimension::Data, 1.0),
    (&["kb", "kilobyte", "kilobytes"], Dimension::Data, 1e3),
    (&["mb", "megabyte", "megabytes"], Dimension::Data, 1e6),
    (&["gb", "gigabyte", "gigabytes"], Dimension::Data, 1e9),
    (&["tb", "terabyte", "terabytes"], Dimension::Data, 1e12),
    (&["kib"], Dimension::Data, 1024.0),
    (&["mib"], Dimension::Data, 1_048_576.0),
    (&["gib"], Dimension::Data, 1_073_741_824.0),
    (&["tib"], Dimension::Data, 1_099_511_627_776.0),
    (&["m2", "sqm"], Dimension::Area, 1.0),
    (&["km2", "sqkm"], Dimension::Area, 1e6),
    (&["ha", "hectare", "hectares"], Dimension::Area, 10_000.0),
    (&["acre", "acres"], Dimension::Area, 4046.856_422_4),
    (&["ft2", "sqft"], Dimension::Area, 0.092_903_04),
    (&["c", "celsius"], Dimension::Temperature, 1.0),
    (&["f", "fahrenheit"], Dimension::Temperature, 1.0),
    (&["k", "kelvin"], Dimension::Temperature, 1.0),
];

fn find_unit(name: &str) -> Option<(usize, Dimension, f64)> {
    let name = name.trim().to_lowercase().replace(['°', ' '], "");
    UNITS
        .iter()
        .enumerate()
        .find(|(_, (names, _, _))| names.contains(&name.as_str()))
        .map(|(index, (_, dimension, factor))| (index, *dimension, *factor))
}

fn to_celsius(value: f64, name: &str) -> f64 {
    match name.trim().to_lowercase().trim_start_matches('°') {
        "f" | "fahrenheit" => (value - 32.0) * 5.0 / 9.0,
        "k" | "kelvin" => value - 273.15,
        _ => value,
    }
}

fn from_celsius(value: f64, name: &str) -> f64 {
    match name.trim().to_lowercase().trim_start_matches('°') {
        "f" | "fahrenheit" => value * 9.0 / 5.0 + 32.0,
        "k" | "kelvin" => value + 273.15,
        _ => value,
    }
}

/// Splits `12 km to mi` into (12.0, "km", "mi").
fn conversion_parts(input: &str) -> Option<(f64, String, String)> {
    let lower = input.to_lowercase();
    let (left, right) = ["->", " to ", " in ", " as ", " into "]
        .iter()
        .find_map(|separator| lower.split_once(separator))?;
    let left = left.trim();
    let split = left
        .char_indices()
        .find(|(_, ch)| ch.is_alphabetic() || *ch == '°')
        .map_or(left.len(), |(i, _)| i);
    let number: f64 = left[..split].trim().replace(',', "").parse().ok()?;
    let from = left[split..].trim().to_owned();
    let to = right.trim().to_owned();
    (!from.is_empty() && !to.is_empty()).then_some((number, from, to))
}

fn convert(input: &str) -> Option<Answer> {
    let (number, from, to) = conversion_parts(input)?;
    if let (Some((_, from_dim, from_factor)), Some((_, to_dim, to_factor))) =
        (find_unit(&from), find_unit(&to))
    {
        if from_dim != to_dim {
            return None;
        }
        let result = if from_dim == Dimension::Temperature {
            from_celsius(to_celsius(number, &from), &to)
        } else {
            number * from_factor / to_factor
        };
        let shown = format_number(result);
        return Some(Answer {
            title: format!("{} {} = {} {}", format_number(number), from, shown, to),
            value: shown,
        });
    }
    // Currency: three-letter codes.
    let (from, to) = (from.to_uppercase(), to.to_uppercase());
    if from.len() != 3 || to.len() != 3 || !from.chars().chain(to.chars()).all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let rates = rates()?;
    let result = number / rates.get(&from)? * rates.get(&to)?;
    let shown = format!("{result:.2}");
    Some(Answer {
        title: format!("{} {from} = {shown} {to}", format_number(number)),
        value: shown,
    })
}

// --- currency rates -------------------------------------------------------

const RATES_URL: &str = "https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml";
const RATES_MAX_AGE: Duration = Duration::from_secs(12 * 3600);

static RATES: Mutex<Option<(SystemTime, HashMap<String, f64>)>> = Mutex::new(None);
static RATES_FETCHING: Mutex<bool> = Mutex::new(false);

fn rates_path() -> PathBuf {
    crate::settings::cache_dir().join("ecb-rates.xml")
}

/// Reads `<Cube currency='USD' rate='1.08'/>` lines of the ECB file.
fn parse_rates(xml: &str) -> HashMap<String, f64> {
    let mut rates = HashMap::new();
    rates.insert("EUR".to_owned(), 1.0);
    for part in xml.split("<Cube ").skip(1) {
        let attribute = |name: &str| {
            let start = part.find(&format!("{name}='"))? + name.len() + 2;
            let end = part[start..].find('\'')?;
            Some(&part[start..start + end])
        };
        if let (Some(code), Some(rate)) = (attribute("currency"), attribute("rate"))
            && let Ok(rate) = rate.parse::<f64>()
            && rate > 0.0
        {
            rates.insert(code.to_owned(), rate);
        }
    }
    rates
}

/// Euro foreign exchange rates, once the daily file has been read. The first
/// call starts a background download (the address bar never waits for the
/// network) and returns `None`; a cached copy under 12 hours old is used.
fn rates() -> Option<HashMap<String, f64>> {
    if let Ok(guard) = RATES.lock()
        && let Some((when, map)) = guard.as_ref()
        && when.elapsed().is_ok_and(|age| age < RATES_MAX_AGE)
    {
        return Some(map.clone());
    }
    let path = rates_path();
    let fresh = fs::metadata(&path)
        .and_then(|meta| meta.modified())
        .ok()
        .filter(|when| when.elapsed().is_ok_and(|age| age < RATES_MAX_AGE));
    if let (Some(when), Ok(xml)) = (fresh, fs::read_to_string(&path)) {
        let map = parse_rates(&xml);
        if map.len() > 1 {
            if let Ok(mut guard) = RATES.lock() {
                *guard = Some((when, map.clone()));
            }
            return Some(map);
        }
    }
    refresh_rates();
    // A stale copy is better than none while the new one downloads.
    fs::read_to_string(&path)
        .ok()
        .map(|xml| parse_rates(&xml))
        .filter(|map| map.len() > 1)
}

fn refresh_rates() {
    {
        let Ok(mut fetching) = RATES_FETCHING.lock() else { return };
        if *fetching {
            return;
        }
        *fetching = true;
    }
    let _ = std::thread::Builder::new()
        .name("aries-rates".into())
        .spawn(|| {
            if let Some(xml) = download(RATES_URL) {
                let _ = fs::create_dir_all(crate::settings::cache_dir());
                let _ = fs::write(rates_path(), xml);
            }
            if let Ok(mut fetching) = RATES_FETCHING.lock() {
                *fetching = false;
            }
        });
}

fn download(url: &str) -> Option<String> {
    let mut body = Vec::new();
    let mut easy = curl::easy::Easy::new();
    easy.url(url).ok()?;
    easy.timeout(Duration::from_secs(10)).ok()?;
    easy.follow_location(true).ok()?;
    {
        let mut transfer = easy.transfer();
        transfer
            .write_function(|data| {
                // Refuse anything unreasonably large for a rates file.
                if body.len() + data.len() > 256 * 1024 {
                    return Ok(0);
                }
                body.extend_from_slice(data);
                Ok(data.len())
            })
            .ok()?;
        transfer.perform().ok()?;
    }
    (easy.response_code().ok()? == 200).then(|| String::from_utf8_lossy(&body).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator() {
        assert_eq!(smart_answer("2+3*4").unwrap().value, "14");
        assert_eq!(smart_answer("(1+2)^2").unwrap().value, "9");
        assert_eq!(smart_answer("= 10/4").unwrap().value, "2.5");
        assert_eq!(smart_answer("sqrt(16)+1").unwrap().value, "5");
        assert!(smart_answer("2024").is_none());
        assert!(smart_answer("rust-lang").is_none());
        assert!(smart_answer("1+").is_none());
    }

    #[test]
    fn units() {
        let answer = smart_answer("10 km to mi").unwrap();
        assert!(answer.value.starts_with("6.2137"), "{}", answer.value);
        assert_eq!(smart_answer("100 c to f").unwrap().value, "212");
        assert_eq!(smart_answer("1 gib in mib").unwrap().value, "1024");
        assert!(smart_answer("5 kg to km").is_none());
    }

    #[test]
    fn rates_file() {
        let xml = "<Cube currency='USD' rate='1.10'/><Cube currency='INR' rate='90.5'/>";
        let rates = parse_rates(xml);
        assert_eq!(rates["USD"], 1.10);
        assert_eq!(rates["EUR"], 1.0);
    }

    #[test]
    fn scopes() {
        assert_eq!(parse_scope("@history rust"), Some((Scope::History, "rust")));
        assert_eq!(parse_scope("@tabs"), Some((Scope::Tabs, "")));
        assert_eq!(parse_scope("@nothing x"), None);
        assert_eq!(parse_scope("history"), None);
    }

    #[test]
    fn keywords() {
        let url = keyword_target("yt rust cats").unwrap();
        assert_eq!(url.host_str(), Some("www.youtube.com"));
        assert!(url.as_str().ends_with("rust+cats"));
        assert!(keyword_target("yt").is_none());
        assert!(keyword_target("zzz foo").is_none());
    }
}
