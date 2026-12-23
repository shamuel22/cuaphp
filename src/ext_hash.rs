//! Pure safe-Rust cryptographic hashing, HMAC, CSPRNG, and encoding (`ext-hash` + standard).
//!
//! Implements FIPS 180-4 (SHA-256, SHA-512, SHA-1), RFC 1321 (MD5), IEEE CRC32,
//! RFC 2104 HMAC, constant-time `hash_equals`, `/dev/urandom` CSPRNG (`random_bytes`,
//! `random_int`), `base64_encode`/`decode`, and `bin2hex`/`hex2bin`.

use std::fs::File;
use std::io::Read;

use crate::heap::PhpArray;
use crate::native::{Call, Fail, NativeDecl, NativeResult, array_value, string};
use crate::value::{Value, given_type_name};
use crate::vm::Vm;

pub fn sha256(data: &[u8]) -> [u8; 32] {
    sha256_from(
        [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ],
        data,
    )
}

/// SHA-224 (FIPS 180-4): SHA-256 with other initial values, cut to 28 bytes.
pub fn sha224(data: &[u8]) -> Vec<u8> {
    let start = [
        0xc1059ed8, 0x367cd507, 0x3070dd17, 0xf70e5939, 0xffc00b31, 0x68581511, 0x64f98fa7,
        0xbefa4fa4,
    ];
    sha256_from(start, data)[..28].to_vec()
}

fn sha256_from(mut h: [u32; 8], data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha512(data: &[u8]) -> [u8; 64] {
    let start = [
        0x6a09e667f3bcc908,
        0xbb67ae8584caa73b,
        0x3c6ef372fe94f82b,
        0xa54ff53a5f1d36f1,
        0x510e527fade682d1,
        0x9b05688c2b3e6c1f,
        0x1f83d9abfb41bd6b,
        0x5be0cd19137e2179,
    ];
    sha512_from(start, data)
}

/// SHA-384 (FIPS 180-4): SHA-512 with other initial values, cut to 48 bytes.
pub fn sha384(data: &[u8]) -> Vec<u8> {
    let start = [
        0xcbbb9d5dc1059ed8,
        0x629a292a367cd507,
        0x9159015a3070dd17,
        0x152fecd8f70e5939,
        0x67332667ffc00b31,
        0x8eb44a8768581511,
        0xdb0c2e0d64f98fa7,
        0x47b5481dbefa4fa4,
    ];
    sha512_from(start, data)[..48].to_vec()
}

fn sha512_from(mut h: [u64; 8], data: &[u8]) -> [u8; 64] {
    const K: [u64; 80] = [
        0x428a2f98d728ae22,
        0x7137449123ef65cd,
        0xb5c0fbcfec4d3b2f,
        0xe9b5dba58189dbbc,
        0x3956c25bf348b538,
        0x59f111f1b605d019,
        0x923f82a4af194f9b,
        0xab1c5ed5da6d8118,
        0xd807aa98a3030242,
        0x12835b0145706fbe,
        0x243185be4ee4b28c,
        0x550c7dc3d5ffb4e2,
        0x72be5d74f27b896f,
        0x80deb1fe3b1696b1,
        0x9bdc06a725c71235,
        0xc19bf174cf692694,
        0xe49b69c19ef14ad2,
        0xefbe4786384f25e3,
        0x0fc19dc68b8cd5b5,
        0x240ca1cc77ac9c65,
        0x2de92c6f592b0275,
        0x4a7484aa6ea6e483,
        0x5cb0a9dcbd41fbd4,
        0x76f988da831153b5,
        0x983e5152ee66dfab,
        0xa831c66d2db43210,
        0xb00327c898fb213f,
        0xbf597fc7beef0ee4,
        0xc6e00bf33da88fc2,
        0xd5a79147930aa725,
        0x06ca6351e003826f,
        0x142929670a0e6e70,
        0x27b70a8546d22ffc,
        0x2e1b21385c26c926,
        0x4d2c6dfc5ac42aed,
        0x53380d139d95b3df,
        0x650a73548baf63de,
        0x766a0abb3c77b2a8,
        0x81c2c92e47edaee6,
        0x92722c851482353b,
        0xa2bfe8a14cf10364,
        0xa81a664bbc423001,
        0xc24b8b70d0f89791,
        0xc76c51a30654be30,
        0xd192e819d6ef5218,
        0xd69906245565a910,
        0xf40e35855771202a,
        0x106aa07032bbd1b8,
        0x19a4c116b8d2d0c8,
        0x1e376c085141ab53,
        0x2748774cdf8eeb99,
        0x34b0bcb5e19b48a8,
        0x391c0cb3c5c95a63,
        0x4ed8aa4ae3418acb,
        0x5b9cca4f7763e373,
        0x682e6ff3d6b2b8a3,
        0x748f82ee5defb2fc,
        0x78a5636f43172f60,
        0x84c87814a1f0ab72,
        0x8cc702081a6439ec,
        0x90befffa23631e28,
        0xa4506cebde82bde9,
        0xbef9a3f7b2c67915,
        0xc67178f2e372532b,
        0xca273eceea26619c,
        0xd186b8c721c0c207,
        0xeada7dd6cde0eb1e,
        0xf57d4f7fee6ed178,
        0x06f067aa72176fba,
        0x0a637dc5a2c898a6,
        0x113f9804bef90dae,
        0x1b710b35131c471b,
        0x28db77f523047d84,
        0x32caab7b40c72493,
        0x3c9ebe0a15c9bebc,
        0x431d67c49c100d4c,
        0x4cc5d4becb3e42b6,
        0x597f299cfc657e2a,
        0x5fcb6fab3ad6faec,
        0x6c44198c4a475817,
    ];
    let bit_len = (data.len() as u128).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 128) != 112 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(128) {
        let mut w = [0u64; 80];
        for i in 0..16 {
            w[i] = u64::from_be_bytes([
                block[i * 8],
                block[i * 8 + 1],
                block[i * 8 + 2],
                block[i * 8 + 3],
                block[i * 8 + 4],
                block[i * 8 + 5],
                block[i * 8 + 6],
                block[i * 8 + 7],
            ]);
        }
        for i in 16..80 {
            let s0 = w[i - 15].rotate_right(1) ^ w[i - 15].rotate_right(8) ^ (w[i - 15] >> 7);
            let s1 = w[i - 2].rotate_right(19) ^ w[i - 2].rotate_right(61) ^ (w[i - 2] >> 6);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 64];
    for (i, word) in h.iter().enumerate() {
        out[i * 8..i * 8 + 8].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476, 0xc3d2e1f0];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a827999u32),
                20..=39 => (b ^ c ^ d, 0x6ed9eba1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1bbcdcu32),
                _ => (b ^ c ^ d, 0xca62c1d6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn md5(data: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    for block in msg.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320u32 & mask);
        }
    }
    !crc
}

/// The CRC that PHP calls "crc32": the same polynomial with the most significant bit first.
fn crc32_bzip2(data: &[u8]) -> u32 {
    let crc = data.iter().fold(!0u32, |crc, b| {
        (0..8).fold(crc ^ u32::from(*b) << 24, |crc, _| {
            crc << 1 ^ if crc >> 31 == 1 { 0x04c1_1db7 } else { 0 }
        })
    });
    !crc
}

pub fn digest_algo(algo: &str, data: &[u8]) -> Option<Vec<u8>> {
    match algo.to_ascii_lowercase().as_str() {
        "sha224" => Some(sha224(data)),
        "sha256" => Some(sha256(data).to_vec()),
        "sha384" => Some(sha384(data)),
        "adler32" => {
            let (a, b) = data.iter().fold((1u32, 0u32), |(a, b), d| {
                let a = (a + u32::from(*d)) % 65521;
                (a, (a + b) % 65521)
            });
            Some((b << 16 | a).to_be_bytes().to_vec())
        }
        "crc32" => Some(crc32_bzip2(data).to_le_bytes().to_vec()),
        "sha512" => Some(sha512(data).to_vec()),
        "sha1" => Some(sha1(data).to_vec()),
        "md5" => Some(md5(data).to_vec()),
        "crc32b" => Some(crc32(data).to_be_bytes().to_vec()),
        _ => None,
    }
}

/// Block size of an algorithm that HMAC may use.
fn hmac_block(algo: &str) -> Option<usize> {
    match algo.to_ascii_lowercase().as_str() {
        "sha224" | "sha256" | "sha1" | "md5" => Some(64),
        "sha384" | "sha512" => Some(128),
        _ => None,
    }
}

pub fn hmac_algo(algo: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    let block_size = hmac_block(algo)?;
    let mut k_block = vec![0u8; block_size];
    if key.len() > block_size {
        let hashed = digest_algo(algo, key)?;
        k_block[..hashed.len()].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = vec![0x36u8; block_size];
    let mut opad = vec![0x5cu8; block_size];
    for i in 0..block_size {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    ipad.extend_from_slice(data);
    let inner = digest_algo(algo, &ipad)?;
    opad.extend_from_slice(&inner);
    digest_algo(algo, &opad)
}

pub fn to_hex(bytes: &[u8]) -> Vec<u8> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = Vec::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize]);
        out.push(HEX[(b & 0x0f) as usize]);
    }
    out
}

pub fn from_hex(hex: &[u8]) -> Option<Vec<u8>> {
    if !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(hex.len() / 2);
    for pair in hex.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn base64_encode(input: &[u8]) -> Vec<u8> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize]);
        out.push(TABLE[((n >> 12) & 63) as usize]);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize]
        } else {
            b'='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize]
        } else {
            b'='
        });
    }
    out
}

pub fn base64_decode(input: &[u8]) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input
        .iter()
        .copied()
        .filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .collect();
    if !cleaned.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((cleaned.len() / 4) * 3);
    for chunk in cleaned.chunks_exact(4) {
        let v0 = b64_val(chunk[0])?;
        let v1 = b64_val(chunk[1])?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        let v2 = if pad2 { 0 } else { b64_val(chunk[2])? };
        let v3 = if pad3 { 0 } else { b64_val(chunk[3])? };
        let n =
            (u32::from(v0) << 18) | (u32::from(v1) << 12) | (u32::from(v2) << 6) | u32::from(v3);
        out.push(((n >> 16) & 0xff) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad3 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn os_random_bytes(len: usize) -> Result<Vec<u8>, String> {
    let mut buf = vec![0u8; len];
    if len == 0 {
        return Ok(buf);
    }
    let mut f = File::open("/dev/urandom").map_err(|e| format!("CSPRNG open failed: {e}"))?;
    f.read_exact(&mut buf)
        .map_err(|e| format!("CSPRNG read failed: {e}"))?;
    Ok(buf)
}

/// Hash algorithms, and whether HMAC may use them.
const ALGORITHMS: [(&str, bool); 9] = [
    ("md5", true),
    ("sha1", true),
    ("sha224", true),
    ("sha256", true),
    ("sha384", true),
    ("sha512", true),
    ("adler32", false),
    ("crc32", false),
    ("crc32b", false),
];

pub(crate) const FUNCTIONS: &[NativeDecl] = &[
    (
        "hash(string $algo, string $data, bool $binary = false, array $options = [])",
        |vm, c| {
            let data = std::mem::replace(&mut c.args[1], Value::Null);
            digest(vm, c, 0, &data, 2)
        },
    ),
    (
        "hash_file(string $algo, string $filename, bool $binary = false, array $options = [])",
        |vm, c| {
            known(vm, c, 0, false)?;
            let data = {
                let name = c.args[1].clone();
                c.invoke(vm, &string("file_get_contents"), vec![name])?
            };
            match &data {
                Value::Bytes(_) => digest(vm, c, 0, &data, 2),
                _ => Ok(Value::Bool(false)),
            }
        },
    ),
    (
        "hash_hmac(string $algo, string $data, #[\\SensitiveParameter] string $key, bool $binary = false)",
        |vm, c| {
            known(vm, c, 0, true)?;
            Ok(match hmac_algo(&c.text(0), c.bytes(2), c.bytes(1)) {
                Some(d) => shown(d, c.boolean(3, false)),
                None => Value::Bool(false),
            })
        },
    ),
    (
        "hash_pbkdf2(string $algo, #[\\SensitiveParameter] string $password, string $salt, int $iterations, int $length = 0, bool $binary = false, array $options = [])",
        hash_pbkdf2,
    ),
    ("hash_algos()", |vm, _| {
        let mut out = PhpArray::new();
        for (name, _) in ALGORITHMS {
            out.push(string(name));
        }
        Ok(array_value(vm, out))
    }),
    ("hash_hmac_algos()", |vm, _| {
        let mut out = PhpArray::new();
        for (name, _) in ALGORITHMS.iter().filter(|(_, hmac)| *hmac) {
            out.push(string(*name));
        }
        Ok(array_value(vm, out))
    }),
    (
        "hash_equals(#[\\SensitiveParameter] mixed $known_string, #[\\SensitiveParameter] mixed $user_string)",
        hash_equals,
    ),
    ("md5(string $string, bool $binary = false)", |_, c| {
        Ok(shown(md5(c.bytes(0)).to_vec(), c.boolean(1, false)))
    }),
    ("sha1(string $string, bool $binary = false)", |_, c| {
        Ok(shown(sha1(c.bytes(0)).to_vec(), c.boolean(1, false)))
    }),
    ("crc32(string $string)", |_, c| {
        Ok(Value::Int(i64::from(crc32(c.bytes(0)))))
    }),
    ("bin2hex(string $string)", |vm, c| {
        vm.reserve_memory(c.frames, c.bytes(0).len().saturating_mul(2))?;
        Ok(Value::bytes(to_hex(c.bytes(0))))
    }),
    ("base64_encode(string $string)", |vm, c| {
        vm.reserve_memory(c.frames, c.bytes(0).len().saturating_mul(2))?;
        Ok(Value::bytes(base64_encode(c.bytes(0))))
    }),
    ("random_bytes(int $length)", random),
    (
        "openssl_random_pseudo_bytes(int $length, mixed &$strong_result = null)",
        |vm, c| {
            let bytes = random(vm, c)?;
            c.assign(vm, 1, Value::Bool(true));
            Ok(bytes)
        },
    ),
    (
        "openssl_digest(string $data, string $digest_algo, bool $binary = false)",
        |vm, c| match digest_algo(&c.text(1), c.bytes(0)) {
            Some(d) => Ok(shown(d, c.boolean(2, false))),
            None => {
                c.warn(vm, "Unknown digest algorithm");
                Ok(Value::Bool(false))
            }
        },
    ),
    ("random_int(int $min, int $max)", random_int),
];

fn shown(digest: Vec<u8>, binary: bool) -> Value {
    Value::bytes(if binary { digest } else { to_hex(&digest) })
}

/// Fail unless argument `i` names an algorithm.
fn known(vm: &mut Vm, c: &Call, i: usize, hmac: bool) -> Result<(), Fail> {
    let name = c.text(i).to_ascii_lowercase();
    if ALGORITHMS
        .iter()
        .any(|(n, keyed)| *n == name && (*keyed || !hmac))
    {
        return Ok(());
    }
    let what = if hmac {
        "must be a valid cryptographic hashing algorithm"
    } else {
        "must be a valid hashing algorithm"
    };
    Err(c.value_error(vm, i, "algo", what))
}

fn digest(vm: &mut Vm, c: &Call, algo: usize, data: &Value, binary: usize) -> NativeResult {
    known(vm, c, algo, false)?;
    let Value::Bytes(data) = data else {
        return Ok(Value::Bool(false));
    };
    Ok(match digest_algo(&c.text(algo), data) {
        Some(d) => shown(d, c.boolean(binary, false)),
        None => Value::Bool(false),
    })
}

fn hash_pbkdf2(vm: &mut Vm, c: &mut Call) -> NativeResult {
    known(vm, c, 0, true)?;
    let (rounds, length) = (c.int(3, 0), c.int(4, 0));
    if rounds <= 0 {
        return Err(c.value_error(vm, 3, "iterations", "must be greater than 0"));
    }
    let Ok(length) = usize::try_from(length) else {
        let what = "must be greater than or equal to 0";
        return Err(c.value_error(vm, 4, "length", what));
    };
    vm.reserve_memory(c.frames, length)?;
    /// Bytes digested by one HMAC of a digest, about.
    const ROUND: usize = 512;
    let (algo, binary) = (c.text(0), c.boolean(5, false));
    // HMAC replaces a long key by its digest. Once is enough for all rounds.
    let mut key = c.bytes(1).to_vec();
    if hmac_block(&algo).is_some_and(|block| key.len() > block) {
        key = digest_algo(&algo, &key).unwrap_or_default();
    }
    let mac = |data: &[u8]| hmac_algo(&algo, &key, data).unwrap_or_default();
    let size = mac(b"").len();
    let wanted = match length {
        0 => size,
        n if binary => n,
        n => n.div_ceil(2),
    };
    let mut out = Vec::with_capacity(wanted + size);
    for block in 1u32.. {
        if out.len() >= wanted {
            break;
        }
        let mut salted = c.bytes(2).to_vec();
        salted.extend_from_slice(&block.to_be_bytes());
        vm.spend(c.frames, ROUND + salted.len())?;
        let mut last = mac(&salted);
        let mut sum = last.clone();
        for _ in 1..rounds {
            // Long derivations are subject to the time limits like any other loop.
            vm.spend(c.frames, ROUND)?;
            last = mac(&last);
            for (s, l) in sum.iter_mut().zip(&last) {
                *s ^= l;
            }
        }
        out.extend_from_slice(&sum);
    }
    out.truncate(wanted);
    let mut out = if binary { out } else { to_hex(&out) };
    if length > 0 {
        out.truncate(length);
    }
    Ok(Value::bytes(out))
}

fn hash_equals(vm: &mut Vm, c: &mut Call) -> NativeResult {
    for (i, name) in ["known_string", "user_string"].iter().enumerate() {
        if !matches!(c.args[i], Value::Bytes(_)) {
            let given = given_type_name(&c.args[i], &vm.heap);
            let msg = format!(
                "hash_equals(): Argument #{} (${name}) must be of type string, {given} given",
                i + 1
            );
            return Err(c.throw(vm, b"TypeError", msg));
        }
    }
    let (a, b) = (c.bytes(0), c.bytes(1));
    let diff = a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y));
    Ok(Value::Bool(
        a.len() == b.len() && std::hint::black_box(diff) == 0,
    ))
}

fn random(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let len = c.int(0, 0);
    if len < 1 {
        return Err(c.value_error(vm, 0, "length", "must be greater than 0"));
    }
    vm.reserve_memory(c.frames, len as usize)?;
    match os_random_bytes(len as usize) {
        Ok(bytes) => Ok(Value::bytes(bytes)),
        Err(msg) => Err(c.throw(vm, b"Random\\RandomException", msg)),
    }
}

fn random_int(vm: &mut Vm, c: &mut Call) -> NativeResult {
    let (min, max) = (c.int(0, 0), c.int(1, 0));
    if min > max {
        let what = "must be less than or equal to argument #2 ($max)";
        return Err(c.value_error(vm, 0, "min", what));
    }
    let span = max.wrapping_sub(min) as u64;
    loop {
        let bytes = match os_random_bytes(8) {
            Ok(bytes) => bytes,
            Err(msg) => return Err(c.throw(vm, b"Random\\RandomException", msg)),
        };
        let r = bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b));
        let Some(count) = span.checked_add(1) else {
            return Ok(Value::Int(min.wrapping_add(r as i64)));
        };
        // Numbers past the last whole multiple would favour the low results.
        if r < u64::MAX - u64::MAX % count {
            return Ok(Value::Int(min.wrapping_add((r % count) as i64)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nist_and_rfc_hash_vectors_match() {
        assert_eq!(
            String::from_utf8(to_hex(&sha256(b"abc"))).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            String::from_utf8(to_hex(&sha1(b"abc"))).unwrap(),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            String::from_utf8(to_hex(&md5(b"abc"))).unwrap(),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            String::from_utf8(to_hex(&sha512(b"abc"))).unwrap(),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(
            String::from_utf8(to_hex(
                &hmac_algo(
                    "sha256",
                    b"key",
                    b"The quick brown fox jumps over the lazy dog"
                )
                .unwrap()
            ))
            .unwrap(),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }
}
