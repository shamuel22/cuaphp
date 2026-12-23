//! `date`: date strings, formats, time zones, and the arithmetic behind the date classes, which
//! are written in PHP (`prelude/date.php`). They keep an instant as seconds, microseconds, and
//! an encoded zone, and call the `__date_*` functions here.

mod civil;
mod format;
mod from_format;
mod interval;
mod parse;
mod zone;

use std::time::{SystemTime, UNIX_EPOCH};

use crate::heap::{ArrayKey, ObjectInstance, PhpArray};
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::{E_NOTICE, Vm};
use civil::{Civil, days_from_civil, days_in_month, from_iso_week, weekday};
use from_format::Fields;
use parse::{Moment, Parsed, Relative};
use zone::Zone;

/// Warnings and errors of the last date string, for `date_get_last_errors()`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Problems {
    warnings: Vec<(usize, String)>,
    errors: Vec<(usize, String)>,
}

fn since_epoch() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

pub fn now_unix_secs() -> i64 {
    since_epoch().as_secs() as i64
}

pub fn now_unix_float() -> f64 {
    since_epoch().as_secs_f64()
}

/// `gmdate()`.
pub(crate) fn utc_date(format: &str, ts: i64) -> String {
    let text = format::format(format.as_bytes(), ts, 0, &Zone::Offset(0));
    String::from_utf8_lossy(&text).into_owned()
}

fn default_zone(vm: &Vm) -> Zone {
    Zone::identifier(&vm.default_timezone).unwrap_or_else(Zone::utc)
}

/// Whether `date.timezone` accepts a name.
pub(crate) fn is_identifier(name: &str) -> bool {
    Zone::identifier(name).is_some()
}

/// Format with argument 0. One character can become 32, as in `c` with a long zone name.
fn formatted(
    vm: &mut Vm,
    c: &mut Call,
    ts: i64,
    micros: i64,
    zone: &Zone,
) -> Result<Vec<u8>, Fail> {
    vm.reserve_memory(c.frames, c.bytes(0).len().saturating_mul(32))?;
    Ok(format::format(c.bytes(0), ts, micros, zone))
}

/// Format, timestamp and forwarding of `date()` and `gmdate()`.
fn date(vm: &mut Vm, c: &mut Call, zone: &Zone) -> NativeResult {
    let ts = if c.given(1) {
        c.int(1, 0)
    } else {
        now_unix_secs()
    };
    Ok(string(formatted(vm, c, ts, 0, zone)?))
}

/// `mktime()` and `gmmktime()`: what is not given comes from the current time.
fn mktime(c: &Call, zone: &Zone) -> Value {
    let now = Moment {
        ts: now_unix_secs(),
        us: 0,
        zone: zone.clone(),
    };
    let t = now.local();
    let year = match (c.given(5), c.int(5, 0)) {
        (false, _) => t.y,
        (_, y @ 0..70) => y + 2000,
        (_, y @ 70..=100) => y + 1900,
        (_, y) => y,
    };
    let t = Civil {
        y: year,
        m: c.int(3, t.m),
        d: c.int(4, t.d),
        h: c.int(0, 0),
        i: c.int(1, t.i),
        s: c.int(2, t.s),
    };
    now.at_local(&t, 0)
        .map_or(Value::Bool(false), |m| Value::Int(m.ts))
}

fn idate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let format = c.bytes(0).to_vec();
    let [code] = format[..] else {
        c.warn(vm, "idate format is one char");
        return Ok(Value::Bool(false));
    };
    if !b"BdhHiILmNosStUwWyYzZ".contains(&code) || code == b'S' {
        c.warn(vm, "Unrecognized date format token");
        return Ok(Value::Bool(false));
    }
    let ts = if c.given(1) {
        c.int(1, 0)
    } else {
        now_unix_secs()
    };
    let text = format::format(&[code], ts, 0, &default_zone(vm));
    let n = String::from_utf8_lossy(&text).parse().unwrap_or(0);
    Ok(Value::Int(n))
}

fn text_key(name: &str) -> ArrayKey {
    ArrayKey::Bytes(name.as_bytes().to_vec())
}

fn map(vm: &mut Vm, items: Vec<(&str, Value)>) -> Value {
    let mut out = PhpArray::new();
    for (k, v) in items {
        out.insert(text_key(k), v);
    }
    array_value(vm, out)
}

fn list(vm: &mut Vm, items: Vec<Value>) -> Value {
    let mut out = PhpArray::new();
    for v in items {
        out.push(v);
    }
    array_value(vm, out)
}

fn getdate(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let ts = c.int(0, now_unix_secs());
    let zone = default_zone(vm);
    let t = Moment { ts, us: 0, zone }.local();
    let days = days_from_civil(t.y, t.m, t.d);
    let dow = weekday(days);
    let mut out = PhpArray::new();
    for (k, v) in [
        ("seconds", Value::Int(t.s)),
        ("minutes", Value::Int(t.i)),
        ("hours", Value::Int(t.h)),
        ("mday", Value::Int(t.d)),
        ("wday", Value::Int(dow)),
        ("mon", Value::Int(t.m)),
        ("year", Value::Int(t.y)),
        ("yday", Value::Int(days - days_from_civil(t.y, 1, 1))),
        ("weekday", string(format::DAYS[dow as usize])),
        ("month", string(format::MONTHS[t.m as usize - 1])),
    ] {
        out.insert(text_key(k), v);
    }
    out.insert(ArrayKey::Int(0), Value::Int(ts));
    Ok(array_value(vm, out))
}

fn localtime(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let ts = c.int(0, now_unix_secs());
    let zone = default_zone(vm);
    let dst = zone.at(ts).dst;
    let t = Moment { ts, us: 0, zone }.local();
    let days = days_from_civil(t.y, t.m, t.d);
    let named = c.boolean(1, false);
    let mut out = PhpArray::new();
    for (i, (k, v)) in [
        ("tm_sec", t.s),
        ("tm_min", t.i),
        ("tm_hour", t.h),
        ("tm_mday", t.d),
        ("tm_mon", t.m - 1),
        ("tm_year", t.y - 1900),
        ("tm_wday", weekday(days)),
        ("tm_yday", days - days_from_civil(t.y, 1, 1)),
        ("tm_isdst", i64::from(dst)),
    ]
    .into_iter()
    .enumerate()
    {
        let key = if named {
            text_key(k)
        } else {
            ArrayKey::Int(i as i64)
        };
        out.insert(key, Value::Int(v));
    }
    Ok(array_value(vm, out))
}

fn strtotime(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let now = Moment {
        ts: c.int(1, now_unix_secs()),
        us: 0,
        zone: default_zone(vm),
    };
    let parsed = parse::parse(c.bytes(0));
    if c.bytes(0).is_empty() || !parsed.errors.is_empty() {
        return Ok(Value::Bool(false));
    }
    let found = parsed.resolve(&now, false);
    Ok(found.map_or(Value::Bool(false), |m| Value::Int(m.ts)))
}

fn microtime(c: &Call) -> Value {
    let now = since_epoch();
    if c.boolean(0, false) {
        // Microseconds, as PHP has them.
        return Value::Float(now.as_micros() as f64 / 1e6);
    }
    string(format!("0.{:06}00 {}", now.subsec_micros(), now.as_secs()))
}

fn hrtime(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let now = cuaphp_os::monotonic_time();
    if c.boolean(0, false) {
        return Ok(Value::Int(now.as_nanos() as i64));
    }
    let parts = vec![
        Value::Int(now.as_secs() as i64),
        Value::Int(i64::from(now.subsec_nanos())),
    ];
    Ok(list(vm, parts))
}

fn set_default(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = c.text(0);
    match Zone::identifier(&name) {
        Some(zone) => {
            vm.default_timezone = zone.name();
            Ok(Value::Bool(true))
        }
        None => {
            let msg = format!("date_default_timezone_set(): Timezone ID '{name}' is invalid");
            c.raise(vm, E_NOTICE, msg);
            Ok(Value::Bool(false))
        }
    }
}

// --- Support for the classes ---

/// The instant in arguments `i..i + 3`: seconds, microseconds, zone.
fn moment(c: &Call, i: usize) -> Moment {
    Moment {
        ts: c.int(i, 0),
        us: c.int(i + 1, 0),
        zone: Zone::decode(&c.text(i + 2)),
    }
}

/// The current time in the zone of argument `i`, or in the default one.
fn current(vm: &Vm, c: &Call, i: usize) -> Moment {
    let now = since_epoch();
    Moment {
        ts: now.as_secs() as i64,
        us: i64::from(now.subsec_micros()),
        zone: if c.given(i) {
            Zone::decode(&c.text(i))
        } else {
            default_zone(vm)
        },
    }
}

fn state(vm: &mut Vm, m: &Moment) -> Value {
    let parts = vec![Value::Int(m.ts), Value::Int(m.us), string(m.zone.encode())];
    list(vm, parts)
}

fn state_or_false(vm: &mut Vm, m: Option<Moment>) -> NativeResult {
    Ok(m.map_or(Value::Bool(false), |m| state(vm, &m)))
}

/// `at position 0 (x): message`, as PHP reports the first problem of a date string.
fn describe(text: &[u8], (at, what): &(usize, String)) -> String {
    let c = text.get(*at).map_or('\0', |c| char::from(*c));
    format!("at position {at} ({c}): {what}")
}

/// Arguments: text, the instant it is relative to (null: now), its microseconds, and the zone.
fn date_parse_state(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let base = if c.given(1) {
        moment(c, 1)
    } else {
        current(vm, c, 3)
    };
    let text = c.bytes(0).to_vec();
    let parsed = parse::parse(&text);
    vm.date_problems = Some(Problems {
        warnings: parsed.warnings.clone(),
        errors: parsed.errors.clone(),
    });
    if let Some(first) = parsed.errors.first() {
        return Ok(string(describe(&text, first)));
    }
    match parsed.resolve(&base, c.given(1)) {
        Some(m) => Ok(state(vm, &m)),
        None => Ok(string(
            "at position 0 (\0): Epoch doesn't fit in a PHP integer",
        )),
    }
}

fn from_format_state(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let base = current(vm, c, 2);
    let fields = from_format::parse(c.bytes(0), c.bytes(1));
    vm.date_problems = Some(Problems {
        warnings: fields.warnings.clone(),
        errors: fields.errors.clone(),
    });
    let found = fields.errors.is_empty().then(|| fields.resolve(&base));
    state_or_false(vm, found.flatten())
}

/// Replace the date (arguments 3 to 5) or the time (6 to 9) of an instant.
fn set_fields(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let m = moment(c, 0);
    let now = m.local();
    let t = Civil {
        y: c.int(3, now.y),
        m: c.int(4, now.m),
        d: c.int(5, now.d),
        h: c.int(6, now.h),
        i: c.int(7, now.i),
        s: c.int(8, now.s),
    };
    let us = c.int(9, m.us);
    let t = Civil {
        s: t.s.saturating_add(us.div_euclid(1_000_000)),
        ..t
    };
    let found = m.at_local(&t, us.rem_euclid(1_000_000));
    state_or_false(vm, found)
}

fn set_iso_date(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let m = moment(c, 0);
    let (year, week, day) = (c.int(3, 0), c.int(4, 1), c.int(5, 1));
    let limit = civil::MAX_YEAR;
    if [year, week, day].iter().any(|n| n.abs() > limit) {
        return Ok(Value::Bool(false));
    }
    let days = from_iso_week(year, week, day);
    let (y, month, d) = civil::civil_from_days(days);
    let t = Civil {
        y,
        m: month,
        d,
        ..m.local()
    };
    let found = m.at_local(&t, m.us);
    state_or_false(vm, found)
}

/// Add years to microseconds, given with their signs.
fn add(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let m = moment(c, 0);
    let rel = Relative {
        y: c.int(3, 0),
        m: c.int(4, 0),
        d: c.int(5, 0),
        h: c.int(6, 0),
        i: c.int(7, 0),
        s: c.int(8, 0),
        us: c.int(9, 0),
        ..Relative::default()
    };
    let found = if (rel.y, rel.m, rel.d) == (0, 0, 0) {
        // Purely elapsed time: the wall clock does not matter, not even where it repeats.
        let us = m.us + rel.us;
        let seconds = (|| {
            m.ts.checked_add(rel.h.checked_mul(3600)?)?
                .checked_add(rel.i.checked_mul(60)?)?
                .checked_add(rel.s)?
                .checked_add(us.div_euclid(1_000_000))
        })();
        seconds.map(|ts| (ts, us.rem_euclid(1_000_000)))
    } else {
        rel.apply(m.local(), m.us, &m.zone, true, m.zone.at(m.ts).dst)
    };
    let zone = m.zone;
    state_or_false(vm, found.map(|(ts, us)| Moment { ts, us, zone }))
}

/// Add the relative part of a text, weekdays included.
fn relative(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let m = moment(c, 0);
    let rel = Relative {
        edge: 0,
        ..parse::parse(c.bytes(3)).rel
    };
    let summer = m.zone.at(m.ts).dst;
    let found = rel.apply(m.local(), m.us, &m.zone, true, summer);
    let zone = m.zone;
    state_or_false(vm, found.map(|(ts, us)| Moment { ts, us, zone }))
}

fn interval_values(vm: &mut Vm, s: &interval::Span) -> Value {
    let items = vec![
        ("y", Value::Int(s.y)),
        ("m", Value::Int(s.m)),
        ("d", Value::Int(s.d)),
        ("h", Value::Int(s.h)),
        ("i", Value::Int(s.i)),
        ("s", Value::Int(s.s)),
        ("f", Value::Float(s.us as f64 / 1e6)),
        ("invert", Value::Int(i64::from(s.invert))),
        ("days", s.days.map_or(Value::Bool(false), Value::Int)),
    ];
    map(vm, items)
}

/// Relative text as interval fields, or the problem as text.
fn interval_from_text(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let text = c.bytes(0).to_vec();
    if text.is_empty() {
        return Ok(string(
            "Unknown or bad format () at position 0 (\0): Empty string",
        ));
    }
    let parsed = parse::parse(&text);
    let shown = String::from_utf8_lossy(&text);
    if let Some(first) = parsed.errors.first() {
        let what = describe(&text, first);
        return Ok(string(format!("Unknown or bad format ({shown}) {what}")));
    }
    if parsed.is_absolute() {
        return Ok(string(format!(
            "String '{shown}' contains non-relative elements"
        )));
    }
    let r = &parsed.rel;
    let span = interval::Span {
        y: r.y,
        m: r.m,
        d: r.d,
        h: r.h,
        i: r.i,
        s: r.s,
        us: r.us,
        invert: false,
        days: None,
    };
    Ok(interval_values(vm, &span))
}

fn transitions(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let zone = Zone::decode(&c.text(0));
    let (from, to) = (c.int(1, i64::MIN), c.int(2, 2_147_483_647));
    let Zone::Named(data) = &zone else {
        return Ok(Value::Bool(false));
    };
    let first = data.at(from).clone();
    let mut rows = vec![(from, first)];
    let later = data.transitions_between(from.saturating_add(1), to);
    rows.extend(later.into_iter().map(|(t, p)| (t, p.clone())));
    let mut out = Vec::with_capacity(rows.len());
    for (ts, p) in rows {
        let time = format::format(b"Y-m-d\\TH:i:sP", ts, 0, &Zone::Offset(0));
        out.push(map(
            vm,
            vec![
                ("ts", Value::Int(ts)),
                ("time", string(time)),
                ("offset", Value::Int(p.offset)),
                ("isdst", Value::Bool(p.dst)),
                ("abbr", string(p.abbr)),
            ],
        ));
    }
    Ok(list(vm, out))
}

fn location(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let name = Zone::decode(&c.text(0)).name();
    let Some((_, country, place, comments)) = zone::places().iter().find(|p| p.0 == name) else {
        return Ok(Value::Bool(false));
    };
    // `+4852+00220` or `+404251-0740023`: degrees, minutes, and maybe seconds.
    let degrees = |s: &str, whole: usize| -> f64 {
        let (sign, digits) = s.split_at(1);
        let n = |r: std::ops::Range<usize>| -> f64 {
            digits.get(r).and_then(|d| d.parse().ok()).unwrap_or(0.0)
        };
        let value = n(0..whole) + n(whole..whole + 2) / 60.0 + n(whole + 2..whole + 4) / 3600.0;
        // PHP has five decimals, cut off.
        let value = (value * 1e5).trunc() / 1e5;
        if sign == "-" { -value } else { value }
    };
    let split = place[1..].find(['+', '-']).map_or(place.len(), |i| i + 1);
    let (lat, long) = place.split_at(split);
    let items = vec![
        ("country_code", string(country.as_str())),
        ("latitude", Value::Float(degrees(lat, 2))),
        ("longitude", Value::Float(degrees(long, 3))),
        ("comments", string(comments.as_str())),
    ];
    Ok(map(vm, items))
}

fn identifiers(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let group = c.int(0, 2047);
    let names: Vec<&str> = if group == 4096 {
        let country = c.text(1);
        if country.len() != 2 {
            let what = "must be a two-letter ISO 3166-1 compatible country code when argument #1 ($timezoneGroup) is DateTimeZone::PER_COUNTRY";
            return Err(c.value_error(vm, 1, "countryCode", what));
        }
        let of = zone::places()
            .iter()
            .filter(|p| p.1.eq_ignore_ascii_case(&country));
        of.map(|p| p.0.as_str()).collect()
    } else if group == 4095 {
        zone::all_names().collect()
    } else {
        const GROUPS: [&str; 10] = [
            "Africa/",
            "America/",
            "Antarctica/",
            "Arctic/",
            "Asia/",
            "Atlantic/",
            "Australia/",
            "Europe/",
            "Indian/",
            "Pacific/",
        ];
        let wanted = |name: &str| {
            let i = GROUPS.iter().position(|g| name.starts_with(g));
            i.is_some_and(|i| group >> i & 1 == 1)
        };
        let places = zone::places().iter().map(|p| p.0.as_str());
        let utc = (group & 1024 != 0).then_some("UTC");
        places.filter(|n| wanted(n)).chain(utc).collect()
    };
    let names = names.into_iter().map(string).collect();
    Ok(list(vm, names))
}

fn name_from_abbr(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let _ = &vm;
    let (abbr, offset, dst) = (c.text(0).to_ascii_lowercase(), c.int(1, -1), c.int(2, -1));
    if abbr == "utc" {
        return Ok(string("UTC"));
    }
    if let Some(found) = zone::ABBREVIATIONS.iter().find(|a| a.0 == abbr) {
        return Ok(string(found.3));
    }
    let mut known = zone::BY_OFFSET.iter();
    let found = known.find(|a| offset != -1 && a.0 == offset && (dst == -1 || a.1 == (dst != 0)));
    Ok(found.map_or(Value::Bool(false), |a| string(a.2)))
}

fn problems(
    vm: &mut Vm,
    warnings: &[(usize, String)],
    errors: &[(usize, String)],
) -> Vec<(&'static str, Value)> {
    let mut group = |items: &[(usize, String)]| {
        let mut out = PhpArray::new();
        for (at, what) in items {
            out.insert(ArrayKey::Int(*at as i64), string(what.as_str()));
        }
        (Value::Int(items.len() as i64), array_value(vm, out))
    };
    let (warning_count, warnings) = group(warnings);
    let (error_count, errors) = group(errors);
    vec![
        ("warning_count", warning_count),
        ("warnings", warnings),
        ("error_count", error_count),
        ("errors", errors),
    ]
}

/// Result of `date_parse()` and `date_parse_from_format()`.
fn describe_fields(vm: &mut Vm, f: Fields, has_zone: bool, rel: Option<&Relative>) -> Value {
    let field = |v: Option<i64>| v.map_or(Value::Bool(false), Value::Int);
    let mut items = vec![
        ("year", field(f.y)),
        ("month", field(f.m)),
        ("day", field(f.d)),
        ("hour", field(f.h)),
        ("minute", field(f.i)),
        ("second", field(f.s)),
        (
            "fraction",
            f.us.map_or(Value::Bool(false), |us| Value::Float(us as f64 / 1e6)),
        ),
    ];
    items.extend(problems(vm, &f.warnings, &f.errors));
    items.push(("is_localtime", Value::Bool(has_zone)));
    if has_zone && f.zone.is_none() {
        items.push(("zone_type", Value::Int(0)));
    }
    if let Some(zone) = &f.zone {
        items.push(("zone_type", Value::Int(zone.kind())));
        match zone {
            Zone::Offset(offset) => {
                items.push(("zone", Value::Int(*offset)));
                items.push(("is_dst", Value::Bool(false)));
            }
            Zone::Abbr { name, offset, dst } => {
                let standard = offset - if *dst { 3600 } else { 0 };
                items.push(("zone", Value::Int(standard)));
                items.push(("is_dst", Value::Bool(*dst)));
                items.push(("tz_abbr", string(name.as_str())));
            }
            Zone::Named(z) => {
                if z.name == "UTC" {
                    items.push(("tz_abbr", string("UTC")));
                }
                items.push(("tz_id", string(z.name.as_str())));
            }
        }
    }
    if let Some(r) = rel {
        let mut parts = vec![
            ("year", Value::Int(r.y)),
            ("month", Value::Int(r.m)),
            ("day", Value::Int(r.d)),
            ("hour", Value::Int(r.h)),
            ("minute", Value::Int(r.i)),
            ("second", Value::Int(r.s)),
        ];
        if let Some((day, _)) = r.weekday {
            parts.push(("weekday", Value::Int(day)));
        }
        if r.weekdays != 0 {
            parts.push(("weekdays", Value::Int(r.weekdays)));
        }
        match r.edge {
            1 => parts.push(("first_day_of_month", Value::Bool(true))),
            2 => parts.push(("last_day_of_month", Value::Bool(true))),
            _ => {}
        }
        items.push(("relative", map(vm, parts)));
    }
    map(vm, items)
}

fn date_parse(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mut p: Parsed = parse::parse(c.bytes(0));
    if c.bytes(0).is_empty() {
        p.errors.push((0, "Empty string".to_string()));
    }
    if let Some((n, day)) = p.rel.nth {
        p.rel.d += 7 * if n > 0 { n - 1 } else { n };
        p.rel.weekday = Some((day, 0));
    }
    let fields = Fields {
        y: p.y,
        m: p.m,
        d: p.d,
        h: p.h,
        i: p.i,
        s: p.s,
        us: p.us,
        zone: p.zone,
        ts: None,
        weekday: None,
        warnings: p.warnings,
        errors: p.errors,
    };
    let rel = p.has_relative.then_some(&p.rel);
    Ok(describe_fields(vm, fields, p.has_zone, rel))
}

/// Pass a procedural function on to its method in `prelude/date.php`.
fn forward(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let count = (0..c.args.len())
        .rev()
        .find(|i| c.given(*i))
        .map_or(0, |i| i + 1);
    let args: Vec<Value> = c.args[..count].to_vec();
    for arg in &args {
        vm.heap.retain_value(arg);
    }
    let target = string(format!("__DateApi::{}", c.name));
    c.invoke(vm, &target, args)
}

/// The properties PHP shows for a date object instead of its private state. The date classes
/// all keep their state in properties with these names.
pub(crate) fn view(object: &ObjectInstance) -> Option<Vec<(Vec<u8>, Value)>> {
    if let Some(Value::Bool(true)) = object.props.get(b"from_string".as_slice()) {
        let text = object.props.get(b"date_string".as_slice())?.clone();
        return Some(vec![
            (b"from_string".to_vec(), Value::Bool(true)),
            (b"date_string".to_vec(), text),
        ]);
    }
    let Value::Bytes(zone) = member(object, "__zone")? else {
        // Its constructor has not run.
        return Some(Vec::new());
    };
    let zone = Zone::decode(&String::from_utf8_lossy(zone));
    let mut out = Vec::with_capacity(3);
    if let Some((ts, us)) = instant(object) {
        let date = format::format(b"x-m-d H:i:s.u", ts, us, &zone);
        out.push((b"date".to_vec(), string(date)));
    }
    out.push((b"timezone_type".to_vec(), Value::Int(zone.kind())));
    out.push((b"timezone".to_vec(), string(zone.name())));
    Some(out)
}

/// A private member of a date class. In objects of subclasses, its name contains the class.
fn member<'a>(object: &'a ObjectInstance, name: &str) -> Option<&'a Value> {
    object.props.get(name.as_bytes()).or_else(|| {
        ["DateTimeImmutable", "DateTime", "DateTimeZone"]
            .iter()
            .find_map(|class| object.props.get(format!("\0{class}\0{name}").as_bytes()))
    })
}

/// Whether [`view`] replaces this property of a date object.
pub(crate) fn is_state(object: &ObjectInstance, name: &[u8]) -> bool {
    if member(object, "__zone").is_some() {
        let name = name.rsplit(|b| *b == 0).next().unwrap_or_default();
        return matches!(name, b"__ts" | b"__us" | b"__zone");
    }
    const INTERVAL: [&[u8]; 11] = [
        b"y",
        b"m",
        b"d",
        b"h",
        b"i",
        b"s",
        b"f",
        b"invert",
        b"days",
        b"from_string",
        b"date_string",
    ];
    INTERVAL.contains(&name)
}

/// The instant of a date object, for comparisons.
pub(crate) fn instant(object: &ObjectInstance) -> Option<(i64, i64)> {
    match (member(object, "__ts")?, member(object, "__us")?) {
        (Value::Int(ts), Value::Int(us)) => Some((*ts, *us)),
        _ => None,
    }
}

/// Whether two objects are intervals, which PHP refuses to compare.
pub(crate) fn are_intervals(a: &ObjectInstance, b: &ObjectInstance) -> bool {
    let is_interval = |o: &ObjectInstance| {
        let has = |name: &[u8]| o.props.contains_key(name);
        has(b"from_string") && has(b"invert") && has(b"days")
    };
    is_interval(a) && is_interval(b)
}

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("time()", |_, _| Ok(Value::Int(now_unix_secs()))),
    ("microtime(bool $as_float = false)", |_, c| Ok(microtime(c))),
    ("hrtime(bool $as_number = false)", hrtime),
    ("date(string $format, ?int $timestamp = null)", |vm, c| { let zone = default_zone(vm); date(vm, c, &zone) }),
    ("gmdate(string $format, ?int $timestamp = null)", |vm, c| date(vm, c, &Zone::gmt())),
    ("idate(string $format, ?int $timestamp = null)", idate),
    ("mktime(int $hour, ?int $minute = null, ?int $second = null, ?int $month = null, ?int $day = null, ?int $year = null)", |vm, c| Ok(mktime(c, &default_zone(vm)))),
    ("gmmktime(int $hour, ?int $minute = null, ?int $second = null, ?int $month = null, ?int $day = null, ?int $year = null)", |_, c| Ok(mktime(c, &Zone::utc()))),
    ("checkdate(int $month, int $day, int $year)", |_, c| {
        let (m, d, y) = (c.int(0, 0), c.int(1, 0), c.int(2, 0));
        let valid = (1..=12).contains(&m) && (1..=32767).contains(&y) && d >= 1 && d <= days_in_month(y, m);
        Ok(Value::Bool(valid))
    }),
    ("getdate(?int $timestamp = null)", getdate),
    ("localtime(?int $timestamp = null, bool $associative = false)", localtime),
    ("strtotime(string $datetime, ?int $baseTimestamp = null)", strtotime),
    ("date_default_timezone_get()", |vm, _| Ok(string(vm.default_timezone.clone()))),
    ("date_default_timezone_set(string $timezoneId)", set_default),
    ("date_parse(string $datetime)", date_parse),
    ("date_parse_from_format(string $format, string $datetime)", |vm, c| {
        let fields = from_format::parse(c.bytes(0), c.bytes(1));
        let has_zone = fields.zone.is_some();
        Ok(describe_fields(vm, fields, has_zone, None))
    }),
    ("date_get_last_errors()", |vm, _| {
        let Some(p) = vm.date_problems.clone().filter(|p| !p.warnings.is_empty() || !p.errors.is_empty()) else {
            return Ok(Value::Bool(false));
        };
        let items = problems(vm, &p.warnings, &p.errors);
        Ok(map(vm, items))
    }),
    ("timezone_identifiers_list(int $timezoneGroup = DateTimeZone::ALL, ?string $countryCode = null)", identifiers),
    ("timezone_name_from_abbr(string $abbr, int $utcOffset = -1, int $isDST = -1)", name_from_abbr),
    ("date_create(string $datetime = \"now\", ?DateTimeZone $timezone = null)", forward),
    ("date_create_immutable(string $datetime = \"now\", ?DateTimeZone $timezone = null)", forward),
    ("date_create_from_format(string $format, string $datetime, ?DateTimeZone $timezone = null)", forward),
    ("date_create_immutable_from_format(string $format, string $datetime, ?DateTimeZone $timezone = null)", forward),
    ("date_format(DateTimeInterface $object, string $format)", forward),
    ("date_modify(DateTime $object, string $modifier)", forward),
    ("date_add(DateTime $object, DateInterval $interval)", forward),
    ("date_sub(DateTime $object, DateInterval $interval)", forward),
    ("date_diff(DateTimeInterface $baseObject, DateTimeInterface $targetObject, bool $absolute = false)", forward),
    ("date_timezone_get(DateTimeInterface $object)", forward),
    ("date_timezone_set(DateTime $object, DateTimeZone $timezone)", forward),
    ("date_offset_get(DateTimeInterface $object)", forward),
    ("date_time_set(DateTime $object, int $hour, int $minute, int $second = 0, int $microsecond = 0)", forward),
    ("date_date_set(DateTime $object, int $year, int $month, int $day)", forward),
    ("date_isodate_set(DateTime $object, int $year, int $week, int $dayOfWeek = 1)", forward),
    ("date_timestamp_set(DateTime $object, int $timestamp)", forward),
    ("date_timestamp_get(DateTimeInterface $object)", forward),
    ("date_interval_create_from_date_string(string $datetime)", forward),
    ("date_interval_format(DateInterval $object, string $format)", forward),
    ("timezone_open(string $timezone)", forward),
    ("timezone_name_get(DateTimeZone $object)", forward),
    ("timezone_offset_get(DateTimeZone $object, DateTimeInterface $datetime)", forward),
    ("timezone_transitions_get(DateTimeZone $object, int $timestampBegin = PHP_INT_MIN, int $timestampEnd = 2147483647)", forward),
    ("timezone_location_get(DateTimeZone $object)", forward),
    // Used by the classes only.
    ("__date_parse(string $text, ?int $ts, int $us, ?string $zone)", date_parse_state),
    ("__date_from_format(string $format, string $text, ?string $zone)", from_format_state),
    ("__date_format(string $format, int $ts, int $us, string $zone)", |vm, c| {
        let m = moment(c, 1);
        Ok(string(formatted(vm, c, m.ts, m.us, &m.zone)?))
    }),
    ("__date_zone(string $name)", |_, c| Ok(Zone::parse(&c.text(0)).map_or(Value::Bool(false), |z| string(z.encode())))),
    ("__date_offset(int $ts, string $zone)", |_, c| Ok(Value::Int(Zone::decode(&c.text(1)).offset(c.int(0, 0))))),
    ("__date_set(int $ts, int $us, string $zone, ?int $y = null, ?int $m = null, ?int $d = null, ?int $h = null, ?int $i = null, ?int $s = null, ?int $f = null)", set_fields),
    ("__date_set_iso(int $ts, int $us, string $zone, int $y, int $w, int $d)", set_iso_date),
    ("__date_add(int $ts, int $us, string $zone, int $y, int $m, int $d, int $h, int $i, int $s, int $f)", add),
    ("__date_diff(int $ts, int $us, string $zone, int $ts2, int $us2, string $zone2)", |vm, c| {
        let span = interval::diff(&moment(c, 0), &moment(c, 3));
        Ok(interval_values(vm, &span))
    }),
    ("__date_interval(string $iso)", |vm, c| match interval::parse_iso(&c.text(0)) {
        Some(span) => Ok(interval_values(vm, &span)),
        None => Ok(Value::Bool(false)),
    }),
    ("__date_is_special(string $text)", |_, c| Ok(Value::Bool(parse::parse(c.bytes(0)).rel.is_special()))),
    ("__date_relative(int $ts, int $us, string $zone, string $text)", relative),
    ("__date_interval_text(string $text)", interval_from_text),
    ("__date_transitions(string $zone, int $from, int $to)", transitions),
    ("__date_location(string $zone)", location),
];
