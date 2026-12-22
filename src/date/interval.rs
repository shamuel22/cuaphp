//! Differences between instants, and ISO 8601 durations.

use super::civil::days_in_month;
use super::parse::Moment;
use super::zone::Zone;

/// Years to microseconds, whether the interval is negative, and the total number of days.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Span {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    pub h: i64,
    pub i: i64,
    pub s: i64,
    pub us: i64,
    pub invert: bool,
    pub days: Option<i64>,
}

/// Move whole units from `low` to `high` so that `low` is in `0..size`.
fn carry(low: &mut i64, high: &mut i64, size: i64) {
    *high += low.div_euclid(size);
    *low = low.rem_euclid(size);
}

pub(crate) fn diff(from: &Moment, to: &Moment) -> Span {
    let invert = (to.ts, to.us) < (from.ts, from.us);
    let (a, b) = if invert { (to, from) } else { (from, to) };
    let (la, lb) = (a.local(), b.local());
    let same_zone = match (&a.zone, &b.zone) {
        (Zone::Named(x), Zone::Named(y)) => x.name == y.name,
        _ => false,
    };
    let (oa, ob) = (a.zone.offset(a.ts), b.zone.offset(b.ts));
    let mut out = Span {
        y: lb.y - la.y,
        m: lb.m - la.m,
        d: lb.d - la.d,
        h: lb.h - la.h,
        i: lb.i - la.i,
        s: lb.s - la.s,
        us: b.us - a.us,
        invert,
        days: None,
    };
    let elapsed = b.ts - a.ts - i64::from(b.us < a.us);
    if !same_zone {
        out.s += oa - ob;
        out.days = Some(elapsed / 86_400);
    } else {
        let day = |t: &super::civil::Civil| t.days().unwrap_or(0);
        let clock = |t: &super::civil::Civil, us| (t.h, t.i, t.s, us);
        let early = clock(&lb, b.us) < clock(&la, a.us);
        out.days = Some((day(&lb) - day(&la) - i64::from(early)).max(0));
        if oa != ob && out.days == Some(0) {
            // Within a day, the clock change shows in the hours, of which there can be 24.
            let mut s = Span {
                s: b.ts - a.ts,
                us: b.us - a.us,
                invert,
                days: Some(0),
                ..Span::default()
            };
            carry(&mut s.us, &mut s.s, 1_000_000);
            carry(&mut s.s, &mut s.i, 60);
            carry(&mut s.i, &mut s.h, 60);
            return s;
        }
    }
    carry(&mut out.us, &mut out.s, 1_000_000);
    carry(&mut out.s, &mut out.i, 60);
    carry(&mut out.i, &mut out.h, 60);
    carry(&mut out.h, &mut out.d, 24);
    carry(&mut out.m, &mut out.y, 12);
    // Days are borrowed from the months before the later date, or, for a negative interval, from
    // the ones that follow the earlier date.
    let (mut y, mut m) = if invert { (la.y, la.m) } else { (lb.y, lb.m) };
    while out.d < 0 {
        if !invert {
            m -= 1;
            if m < 1 {
                (y, m) = (y - 1, 12);
            }
        }
        out.d += days_in_month(y, m);
        out.m -= 1;
        if invert {
            m += 1;
            if m > 12 {
                (y, m) = (y + 1, 1);
            }
        }
    }
    carry(&mut out.m, &mut out.y, 12);
    out
}

/// `P1Y2M10DT2H30M`, `P2W`, `P0001-02-10T02:30:00`.
pub(crate) fn parse_iso(text: &str) -> Option<Span> {
    let rest = text.strip_prefix('P')?;
    let mut out = Span::default();
    if rest.len() == 19 && rest.as_bytes()[4] == b'-' {
        let n = |a: usize, b: usize| -> Option<i64> {
            let part = rest.get(a..b)?;
            let plain = part.bytes().all(|c| c.is_ascii_digit());
            plain.then(|| part.parse().ok()).flatten()
        };
        let marks: Vec<u8> = [7, 10, 13, 16]
            .iter()
            .map(|i| rest.as_bytes()[*i])
            .collect();
        if marks != b"-T::" {
            return None;
        }
        (out.y, out.m, out.d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
        (out.h, out.i, out.s) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
        let valid = out.m <= 12 && out.d <= 31 && out.h <= 24 && out.i <= 59 && out.s <= 59;
        return valid.then_some(out);
    }
    let mut number: Option<i64> = None;
    let mut in_time = false;
    let mut last = 0;
    let mut any = false;
    for c in rest.bytes() {
        if c.is_ascii_digit() {
            let n = number.unwrap_or(0);
            number = Some(n.checked_mul(10)?.checked_add(i64::from(c - b'0'))?);
            continue;
        }
        if c == b'T' {
            if in_time || number.is_some() {
                return None;
            }
            (in_time, any) = (true, false);
            continue;
        }
        let n = number.take()?;
        let (rank, field, times) = match (in_time, c) {
            (false, b'Y') => (1, &mut out.y, 1),
            (false, b'M') => (2, &mut out.m, 1),
            (false, b'W') => (3, &mut out.d, 7),
            (false, b'D') => (4, &mut out.d, 1),
            (true, b'H') => (5, &mut out.h, 1),
            (true, b'M') => (6, &mut out.i, 1),
            (true, b'S') => (7, &mut out.s, 1),
            _ => return None,
        };
        if rank <= last {
            return None;
        }
        (last, any) = (rank, true);
        *field = field.checked_add(n.checked_mul(times)?)?;
    }
    (any && number.is_none()).then_some(out)
}
