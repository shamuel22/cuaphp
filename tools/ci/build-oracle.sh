#!/usr/bin/env bash
# Build the pinned official PHP CLI used as the reference in differential tests.
# cuaPHP itself never uses it. Usage: build-oracle.sh <empty work dir>
# Result: <dir>/php/bin/php, and the php-src tree with its tests in <dir>/src.
set -euo pipefail

VERSION=8.5.14
SHA256=1aa2b57cb65747377cb76c54c21780b6fb5b1906af431f8e2812e5ab3435e17e

mkdir -p "$1"
dir=$(cd "$1" && pwd)
curl -fsSL --retry 3 -o "$dir/php.tar.xz" "https://www.php.net/distributions/php-$VERSION.tar.xz"
echo "$SHA256  $dir/php.tar.xz" | sha256sum -c -
mkdir "$dir/src"
tar -xJf "$dir/php.tar.xz" -C "$dir/src" --strip-components=1
rm "$dir/php.tar.xz"
cd "$dir/src"
./configure --prefix="$dir/php" --disable-cgi --disable-phpdbg --enable-cli \
    --with-openssl --with-zlib --with-pdo-sqlite --with-sqlite3 >configure.log
make -j"$(nproc)" >make.log 2>&1 || { tail -50 make.log; exit 1; }
make install >install.log
# The object files are not needed again.
make clean >/dev/null
"$dir/php/bin/php" -r 'exit(PHP_VERSION === "'"$VERSION"'" ? 0 : 1);'
