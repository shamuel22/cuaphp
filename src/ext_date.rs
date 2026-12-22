//! Pure safe-Rust `ext-date` (`DateTimeImmutable`, `DateTime`, `DateTimeZone`, `DateInterval`,
//! `date()`, `gmdate()`, `strtotime()`, `mktime()`, `microtime()`, `hrtime()`).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::bytecode::{CallSpec, UnitId};
use crate::heap::{ObjectId, ObjectInstance};
use crate::stdlib::BuiltinOutcome;
use crate::value::Value;
use crate::vm::{CallFrame, Vm};

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn now_unix_float() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Howard Hinnant's exact civil-from-days algorithm (UTC seconds -> `(Y, M, D, h, m, s, weekday)`).
pub fn epoch_to_civil(ts: i64) -> (i64, u32, u32, u32, u32, u32, u32) {
    let days = ts.div_euclid(86_400);
    let secs_of_day = ts.rem_euclid(86_400) as u32;
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    let weekday = (days + 4).rem_euclid(7) as u32; // 0 = Sunday .. 6 = Saturday

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if mo <= 2 { y + 1 } else { y };
    (year, mo, d, h, m, s, weekday)
}

/// Howard Hinnant's exact days-from-civil algorithm (`(Y, M, D, h, m, s)` -> UTC unix seconds).
pub fn civil_to_epoch(year: i64, month: u32, day: u32, h: u32, m: u32, s: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    days * 86_400 + i64::from(h) * 3600 + i64::from(m) * 60 + i64::from(s)
}

pub fn parse_tz_offset_secs(tz: &str) -> i64 {
    let t = tz.trim();
    if t.eq_ignore_ascii_case("UTC") || t.eq_ignore_ascii_case("GMT") || t == "Z" || t.is_empty() {
        return 0;
    }
    if let Some(sign) = t.bytes().next().filter(|&b| b == b'+' || b == b'-') {
        let rest = &t[1..];
        let (hh, mm) = if let Some((a, b)) = rest.split_once(':') {
            (a.parse::<i64>().unwrap_or(0), b.parse::<i64>().unwrap_or(0))
        } else if rest.len() == 4 {
            (
                rest[0..2].parse::<i64>().unwrap_or(0),
                rest[2..4].parse::<i64>().unwrap_or(0),
            )
        } else {
            (rest.parse::<i64>().unwrap_or(0), 0)
        };
        let total = hh * 3600 + mm * 60;
        return if sign == b'-' { -total } else { total };
    }
    0
}

pub fn format_php_date(fmt: &str, ts: i64, tz_offset_secs: i64) -> String {
    let local_ts = ts.saturating_add(tz_offset_secs);
    let (year, month, day, h, m, s, wday) = epoch_to_civil(local_ts);
    let mut out = String::with_capacity(fmt.len() + 16);
    let bytes = fmt.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\\' && i + 1 < bytes.len() {
            out.push(bytes[i + 1] as char);
            i += 2;
            continue;
        }
        match c {
            b'Y' => out.push_str(&format!("{year:04}")),
            b'y' => out.push_str(&format!("{:02}", year.rem_euclid(100))),
            b'm' => out.push_str(&format!("{month:02}")),
            b'n' => out.push_str(&month.to_string()),
            b'd' => out.push_str(&format!("{day:02}")),
            b'j' => out.push_str(&day.to_string()),
            b'H' => out.push_str(&format!("{h:02}")),
            b'G' => out.push_str(&h.to_string()),
            b'i' => out.push_str(&format!("{m:02}")),
            b's' => out.push_str(&format!("{s:02}")),
            b'U' => out.push_str(&ts.to_string()),
            b'w' => out.push_str(&wday.to_string()),
            b'N' => out.push_str(&(if wday == 0 { 7 } else { wday }).to_string()),
            b'P' => {
                let sign = if tz_offset_secs < 0 { '-' } else { '+' };
                let abs = tz_offset_secs.abs();
                out.push_str(&format!("{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60));
            }
            b'O' => {
                let sign = if tz_offset_secs < 0 { '-' } else { '+' };
                let abs = tz_offset_secs.abs();
                out.push_str(&format!("{sign}{:02}{:02}", abs / 3600, (abs % 3600) / 60));
            }
            b'c' => {
                out.push_str(&format_php_date("Y-m-d\\TH:i:sP", ts, tz_offset_secs));
            }
            b'D' => {
                const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
                out.push_str(DAYS[wday as usize]);
            }
            b'M' => {
                const MONTHS: [&str; 12] = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ];
                out.push_str(MONTHS[(month.saturating_sub(1) as usize).min(11)]);
            }
            other => out.push(other as char),
        }
        i += 1;
    }
    out
}

pub fn parse_datetime_str(spec: &str, base_ts: i64) -> Option<i64> {
    let s = spec.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("now") {
        return Some(base_ts);
    }
    if let Some(rest) = s.strip_prefix('@') {
        return rest.trim().parse::<i64>().ok();
    }
    // Relative modifiers: `+5 days`, `-2 hours`, `+30 minutes`, `+10 seconds`
    if s.starts_with('+') || s.starts_with('-') {
        let parts: Vec<&str> = s.split_whitespace().collect();
        if parts.len() >= 2
            && let Ok(amount) = parts[0].parse::<i64>()
        {
            let unit = parts[1].to_ascii_lowercase();
            let mult = if unit.starts_with("sec") {
                1
            } else if unit.starts_with("min") {
                60
            } else if unit.starts_with("hour") {
                3600
            } else if unit.starts_with("day") {
                86_400
            } else if unit.starts_with("week") {
                7 * 86_400
            } else {
                return None;
            };
            return Some(base_ts.saturating_add(amount.saturating_mul(mult)));
        }
    }
    // ISO 8601 / SQL date: `YYYY-MM-DD[T| HH:MM:SS[Z|+HH:MM]]`
    if s.len() >= 10 && s.as_bytes()[4] == b'-' && s.as_bytes()[7] == b'-' {
        let year = s[0..4].parse::<i64>().ok()?;
        let month = s[5..7].parse::<u32>().ok()?;
        let day = s[8..10].parse::<u32>().ok()?;
        let (mut h, mut m, mut sec, mut tz_off) = (0u32, 0u32, 0u32, 0i64);
        if s.len() >= 19 {
            let time_part = &s[11..19];
            if time_part.as_bytes()[2] == b':' && time_part.as_bytes()[5] == b':' {
                h = time_part[0..2].parse::<u32>().ok()?;
                m = time_part[3..5].parse::<u32>().ok()?;
                sec = time_part[6..8].parse::<u32>().ok()?;
            }
            if s.len() > 19 {
                tz_off = parse_tz_offset_secs(&s[19..]);
            }
        }
        return Some(civil_to_epoch(year, month, day, h, m, sec) - tz_off);
    }
    None
}

/// `DateTimeInterface` format constants.
pub fn date_format_const(name: &[u8]) -> Option<Value> {
    let fmt: &[u8] = match name {
        b"ATOM" | b"RFC3339" | b"W3C" => b"Y-m-d\\TH:i:sP",
        b"ISO8601" => b"Y-m-d\\TH:i:sO",
        b"COOKIE" => b"l, d-M-Y H:i:s T",
        b"RFC822" | b"RFC1036" => b"D, d M y H:i:s O",
        b"RFC1123" | b"RFC2822" | b"RSS" => b"D, d M Y H:i:s O",
        b"RFC7231" => b"D, d M Y H:i:s \\G\\M\\T",
        _ => return None,
    };
    Some(Value::Bytes(fmt.to_vec()))
}

impl Vm {
    pub(crate) fn construct_date_object(
        &mut self,
        class_key: &str,
        spec: &CallSpec,
        frames: &[CallFrame],
        unit_id: UnitId,
        line: Option<u32>,
    ) -> Option<BuiltinOutcome> {
        let arg_str = |i: usize| -> String {
            spec.args
                .get(i)
                .map(|a| {
                    String::from_utf8_lossy(
                        &frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&self.heap),
                    )
                    .into_owned()
                })
                .unwrap_or_default()
        };
        match class_key {
            "datetimezone" => {
                let tz_name = {
                    let s = arg_str(0);
                    if s.is_empty() { "UTC".to_string() } else { s }
                };
                let off = parse_tz_offset_secs(&tz_name);
                let mut props = crate::tables::PropMap::new();
                props.insert(b"__tz_name".to_vec(), Value::Bytes(tz_name.into_bytes()));
                props.insert(b"__tz_offset".to_vec(), Value::Int(off));
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: b"DateTimeZone".to_vec(),
                    prop_order: vec![b"__tz_name".to_vec(), b"__tz_offset".to_vec()],
                    props,
                    destroyed: false,
                });
                Some(BuiltinOutcome::Value(Value::Object(oid)))
            }
            "dateinterval" => {
                let iso = arg_str(0);
                let secs = parse_iso_duration_secs(&iso).unwrap_or(0);
                let mut props = crate::tables::PropMap::new();
                props.insert(b"__secs".to_vec(), Value::Int(secs));
                props.insert(b"__spec".to_vec(), Value::Bytes(iso.into_bytes()));
                let oid = self.heap.alloc_object(ObjectInstance {
                    class_name: b"DateInterval".to_vec(),
                    prop_order: vec![b"__secs".to_vec(), b"__spec".to_vec()],
                    props,
                    destroyed: false,
                });
                Some(BuiltinOutcome::Value(Value::Object(oid)))
            }
            "datetimeimmutable" | "datetime" => {
                let canonical = if class_key == "datetimeimmutable" {
                    b"DateTimeImmutable".to_vec()
                } else {
                    b"DateTime".to_vec()
                };
                let time_str = arg_str(0);
                let Some(ts) = parse_datetime_str(&time_str, now_unix_secs()) else {
                    return Some(BuiltinOutcome::Throw(self.alloc_exc(
                        b"Exception",
                        format!("Failed to parse time string ({time_str})"),
                        unit_id,
                        line,
                    )));
                };
                let mut tz_name = self.default_timezone.clone();
                let mut tz_off = parse_tz_offset_secs(&tz_name);
                if let Some(tz_arg) = spec.args.get(1)
                    && let Value::Object(tz_oid) = self
                        .heap
                        .deref_value(&frames.last().unwrap().regs[tz_arg.reg.0 as usize])
                {
                    let tz_obj = self.heap.object(*tz_oid);
                    if let Some(Value::Bytes(n)) = tz_obj.props.get(b"__tz_name".as_slice()) {
                        tz_name = String::from_utf8_lossy(n).into_owned();
                    }
                    if let Some(Value::Int(o)) = tz_obj.props.get(b"__tz_offset".as_slice()) {
                        tz_off = *o;
                    }
                }
                let oid = self.make_date_obj(canonical, ts, tz_name, tz_off);
                Some(BuiltinOutcome::Value(Value::Object(oid)))
            }
            _ => None,
        }
    }

    pub(crate) fn call_date_object_method(
        &mut self,
        oid: ObjectId,
        ckey: &str,
        mlower: &[u8],
        spec: &CallSpec,
        frames: &[CallFrame],
    ) -> Option<BuiltinOutcome> {
        let arg_str = |this: &Self, i: usize| -> String {
            spec.args
                .get(i)
                .map(|a| {
                    String::from_utf8_lossy(
                        &frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&this.heap),
                    )
                    .into_owned()
                })
                .unwrap_or_default()
        };
        match ckey {
            "datetimezone" => match mlower {
                b"getname" => {
                    let n = self
                        .heap
                        .object(oid)
                        .props
                        .get(b"__tz_name".as_slice())
                        .cloned()
                        .unwrap_or_else(|| Value::Bytes(b"UTC".to_vec()));
                    Some(BuiltinOutcome::Value(n))
                }
                _ => Some(BuiltinOutcome::Undefined),
            },
            "dateinterval" => Some(BuiltinOutcome::Undefined),
            "datetimeimmutable" | "datetime" => {
                let is_immutable = ckey == "datetimeimmutable";
                let (ts, tz_name, tz_off) = {
                    let props = &self.heap.object(oid).props;
                    let t = match props.get(b"__ts".as_slice()) {
                        Some(Value::Int(n)) => *n,
                        _ => 0,
                    };
                    let n = match props.get(b"__tz_name".as_slice()) {
                        Some(Value::Bytes(b)) => String::from_utf8_lossy(b).into_owned(),
                        _ => "UTC".to_string(),
                    };
                    let o = match props.get(b"__tz_offset".as_slice()) {
                        Some(Value::Int(n)) => *n,
                        _ => 0,
                    };
                    (t, n, o)
                };
                match mlower {
                    b"gettimestamp" => Some(BuiltinOutcome::Value(Value::Int(ts))),
                    b"format" => {
                        let fmt = arg_str(self, 0);
                        let s = format_php_date(&fmt, ts, tz_off);
                        Some(BuiltinOutcome::Value(Value::Bytes(s.into_bytes())))
                    }
                    b"modify" => {
                        let mod_str = arg_str(self, 0);
                        let new_ts = parse_datetime_str(&mod_str, ts).unwrap_or(ts);
                        if is_immutable {
                            let new_oid = self.make_date_obj(
                                b"DateTimeImmutable".to_vec(),
                                new_ts,
                                tz_name,
                                tz_off,
                            );
                            Some(BuiltinOutcome::Value(Value::Object(new_oid)))
                        } else {
                            self.heap
                                .object_mut(oid)
                                .props
                                .insert(b"__ts".to_vec(), Value::Int(new_ts));
                            self.heap.retain_object(oid);
                            Some(BuiltinOutcome::Value(Value::Object(oid)))
                        }
                    }
                    b"add" | b"sub" => {
                        let delta = spec.args.first().map_or(0, |a| {
                            if let Value::Object(iv_oid) = self
                                .heap
                                .deref_value(&frames.last().unwrap().regs[a.reg.0 as usize])
                            {
                                match self.heap.object(*iv_oid).props.get(b"__secs".as_slice()) {
                                    Some(Value::Int(n)) => *n,
                                    _ => 0,
                                }
                            } else {
                                0
                            }
                        });
                        let new_ts = if mlower == b"add" {
                            ts.saturating_add(delta)
                        } else {
                            ts.saturating_sub(delta)
                        };
                        if is_immutable {
                            let new_oid = self.make_date_obj(
                                b"DateTimeImmutable".to_vec(),
                                new_ts,
                                tz_name,
                                tz_off,
                            );
                            Some(BuiltinOutcome::Value(Value::Object(new_oid)))
                        } else {
                            self.heap
                                .object_mut(oid)
                                .props
                                .insert(b"__ts".to_vec(), Value::Int(new_ts));
                            self.heap.retain_object(oid);
                            Some(BuiltinOutcome::Value(Value::Object(oid)))
                        }
                    }
                    b"settimezone" => {
                        let (new_name, new_off) =
                            spec.args.first().map_or((tz_name.clone(), tz_off), |a| {
                                if let Value::Object(tz_oid) = self
                                    .heap
                                    .deref_value(&frames.last().unwrap().regs[a.reg.0 as usize])
                                {
                                    let p = &self.heap.object(*tz_oid).props;
                                    let n = match p.get(b"__tz_name".as_slice()) {
                                        Some(Value::Bytes(b)) => {
                                            String::from_utf8_lossy(b).into_owned()
                                        }
                                        _ => "UTC".to_string(),
                                    };
                                    let o = match p.get(b"__tz_offset".as_slice()) {
                                        Some(Value::Int(i)) => *i,
                                        _ => 0,
                                    };
                                    (n, o)
                                } else {
                                    (tz_name.clone(), tz_off)
                                }
                            });
                        if is_immutable {
                            let new_oid = self.make_date_obj(
                                b"DateTimeImmutable".to_vec(),
                                ts,
                                new_name,
                                new_off,
                            );
                            Some(BuiltinOutcome::Value(Value::Object(new_oid)))
                        } else {
                            let p = &mut self.heap.object_mut(oid).props;
                            p.insert(b"__tz_name".to_vec(), Value::Bytes(new_name.into_bytes()));
                            p.insert(b"__tz_offset".to_vec(), Value::Int(new_off));
                            self.heap.retain_object(oid);
                            Some(BuiltinOutcome::Value(Value::Object(oid)))
                        }
                    }
                    _ => Some(BuiltinOutcome::Undefined),
                }
            }
            _ => None,
        }
    }

    fn make_date_obj(
        &mut self,
        class_name: Vec<u8>,
        ts: i64,
        tz_name: String,
        tz_off: i64,
    ) -> ObjectId {
        let mut props = crate::tables::PropMap::new();
        props.insert(b"__ts".to_vec(), Value::Int(ts));
        props.insert(b"__tz_name".to_vec(), Value::Bytes(tz_name.into_bytes()));
        props.insert(b"__tz_offset".to_vec(), Value::Int(tz_off));
        self.heap.alloc_object(ObjectInstance {
            class_name,
            prop_order: vec![
                b"__ts".to_vec(),
                b"__tz_name".to_vec(),
                b"__tz_offset".to_vec(),
            ],
            props,
            destroyed: false,
        })
    }

    pub(crate) fn try_invoke_date_builtin(
        &mut self,
        lower: &[u8],
        spec: &CallSpec,
        frames: &[CallFrame],
    ) -> Option<BuiltinOutcome> {
        let arg_str = |this: &Self, i: usize| -> String {
            spec.args
                .get(i)
                .map(|a| {
                    String::from_utf8_lossy(
                        &frames.last().unwrap().regs[a.reg.0 as usize].to_echo_bytes(&this.heap),
                    )
                    .into_owned()
                })
                .unwrap_or_default()
        };
        let arg_i = |this: &Self, i: usize, def: i64| -> i64 {
            spec.args.get(i).map_or(def, |a| {
                frames.last().unwrap().regs[a.reg.0 as usize].to_int(&this.heap)
            })
        };
        match lower {
            b"date" => {
                let fmt = arg_str(self, 0);
                let ts = if spec.args.len() > 1 {
                    arg_i(self, 1, now_unix_secs())
                } else {
                    now_unix_secs()
                };
                let off = parse_tz_offset_secs(&self.default_timezone);
                Some(BuiltinOutcome::Value(Value::Bytes(
                    format_php_date(&fmt, ts, off).into_bytes(),
                )))
            }
            b"gmdate" => {
                let fmt = arg_str(self, 0);
                let ts = if spec.args.len() > 1 {
                    arg_i(self, 1, now_unix_secs())
                } else {
                    now_unix_secs()
                };
                Some(BuiltinOutcome::Value(Value::Bytes(
                    format_php_date(&fmt, ts, 0).into_bytes(),
                )))
            }
            b"strtotime" => {
                let s = arg_str(self, 0);
                let base = if spec.args.len() > 1 {
                    arg_i(self, 1, now_unix_secs())
                } else {
                    now_unix_secs()
                };
                match parse_datetime_str(&s, base) {
                    Some(ts) => Some(BuiltinOutcome::Value(Value::Int(ts))),
                    None => Some(BuiltinOutcome::Value(Value::Bool(false))),
                }
            }
            b"mktime" => {
                let h = arg_i(self, 0, 0).max(0) as u32;
                let m = arg_i(self, 1, 0).max(0) as u32;
                let s = arg_i(self, 2, 0).max(0) as u32;
                let mo = arg_i(self, 3, 1).max(1) as u32;
                let d = arg_i(self, 4, 1).max(1) as u32;
                let y = arg_i(self, 5, 1970);
                Some(BuiltinOutcome::Value(Value::Int(civil_to_epoch(
                    y, mo, d, h, m, s,
                ))))
            }
            b"microtime" => {
                let as_float = spec.args.first().is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let f = now_unix_float();
                if as_float {
                    Some(BuiltinOutcome::Value(Value::Float(f)))
                } else {
                    let secs = f.trunc() as i64;
                    let frac = f - f.trunc();
                    Some(BuiltinOutcome::Value(Value::Bytes(
                        format!("{frac:.8} {secs}").into_bytes(),
                    )))
                }
            }
            b"hrtime" => {
                let as_num = spec.args.first().is_some_and(|a| {
                    frames.last().unwrap().regs[a.reg.0 as usize].to_bool(&self.heap)
                });
                let nanos = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos() as i64);
                if as_num {
                    Some(BuiltinOutcome::Value(Value::Int(nanos)))
                } else {
                    let mut arr = crate::heap::PhpArray::new();
                    arr.push(Value::Int(nanos / 1_000_000_000));
                    arr.push(Value::Int(nanos % 1_000_000_000));
                    Some(BuiltinOutcome::Value(Value::Array(
                        self.heap.alloc_array(arr),
                    )))
                }
            }
            b"date_default_timezone_set" => {
                let tz = arg_str(self, 0);
                if !tz.is_empty() {
                    self.default_timezone = tz;
                }
                Some(BuiltinOutcome::Value(Value::Bool(true)))
            }
            b"date_default_timezone_get" => Some(BuiltinOutcome::Value(Value::Bytes(
                self.default_timezone.as_bytes().to_vec(),
            ))),
            _ => None,
        }
    }
}

fn parse_iso_duration_secs(spec: &str) -> Option<i64> {
    let rest = spec.strip_prefix('P')?;
    let mut total = 0i64;
    let mut in_time = false;
    let mut num = 0i64;
    for ch in rest.chars() {
        if ch == 'T' {
            in_time = true;
            continue;
        }
        if ch.is_ascii_digit() {
            num = num * 10 + i64::from((ch as u8) - b'0');
            continue;
        }
        let mult = match (in_time, ch) {
            (false, 'D') => 86_400,
            (false, 'W') => 7 * 86_400,
            (false, 'M') => 30 * 86_400,
            (false, 'Y') => 365 * 86_400,
            (true, 'H') => 3600,
            (true, 'M') => 60,
            (true, 'S') => 1,
            _ => 0,
        };
        total += num * mult;
        num = 0;
    }
    Some(total)
}
