//! Time zones: fixed offsets, abbreviations, and the embedded IANA main-format zone database
//! (TZif files, RFC 8536).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use cuaphp_zlib::{ZlibFormat, decompress};

use super::civil::{days_from_civil, days_in_month, weekday, year_of};

const EMBEDDED_TZDB: &[u8] = include_bytes!("tzdb.zlib");
const MAX_TZDB_BYTES: usize = 2 * 1024 * 1024;

struct EmbeddedTzdb {
    blobs: Vec<Vec<u8>>,
    zones: HashMap<String, usize>,
    links: HashMap<String, String>,
    names: BTreeMap<String, String>,
    places: Vec<(String, String, String, String)>,
}

impl EmbeddedTzdb {
    fn decode(raw: &[u8]) -> Option<Self> {
        if raw.get(..5)? != b"PXTZ1" {
            return None;
        }
        let mut at = 5usize;
        let read_u16 = |at: &mut usize| -> Option<usize> {
            let b = raw.get(*at..at.checked_add(2)?)?;
            *at += 2;
            Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
        };
        let read_u32 = |at: &mut usize| -> Option<usize> {
            let b = raw.get(*at..at.checked_add(4)?)?;
            *at += 4;
            Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize)
        };
        let read_bytes = |at: &mut usize, len: usize| -> Option<&[u8]> {
            let end = at.checked_add(len)?;
            let slice = raw.get(*at..end)?;
            *at = end;
            Some(slice)
        };

        let blob_count = read_u32(&mut at)?;
        let mut blobs = Vec::with_capacity(blob_count);
        for _ in 0..blob_count {
            let len = read_u32(&mut at)?;
            blobs.push(read_bytes(&mut at, len)?.to_vec());
        }

        let zone_count = read_u32(&mut at)?;
        let mut zones = HashMap::with_capacity(zone_count);
        let mut names = BTreeMap::new();
        for _ in 0..zone_count {
            let nlen = read_u16(&mut at)?;
            let name = std::str::from_utf8(read_bytes(&mut at, nlen)?)
                .ok()?
                .to_string();
            let blob_idx = read_u32(&mut at)?;
            if blob_idx >= blobs.len() {
                return None;
            }
            names.insert(name.to_ascii_lowercase(), name.clone());
            zones.insert(name, blob_idx);
        }

        let link_count = read_u32(&mut at)?;
        let mut links = HashMap::with_capacity(link_count);
        for _ in 0..link_count {
            let nlen = read_u16(&mut at)?;
            let name = std::str::from_utf8(read_bytes(&mut at, nlen)?)
                .ok()?
                .to_string();
            let tlen = read_u16(&mut at)?;
            let target = std::str::from_utf8(read_bytes(&mut at, tlen)?)
                .ok()?
                .to_string();
            names
                .entry(name.to_ascii_lowercase())
                .or_insert_with(|| name.clone());
            links.insert(name, target);
        }
        names.insert("utc".to_string(), "UTC".to_string());

        let ztab_len = read_u32(&mut at)?;
        let ztab = std::str::from_utf8(read_bytes(&mut at, ztab_len)?).ok()?;
        let mut places: Vec<_> = ztab
            .lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| {
                let mut f = l.split('\t').map(str::to_string);
                let (country, place, name) = (f.next()?, f.next()?, f.next()?);
                Some((name, country, place, f.next().unwrap_or_default()))
            })
            .collect();
        places.sort();

        Some(Self {
            blobs,
            zones,
            links,
            names,
            places,
        })
    }

    fn bytes_for(&self, name: &str) -> Option<&[u8]> {
        let idx = self
            .zones
            .get(name)
            .or_else(|| self.zones.get(self.links.get(name)?.as_str()))?;
        self.blobs.get(*idx).map(Vec::as_slice)
    }
}

fn tzdb() -> &'static EmbeddedTzdb {
    static DB: OnceLock<EmbeddedTzdb> = OnceLock::new();
    DB.get_or_init(|| {
        let raw = decompress(EMBEDDED_TZDB, ZlibFormat::Zlib, &mut |n| {
            n <= MAX_TZDB_BYTES
        })
        .expect("embedded tzdb.zlib must decompress");
        EmbeddedTzdb::decode(&raw).expect("embedded tzdb.zlib must decode")
    })
}

/// Offset from UTC in seconds, daylight-saving flag, and abbreviation in effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Period {
    pub offset: i64,
    pub dst: bool,
    pub abbr: String,
}

#[derive(Debug, Clone)]
pub(crate) enum Zone {
    Offset(i64),
    Abbr {
        name: String,
        offset: i64,
        dst: bool,
    },
    Named(Arc<ZoneData>),
}

#[derive(Debug)]
pub(crate) struct ZoneData {
    pub name: String,
    pub transitions: Vec<(i64, u8)>,
    pub types: Vec<Period>,
    rule: Option<Rule>,
}

/// The POSIX rule that applies after the last listed transition.
#[derive(Debug)]
struct Rule {
    standard: Period,
    daylight: Option<(Period, Change, Change)>,
}

#[derive(Debug, Clone, Copy)]
enum Day {
    /// 1 to 365, never counting 29 February.
    Julian(i64),
    /// 0 to 365.
    Ordinal(i64),
    /// Month, week (5 is the last), weekday.
    Month(i64, i64, i64),
}

#[derive(Debug, Clone, Copy)]
struct Change {
    day: Day,
    time: i64,
}

impl Change {
    /// Local seconds since the epoch at which the change happens in `year`.
    fn at(self, year: i64) -> i64 {
        let first = days_from_civil(year, 1, 1);
        let day = match self.day {
            Day::Julian(n) => first + n - 1 + i64::from(n >= 60 && days_in_month(year, 2) == 29),
            Day::Ordinal(n) => first + n,
            Day::Month(m, week, dow) => {
                let start = days_from_civil(year, m, 1);
                let first = start + (dow - weekday(start)).rem_euclid(7);
                let last = start + days_in_month(year, m) - 1;
                let day = first + (week - 1) * 7;
                if day > last { day - 7 } else { day }
            }
        };
        day * 86_400 + self.time
    }
}

impl Rule {
    fn parse(text: &[u8]) -> Option<Self> {
        let mut p = Cursor { b: text, at: 0 };
        let name = p.name()?;
        let standard = Period {
            offset: -p.time()?,
            dst: false,
            abbr: name,
        };
        if p.b.len() == p.at {
            return Some(Self {
                standard,
                daylight: None,
            });
        }
        let abbr = p.name()?;
        let offset = match p.peek() {
            Some(b',') | None => standard.offset + 3600,
            _ => -p.time()?,
        };
        let start = p.change()?;
        let end = p.change()?;
        let daylight = Period {
            offset,
            dst: true,
            abbr,
        };
        Some(Self {
            standard,
            daylight: Some((daylight, start, end)),
        })
    }

    fn at(&self, ts: i64) -> &Period {
        let Some((daylight, start, end)) = &self.daylight else {
            return &self.standard;
        };
        let year = year_of(ts + self.standard.offset);
        let start = start.at(year) - self.standard.offset;
        let end = end.at(year) - daylight.offset;
        let on = if start < end {
            (start..end).contains(&ts)
        } else {
            !(end..start).contains(&ts)
        };
        if on { daylight } else { &self.standard }
    }
}

struct Cursor<'a> {
    b: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let found = self.peek() == Some(c);
        self.at += usize::from(found);
        found
    }

    fn name(&mut self) -> Option<String> {
        let quoted = self.eat(b'<');
        let start = self.at;
        while self.peek().is_some_and(|c| match quoted {
            true => c != b'>',
            false => c.is_ascii_alphabetic(),
        }) {
            self.at += 1;
        }
        let name = String::from_utf8(self.b[start..self.at].to_vec()).ok()?;
        (!quoted || self.eat(b'>')).then_some(name)
    }

    fn number(&mut self) -> Option<i64> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) && self.at - start < 4 {
            self.at += 1;
        }
        std::str::from_utf8(&self.b[start..self.at])
            .ok()?
            .parse()
            .ok()
    }

    /// `[+-]h[:m[:s]]` in seconds.
    fn time(&mut self) -> Option<i64> {
        let negative = self.eat(b'-');
        if !negative {
            self.eat(b'+');
        }
        let mut total = self.number()? * 3600;
        for unit in [60, 1] {
            if !self.eat(b':') {
                break;
            }
            total += self.number()? * unit;
        }
        Some(if negative { -total } else { total })
    }

    fn change(&mut self) -> Option<Change> {
        if !self.eat(b',') {
            return None;
        }
        let day = if self.eat(b'M') {
            let m = self.number().filter(|m| (1..=12).contains(m))?;
            let week = self.eat(b'.').then(|| self.number())??;
            let dow = self.eat(b'.').then(|| self.number())??;
            Day::Month(m, week, dow)
        } else if self.eat(b'J') {
            Day::Julian(self.number()?)
        } else {
            Day::Ordinal(self.number()?)
        };
        let time = if self.eat(b'/') { self.time()? } else { 7200 };
        Some(Change { day, time })
    }
}

fn be(b: &[u8]) -> i64 {
    let first = if b.first().is_some_and(|b| b & 0x80 != 0) {
        -1
    } else {
        0
    };
    b.iter().fold(first, |n, b| n << 8 | i64::from(*b))
}

impl ZoneData {
    fn parse(name: &str, file: &[u8]) -> Option<Self> {
        let header = |b: &[u8]| -> Option<[usize; 6]> {
            if b.get(..4)? != b"TZif" {
                return None;
            }
            let count = |i: usize| Some(be(b.get(20 + 4 * i..24 + 4 * i)?) as usize);
            Some([
                count(0)?,
                count(1)?,
                count(2)?,
                count(3)?,
                count(4)?,
                count(5)?,
            ])
        };
        // The first block has 32-bit times; version 2 repeats everything with 64-bit ones.
        let [ut, std, leap, times, types, chars] = header(file)?;
        let first = 44 + times * 5 + types * 6 + chars + leap * 8 + std + ut;
        let (rest, width) = if *file.get(4)? >= b'2' {
            (file.get(first..)?, 8)
        } else {
            (file, 4)
        };
        let [ut, std, leap, times, types, chars] = header(rest)?;
        let mut at = 44usize;
        let mut take = |n: usize| {
            let part = rest.get(at..at.checked_add(n)?);
            at += n;
            part
        };
        let when = take(times.checked_mul(width)?)?;
        let which = take(times)?;
        let infos = take(types * 6)?;
        let abbrs = take(chars)?;
        take(leap * (width + 4) + std + ut)?;
        let end = at;
        let types = infos
            .chunks(6)
            .map(|t| {
                let abbr = abbrs.get(usize::from(t[5])..)?;
                let abbr = abbr.split(|b| *b == 0).next()?;
                Some(Period {
                    offset: be(&t[..4]),
                    dst: t[4] != 0,
                    abbr: String::from_utf8_lossy(abbr).into_owned(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        if types.is_empty() || which.iter().any(|w| usize::from(*w) >= types.len()) {
            return None;
        }
        let transitions = when.chunks(width).map(be).zip(which.iter().copied());
        let footer = rest.get(end..)?.split(|b| *b == b'\n').nth(1);
        Some(Self {
            name: name.to_string(),
            transitions: transitions.collect(),
            types,
            rule: footer.filter(|_| width == 8).and_then(Rule::parse),
        })
    }

    pub fn at(&self, ts: i64) -> &Period {
        let next = self.transitions.partition_point(|(t, _)| *t <= ts);
        match (next.checked_sub(1), &self.rule) {
            (_, Some(rule)) if next == self.transitions.len() => rule.at(ts),
            (Some(i), _) => &self.types[usize::from(self.transitions[i].1)],
            (None, _) => &self.types[0],
        }
    }

    /// Transitions in `from..=to`, those the rule produces included.
    pub fn transitions_between(&self, from: i64, to: i64) -> Vec<(i64, &Period)> {
        let mut out: Vec<_> = self
            .transitions
            .iter()
            .filter(|(t, _)| (from..=to).contains(t))
            .map(|(t, i)| (*t, &self.types[usize::from(*i)]))
            .collect();
        let last = self.transitions.last().map_or(i64::MIN, |t| t.0);
        if let Some(rule) = &self.rule
            && let Some((daylight, start, end)) = &rule.daylight
        {
            // PHP's own database lists transitions up to 2037.
            let begin = year_of(from.max(last)).max(1900);
            for year in begin..=year_of(to).min(2037) {
                let mut pair = [
                    (start.at(year) - rule.standard.offset, daylight),
                    (end.at(year) - daylight.offset, &rule.standard),
                ];
                pair.sort_by_key(|p| p.0);
                out.extend(
                    pair.into_iter()
                        .filter(|p| p.0 > last && (from..=to).contains(&p.0)),
                );
            }
        }
        out
    }
}

/// Lowercase name -> name as spelled in the database.
fn names() -> &'static BTreeMap<String, String> {
    &tzdb().names
}

/// `zone.tab`: country code, coordinates, name, comments.
pub(crate) fn places() -> &'static [(String, String, String, String)] {
    &tzdb().places
}

pub(crate) fn all_names() -> impl Iterator<Item = &'static str> {
    names().values().map(String::as_str)
}

fn named(name: &str) -> Option<Arc<ZoneData>> {
    static LOADED: OnceLock<Mutex<HashMap<&'static str, Arc<ZoneData>>>> = OnceLock::new();
    if name.eq_ignore_ascii_case("utc") {
        static UTC: OnceLock<Arc<ZoneData>> = OnceLock::new();
        return Some(Arc::clone(UTC.get_or_init(|| {
            Arc::new(ZoneData {
                name: "UTC".to_string(),
                transitions: Vec::new(),
                types: vec![Period {
                    offset: 0,
                    dst: false,
                    abbr: "UTC".to_string(),
                }],
                rule: None,
            })
        })));
    }
    let name = names().get(&name.to_ascii_lowercase())?;
    let mut loaded = LOADED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(zone) = loaded.get(name.as_str()) {
        return Some(Arc::clone(zone));
    }
    let file = tzdb().bytes_for(name)?;
    let zone = Arc::new(ZoneData::parse(name, file)?);
    loaded.insert(name, Arc::clone(&zone));
    Some(zone)
}

/// Abbreviations understood in date strings, with the meaning PHP gives ambiguous ones: name, offset in seconds, daylight saving, and the
/// zone `timezone_name_from_abbr()` gives.
#[rustfmt::skip]
pub(crate) const ABBREVIATIONS: &[(&str, i64, bool, &str)] = &[
    ("est", -18000, false, "America/New_York"), ("edt", -14400, true, "America/New_York"),
    ("cst", -21600, false, "America/Chicago"), ("cdt", -18000, true, "America/Chicago"),
    ("mst", -25200, false, "America/Denver"), ("mdt", -21600, true, "America/Denver"),
    ("pst", -28800, false, "America/Los_Angeles"), ("pdt", -25200, true, "America/Los_Angeles"),
    ("akst", -32400, false, "America/Anchorage"), ("akdt", -28800, true, "America/Anchorage"),
    ("hst", -36000, false, "Pacific/Honolulu"), ("hdt", -34200, true, "Pacific/Honolulu"),
    ("ast", -14400, false, "America/Anguilla"), ("adt", -10800, true, "America/Halifax"),
    ("nst", -12600, false, "America/St_Johns"), ("ndt", -9052, true, "America/St_Johns"),
    ("gmt", 0, false, "UTC"), ("bst", 3600, true, "Europe/London"),
    ("wet", 0, false, "Europe/Paris"), ("west", 3600, true, "Europe/Paris"),
    ("cet", 3600, false, "Europe/Berlin"), ("cest", 7200, true, "Europe/Berlin"),
    ("eet", 7200, false, "Europe/Helsinki"), ("eest", 10800, true, "Europe/Helsinki"),
    ("msk", 10800, false, "Europe/Moscow"), ("msd", 14400, true, "Europe/Moscow"),
    ("ist", 7200, false, "Asia/Jerusalem"), ("pkt", 18000, false, "Asia/Karachi"),
    ("hkt", 28800, false, "Asia/Hong_Kong"), ("jst", 32400, false, "Asia/Tokyo"),
    ("kst", 30600, false, "Asia/Seoul"), ("sast", 7200, false, "Africa/Johannesburg"),
    ("cat", 7200, false, "Africa/Khartoum"), ("eat", 10800, false, "Africa/Addis_Ababa"),
    ("wat", 3600, false, "Africa/Brazzaville"), ("aest", 36000, false, "Australia/Melbourne"),
    ("aedt", 39600, true, "Australia/Melbourne"), ("acst", 34200, false, "Australia/Adelaide"),
    ("acdt", 37800, true, "Australia/Adelaide"), ("awst", 28800, false, "Australia/Perth"),
    ("nzst", 43200, false, "Pacific/Auckland"), ("nzdt", 46800, true, "Pacific/Auckland"),
    ("z", 0, false, ""),
];

/// What `timezone_name_from_abbr()` gives for an offset in seconds and daylight saving.
#[rustfmt::skip]
pub(crate) const BY_OFFSET: &[(i64, bool, &str)] = &[
    (-39600, false, "Pacific/Apia"), (-36000, false, "Pacific/Honolulu"),
    (-32400, false, "America/Anchorage"), (-28800, false, "America/Los_Angeles"),
    (-25200, false, "America/Denver"), (-21600, false, "America/Chicago"),
    (-18000, false, "America/New_York"), (-16200, false, "America/Caracas"),
    (-14400, false, "America/Halifax"), (-10800, false, "America/Sao_Paulo"),
    (-3600, false, "Atlantic/Azores"), (0, false, "Europe/London"), (3600, false, "Europe/Paris"),
    (7200, false, "Europe/Helsinki"), (10800, false, "Europe/Moscow"), (14400, false, "Asia/Dubai"),
    (18000, false, "Asia/Karachi"), (19800, false, "Asia/Kolkata"), (20700, false, "Asia/Katmandu"),
    (25200, false, "Asia/Krasnoyarsk"), (28800, false, "Asia/Shanghai"),
    (32400, false, "Asia/Tokyo"), (36000, false, "Australia/Melbourne"),
    (43200, false, "Pacific/Auckland"), (-28800, true, "America/Anchorage"),
    (-25200, true, "America/Los_Angeles"), (-21600, true, "America/Denver"),
    (-18000, true, "America/Chicago"), (-14400, true, "America/New_York"),
    (-10800, true, "America/Halifax"), (-7200, true, "America/Sao_Paulo"),
    (0, true, "Atlantic/Azores"), (3600, true, "Europe/London"), (7200, true, "Europe/Paris"),
    (10800, true, "Europe/Helsinki"), (14400, true, "Europe/Moscow"),
    (21600, true, "Asia/Yekaterinburg"), (25200, true, "Asia/Novosibirsk"),
    (28800, true, "Asia/Krasnoyarsk"), (37800, true, "Australia/Adelaide"),
    (39600, true, "Australia/Melbourne"), (46800, true, "Pacific/Auckland"),
];

/// Military zone letters, A to Z without J.
fn letter(c: u8) -> Option<i64> {
    Some(match c.to_ascii_uppercase() {
        c @ b'A'..=b'I' => i64::from(c - b'A') + 1,
        c @ b'K'..=b'M' => i64::from(c - b'K') + 10,
        c @ b'N'..=b'Y' => -i64::from(c - b'N') - 1,
        b'Z' => 0,
        _ => return None,
    })
}

impl Zone {
    /// The zone of `gmdate()`.
    pub fn gmt() -> Self {
        static GMT: OnceLock<Arc<ZoneData>> = OnceLock::new();
        Self::Named(Arc::clone(GMT.get_or_init(|| {
            Arc::new(ZoneData {
                name: "UTC".to_string(),
                transitions: Vec::new(),
                types: vec![Period {
                    offset: 0,
                    dst: false,
                    abbr: "GMT".to_string(),
                }],
                rule: None,
            })
        })))
    }

    pub fn utc() -> Self {
        Self::Named(named("utc").expect("built in"))
    }

    /// `+2`, `+02:00`, `-0330`, `+02:00:30`.
    pub fn parse_offset(text: &str) -> Option<Self> {
        let rest = text.strip_prefix(['+', '-'])?;
        // The longest form is `hh:mm:ss`. ASCII only, so that every index below is a character
        // boundary.
        if rest.len() > 8 || !rest.bytes().all(|b| b.is_ascii_digit() || b == b':') {
            return None;
        }
        let digits: Vec<&str> = rest.split(':').collect();
        let n = |s: &str| {
            let plain = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            plain.then(|| s.parse::<i64>().ok()).flatten()
        };
        let (h, m, s) = match digits[..] {
            [all] => match all.len() {
                1 | 2 => (n(all)?, 0, 0),
                3 => (n(&all[..1])?, n(&all[1..])?, 0),
                4 => (n(&all[..2])?, n(&all[2..])?, 0),
                6 => (n(&all[..2])?, n(&all[2..4])?, n(&all[4..])?),
                _ => return None,
            },
            [h, m] if h.len() <= 2 && m.len() <= 2 => (n(h)?, n(m)?, 0),
            [h, m, s] if h.len() <= 2 && m.len() <= 2 && s.len() <= 2 => (n(h)?, n(m)?, n(s)?),
            _ => return None,
        };
        let total = h * 3600 + m * 60 + s;
        Some(Self::Offset(if text.starts_with('-') {
            -total
        } else {
            total
        }))
    }

    /// Any form of zone accepted by `new DateTimeZone()`.
    pub fn parse(text: &str) -> Option<Self> {
        if text.starts_with(['+', '-']) {
            return Self::parse_offset(text);
        }
        if text.eq_ignore_ascii_case("utc") {
            return Some(Self::utc());
        }
        let abbr = |offset, dst| Self::Abbr {
            name: text.to_ascii_uppercase(),
            offset,
            dst,
        };
        let lower = text.to_ascii_lowercase();
        if let Some((_, offset, dst, _)) = ABBREVIATIONS.iter().find(|a| a.0 == lower) {
            return Some(abbr(*offset, *dst));
        }
        if let [c] = lower.as_bytes() {
            return letter(*c).map(|h| abbr(h * 3600, false));
        }
        named(text).map(Self::Named)
    }

    /// A time zone usable as the default: only names from the database.
    pub fn identifier(text: &str) -> Option<Self> {
        named(text).map(Self::Named)
    }

    /// The form kept in PHP objects: PHP's `timezone_type`, then the name.
    pub fn encode(&self) -> String {
        format!("{}{}", self.kind(), self.name())
    }

    pub fn decode(text: &str) -> Self {
        let name = text.get(1..).unwrap_or_default();
        Self::parse(name).unwrap_or_else(Self::utc)
    }

    /// PHP's `timezone_type`.
    pub fn kind(&self) -> i64 {
        match self {
            Self::Offset(_) => 1,
            Self::Abbr { .. } => 2,
            Self::Named(_) => 3,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Self::Offset(o) => show_offset(*o, ":"),
            Self::Abbr { name, .. } => name.clone(),
            Self::Named(z) => z.name.clone(),
        }
    }

    pub fn at(&self, ts: i64) -> Period {
        match self {
            Self::Offset(o) => Period {
                offset: *o,
                dst: false,
                abbr: format!("GMT{}", show_offset(*o, "")),
            },
            Self::Abbr { name, offset, dst } => Period {
                offset: *offset,
                dst: *dst,
                abbr: name.clone(),
            },
            Self::Named(z) => z.at(ts).clone(),
        }
    }

    pub fn offset(&self, ts: i64) -> i64 {
        match self {
            Self::Offset(offset) | Self::Abbr { offset, .. } => *offset,
            Self::Named(z) => z.at(ts).offset,
        }
    }

    /// The instant of a local time given in seconds. One that is skipped moves forward by the
    /// size of the gap. One that happens twice means the first occurrence if `summer` is set;
    /// otherwise PHP takes the offset in effect at that time of day in UTC.
    pub fn to_utc(&self, local: i64, summer: bool) -> i64 {
        let before = self.offset(local.saturating_sub(86_400));
        let after = self.offset(local.saturating_add(86_400));
        let first = local.saturating_sub(before);
        let second = local.saturating_sub(after);
        match (self.offset(first) == before, self.offset(second) == after) {
            (true, true) if before != after && !summer && self.offset(local) == after => second,
            (false, true) => second,
            _ => first,
        }
    }
}

/// `+02:00` or `+0200`, with seconds if there are any.
pub(crate) fn show_offset(offset: i64, separator: &str) -> String {
    let sign = if offset < 0 { '-' } else { '+' };
    let n = offset.abs();
    let mut out = format!("{sign}{:02}{separator}{:02}", n / 3600, n / 60 % 60);
    if n % 60 != 0 {
        out.push_str(&format!("{separator}{:02}", n % 60));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_tzdb_uses_iana_main_format_and_resolves_links() {
        // 2024-02-29 00:00:00 UTC: matches PHP 8.5 timelib (IANA main format, non-rearguard).
        let casa = Zone::identifier("Africa/Casablanca").expect("Africa/Casablanca");
        assert_eq!(
            casa.at(1_709_164_800),
            Period {
                offset: 3600,
                dst: false,
                abbr: "+01".to_string(),
            }
        );

        let dublin = Zone::identifier("Europe/Dublin").expect("Europe/Dublin");
        assert_eq!(
            dublin.at(1_709_164_800),
            Period {
                offset: 0,
                dst: true,
                abbr: "GMT".to_string(),
            }
        );

        let legacy = Zone::identifier("US/Eastern").expect("US/Eastern legacy link");
        assert_eq!(legacy.at(1_709_164_800).offset, -18_000);
        assert!(!places().is_empty());
    }
}
