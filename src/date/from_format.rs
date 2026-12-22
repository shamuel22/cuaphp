//! `DateTime::createFromFormat()`.

use super::civil::{Civil, civil_from_days, days_from_civil, days_in_month, weekday};
use super::format::{DAYS, MONTHS};
use super::parse::Moment;
use super::zone::Zone;

type Problem = (usize, String);

#[derive(Debug, Default)]
pub(crate) struct Fields {
    pub y: Option<i64>,
    pub m: Option<i64>,
    pub d: Option<i64>,
    pub h: Option<i64>,
    pub i: Option<i64>,
    pub s: Option<i64>,
    pub us: Option<i64>,
    pub zone: Option<Zone>,
    pub ts: Option<i64>,
    /// Named day to move forward to.
    pub weekday: Option<i64>,
    pub warnings: Vec<Problem>,
    pub errors: Vec<Problem>,
}

struct Input<'a> {
    b: &'a [u8],
    at: usize,
}

impl Input<'_> {
    fn number(&mut self, max: usize) -> Option<(i64, usize)> {
        let rest = &self.b[self.at..];
        let n = rest
            .iter()
            .take(max)
            .take_while(|c| c.is_ascii_digit())
            .count();
        if n == 0 {
            return None;
        }
        self.at += n;
        let text = std::str::from_utf8(&rest[..n]).ok()?;
        Some((text.parse().ok()?, n))
    }

    /// Index of the name here: the full one or its first three letters.
    fn name(&mut self, names: &[&str]) -> Option<usize> {
        let rest = &self.b[self.at..];
        let starts = |w: &str| {
            rest.get(..w.len())
                .is_some_and(|r| r.eq_ignore_ascii_case(w.as_bytes()))
        };
        let (i, len) = names.iter().enumerate().find_map(|(i, w)| {
            let len = [w.len(), 3].into_iter().find(|n| starts(&w[..*n]))?;
            Some((i, len))
        })?;
        self.at += len;
        Some(i)
    }
}

pub(crate) fn parse(format: &[u8], text: &[u8]) -> Fields {
    let mut out = Fields::default();
    let mut t = Input { b: text, at: 0 };
    let mut pm: Option<bool> = None;
    let mut day_of_year: Option<i64> = None;
    let mut reset = false;
    let mut f = 0;
    const SEPARATORS: &[u8] = b";:/.,-()";
    while f < format.len() {
        let c = format[f];
        let at = t.at;
        if t.at >= text.len() && !matches!(c, b'!' | b'|' | b'+' | b'*' | b' ') {
            break;
        }
        f += 1;
        let mut fail = |what: &str| out.errors.push((at, what.to_string()));
        match c {
            b'd' | b'j' => match t.number(2) {
                Some((n, _)) => out.d = Some(n),
                None => fail("A two digit day could not be found"),
            },
            b'S' => {
                let suffix = text.get(t.at..t.at + 2).map(<[u8]>::to_ascii_lowercase);
                match suffix.as_deref() {
                    Some(b"st" | b"nd" | b"rd" | b"th") => t.at += 2,
                    _ => fail("A textual day suffix could not be found"),
                }
            }
            b'z' if out.y.is_none() => {
                fail("A 'day of year' can only come after a year has been found");
            }
            b'z' => match t.number(3) {
                Some((n, _)) => day_of_year = Some(n),
                None => fail("A three digit day-of-year could not be found"),
            },
            b'm' | b'n' => match t.number(2) {
                Some((n, _)) => out.m = Some(n),
                None => fail("A two digit month could not be found"),
            },
            b'M' | b'F' => match t.name(&MONTHS) {
                Some(i) => out.m = Some(i as i64 + 1),
                None => fail("A textual month could not be found"),
            },
            b'D' | b'l' => match t.name(&DAYS) {
                Some(day) => out.weekday = Some(day as i64),
                None => fail("A textual day could not be found"),
            },
            b'y' => match t.number(2) {
                Some((n, 2)) => out.y = Some(if n < 70 { 2000 + n } else { 1900 + n }),
                _ => fail("A two digit year could not be found"),
            },
            b'Y' => match t.number(4) {
                Some((n, _)) => out.y = Some(n),
                None => fail("A four digit year could not be found"),
            },
            b'x' | b'X' => {
                let negative = match text.get(t.at) {
                    Some(b'-') => true,
                    Some(b'+') => false,
                    _ => {
                        t.at = t.at.wrapping_sub(1);
                        false
                    }
                };
                t.at = t.at.wrapping_add(1);
                match t.number(19) {
                    Some((n, _)) => out.y = Some(if negative { -n } else { n }),
                    None => fail("An expanded digit year could not be found"),
                }
            }
            b'g' | b'h' => match t.number(2) {
                Some((n, _)) if (1..=12).contains(&n) => out.h = Some(n),
                Some(_) => fail("Hour cannot be higher than 12"),
                None => fail("A two digit hour could not be found"),
            },
            b'G' | b'H' => match t.number(2) {
                Some((n, _)) => out.h = Some(n),
                None => fail("A two digit hour could not be found"),
            },
            b'a' | b'A' => {
                let rest = text[t.at..].to_ascii_lowercase();
                let found = [
                    (&b"am"[..], false),
                    (b"pm", true),
                    (b"a.m.", false),
                    (b"p.m.", true),
                ];
                match found.iter().find(|(w, _)| rest.starts_with(w)) {
                    _ if out.h.is_none() => {
                        fail("Meridian can only come after an hour has been found")
                    }
                    Some((w, is_pm)) => {
                        t.at += w.len();
                        pm = Some(*is_pm);
                    }
                    None => fail("A meridian could not be found"),
                }
            }
            b'i' => match t.number(2) {
                Some((n, 2)) if n < 60 => out.i = Some(n),
                Some((_, 2)) => fail("A two digit minute could not be found"),
                _ => fail("A two digit minute could not be found"),
            },
            b's' => match t.number(2) {
                Some((n, 2)) => out.s = Some(n),
                _ => fail("A two digit second could not be found"),
            },
            b'u' | b'v' => {
                let max = if c == b'u' { 6 } else { 3 };
                match t.number(max) {
                    Some((n, len)) => out.us = Some(n * 10i64.pow(6 - len as u32)),
                    None if c == b'u' => fail("A six digit microsecond could not be found"),
                    None => fail("A three digit millisecond could not be found"),
                }
            }
            b'U' => {
                let negative = text.get(t.at) == Some(&b'-');
                t.at += usize::from(negative);
                match t.number(19) {
                    Some((n, _)) => {
                        out.ts = Some(if negative { -n } else { n });
                        (out.y, out.m, out.d) = (None, None, None);
                        (out.h, out.i, out.s) = (None, None, None);
                        out.zone = Some(Zone::Offset(0));
                    }
                    None => fail("A unix timestamp could not be found"),
                }
            }
            b'e' | b'T' | b'O' | b'P' | b'p' => {
                let rest = &text[t.at..];
                let open = usize::from(rest.first() == Some(&b'('));
                let len = rest[open..]
                    .iter()
                    .take_while(|c| c.is_ascii_alphanumeric() || b"+-:/_".contains(c))
                    .count();
                let name = String::from_utf8_lossy(&rest[open..open + len]).into_owned();
                let name = match name.get(..3) {
                    Some(g) if g.eq_ignore_ascii_case("gmt") && name.len() > 3 => {
                        name[3..].to_string()
                    }
                    _ => name,
                };
                match Zone::parse(&name) {
                    Some(zone) => {
                        t.at += open + len;
                        t.at += usize::from(open == 1 && text.get(t.at) == Some(&b')'));
                        out.zone = Some(zone);
                    }
                    None => {
                        fail("The timezone could not be found in the database");
                    }
                }
            }
            b'!' => {
                out = Fields {
                    warnings: std::mem::take(&mut out.warnings),
                    errors: std::mem::take(&mut out.errors),
                    ..Fields::default()
                };
                reset = true;
            }
            b'|' => reset = true,
            b'?' => t.at += 1,
            b'*' => {
                while t.at < text.len()
                    && !b" ,;:/.\\()-".contains(&text[t.at])
                    && !text[t.at].is_ascii_digit()
                {
                    t.at += 1;
                }
            }
            b'#' => match text.get(t.at) {
                Some(c) if SEPARATORS.contains(c) => t.at += 1,
                _ => fail("The separation symbol ([;:/.,-]) could not be found"),
            },
            b' ' => {
                let start = t.at;
                while text.get(t.at).is_some_and(|c| matches!(c, b' ' | b'\t')) {
                    t.at += 1;
                }
                if start == t.at && t.at < text.len() {
                    fail("The separation symbol could not be found");
                }
            }
            b'+' => {
                if t.at < text.len() {
                    out.warnings.push((t.at, "Trailing data".to_string()));
                    t.at = text.len();
                }
            }
            b'\\' => {
                let wanted = format.get(f);
                f += 1;
                if wanted == text.get(t.at) {
                    t.at += 1;
                } else {
                    fail("The escaped character could not be found");
                }
            }
            c if SEPARATORS.contains(&c) => {
                if text[t.at] == c {
                    t.at += 1;
                } else {
                    fail("The separation symbol could not be found");
                }
            }
            c => {
                if text[t.at] == c {
                    t.at += 1;
                } else {
                    fail("The format separator does not match");
                }
            }
        }
        if !out.errors.is_empty() {
            break;
        }
    }
    if out.errors.is_empty() {
        if t.at < text.len() {
            out.errors.push((t.at, "Trailing data".to_string()));
        } else {
            let left = &format[f.min(format.len())..];
            reset |= left.iter().any(|c| matches!(c, b'!' | b'|'));
            if left.iter().any(|c| !b"!|+* ".contains(c)) {
                let what = "Not enough data available to satisfy format";
                out.errors.push((t.at, what.to_string()));
            }
        }
    }
    if let (Some(pm), Some(h)) = (pm, out.h) {
        out.h = Some(h % 12 + if pm { 12 } else { 0 });
    }
    if let (Some(n), Some(y)) = (day_of_year, out.y) {
        let (y, m, d) = civil_from_days(days_from_civil(y, 1, 1) + n);
        (out.y, out.m, out.d) = (Some(y), Some(m), Some(d));
    }
    if out.h.is_some() || out.i.is_some() || out.s.is_some() || out.us.is_some() {
        for field in [&mut out.h, &mut out.i, &mut out.s, &mut out.us] {
            field.get_or_insert(0);
        }
    }
    if reset && out.ts.is_none() {
        out.y.get_or_insert(1970);
        for field in [&mut out.m, &mut out.d] {
            field.get_or_insert(1);
        }
        for field in [&mut out.h, &mut out.i, &mut out.s, &mut out.us] {
            field.get_or_insert(0);
        }
    }
    let bad_date = matches!((out.y, out.m, out.d), (Some(y), Some(m), Some(d))
        if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m));
    let bad_time = out.h.is_some_and(|h| h > 23)
        || out.i.is_some_and(|i| i > 59)
        || out.s.is_some_and(|s| s > 59);
    if out.errors.is_empty() {
        if bad_time {
            out.warnings
                .push((text.len(), "The parsed time was invalid".to_string()));
        }
        if bad_date {
            out.warnings
                .push((text.len(), "The parsed date was invalid".to_string()));
        }
    }
    out
}

impl Fields {
    pub fn resolve(&self, now: &Moment) -> Option<Moment> {
        let zone = self.zone.clone().unwrap_or_else(|| now.zone.clone());
        if let Some(ts) = self.ts {
            return Some(Moment {
                ts,
                us: self.us.unwrap_or(0),
                zone,
            });
        }
        let base = Moment {
            zone,
            ..now.clone()
        };
        let t = base.local();
        let t = Civil {
            y: self.y.unwrap_or(t.y),
            m: self.m.unwrap_or(t.m),
            d: self.d.unwrap_or(t.d),
            h: self.h.unwrap_or(t.h),
            i: self.i.unwrap_or(t.i),
            s: self.s.unwrap_or(t.s),
        };
        let t = match (self.weekday, t.days()) {
            (Some(day), Some(days)) => Civil {
                d: t.d + (day - weekday(days)).rem_euclid(7),
                ..t
            },
            _ => t,
        };
        let any = [self.y, self.m, self.d].iter().any(Option::is_some);
        let us = self.us.unwrap_or(if any { 0 } else { now.us });
        let summer = self.zone.is_some();
        let ts = base.zone.to_utc(t.seconds()?, summer);
        Some(Moment { ts, us, ..base })
    }
}
