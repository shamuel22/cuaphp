//! `date()` formats.

use super::civil::{Civil, days_from_civil, days_in_month, is_leap, iso_week, weekday};
use super::zone::{Zone, show_offset};

pub(crate) const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];
pub(crate) const MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

pub(crate) fn format(fmt: &[u8], ts: i64, micros: i64, zone: &Zone) -> Vec<u8> {
    let period = zone.at(ts);
    let t = Civil::from_seconds(ts.saturating_add(period.offset));
    let days = days_from_civil(t.y, t.m, t.d);
    let dow = weekday(days) as usize;
    let hour12 = if t.h % 12 == 0 { 12 } else { t.h % 12 };
    let mut out = Vec::with_capacity(fmt.len() * 2);
    let mut chars = fmt.iter();
    while let Some(c) = chars.next() {
        let text = match c {
            b'd' => format!("{:02}", t.d),
            b'D' => DAYS[dow][..3].to_string(),
            b'j' => t.d.to_string(),
            b'l' => DAYS[dow].to_string(),
            b'S' => match t.d {
                1 | 21 | 31 => "st",
                2 | 22 => "nd",
                3 | 23 => "rd",
                _ => "th",
            }
            .to_string(),
            b'w' => dow.to_string(),
            b'N' => (if dow == 0 { 7 } else { dow }).to_string(),
            b'z' => (days - days_from_civil(t.y, 1, 1)).to_string(),
            b'W' => format!("{:02}", iso_week(days).1),
            b'o' => iso_week(days).0.to_string(),
            b'F' => MONTHS[t.m as usize - 1].to_string(),
            b'm' => format!("{:02}", t.m),
            b'M' => MONTHS[t.m as usize - 1][..3].to_string(),
            b'n' => t.m.to_string(),
            b't' => days_in_month(t.y, t.m).to_string(),
            b'L' => i64::from(is_leap(t.y)).to_string(),
            b'y' => format!("{:02}", t.y % 100),
            b'Y' | b'x' | b'X' => {
                let sign = match (c, t.y) {
                    (_, ..0) => "-",
                    (b'X', _) | (b'x', 10_000..) => "+",
                    _ => "",
                };
                format!("{sign}{:04}", t.y.unsigned_abs())
            }
            b'a' => (if t.h < 12 { "am" } else { "pm" }).to_string(),
            b'A' => (if t.h < 12 { "AM" } else { "PM" }).to_string(),
            b'B' => {
                let beat = (ts.rem_euclid(86_400) + 3600) * 10 / 864;
                format!("{:03}", beat % 1000)
            }
            b'g' => hour12.to_string(),
            b'G' => t.h.to_string(),
            b'h' => format!("{hour12:02}"),
            b'H' => format!("{:02}", t.h),
            b'i' => format!("{:02}", t.i),
            b's' => format!("{:02}", t.s),
            b'u' => format!("{micros:06}"),
            b'v' => format!("{:03}", micros / 1000),
            b'I' => i64::from(period.dst).to_string(),
            b'p' if period.offset == 0 && matches!(&zone.name()[..], "UTC" | "Z" | "+00:00") => {
                "Z".to_string()
            }
            b'P' | b'p' => show_offset(period.offset / 60 * 60, ":"),
            b'O' => show_offset(period.offset / 60 * 60, ""),
            b'T' => period.abbr.clone(),
            b'e' => zone.name(),
            b'Z' => period.offset.to_string(),
            b'c' => {
                out.extend(format!("{:04}", t.y).bytes());
                out.extend(format(b"-m-d\\TH:i:sP", ts, micros, zone));
                continue;
            }
            b'r' => {
                out.extend(format(b"D, d M ", ts, micros, zone));
                out.extend(format!("{:04}", t.y).bytes());
                out.extend(format(b" H:i:s O", ts, micros, zone));
                continue;
            }
            b'U' => ts.to_string(),
            b'\\' => {
                out.extend(chars.next());
                continue;
            }
            other => {
                out.push(*other);
                continue;
            }
        };
        out.extend_from_slice(text.as_bytes());
    }
    out
}
