//! Password hashing with bcrypt.

use std::sync::OnceLock;

use crate::heap::{ArrayKey, PhpArray};
use crate::native::{Call, NativeDecl, NativeResult, array_value, string};
use crate::value::Value;
use crate::vm::{E_WARNING, Vm};

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "password_hash(#[\\SensitiveParameter] string $password, string|int|null $algo, array $options = [])",
        password_hash,
    ),
    (
        "password_verify(#[\\SensitiveParameter] string $password, string $hash)",
        password_verify,
    ),
    ("password_get_info(string $hash)", password_get_info),
    (
        "password_needs_rehash(string $hash, string|int|null $algo, array $options = [])",
        password_needs_rehash,
    ),
    ("password_algos()", |vm, _| {
        let mut out = PhpArray::new();
        out.push(string("2y"));
        Ok(array_value(vm, out))
    }),
];

const DEFAULT_COST: i64 = 12;
const ALPHABET: &[u8; 64] = b"./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// The state Blowfish starts from: 18 subkeys and four S-boxes of 256 words.
#[derive(Clone)]
struct Blowfish {
    p: [u32; 18],
    s: Vec<u32>,
}

/// The first `n` 32-bit words of the binary expansion of pi - 3, which Blowfish uses as its
/// initial state, by Machin's formula.
fn pi_words(n: usize) -> Vec<u32> {
    // Fixed point: the word before the point, then the fraction, with a few guard words.
    let len = n + 4;
    let divide = |x: &mut [u32], by: u32| {
        let mut rest = 0u64;
        for w in x.iter_mut() {
            let cur = rest << 32 | u64::from(*w);
            *w = (cur / u64::from(by)) as u32;
            rest = cur % u64::from(by);
        }
    };
    let add = |x: &mut [u32], y: &[u32], subtract: bool| {
        let mut carry = 0i64;
        for (a, b) in x.iter_mut().zip(y).rev() {
            let b = if subtract {
                -i64::from(*b)
            } else {
                i64::from(*b)
            };
            let sum = i64::from(*a) + b + carry;
            *a = sum as u32;
            carry = sum >> 32;
        }
    };
    let mut pi = vec![0u32; len];
    // pi = 16 arctan(1/5) - 4 arctan(1/239)
    for (scale, inverse, negative) in [(16u32, 5u32, false), (4, 239, true)] {
        let mut power = vec![0u32; len];
        power[0] = scale;
        divide(&mut power, inverse);
        let mut k = 1u32;
        while power.iter().any(|w| *w != 0) {
            let mut term = power.clone();
            divide(&mut term, k);
            add(&mut pi, &term, negative != (k % 4 == 3));
            divide(&mut power, inverse * inverse);
            k += 2;
        }
    }
    pi[1..=n].to_vec()
}

impl Blowfish {
    fn initial() -> &'static Self {
        static STATE: OnceLock<Blowfish> = OnceLock::new();
        STATE.get_or_init(|| {
            let words = pi_words(18 + 1024);
            let mut p = [0; 18];
            p.copy_from_slice(&words[..18]);
            Blowfish {
                p,
                s: words[18..].to_vec(),
            }
        })
    }

    #[inline]
    fn encrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        let s: &[u32; 1024] = self.s.as_slice().try_into().expect("four S-boxes");
        for i in 0..16 {
            l ^= self.p[i];
            let [a, b, c, d] = l.to_be_bytes().map(usize::from);
            let f = s[a].wrapping_add(s[256 + b]) ^ s[512 + c];
            r ^= f.wrapping_add(s[768 + d]);
            (l, r) = (r, l);
        }
        (r ^ self.p[17], l ^ self.p[16])
    }

    /// Mix in a key, and a salt that may be all zero.
    fn expand(&mut self, key: &[u8], salt: &[u32; 4]) {
        let mut bytes = key.iter().cycle();
        for p in &mut self.p {
            *p ^= (0..4).fold(0, |w, _| {
                w << 8 | u32::from(*bytes.next().expect("not empty"))
            });
        }
        let (mut l, mut r, mut n) = (0, 0, 0);
        for i in 0..(18 + 1024) / 2 {
            (l, r) = self.encrypt(l ^ salt[n], r ^ salt[n + 1]);
            n ^= 2;
            if i < 9 {
                (self.p[2 * i], self.p[2 * i + 1]) = (l, r);
            } else {
                let at = 2 * (i - 9);
                (self.s[at], self.s[at + 1]) = (l, r);
            }
        }
    }
}

/// The 23 bytes bcrypt derives from a password.
fn bcrypt(password: &[u8], salt: &[u8; 16], cost: u32) -> [u8; 23] {
    let mut key = password[..password.len().min(72)].to_vec();
    if key.len() < 72 {
        key.push(0);
    }
    let mut words = [0; 4];
    for (w, b) in words.iter_mut().zip(salt.chunks_exact(4)) {
        *w = u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
    }
    let mut state = Blowfish::initial().clone();
    state.expand(&key, &words);
    for _ in 0..1u64 << cost {
        state.expand(&key, &[0; 4]);
        state.expand(salt, &[0; 4]);
    }
    let mut out = [0; 24];
    for (part, text) in out
        .chunks_exact_mut(8)
        .zip(b"OrpheanBeholderScryDoubt".chunks_exact(8))
    {
        let word = |b: &[u8]| u32::from_be_bytes([b[0], b[1], b[2], b[3]]);
        let (mut l, mut r) = (word(&text[..4]), word(&text[4..]));
        for _ in 0..64 {
            (l, r) = state.encrypt(l, r);
        }
        part[..4].copy_from_slice(&l.to_be_bytes());
        part[4..].copy_from_slice(&r.to_be_bytes());
    }
    let mut hash = [0; 23];
    hash.copy_from_slice(&out[..23]);
    hash
}

fn encode(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let at = |i: usize| u32::from(*chunk.get(i).unwrap_or(&0));
        let word = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..=chunk.len() {
            out.push(char::from(ALPHABET[(word >> (18 - 6 * i) & 63) as usize]));
        }
    }
    out
}

fn decode_salt(text: &[u8]) -> Option<[u8; 16]> {
    let mut bytes = Vec::new();
    for chunk in text.chunks(4) {
        let mut word = 0;
        for i in 0..4 {
            let digit = match chunk.get(i) {
                Some(b) => ALPHABET.iter().position(|a| a == b)?,
                None => 0,
            };
            word = word << 6 | digit as u32;
        }
        bytes.extend_from_slice(&word.to_be_bytes()[1..]);
    }
    bytes.get(..16)?.try_into().ok()
}

/// `(cost, salt)` of a bcrypt hash.
fn parse(hash: &[u8]) -> Option<(u32, [u8; 16])> {
    let rest = [b"$2y$", b"$2a$", b"$2b$", b"$2x$"]
        .iter()
        .find_map(|p| hash.strip_prefix(*p))?;
    if hash.len() != 60 || rest[2] != b'$' || hash.starts_with(b"$2x$") {
        return None;
    }
    let cost: u32 = std::str::from_utf8(&rest[..2]).ok()?.parse().ok()?;
    if !(4..=31).contains(&cost) {
        return None;
    }
    Some((cost, decode_salt(&rest[3..25])?))
}

fn hash_with(password: &[u8], salt: &[u8; 16], cost: u32) -> String {
    let hash = bcrypt(password, salt, cost);
    format!("$2y${cost:02}${}{}", encode(salt), encode(&hash))
}

/// Cost asked for in an options array.
fn cost_option(vm: &Vm, c: &Call) -> i64 {
    let Some(Value::Array(id)) = c.args.get(2) else {
        return DEFAULT_COST;
    };
    let cost = vm.heap.array(*id).get(&ArrayKey::bytes(b"cost".to_vec()));
    cost.map_or(DEFAULT_COST, |v| v.to_int(&vm.heap))
}

fn is_bcrypt(v: &Value) -> bool {
    match v {
        Value::Null | Value::Int(1) => true,
        Value::Bytes(b) => matches!(b.as_slice(), b"2y" | b"1"),
        _ => false,
    }
}

fn password_hash(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !is_bcrypt(&c.args[1]) {
        let what = "must be a valid password hashing algorithm";
        return Err(c.value_error(vm, 1, "algo", what));
    }
    if c.bytes(0).contains(&0) {
        return Err(c.throw(
            vm,
            b"ValueError",
            "Bcrypt password must not contain null character",
        ));
    }
    let options = match c.args.get(2) {
        Some(Value::Array(id)) => vm.heap.array(*id).clone(),
        _ => PhpArray::new(),
    };
    if options.get(&ArrayKey::bytes(b"salt".to_vec())).is_some() {
        c.warn(vm, "The \"salt\" option has been ignored, since providing a custom salt is no longer supported");
    }
    let cost = cost_option(vm, c);
    if !(4..=31).contains(&cost) {
        let msg = format!("Invalid bcrypt cost parameter specified: {cost}");
        return Err(c.throw(vm, b"ValueError", msg));
    }
    let salt = crate::ext_hash::os_random_bytes(16).ok();
    let Some(salt) = salt.and_then(|s| <[u8; 16]>::try_from(s).ok()) else {
        c.raise(
            vm,
            E_WARNING,
            "password_hash(): Unable to generate salt".to_string(),
        );
        return Ok(Value::Bool(false));
    };
    Ok(string(hash_with(c.bytes(0), &salt, cost as u32)))
}

fn password_verify(_: &mut Vm, c: &mut Call) -> NativeResult {
    let Some((cost, salt)) = parse(c.bytes(1)) else {
        return Ok(Value::Bool(false));
    };
    let ours = hash_with(c.bytes(0), &salt, cost);
    // The prefix may differ in the letter of the variant; the time must not depend on the rest.
    let pairs = ours.as_bytes()[4..].iter().zip(&c.bytes(1)[4..]);
    Ok(Value::Bool(pairs.fold(0, |d, (a, b)| d | (a ^ b)) == 0))
}

fn password_get_info(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let hash = c.bytes(0);
    let cost = (hash.starts_with(b"$2y$")).then(|| parse(hash)).flatten();
    let mut options = PhpArray::new();
    if let Some((cost, _)) = cost {
        options.insert(ArrayKey::bytes(b"cost".to_vec()), Value::Int(cost.into()));
    }
    let mut out = PhpArray::new();
    let known = cost.is_some();
    let algo = if known { string("2y") } else { Value::Null };
    out.insert(ArrayKey::bytes(b"algo".to_vec()), algo);
    let name = if known { "bcrypt" } else { "unknown" };
    out.insert(ArrayKey::bytes(b"algoName".to_vec()), string(name));
    let options = array_value(vm, options);
    out.insert(ArrayKey::bytes(b"options".to_vec()), options);
    Ok(array_value(vm, out))
}

fn password_needs_rehash(vm: &mut Vm, c: &mut Call) -> NativeResult {
    if !is_bcrypt(&c.args[1]) {
        let what = "must be a valid password hashing algorithm";
        return Err(c.value_error(vm, 1, "algo", what));
    }
    let wanted = cost_option(vm, c);
    let hash = c.bytes(0);
    let current = parse(hash).filter(|_| hash.starts_with(b"$2y$"));
    Ok(Value::Bool(
        current.is_none_or(|(cost, _)| i64::from(cost) != wanted),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_state_is_the_fraction_of_pi() {
        let state = Blowfish::initial();
        assert_eq!(state.p[..2], [0x243f_6a88, 0x85a3_08d3]);
        assert_eq!(state.s[1023], 0x3ac3_72e6);
    }

    #[test]
    fn known_hashes() {
        for (password, hash) in [
            (
                "U*U",
                "$2a$05$CCCCCCCCCCCCCCCCCCCCC.E5YPO9kmyuRGyh0XouQYb4YMJKvyOeW",
            ),
            (
                "",
                "$2a$06$DCq7YPn5Rq63x1Lad4cll.TV4S6ytwfsfvkgY8jIucDrjc8deX1s.",
            ),
        ] {
            let (cost, salt) = parse(hash.as_bytes()).unwrap();
            assert_eq!(hash_with(password.as_bytes(), &salt, cost)[4..], hash[4..]);
        }
    }
}
