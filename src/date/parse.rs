//! Date strings: the formats documented for `strtotime()`, relative expressions included.
//!
//! At each position every format is tried and the longest match wins, the earlier one on a tie.

use super::civil::{Civil, civil_from_days, days_in_month, from_iso_week, weekday};
use super::zone::Zone;

/// Relative part of a date string.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Relative {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    pub h: i64,
    pub i: i64,
    pub s: i64,
    pub us: i64,
    /// Weekday to move to, and how: see [`Relative::shift_weekday`].
    pub weekday: Option<(i64, i64)>,
    /// `first monday of`: which one (-1 is the last), and the weekday.
    pub nth: Option<(i64, i64)>,
    pub weekdays: i64,
    /// `first day of` (1) or `last day of` (2).
    pub edge: u8,
}

/// Problems reported in one text. Each byte of a long one could be a problem of its own.
const MAX_PROBLEMS: usize = 10_000;

#[derive(Debug, Clone, Default)]
pub(crate) struct Parsed {
    pub y: Option<i64>,
    pub m: Option<i64>,
    pub d: Option<i64>,
    pub h: Option<i64>,
    pub i: Option<i64>,
    pub s: Option<i64>,
    pub us: Option<i64>,
    pub zone: Option<Zone>,
    pub rel: Relative,
    pub has_relative: bool,
    has_date: bool,
    has_time: bool,
    pub has_zone: bool,
    pub warnings: Vec<(usize, String)>,
    pub errors: Vec<(usize, String)>,
}

/// An instant with its zone.
#[derive(Debug, Clone)]
pub(crate) struct Moment {
    pub ts: i64,
    pub us: i64,
    pub zone: Zone,
}

impl Moment {
    pub fn local(&self) -> Civil {
        Civil::from_seconds(self.ts.saturating_add(self.zone.offset(self.ts)))
    }

    /// The same zone at another local time.
    pub fn at_local(&self, t: &Civil, us: i64) -> Option<Self> {
        Some(Self {
            ts: self.zone.to_utc(t.seconds()?, self.zone.at(self.ts).dst),
            us,
            zone: self.zone.clone(),
        })
    }
}

impl Relative {
    /// Day offset to a weekday. Mode 0 always moves, 1 stays on a matching day, 2 stays within
    /// the current week, which starts on Monday.
    fn shift_weekday(&self, today: i64) -> i64 {
        let Some((day, mode)) = self.weekday else {
            return 0;
        };
        if mode == 2 {
            let monday_based = |d: i64| (d + 6) % 7;
            return monday_based(day) - monday_based(today);
        }
        if day < 0 {
            // `2 mondays ago`
            return day.abs() - today - 7;
        }
        let mut diff = day - today;
        if (self.d < 0 && diff < 0) || (self.d >= 0 && diff <= -mode) {
            diff += 7;
        }
        diff
    }

    /// Apply to a local time. The time of day moves on the clock, or in elapsed time after the
    /// date has moved. `summer` is explained at [`Zone::to_utc`].
    pub fn apply(
        &self,
        mut t: Civil,
        us: i64,
        zone: &Zone,
        elapsed: bool,
        summer: bool,
    ) -> Option<(i64, i64)> {
        if let Some((n, day)) = self.nth {
            t.m = t.m.checked_add(self.m)?;
            t.y = t.y.checked_add(self.y)?;
            t.d = 1;
            let first = t.days()?;
            let (y, m, _) = civil_from_days(first);
            let to_first = (day - weekday(first)).rem_euclid(7);
            t.d = if n > 0 {
                1 + to_first + (n - 1) * 7
            } else {
                let last = days_in_month(y, m);
                let dow = weekday(first + last - 1);
                last - (dow - day).rem_euclid(7)
            };
            t.d += self.d;
        } else {
            t.d += self.shift_weekday(weekday(t.days()?));
            // Days count from the normalized date.
            let (y, m, d) = civil_from_days(t.days()?);
            t.y = y.checked_add(self.y)?;
            t.m = m.checked_add(self.m)?;
            t.d = d.checked_add(self.d)?;
            match self.edge {
                1 => t.d = 1,
                2 => {
                    t.d = 0;
                    t.m += 1;
                }
                _ => {}
            }
        }
        if self.weekdays != 0 {
            let day = t.days()?;
            t.d = t.d.checked_add(weekdays(day, self.weekdays)? - day)?;
        }
        let us = us.checked_add(self.us)?;
        let seconds = self
            .h
            .checked_mul(3600)?
            .checked_add(self.i.checked_mul(60)?)?
            .checked_add(self.s)?
            .checked_add(us.div_euclid(1_000_000))?;
        let local = t.seconds()?;
        let ts = if elapsed {
            zone.to_utc(local, summer).checked_add(seconds)?
        } else {
            zone.to_utc(local.checked_add(seconds)?, summer)
        };
        Some((ts, us.rem_euclid(1_000_000)))
    }

    /// Whether it depends on weekdays, so that it cannot be subtracted.
    pub fn is_special(&self) -> bool {
        self.weekday.is_some() || self.nth.is_some() || self.weekdays != 0
    }

    fn negate(&mut self) {
        for n in [
            &mut self.y,
            &mut self.m,
            &mut self.d,
            &mut self.h,
            &mut self.i,
            &mut self.s,
            &mut self.us,
            &mut self.weekdays,
        ] {
            *n = n.saturating_neg();
        }
        if let Some((day, _)) = &mut self.weekday {
            *day = if *day == 0 { -7 } else { -*day };
        }
    }
}

/// The day `n` working days after `day`.
fn weekdays(mut day: i64, n: i64) -> Option<i64> {
    let step = n.signum();
    let is_weekend = |d: i64| matches!(weekday(d), 0 | 6);
    // From a weekend, count from the working day before the direction of travel.
    while is_weekend(day) {
        day -= step;
    }
    day = day.checked_add((n / 5).checked_mul(7)?)?;
    let mut left = (n % 5).abs();
    while left > 0 {
        day += step;
        left -= i64::from(!is_weekend(day));
    }
    Some(day)
}

impl Parsed {
    /// Whether the text names a date, time or zone and not only a distance.
    pub fn is_absolute(&self) -> bool {
        self.has_date || self.has_time || self.has_zone || self.y.is_some()
    }

    /// Fill in what the string leaves open from `now`, and apply the relative part. `keep` says
    /// that `now` is the date being modified, not the current time.
    pub fn resolve(&self, now: &Moment, keep: bool) -> Option<Moment> {
        let zone = self.zone.clone().unwrap_or_else(|| now.zone.clone());
        let base = Moment {
            ts: now.ts,
            us: now.us,
            zone: zone.clone(),
        }
        .local();
        // A date without a time means midnight.
        let midnight = self.has_date && !self.has_time;
        let pick = |own: Option<i64>, now: i64| own.unwrap_or(if midnight { 0 } else { now });
        let t = Civil {
            y: self.y.unwrap_or(base.y),
            m: self.m.unwrap_or(base.m),
            d: self.d.unwrap_or(base.d),
            h: pick(self.h, base.h),
            i: pick(self.i, base.i),
            s: pick(self.s, base.s),
        };
        let us = pick(self.us, now.us);
        let summer = self.zone.is_some() || (keep && zone.at(now.ts).dst);
        let (ts, us) = self.rel.apply(t, us, &zone, false, summer)?;
        Some(Moment { ts, us, zone })
    }
}

// --- Scanner ---

/// A position inside the lowercased text. Methods advance it, or return `None`.
#[derive(Clone, Copy)]
struct Scan<'a> {
    b: &'a [u8],
    at: usize,
}

impl Scan<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.at).copied()
    }

    fn one(&mut self, set: &[u8]) -> Option<u8> {
        let c = self.peek().filter(|c| set.contains(c))?;
        self.at += 1;
        Some(c)
    }

    fn many(&mut self, set: &[u8]) -> usize {
        let start = self.at;
        while self.one(set).is_some() {}
        self.at - start
    }

    fn text(&mut self, word: &str) -> Option<()> {
        self.b[self.at..].starts_with(word.as_bytes()).then(|| {
            self.at += word.len();
        })
    }

    /// Between `min` and `max` digits, as many as there are.
    fn digits(&mut self, min: usize, max: usize) -> Option<i64> {
        let rest = &self.b[self.at..];
        let n = rest
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_digit())
            .count();
        if n < min {
            return None;
        }
        let value = rest[..n].iter().try_fold(0i64, |v, c| {
            v.checked_mul(10)?.checked_add(i64::from(c - b'0'))
        });
        self.at += n;
        Some(value.unwrap_or(i64::MAX))
    }

    /// One or two digits up to `max`; only one if both together exceed it.
    fn small(&mut self, max: i64) -> Option<i64> {
        let mut two = *self;
        if let Some(n) = two.digits(2, 2).filter(|n| *n <= max) {
            *self = two;
            return Some(n);
        }
        self.digits(1, 1)
    }

    /// Exactly two digits up to `max`.
    fn two(&mut self, max: i64) -> Option<i64> {
        self.digits(2, 2).filter(|n| *n <= max)
    }

    fn within(n: Option<i64>, low: i64) -> Option<i64> {
        n.filter(|n| *n >= low)
    }

    /// Microseconds after the decimal separator.
    fn fraction(&mut self) -> Option<i64> {
        let start = self.at;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.at += 1;
        }
        let digits = &self.b[start..self.at];
        if digits.is_empty() {
            return None;
        }
        Some((0..6).fold(0, |v, i| {
            v * 10 + digits.get(i).map_or(0, |c| i64::from(c - b'0'))
        }))
    }

    /// The longest of `words` at this position that is not the start of a longer word.
    fn word<T: Copy>(&mut self, words: &[(&str, T)]) -> Option<T> {
        let rest = &self.b[self.at..];
        let found = words
            .iter()
            .filter(|(w, _)| rest.starts_with(w.as_bytes()))
            .max_by_key(|(w, _)| w.len())?;
        self.at += found.0.len();
        Some(found.1)
    }

    fn ends_word(&self) -> Option<()> {
        (!self.peek().is_some_and(|c| c.is_ascii_alphabetic())).then_some(())
    }

    fn month(&mut self) -> Option<i64> {
        let m = self.word(MONTHS)?;
        self.ends_word().map(|()| m)
    }

    /// Seconds with their fraction: `:45.123`.
    fn meridian(&mut self) -> Option<bool> {
        let pm = self.one(b"ap")? == b'p';
        self.one(b".");
        self.one(b"m")?;
        self.one(b".");
        self.ends_word().map(|()| pm)
    }

    fn day_suffix(&mut self) {
        let mut s = *self;
        if s.word(&[("st", ()), ("nd", ()), ("rd", ()), ("th", ())])
            .is_some()
            && s.ends_word().is_some()
        {
            *self = s;
        }
    }

    fn month_number(&mut self) -> Option<i64> {
        self.small(12)
    }

    fn day(&mut self) -> Option<i64> {
        self.small(31)
    }
}

#[rustfmt::skip]
const MONTHS: &[(&str, i64)] = &[
    ("january", 1), ("february", 2), ("march", 3), ("april", 4), ("may", 5), ("june", 6),
    ("july", 7), ("august", 8), ("september", 9), ("october", 10), ("november", 11),
    ("december", 12), ("jan", 1), ("feb", 2), ("mar", 3), ("apr", 4), ("jun", 6), ("jul", 7),
    ("aug", 8), ("sept", 9), ("sep", 9), ("oct", 10), ("nov", 11), ("dec", 12), ("i", 1),
    ("ii", 2), ("iii", 3), ("iv", 4), ("v", 5), ("vi", 6), ("vii", 7), ("viii", 8), ("ix", 9),
    ("x", 10), ("xi", 11), ("xii", 12),
];
#[rustfmt::skip]
const WEEKDAYS: &[(&str, i64)] = &[
    ("sunday", 0), ("sun", 0), ("sundays", 0), ("monday", 1), ("mon", 1), ("mondays", 1),
    ("tuesday", 2), ("tue", 2), ("tuesdays", 2), ("wednesday", 3), ("wed", 3),
    ("wednesdays", 3), ("thursday", 4), ("thu", 4),
    ("thursdays", 4), ("friday", 5), ("fri", 5), ("fridays", 5), ("saturday", 6), ("sat", 6),
    ("saturdays", 6),
];
/// Ordinals and their amounts. `this` is the only one that keeps a matching weekday.
#[rustfmt::skip]
const ORDINALS: &[(&str, i64)] = &[
    ("first", 1), ("second", 2), ("third", 3), ("fourth", 4), ("fifth", 5), ("sixth", 6),
    ("seventh", 7), ("eighth", 8), ("ninth", 9), ("tenth", 10), ("eleventh", 11),
    ("twelfth", 12), ("next", 1), ("last", -1), ("previous", -1), ("this", 0),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Unit {
    Micro,
    Milli,
    Second,
    Minute,
    Hour,
    Day,
    Week,
    Fortnight,
    Month,
    Year,
    Working,
    Named(i64),
}

#[rustfmt::skip]
const UNITS: &[(&str, Unit)] = &[
    ("microsecond", Unit::Micro), ("microseconds", Unit::Micro), ("usec", Unit::Micro),
    ("usecs", Unit::Micro), ("µs", Unit::Micro), ("µsec", Unit::Micro), ("µsecs", Unit::Micro),
    ("millisecond", Unit::Milli), ("milliseconds", Unit::Milli), ("msec", Unit::Milli),
    ("msecs", Unit::Milli), ("ms", Unit::Milli), ("second", Unit::Second),
    ("seconds", Unit::Second), ("sec", Unit::Second), ("secs", Unit::Second),
    ("minute", Unit::Minute), ("minutes", Unit::Minute), ("min", Unit::Minute),
    ("mins", Unit::Minute), ("hour", Unit::Hour), ("hours", Unit::Hour), ("day", Unit::Day),
    ("days", Unit::Day), ("week", Unit::Week), ("weeks", Unit::Week),
    ("fortnight", Unit::Fortnight), ("fortnights", Unit::Fortnight),
    ("forthnight", Unit::Fortnight), ("forthnights", Unit::Fortnight), ("month", Unit::Month),
    ("months", Unit::Month), ("year", Unit::Year), ("years", Unit::Year),
    ("weekday", Unit::Working), ("weekdays", Unit::Working),
];

const SPACE: &[u8] = b" \t";

fn unit(s: &mut Scan) -> Option<Unit> {
    let mut named = *s;
    let day = named.word(WEEKDAYS).filter(|_| named.ends_word().is_some());
    let mut plain = *s;
    if let Some(u) = plain.word(UNITS).filter(|_| plain.ends_word().is_some()) {
        *s = plain;
        return Some(u);
    }
    *s = named;
    day.map(Unit::Named)
}

/// What a match means.
#[derive(Debug, Clone)]
enum Item {
    Date(Option<i64>, Option<i64>, Option<i64>),
    Time(i64, i64, i64, i64),
    DateTime(Civil, i64),
    /// Year or `hhmm`, depending on what came before.
    Four(i64),
    /// Day of an ISO week, as a date.
    Timestamp(i64, i64),
    Keyword(Keyword),
    Relative(i64, bool, Unit),
    Nth(i64, i64),
    Edge(u8),
    Around(i64),
    Weekday(i64),
    WeekText(i64),
    Ago,
    Zone(Option<Zone>),
}

#[derive(Debug, Clone, Copy)]
enum Keyword {
    Now,
    Today,
    Noon,
    Tomorrow,
    Yesterday,
}

/// Two-digit years are 1970 to 2069.
fn full_year(digits: usize, y: i64) -> i64 {
    match (digits, y) {
        (1 | 2, ..70) => y + 2000,
        (1 | 2, _) => y + 1900,
        _ => y,
    }
}

fn year(s: &mut Scan, min: usize, max: usize) -> Option<i64> {
    let start = s.at;
    let y = s.digits(min, max)?;
    Some(full_year(s.at - start, y))
}

/// `:ss` and its fraction after `hh:mm`.
fn seconds(s: &mut Scan) -> Option<(i64, i64)> {
    let mut ahead = *s;
    let found = (|| {
        ahead.one(b":.")?;
        let sec = ahead.small(60)?;
        let mut more = ahead;
        let us = more.one(b".,:").and_then(|_| more.fraction());
        if us.is_some() {
            ahead = more;
        }
        Some((sec, us.unwrap_or(0)))
    })();
    if found.is_some() {
        *s = ahead;
    }
    found
}

type Format = fn(&mut Scan) -> Option<Item>;

const FORMATS: &[Format] = &[
    // yesterday, noon, ...
    |s| {
        let k = s.word(&[
            ("now", Keyword::Now),
            ("today", Keyword::Today),
            ("midnight", Keyword::Today),
            ("noon", Keyword::Noon),
            ("tomorrow", Keyword::Tomorrow),
            ("yesterday", Keyword::Yesterday),
        ])?;
        s.ends_word().map(|()| Item::Keyword(k))
    },
    // @1234567890.5
    |s| {
        s.one(b"@")?;
        let negative = s.one(b"-").is_some();
        let n = s.digits(1, 20)?;
        let mut more = *s;
        let us = more.one(b".").and_then(|_| more.fraction());
        if us.is_some() {
            *s = more;
        }
        let us = us.unwrap_or(0);
        let sign = if negative { -1 } else { 1 };
        Some(Item::Timestamp(sign * n, sign * us))
    },
    // 10am, 10:30:45.5 p.m.
    |s| {
        let h = Scan::within(s.small(12), 1)?;
        let mut min = 0;
        let mut sec = (0, 0);
        if s.one(b":.").is_some() {
            min = s.small(59)?;
            sec = seconds(s).unwrap_or((0, 0));
        }
        s.many(SPACE);
        let pm = s.meridian()?;
        Some(Item::Time(
            h % 12 + if pm { 12 } else { 0 },
            min,
            sec.0,
            sec.1,
        ))
    },
    // T10:30, 10:30:45.123456
    |s| {
        s.one(b"t");
        let h = s.small(24)?;
        s.one(b":.")?;
        let min = s.small(59)?;
        let sec = seconds(s).unwrap_or((0, 0));
        Some(Item::Time(h, min, sec.0, sec.1))
    },
    // T1030, T103045
    |s| {
        s.one(b"t")?;
        let (h, min) = (s.two(24)?, s.two(59)?);
        let mut more = *s;
        let sec = more.two(59);
        if sec.is_some() {
            *s = more;
        }
        Some(Item::Time(h, min, sec.unwrap_or(0), 0))
    },
    // T10
    |s| {
        s.one(b"t")?;
        Some(Item::Time(s.small(24)?, 0, 0, 0))
    },
    // 5/17/2006, 5/17
    |s| {
        let m = s.month_number()?;
        s.one(b"/")?;
        let d = s.day()?;
        s.day_suffix();
        let mut more = *s;
        let y = more.one(b"/").and_then(|_| year(&mut more, 1, 4));
        if y.is_some() {
            *s = more;
        }
        Some(Item::Date(y, Some(m), Some(d)))
    },
    // 2008-06-30, 2008/6/30, +2008-06-30, 08-06-30
    |s| {
        let sign = s.one(b"+-");
        let start = s.at;
        let y = s.digits(1, if sign.is_some() { 19 } else { 4 })?;
        let n = s.at - start;
        let sep = s.one(b"-/")?;
        if sign.is_some() && (n < 4 || sep == b'/') || sep == b'/' && n != 4 {
            return None;
        }
        let m = s.month_number()?;
        s.one(&[sep])?;
        let d = s.day()?;
        s.day_suffix();
        let y = if sign.is_some() { y } else { full_year(n, y) };
        let y = if sign == Some(b'-') { -y } else { y };
        Some(Item::Date(Some(y), Some(m), Some(d)))
    },
    // 2008-06
    |s| {
        let y = s.digits(4, 4)?;
        s.one(b"-")?;
        Some(Item::Date(Some(y), Some(s.month_number()?), Some(1)))
    },
    // 30-6-2008, 30.6.2008
    |s| {
        let d = s.day()?;
        s.one(b".\t-")?;
        let m = s.month_number()?;
        s.one(b".-")?;
        Some(Item::Date(Some(s.digits(4, 4)?), Some(m), Some(d)))
    },
    // 30.6.08
    |s| {
        let d = s.day()?;
        s.one(b".\t")?;
        let m = s.month_number()?;
        s.one(b".")?;
        Some(Item::Date(
            Some(full_year(2, s.digits(2, 2)?)),
            Some(m),
            Some(d),
        ))
    },
    // 30-June 2008, 22DEC78, 14 III 1879, 1 July
    |s| {
        let d = s.day()?;
        s.day_suffix();
        s.many(b" \t.-");
        let m = s.month()?;
        let mut more = *s;
        more.many(b" \t.-");
        let start = more.at;
        let y = year(&mut more, 1, 4).filter(|_| {
            !more.peek().is_some_and(|c| {
                // `1 July 10:30` ends with a time.
                c == b':' || c.is_ascii_digit() && more.at - start == 4
            })
        });
        if y.is_some() {
            *s = more;
        }
        Some(Item::Date(y, Some(m), Some(d)))
    },
    // June 2008
    |s| {
        let m = s.month()?;
        s.many(b" \t.-");
        let y = s.digits(4, 4)?;
        if s.peek().is_some_and(|c| c.is_ascii_digit()) {
            return None;
        }
        Some(Item::Date(Some(y), Some(m), Some(1)))
    },
    // July 1st, 2008; April 17
    |s| {
        let m = s.month()?;
        s.many(b" \t.-");
        let d = s.day()?;
        if s.peek().is_some_and(|c| c.is_ascii_digit() || c == b':') {
            return None;
        }
        s.day_suffix();
        let mut more = *s;
        let y = (more.many(b" \t,.-") > 0)
            .then(|| year(&mut more, 1, 4))
            .flatten()
            .filter(|_| !more.peek().is_some_and(|c| c == b':' || c.is_ascii_digit()));
        if y.is_some() {
            *s = more;
        }
        Some(Item::Date(y, Some(m), Some(d)))
    },
    // May
    |s| Some(Item::Date(None, Some(s.month()?), None)),
    // 78-Dec-22, 1814-May-17
    |s| {
        let y = year(s, 1, 4)?;
        s.one(b"-")?;
        let m = s.month()?;
        s.one(b"-")?;
        Some(Item::Date(Some(y), Some(m), Some(s.day()?)))
    },
    // 20080630
    |s| {
        let y = s.digits(4, 4)?;
        let (m, d) = (s.two(12)?, s.two(31)?);
        Some(Item::Date(Some(y), Some(m), Some(d)))
    },
    // 20080701T22:38:07, 20080701t223807, 20080701223807
    |s| {
        let y = s.digits(4, 4)?;
        let (m, d) = (s.two(12)?, s.two(31)?);
        s.one(b"t");
        let h = s.small(24)?;
        let colon = s.one(b":").is_some();
        let i = s.two(59)?;
        if colon {
            s.one(b":")?;
        }
        let sec = s.two(59)?;
        Some(Item::DateTime(
            Civil {
                y,
                m,
                d,
                h,
                i,
                s: sec,
            },
            0,
        ))
    },
    // 10/Oct/2000:13:55:36
    |s| {
        let d = s.day()?;
        s.one(b"/")?;
        let m = s.month()?;
        s.one(b"/")?;
        let y = s.digits(4, 4)?;
        s.one(b":")?;
        let h = s.two(24)?;
        s.one(b":")?;
        let i = s.two(59)?;
        s.one(b":")?;
        let sec = s.two(59)?;
        Some(Item::DateTime(
            Civil {
                y,
                m,
                d,
                h,
                i,
                s: sec,
            },
            0,
        ))
    },
    // 2008:08:07 18:11:31
    |s| {
        let y = s.digits(4, 4)?;
        s.one(b":")?;
        let m = s.two(12)?;
        s.one(b":")?;
        let d = s.two(31)?;
        s.one(b" ")?;
        let h = s.two(24)?;
        s.one(b":")?;
        let i = s.two(59)?;
        s.one(b":")?;
        let sec = s.two(59)?;
        Some(Item::DateTime(
            Civil {
                y,
                m,
                d,
                h,
                i,
                s: sec,
            },
            0,
        ))
    },
    // 2008.197, 2008197
    |s| {
        let y = s.digits(4, 4)?;
        s.one(b".-");
        let n = s.digits(3, 3).filter(|n| (1..=366).contains(n))?;
        Some(Item::Date(Some(y), Some(1), Some(n)))
    },
    // 2008W27, 2008-W28-3
    |s| {
        let y = s.digits(4, 4)?;
        s.one(b"-");
        s.one(b"w")?;
        let w = s.two(53)?;
        let mut more = *s;
        more.one(b"-");
        let day = more.digits(1, 1).filter(|d| *d <= 7);
        if day.is_some() {
            *s = more;
        }
        let (y, m, d) = civil_from_days(from_iso_week(y, w, day.unwrap_or(1)));
        Some(Item::Date(Some(y), Some(m), Some(d)))
    },
    |s| Some(Item::Four(s.digits(4, 4)?)),
    // first day of, last day of
    |s| {
        let edge = s.word(&[("first", 1), ("last", 2)])?;
        (s.many(SPACE) > 0).then_some(())?;
        s.text("day")?;
        (s.many(SPACE) > 0).then_some(())?;
        s.text("of")?;
        Some(Item::Edge(edge))
    },
    // back of 7pm, front of 19
    |s| {
        let shift = s.word(&[("back", 15), ("front", -15)])?;
        s.text(" of ")?;
        let mut twelve = *s;
        let h = Scan::within(twelve.small(12), 1).and_then(|h| {
            twelve.many(SPACE);
            Some(h % 12 + if twelve.meridian()? { 12 } else { 0 })
        });
        let h = match h {
            Some(h) => {
                *s = twelve;
                h
            }
            None => s.small(24)?,
        };
        Some(Item::Around(h * 60 + shift))
    },
    // first monday of
    |s| {
        let n = s.word(ORDINALS)?;
        (s.many(SPACE) > 0).then_some(())?;
        let day = s.word(WEEKDAYS)?;
        (s.many(SPACE) > 0).then_some(())?;
        s.text("of")?;
        s.ends_word().map(|()| Item::Nth(n, day))
    },
    // next month, last monday, third week
    |s| {
        let n = s.word(ORDINALS)?;
        let this = n == 0;
        (s.many(SPACE) > 0).then_some(())?;
        let u = unit(s)?;
        if u == Unit::Week {
            return Some(Item::WeekText(n));
        }
        Some(Item::Relative(n, this, u))
    },
    // +1 week, -2days, 3 months
    |s| {
        let mut negative = false;
        // A bound, as this is tried again at each sign.
        for _ in 0..1000 {
            let Some(c) = s.one(b"+-") else { break };
            negative ^= c == b'-';
        }
        s.many(SPACE);
        let n = s.digits(1, 24)?;
        s.many(SPACE);
        let u = unit(s)?;
        Some(Item::Relative(if negative { -n } else { n }, false, u))
    },
    |s| {
        let day = s.word(WEEKDAYS)?;
        s.ends_word().map(|()| Item::Weekday(day))
    },
    |s| {
        s.text("ago")?;
        s.ends_word().map(|()| Item::Ago)
    },
    // GMT+2, +02:00, (CEST), Europe/Paris
    |s| {
        let open = s.one(b"(").is_some();
        let mut signed = *s;
        let _ = signed.text("gmt");
        if signed.peek().is_some_and(|c| c == b'+' || c == b'-') {
            let start = signed.at;
            signed.at += 1;
            signed.digits(1, 6)?;
            for _ in 0..2 {
                let mut more = signed;
                if more.one(b":").is_some() && more.two(59).is_some() {
                    signed = more;
                }
            }
            let text = std::str::from_utf8(&s.b[start..signed.at]).ok()?;
            let zone = Zone::parse_offset(text);
            *s = signed;
            if open {
                s.one(b")");
            }
            return Some(Item::Zone(zone));
        }
        let start = s.at;
        let in_name = |c: u8, at: usize| {
            c.is_ascii_alphabetic() || at > start && matches!(c, b'/' | b'_' | b'-')
        };
        // Looking further ahead at every place would take time quadratic in the text.
        while s.at - start <= LONGEST_ZONE && s.peek().is_some_and(|c| in_name(c, s.at)) {
            s.at += 1;
        }
        // A sign belongs to the name only if the name exists (`Etc/GMT+5`).
        let mut end = s.at;
        let zone = loop {
            if end == start {
                break None;
            }
            let text = std::str::from_utf8(&s.b[start..end]).ok()?;
            if text.len() <= LONGEST_ZONE
                && let Some(zone) = Zone::parse(text)
            {
                break Some(zone);
            }
            match text.rfind(['+', '-']) {
                Some(cut) => end = start + cut,
                None => break None,
            }
        };
        if zone.is_some() {
            s.at = end;
        } else {
            (s.at > start).then_some(())?;
            // The unknown name is one problem, however long it is.
            while s.peek().is_some_and(|c| in_name(c, s.at)) {
                s.at += 1;
            }
        }
        if open {
            s.one(b")");
        }
        Some(Item::Zone(zone))
    },
];

/// Longer than the name of any time zone. Each prefix of a name can cost a look into the database.
const LONGEST_ZONE: usize = 64;

pub(crate) fn parse(text: &[u8]) -> Parsed {
    let lower = text.to_ascii_lowercase();
    let mut out = Parsed::default();
    let mut s = Scan { b: &lower, at: 0 };
    let blank = |c: &u8| c.is_ascii_whitespace() || *c == 0;
    let end = lower.iter().rposition(|c| !blank(c)).map_or(0, |i| i + 1);
    s.b = &lower[..end];
    while let Some(c) = s.peek() {
        if out.errors.len() + out.warnings.len() >= MAX_PROBLEMS {
            break;
        }
        if c.is_ascii_whitespace() || c == b',' || c == b'.' && s.at > 0 {
            s.at += 1;
            continue;
        }
        let mut best: Option<(usize, Item)> = None;
        for format in FORMATS {
            let mut try_at = s;
            if let Some(item) = format(&mut try_at)
                && best.as_ref().is_none_or(|(len, _)| try_at.at > *len)
            {
                best = Some((try_at.at, item));
            }
        }
        let start = s.at;
        let Some((end, item)) = best else {
            out.errors.push((start, "Unexpected character".to_string()));
            s.at += 1;
            continue;
        };
        s.at = end;
        out.take(item, start);
    }
    if let (Some(y), Some(m), Some(d)) = (out.y, out.m, out.d)
        && (m < 1 || d < 1 || (m != 1 && d > days_in_month(y, m)) || d > 366)
    {
        out.warnings
            .push((end + 1, "The parsed date was invalid".to_string()));
    }
    if out.h == Some(24) && (out.i, out.s) != (Some(0), Some(0)) {
        out.warnings
            .push((end + 1, "The parsed time was invalid".to_string()));
    }
    out
}

impl Parsed {
    fn take(&mut self, item: Item, at: usize) {
        match item {
            Item::Date(y, m, d) => self.date(y, m, d, at),
            Item::Time(h, i, s, us) => self.time(h, i, s, us, at),
            Item::DateTime(t, us) => {
                self.date(Some(t.y), Some(t.m), Some(t.d), at);
                self.time(t.h, t.i, t.s, us, at);
            }
            Item::Four(n) => {
                if !self.has_time && n / 100 <= 24 && n % 100 < 60 {
                    self.time(n / 100, n % 100, 0, 0, at);
                } else {
                    self.y = Some(n);
                }
            }
            Item::Timestamp(s, us) => {
                self.date(Some(1970), Some(1), Some(1), at);
                self.time(0, 0, 0, 0, at);
                self.set_zone(Some(Zone::Offset(0)), at);
                self.has_relative = true;
                self.rel.s = self.rel.s.saturating_add(s);
                self.rel.us += us;
            }
            Item::Keyword(k) => {
                let shift = match k {
                    Keyword::Now => return,
                    Keyword::Noon => {
                        self.has_time = true;
                        self.set_time(12);
                        return;
                    }
                    Keyword::Today => 0,
                    Keyword::Tomorrow => 1,
                    Keyword::Yesterday => -1,
                };
                self.clear_time();
                self.has_relative |= shift != 0;
                self.rel.d += shift;
            }
            Item::Relative(n, this, unit) => self.relative(n, this, unit),
            Item::Nth(n, day) => {
                self.has_relative = true;
                self.clear_time();
                self.rel.nth = Some((n, day));
            }
            Item::Edge(edge) => {
                self.has_relative = true;
                self.rel.edge = edge;
            }
            Item::Around(minutes) => {
                self.has_time = true;
                self.set_time(minutes.div_euclid(60));
                self.i = Some(minutes.rem_euclid(60));
            }
            Item::Weekday(day) => {
                self.has_relative = true;
                self.clear_time();
                let mode = self.rel.weekday.map_or(1, |(_, mode)| mode.max(1));
                self.rel.weekday = Some((day, mode));
            }
            Item::WeekText(n) => {
                self.has_relative = true;
                self.rel.d = self.rel.d.saturating_add(n * 7);
                // `monday next week` stays within that week.
                if let Some((_, mode)) = &mut self.rel.weekday {
                    *mode = 2;
                } else {
                    self.rel.weekday = Some((1, 2));
                }
            }
            Item::Ago => self.rel.negate(),
            Item::Zone(zone) => self.set_zone(zone, at),
        }
    }

    fn date(&mut self, y: Option<i64>, m: Option<i64>, d: Option<i64>, at: usize) {
        if self.has_date {
            self.errors
                .push((at, "Double date specification".to_string()));
        }
        self.has_date = true;
        self.y = y.or(self.y);
        self.m = m.or(self.m);
        self.d = d.or(self.d);
    }

    fn time(&mut self, h: i64, i: i64, s: i64, us: i64, at: usize) {
        if self.has_time {
            self.errors
                .push((at, "Double time specification".to_string()));
        }
        self.has_time = true;
        self.set_time(h);
        (self.i, self.s, self.us) = (Some(i), Some(s), Some(us));
    }

    fn set_time(&mut self, h: i64) {
        (self.h, self.i, self.s, self.us) = (Some(h), Some(0), Some(0), Some(0));
    }

    /// Midnight, unless a time follows.
    fn clear_time(&mut self) {
        self.has_time = false;
        self.set_time(0);
    }

    fn set_zone(&mut self, zone: Option<Zone>, at: usize) {
        if self.has_zone {
            let what = "Double timezone specification".to_string();
            self.warnings.push((at, what));
            return;
        }
        if zone.is_none() {
            let what = "The timezone could not be found in the database";
            self.errors.push((at, what.to_string()));
        }
        self.has_zone = true;
        self.zone = zone;
    }

    fn relative(&mut self, n: i64, this: bool, unit: Unit) {
        self.has_relative = true;
        let rel = &mut self.rel;
        let (field, times) = match unit {
            Unit::Micro => (&mut rel.us, 1),
            Unit::Milli => (&mut rel.us, 1000),
            Unit::Second => (&mut rel.s, 1),
            Unit::Minute => (&mut rel.i, 1),
            Unit::Hour => (&mut rel.h, 1),
            Unit::Day => (&mut rel.d, 1),
            Unit::Week => (&mut rel.d, 7),
            Unit::Fortnight => (&mut rel.d, 14),
            Unit::Month => (&mut rel.m, 1),
            Unit::Year => (&mut rel.y, 1),
            Unit::Working => (&mut rel.weekdays, 1),
            Unit::Named(day) => {
                let weeks = if n > 0 { n - 1 } else { n };
                rel.d = rel.d.saturating_add(weeks.saturating_mul(7));
                rel.weekday = Some((day, i64::from(this)));
                self.clear_time();
                return;
            }
        };
        *field = field.saturating_add(n.saturating_mul(times));
    }
}
