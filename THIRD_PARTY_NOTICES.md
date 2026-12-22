# Third-Party Notices

PHPX is released under the [MIT License](LICENSE). It uses no crates from crates.io: `Cargo.lock` lists only the packages of this repository.

PHPX contains no code of PHP or of the Zend Engine. PHP's sources and tests are used as a reference for behaviour and to run the official test suite. They are not part of this repository or of the binaries. PHP is a project of The PHP Group, which is not involved in PHPX.

## Linked libraries

PHPX links these libraries dynamically and does not distribute them. They come from the operating system.

| Library | Used for | Licence |
|---|---|---|
| OpenSSL 3 (`libssl`, `libcrypto`) | TLS to PostgreSQL | Apache-2.0 |
| SQLite 3 (`libsqlite3`) | `pdo_sqlite` | Public domain |
| PCRE2 (`libpcre2-8`) | `preg_*` | BSD-3-Clause with exemption |
| zlib (`libz`) | `gz*`, `zlib_*` | Zlib |
| glibc (`libc`, `libm`) | Rust standard library, `phpx-os` | LGPL-2.1-or-later |
| `libgcc_s` | Unwinding in the Rust standard library | GPL-3.0 with the GCC Runtime Library Exception |

OpenSSL may load others, such as `libzstd` (BSD-3-Clause), depending on the distribution.

The time zone database (`tzdata`, public domain) is read from `/usr/share/zoneinfo` when a script needs it. It is not part of PHPX.

The Rust standard library is linked statically (MIT or Apache-2.0).

## Algorithms

`strnatcmp()` follows the algorithm of `strnatcmp.c`:

> Copyright (C) 2000, 2004 by Martin Pool. This software is provided 'as-is', without any express or implied warranty. In no event will the authors be held liable for any damages arising from the use of this software. Permission is granted to anyone to use this software for any purpose, including commercial applications, and to alter it and redistribute it freely, subject to the following restrictions: 1. The origin of this software must not be misrepresented; you must not claim that you wrote the original software. If you use this software in a product, an acknowledgment in the product documentation would be appreciated but is not required. 2. Altered source versions must be plainly marked as such, and must not be misrepresented as being the original software. 3. This notice may not be removed or altered from any source distribution.

`mt_rand()` implements the published Mersenne Twister MT19937 (M. Matsumoto and T. Nishimura, 1998).
