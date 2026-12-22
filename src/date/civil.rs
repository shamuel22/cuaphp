//! Proleptic Gregorian calendar arithmetic.

/// Years beyond this cannot be a timestamp in 64 bits.
pub(crate) const MAX_YEAR: i64 = 292_277_026_596;

/// A local date and time. Fields may be out of range until [`Civil::seconds`] normalizes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Civil {
    pub y: i64,
    pub m: i64,
    pub d: i64,
    pub h: i64,
    pub i: i64,
    pub s: i64,
}

/// Days since 1970-01-01 of a date whose month is in `1..=12`; the day may be anything.
pub(crate) fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Years start in March here, so that the leap day comes last.
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let year = y.rem_euclid(400);
    let day = (153 * ((m + 9) % 12) + 2) / 5;
    era * 146_097 + year * 365 + year / 4 - year / 100 + day + d - 1 - 719_468
}

pub(crate) fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let n = z.rem_euclid(146_097);
    let year = (n - n / 1460 + n / 36_524 - n / 146_096) / 365;
    let day = n - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let d = day - (153 * month + 2) / 5 + 1;
    let m = if month < 10 { month + 3 } else { month - 9 };
    (era * 400 + year + i64::from(m <= 2), m, d)
}

/// 0 is Sunday.
pub(crate) fn weekday(days: i64) -> i64 {
    (days + 4).rem_euclid(7)
}

pub(crate) fn is_leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

pub(crate) fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 => 28 + i64::from(is_leap(y)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

pub(crate) fn year_of(seconds: i64) -> i64 {
    civil_from_days(seconds.div_euclid(86_400)).0
}

/// ISO 8601 year and week of a day.
pub(crate) fn iso_week(days: i64) -> (i64, i64) {
    // The week belongs to the year of its Thursday.
    let thursday = days - (weekday(days) + 6) % 7 + 3;
    let year = civil_from_days(thursday).0;
    (year, (thursday - days_from_civil(year, 1, 1)) / 7 + 1)
}

/// Day number of a day of an ISO week; Monday is 1.
pub(crate) fn from_iso_week(year: i64, week: i64, day: i64) -> i64 {
    let fourth = days_from_civil(year, 1, 4);
    let monday = fourth - (weekday(fourth) + 6) % 7;
    monday + (week - 1) * 7 + day - 1
}

impl Civil {
    pub fn from_seconds(seconds: i64) -> Self {
        let (y, m, d) = civil_from_days(seconds.div_euclid(86_400));
        let t = seconds.rem_euclid(86_400);
        Self {
            y,
            m,
            d,
            h: t / 3600,
            i: t / 60 % 60,
            s: t % 60,
        }
    }

    /// Days since the epoch, normalizing the month. `None` if the year is out of range.
    pub fn days(&self) -> Option<i64> {
        let months = self.m.checked_sub(1)?;
        let y = self.y.checked_add(months.div_euclid(12))?;
        if y.abs() > MAX_YEAR || self.d.abs() > MAX_YEAR * 366 {
            return None;
        }
        Some(days_from_civil(y, months.rem_euclid(12) + 1, self.d))
    }

    /// Seconds since the epoch, as if the local time were UTC.
    pub fn seconds(&self) -> Option<i64> {
        self.days()?
            .checked_mul(86_400)?
            .checked_add(self.h.checked_mul(3600)?)?
            .checked_add(self.i.checked_mul(60)?)?
            .checked_add(self.s)
    }
}
