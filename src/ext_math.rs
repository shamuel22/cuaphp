//! Math functions of `ext-standard`, and the generator behind `mt_rand()`.

use crate::ext_hash::os_random_bytes;
use crate::native::{Call, NativeDecl, NativeResult, string};
use crate::value::{Number, Value};
use crate::vm::{E_DEPRECATED, Vm};
use std::cmp::Ordering;

#[rustfmt::skip]
pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    ("abs(int|float $num)", |_, c| Ok(match c.args[0] {
        Value::Int(n) => n.checked_abs().map_or(Value::Float(-(n as f64)), Value::Int),
        ref v => Value::Float(float(v).abs()),
    })),
    ("ceil(int|float $num)", |_, c| Ok(Value::Float(float(&c.args[0]).ceil()))),
    ("floor(int|float $num)", |_, c| Ok(Value::Float(float(&c.args[0]).floor()))),
    ("round(int|float $num, int $precision = 0, mixed $mode = RoundingMode::HalfAwayFromZero)", round),
    ("pow(mixed $num, mixed $exponent)", |vm, c| {
        let args = c.args.clone();
        Ok(vm.pow_values(&args[0], &args[1]))
    }),
    ("fpow(float $num, float $exponent)", |_, c| Ok(Value::Float(float(&c.args[0]).powf(float(&c.args[1]))))),
    ("intdiv(int $num1, int $num2)", intdiv),
    ("fmod(float $num1, float $num2)", |_, c| Ok(Value::Float(float(&c.args[0]) % float(&c.args[1])))),
    ("fdiv(float $num1, float $num2)", |_, c| Ok(Value::Float(float(&c.args[0]) / float(&c.args[1])))),
    ("sqrt(float $num)", |_, c| real(c, f64::sqrt)),
    ("exp(float $num)", |_, c| real(c, f64::exp)),
    ("expm1(float $num)", |_, c| real(c, f64::exp_m1)),
    ("log10(float $num)", |_, c| real(c, f64::log10)),
    ("log1p(float $num)", |_, c| real(c, f64::ln_1p)),
    ("log(float $num, float $base = M_E)", log),
    ("sin(float $num)", |_, c| real(c, f64::sin)),
    ("cos(float $num)", |_, c| real(c, f64::cos)),
    ("tan(float $num)", |_, c| real(c, f64::tan)),
    ("asin(float $num)", |_, c| real(c, f64::asin)),
    ("acos(float $num)", |_, c| real(c, f64::acos)),
    ("atan(float $num)", |_, c| real(c, f64::atan)),
    ("atan2(float $y, float $x)", |_, c| Ok(Value::Float(float(&c.args[0]).atan2(float(&c.args[1]))))),
    ("sinh(float $num)", |_, c| real(c, f64::sinh)),
    ("cosh(float $num)", |_, c| real(c, f64::cosh)),
    ("tanh(float $num)", |_, c| real(c, f64::tanh)),
    ("asinh(float $num)", |_, c| real(c, f64::asinh)),
    ("acosh(float $num)", |_, c| real(c, f64::acosh)),
    ("atanh(float $num)", |_, c| real(c, f64::atanh)),
    ("deg2rad(float $num)", |_, c| real(c, |f| f / 180.0 * std::f64::consts::PI)),
    ("rad2deg(float $num)", |_, c| real(c, |f| f / std::f64::consts::PI * 180.0)),
    ("hypot(float $x, float $y)", |_, c| Ok(Value::Float(float(&c.args[0]).hypot(float(&c.args[1]))))),
    ("pi()", |_, _| Ok(Value::Float(std::f64::consts::PI))),
    ("is_nan(float $num)", |_, c| Ok(Value::Bool(float(&c.args[0]).is_nan()))),
    ("is_infinite(float $num)", |_, c| Ok(Value::Bool(float(&c.args[0]).is_infinite()))),
    ("is_finite(float $num)", |_, c| Ok(Value::Bool(float(&c.args[0]).is_finite()))),
    ("bindec(string $binary_string)", |vm, c| { let t = c.bytes(0).to_vec(); Ok(parse_base(vm, c, &t, 2)) }),
    ("octdec(string $octal_string)", |vm, c| { let t = c.bytes(0).to_vec(); Ok(parse_base(vm, c, &t, 8)) }),
    ("hexdec(string $hex_string)", |vm, c| { let t = c.bytes(0).to_vec(); Ok(parse_base(vm, c, &t, 16)) }),
    ("decbin(int $num)", |_, c| Ok(string(format!("{:b}", c.int(0, 0))))),
    ("decoct(int $num)", |_, c| Ok(string(format!("{:o}", c.int(0, 0))))),
    ("dechex(int $num)", |_, c| Ok(string(format!("{:x}", c.int(0, 0))))),
    ("base_convert(string $num, int $from_base, int $to_base)", base_convert),
    ("mt_srand(?int $seed = null, int $mode = MT_RAND_MT19937)", mt_srand),
    ("srand(?int $seed = null, int $mode = MT_RAND_MT19937)", mt_srand),
    ("mt_rand(int $min = UNKNOWN, int $max = UNKNOWN)", |vm, c| mt_rand(vm, c, false)),
    ("rand(int $min = UNKNOWN, int $max = UNKNOWN)", |vm, c| mt_rand(vm, c, true)),
    ("mt_getrandmax()", |_, _| Ok(Value::Int(i64::from(i32::MAX)))),
    ("getrandmax()", |_, _| Ok(Value::Int(i64::from(i32::MAX)))),
    ("lcg_value()", |vm, c| {
        c.raise(vm, E_DEPRECATED, "Function lcg_value() is deprecated since 8.4, use \\Random\\Randomizer::getFloat() instead".into());
        Ok(Value::Float(f64::from(vm.random.next()) / 4_294_967_296.0))
    }),
];

fn float(v: &Value) -> f64 {
    match v {
        Value::Int(n) => *n as f64,
        Value::Float(f) => *f,
        _ => 0.0,
    }
}

fn real(c: &Call, f: fn(f64) -> f64) -> NativeResult {
    Ok(Value::Float(f(float(&c.args[0]))))
}

fn log(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let x = float(&c.args[0]);
    if !c.has(1) {
        return Ok(Value::Float(x.ln()));
    }
    let base = float(&c.args[1]);
    if base <= 0.0 {
        return Err(c.value_error(vm, 1, "base", "must be greater than 0"));
    }
    Ok(Value::Float(if base == 2.0 {
        x.log2()
    } else if base == 10.0 {
        x.log10()
    } else if base == 1.0 {
        f64::NAN
    } else {
        x.ln() / base.ln()
    }))
}

fn intdiv(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (a, b) = (c.int(0, 0), c.int(1, 0));
    if b == 0 {
        return Err(c.throw(vm, b"DivisionByZeroError", "Division by zero"));
    }
    match a.checked_div(b) {
        Some(n) => Ok(Value::Int(n)),
        None => {
            let msg = "Division of PHP_INT_MIN by -1 is not an integer";
            Err(c.throw(vm, b"ArithmeticError", msg))
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Rounding {
    HalfUp,
    HalfDown,
    HalfEven,
    HalfOdd,
    Ceiling,
    Floor,
    TowardZero,
    AwayFromZero,
}

fn round(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let mode = match c.args.get(2) {
        None | Some(Value::Undefined) => Rounding::HalfUp,
        Some(Value::Object(oid)) => {
            let case = vm.heap.object(*oid).props.get(b"name").cloned();
            match case.map(|v| v.to_echo_bytes(&vm.heap)).as_deref() {
                Some(b"HalfTowardsZero") => Rounding::HalfDown,
                Some(b"HalfEven") => Rounding::HalfEven,
                Some(b"HalfOdd") => Rounding::HalfOdd,
                Some(b"TowardsZero") => Rounding::TowardZero,
                Some(b"AwayFromZero") => Rounding::AwayFromZero,
                Some(b"NegativeInfinity") => Rounding::Floor,
                Some(b"PositiveInfinity") => Rounding::Ceiling,
                _ => Rounding::HalfUp,
            }
        }
        Some(v) => match v.to_int(&vm.heap) {
            1 => Rounding::HalfUp,
            2 => Rounding::HalfDown,
            3 => Rounding::HalfEven,
            4 => Rounding::HalfOdd,
            _ => {
                let what = "must be a valid rounding mode (RoundingMode::*)";
                return Err(c.value_error(vm, 2, "mode", what));
            }
        },
    };
    let places = c.int(1, 0).clamp(-i64::from(i32::MAX), i64::from(i32::MAX)) as i32;
    Ok(Value::Float(match c.args[0] {
        Value::Int(n) if places >= 0 => n as f64,
        ref v => round_to(float(v), places, mode),
    }))
}

/// Rounds the shortest decimal number that reads back as `value`, digit by digit. So 0.285, whose
/// binary value is slightly less, counts as exactly halfway between 0.28 and 0.29.
pub(crate) fn round_to(value: f64, places: i32, mode: Rounding) -> f64 {
    if !value.is_finite() || value == 0.0 {
        return value;
    }
    let text = format!("{:e}", value.abs());
    let (mantissa, exponent) = text.split_once('e').expect("scientific notation");
    let mut digits: Vec<u8> = mantissa.bytes().filter(u8::is_ascii_digit).collect();
    let before_point = exponent.parse::<i64>().expect("decimal exponent") + 1;
    let keep = before_point + i64::from(places);
    if keep >= digits.len() as i64 {
        return value;
    }
    // The part that goes, which is never zero, against half a unit of the last place that stays.
    let kept = usize::try_from(keep).unwrap_or(0);
    let part = match (keep, &digits[kept..]) {
        (..0, _) => Ordering::Less,
        (_, [b'5']) => Ordering::Equal,
        (_, part) => part[0].cmp(&b'5').then(Ordering::Greater),
    };
    let odd = kept > 0 && digits[kept - 1] % 2 == 1;
    let up = match mode {
        Rounding::HalfUp => part.is_ge(),
        Rounding::HalfDown => part.is_gt(),
        Rounding::HalfEven => part.is_gt() || (part.is_eq() && odd),
        Rounding::HalfOdd => part.is_gt() || (part.is_eq() && !odd),
        Rounding::Ceiling => value > 0.0,
        Rounding::Floor => value < 0.0,
        Rounding::TowardZero => false,
        Rounding::AwayFromZero => true,
    };
    digits.truncate(kept);
    if up {
        let nines = digits.iter().rev().take_while(|d| **d == b'9').count();
        let at = digits.len() - nines;
        digits[at..].fill(b'0');
        match at.checked_sub(1) {
            Some(i) => digits[i] += 1,
            None => digits.insert(0, b'1'),
        }
    }
    let digits = String::from_utf8(digits).expect("digits");
    let result: f64 = format!("0{digits}e{}", -i64::from(places))
        .parse()
        .unwrap_or(value);
    if result.is_finite() {
        result.copysign(value)
    } else {
        value
    }
}

/// Digits of any base; what is not one is skipped with a notice.
fn parse_base(vm: &mut Vm, c: &mut Call, text: &[u8], base: u32) -> Value {
    let digits = match (base, text) {
        (16, [b'0', b'x' | b'X', rest @ ..])
        | (8, [b'0', b'o' | b'O', rest @ ..])
        | (2, [b'0', b'b' | b'B', rest @ ..]) => rest,
        _ => text,
    };
    let mut total = Number::Int(0);
    let mut skipped = false;
    for &b in digits {
        let Some(d) = (b as char).to_digit(base) else {
            skipped = true;
            continue;
        };
        total = match total {
            Number::Int(n) => match n
                .checked_mul(i64::from(base))
                .and_then(|n| n.checked_add(i64::from(d)))
            {
                Some(n) => Number::Int(n),
                None => Number::Float(n as f64 * f64::from(base) + f64::from(d)),
            },
            Number::Float(f) => Number::Float(f * f64::from(base) + f64::from(d)),
        };
    }
    if skipped {
        let msg = "Invalid characters passed for attempted conversion, these have been ignored";
        c.raise(vm, E_DEPRECATED, msg.into());
    }
    match total {
        Number::Int(n) => Value::Int(n),
        Number::Float(f) => Value::Float(f),
    }
}

fn base_convert(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (from, to) = (c.int(1, 0), c.int(2, 0));
    for (i, name, base) in [(1, "from_base", from), (2, "to_base", to)] {
        if !(2..=36).contains(&base) {
            return Err(c.value_error(vm, i, name, "must be between 2 and 36 (inclusive)"));
        }
    }
    let text = c.bytes(0).to_vec();
    let digit = |d: u32| char::from_digit(d, 36).unwrap_or('0');
    let mut out = Vec::new();
    match parse_base(vm, c, &text, from as u32) {
        Value::Int(n) => {
            let (mut n, to) = (n as u64, to as u64);
            loop {
                out.push(digit((n % to) as u32));
                n /= to;
                if n == 0 {
                    break;
                }
            }
        }
        v => {
            let (mut f, to) = (float(&v).floor(), to as f64);
            if !f.is_finite() {
                c.warn(vm, "An infinite value cannot be converted to base");
                return Ok(string(""));
            }
            while f.abs() >= 1.0 {
                out.push(digit((f % to) as u32));
                f = (f / to).floor();
            }
        }
    }
    Ok(string(out.into_iter().rev().collect::<String>()))
}

// --- Random numbers ---

/// MT19937 as PHP seeds and reads it.
#[derive(Default)]
pub(crate) struct Random {
    state: Vec<u32>,
    at: usize,
}

impl Random {
    pub(crate) fn seed(&mut self, seed: u32) {
        self.state.clear();
        self.state.push(seed);
        for i in 1..624 {
            let prev = self.state[i - 1];
            let next = (prev ^ (prev >> 30)).wrapping_mul(1_812_433_253);
            self.state.push(next.wrapping_add(i as u32));
        }
        self.at = 624;
    }

    pub(crate) fn next(&mut self) -> u32 {
        if self.state.is_empty() {
            let seed = os_random_bytes(4).ok().and_then(|b| b.try_into().ok());
            self.seed(u32::from_le_bytes(seed.unwrap_or_else(|| {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
                (now.map_or(0, |d| d.as_nanos()) as u32).to_le_bytes()
            })));
        }
        if self.at == 624 {
            for i in 0..624 {
                let y = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
                let mix = if y & 1 == 0 { 0 } else { 0x9908_b0df };
                self.state[i] = self.state[(i + 397) % 624] ^ (y >> 1) ^ mix;
            }
            self.at = 0;
        }
        let mut y = self.state[self.at];
        self.at += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// Uniform integer from `min` to `max`, both included.
    pub(crate) fn range(&mut self, min: i64, max: i64) -> i64 {
        let span = max.wrapping_sub(min) as u64;
        let offset = if let Ok(span) = u32::try_from(span) {
            let mut n = self.next();
            if span != u32::MAX {
                let count = span + 1;
                if count.is_power_of_two() {
                    n &= count - 1;
                } else {
                    while n > u32::MAX - (u32::MAX % count) - 1 {
                        n = self.next();
                    }
                    n %= count;
                }
            }
            u64::from(n)
        } else {
            let mut wide = || (u64::from(self.next()) << 32) | u64::from(self.next());
            let mut n = wide();
            if span != u64::MAX {
                let count = span + 1;
                if count.is_power_of_two() {
                    n &= count - 1;
                } else {
                    while n > u64::MAX - (u64::MAX % count) - 1 {
                        n = wide();
                    }
                    n %= count;
                }
            }
            n
        };
        min.wrapping_add_unsigned(offset)
    }
}

fn mt_srand(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if c.given(0) {
        vm.random.seed(c.int(0, 0) as u32);
    } else {
        vm.random = Random::default();
    }
    Ok(Value::Null)
}

fn mt_rand(vm: &mut Vm, c: &mut Call, legacy: bool) -> NativeResult {
    if !c.has(0) {
        return Ok(Value::Int(i64::from(vm.random.next() >> 1)));
    }
    if !c.has(1) {
        let msg = format!("{}() expects exactly 2 arguments, 1 given", c.name);
        return Err(c.throw(vm, b"ArgumentCountError", msg));
    }
    let (min, max) = (c.int(0, 0), c.int(1, 0));
    if max < min {
        if legacy {
            return Ok(Value::Int(vm.random.range(max, min)));
        }
        let what = "must be greater than or equal to argument #1 ($min)";
        return Err(c.value_error(vm, 1, "max", what));
    }
    Ok(Value::Int(vm.random.range(min, max)))
}
