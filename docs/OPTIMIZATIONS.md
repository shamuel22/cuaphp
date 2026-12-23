# Optimizations

Three options reduce the work done before a script's first line runs. All are **off by default** and independent of each other. They go before `serve`, or before the script in the CLI.

| Option | Saves | Keeps |
|---|---|---|
| `--code-cache=memory\|<directory>` | Reading, parsing, compiling and verifying files | Compiled files |
| `--preload=<file>` | The above, and `require` of the files that declare your classes and functions | Compiled code of the declared functions and classes |
| `--bootstrap=<file> --snapshot` | Running the bootstrap file | The variables, objects, functions, classes, constants and settings it leaves |

```bash
cphp --code-cache=/var/cache/cphp --preload=/srv/app/preload.php serve --root=/srv/app/public
```

The compatibility suites give the same results with every option on and off (see [Testing](#testing)). For what each option gains, and when it costs more than it saves, see [the benchmark report](../reports/h8-benchmarks.md).

## Code cache

`memory` keeps programs in each worker process. A directory also keeps them on disk, for later processes.

The name of a disk entry is the SHA-256 of everything its content depends on: entry format, engine build, PHP version, profile, compile-time INI directives, extension set, path, and source text. A change to any of them leads to a different entry, so no entry is ever stale.

- An entry is used only if it belongs to the current user, nobody else can write to it, its checksum matches, it decodes completely, and the bytecode verifier accepts it. Otherwise it is deleted and the file is compiled again.
- The directory must belong to the current user with mode `0700`. cuaPHP creates it that way. Entries are `0600` and appear by atomic rename.
- With `--profile=restricted`, a directory that the script may write to is refused.
- A service trims the directory to 512 MiB when it starts. A process keeps at most 64 MiB of programs in memory.
- cuaPHP checks the size, times and inode of each file every time it is included. There is no option to skip that check.

The checksum detects damage, not forgery. Whoever can write as your user can already change your PHP files.

## Preload

The file runs once, before the first request. cuaPHP keeps the functions and classes declared by it and by the files it includes, and nothing else: no variables, no objects, no output. Each request gets static properties and constants of its own.

Unlike in PHP, a script may `require` a preloaded file again. The declarations are already there and are skipped.

## Bootstrap and snapshot

`--bootstrap=FILE` runs a file before every script, in its global scope, like `auto_prepend_file`. With `--snapshot`, the file runs once and every request starts from a copy of the state it left.

```php
<?php // bootstrap.php
require __DIR__ . '/vendor/autoload.php';
$app = new App(require __DIR__ . '/config.php');
```

With `--profile=restricted`, naming a bootstrap or preload file makes only that file readable. Allow what it includes, unless it is below the document root: `--allow-read=/srv/app/vendor,/srv/app/config.php`.

Requests do not share anything they can change. Compiled code is shared. All other state is **copied for every request**, so a large snapshot makes every request more expensive, including requests that never use it.

## What cannot be kept

The preload or bootstrap file first runs as a *trial*. A trial is refused as soon as the file attempts anything whose result could differ in the next request or that has an effect outside the script:

- time, random numbers, environment variables, and request data (`$_SERVER`, `$_GET`, …)
- database connections, streams, sockets, sessions, and headers
- writing files, output, and sleeping
- built-in functions and classes not on the list of those known to be safe

The refused operation does not run. The list names what is allowed, so a function added to cuaPHP later is refused until someone adds it. A trial also ends after two seconds.

When a trial is refused, the option turns itself off and the reason is logged. Scripts still work: a bootstrap file runs in every request, and preloaded files are included where the script asks for them.

Files read by the trial are checked before each request. If one has changed, the worker prepares again.

## Turning it off

Remove the option and restart the service. The cache directory can be deleted at any time.

## Testing

- `tests/h8_optimizations.rs`: damaged, foreign and outdated cache entries, refused trials, and independence of requests.
- `tests/h7_service.rs`: the A→B→A isolation test on one worker, for seven combinations of options.
- `tools/compat/matrix.py`: differential and HTTP suites, and optionally the PHPT corpus, once per option:

```bash
python3 tools/compat/matrix.py --php <php-8.5.14> --engine target/release/cphp --phpt <php-src>
```
