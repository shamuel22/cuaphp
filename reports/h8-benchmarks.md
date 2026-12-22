# H8 Benchmarks

Measured on 2026-12-22 on one laptop. The raw data, with every round, is in [`h8-bench-cli.json`](h8-bench-cli.json) and [`h8-bench-http.json`](h8-bench-http.json).

**PHPX is slower than PHP in all tests except starting short command-line scripts.** PHP-FPM with OPcache serves 2 to 7 times as many requests as the best PHPX configuration. In the CPU-bound scripts, PHP is 6 to 28 times as fast. The H8 options do what they are for: they remove start-up work, and make PHPX itself up to 14 times as fast as without them.

These numbers describe this machine and these scripts. They were not repeated on a second machine, so they do not support general claims.

## What each option gains

The page (`app`) loads about 65 files: a front controller, a container, a router and 60 service classes. One client, median of five rounds:

| Configuration | Requests/s | Against no option |
|---|---:|---:|
| No option | 147 | 1.0× |
| `--code-cache` | 517 | 3.5× |
| `--code-cache --preload` | 716 | 4.9× |
| `--code-cache --bootstrap --snapshot` | 2,007 | 13.6× |

**A snapshot also has a cost.** Its state is copied for every request, used or not. The `json` and `db` endpoints do not use it, and it makes them slower: from 3,968 to 1,998 and from 2,078 to 1,407 requests per second. Use it only if most requests need the bootstrapped state.

## Command line

Each figure is the wall time in milliseconds of a new process: median of 30 runs, with the first and third quartile.

| Script | PHP | PHP, OPcache + JIT | PHPX | PHPX, code cache |
|---|---:|---:|---:|---:|
| `hello` | 6.5 (6.2–7.0) | 9.6 (8.3–10.4) | 2.4 (2.2–2.6) | 2.2 (2.1–2.5) |
| `app` | 8.3 (8.1–8.5) | 16.2 (15.8–17.1) | 9.8 (9.7–9.9) | 7.2 (7.0–7.4) |
| `arrays` | 61.2 (60.6–61.7) | 60.6 (60.3–61.0) | 354.9 (346.8–364.7) | 352.5 (347.9–369.1) |
| `loops` | 16.1 (16.0–16.4) | 14.8 (14.5–15.2) | 407.9 (401.6–434.1) | 438.7 (418.7–459.1) |
| `objects` | 21.1 (20.8–21.5) | 17.9 (17.6–18.1) | 451.6 (445.9–467.1) | 449.7 (439.3–457.6) |
| `strings` | 24.1 (23.8–24.5) | 22.5 (22.3–22.7) | 205.3 (203.4–210.9) | 206.6 (203.2–210.7) |

OPcache does not keep code between command-line processes here, so it only adds start-up time to `hello` and `app`. The code cache makes no difference to the last four scripts: they are one small file each, and the interpreter does the work.

Largest resident memory, median, in MiB:

| Script | PHP | PHP, OPcache + JIT | PHPX | PHPX, code cache |
|---|---:|---:|---:|---:|
| `hello` | 17.6 | 21.2 | 8.0 | 7.7 |
| `app` | 18.5 | 23.3 | 9.9 | 9.6 |
| `arrays` | 96.5 | 100.6 | 102.4 | 102.2 |
| `loops` | 17.7 | 21.7 | 8.1 | 8.0 |
| `objects` | 17.9 | 21.9 | 8.5 | 8.6 |
| `strings` | 18.3 | 22.3 | 10.4 | 10.1 |

## HTTP

Four workers for every engine, all behind the same nginx. Each response was compared with PHP-FPM's: none was wrong, and none failed. Latencies are medians over the rounds. CPU time and memory (PSS) cover all processes of the engine, not nginx.

| Endpoint | Clients | Engine | Requests/s (min–max) | p50 ms | p95 ms | p99 ms | CPU ms/request | Memory MiB | Requests |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| `app` | 1 | php-fpm-opcache | 7,103 (7,005–7,269) | 0.14 | 0.17 | 0.20 | 0.11 | 15.8 | 106,630 |
| `app` | 1 | php-fpm-preload | 10,001 (9,662–10,071) | 0.10 | 0.12 | 0.14 | 0.07 | 15.2 | 148,554 |
| `app` | 1 | phpx | 147 (146–149) | 6.75 | 7.16 | 8.06 | 6.90 | 14.2 | 2,212 |
| `app` | 1 | phpx-code-cache | 517 (505–523) | 1.91 | 2.06 | 2.31 | 1.91 | 12.2 | 7,739 |
| `app` | 1 | phpx-preload | 716 (715–720) | 1.38 | 1.51 | 1.67 | 1.36 | 12.6 | 10,751 |
| `app` | 1 | phpx-snapshot | 2,007 (1,978–2,024) | 0.49 | 0.55 | 0.63 | 0.48 | 13.3 | 30,023 |
| `app` | 8 | php-fpm-opcache | 17,703 (17,555–17,792) | 0.46 | 0.53 | 0.62 | 0.21 | 15.8 | 265,411 |
| `app` | 8 | php-fpm-preload | 25,471 (25,260–25,777) | 0.32 | 0.36 | 0.45 | 0.14 | 15.2 | 382,376 |
| `app` | 8 | phpx | 335 (329–338) | 23.07 | 31.09 | 32.22 | 12.23 | 14.3 | 5,050 |
| `app` | 8 | phpx-code-cache | 1,114 (1,101–1,130) | 7.02 | 9.58 | 10.32 | 3.71 | 12.4 | 16,749 |
| `app` | 8 | phpx-preload | 1,573 (1,558–1,578) | 5.02 | 6.72 | 7.47 | 2.64 | 12.8 | 23,584 |
| `app` | 8 | phpx-snapshot | 4,678 (4,664–4,760) | 1.66 | 2.29 | 2.70 | 0.92 | 13.4 | 70,504 |
| `app` | 32 | php-fpm-opcache | 17,310 (16,009–17,450) | 1.83 | 2.04 | 2.33 | 0.22 | 15.8 | 255,739 |
| `app` | 32 | php-fpm-preload | 24,983 (24,171–25,200) | 1.27 | 1.39 | 1.74 | 0.14 | 15.2 | 373,228 |
| `app` | 32 | phpx | 322 (304–327) | 98.49 | 108.85 | 112.97 | 13.07 | 14.9 | 4,953 |
| `app` | 32 | phpx-code-cache | 1,027 (1,018–1,031) | 30.88 | 34.68 | 38.72 | 4.23 | 13.0 | 15,533 |
| `app` | 32 | phpx-preload | 1,413 (1,367–1,417) | 22.50 | 25.03 | 27.41 | 3.11 | 13.4 | 21,205 |
| `app` | 32 | phpx-snapshot | 3,619 (3,509–3,641) | 8.73 | 10.00 | 11.60 | 1.23 | 14.0 | 54,174 |
| `json` | 1 | php-fpm-opcache | 15,979 (15,790–16,117) | 0.06 | 0.08 | 0.09 | 0.04 | 15.9 | 239,057 |
| `json` | 1 | phpx | 3,968 (3,865–3,990) | 0.25 | 0.29 | 0.33 | 0.23 | 16.0 | 59,282 |
| `json` | 1 | phpx-snapshot | 1,998 (1,978–2,016) | 0.50 | 0.55 | 0.65 | 0.48 | 15.4 | 29,965 |
| `json` | 8 | php-fpm-opcache | 44,041 (39,162–44,789) | 0.17 | 0.22 | 0.29 | 0.07 | 15.9 | 644,818 |
| `json` | 8 | phpx | 8,861 (8,770–8,936) | 0.88 | 1.24 | 1.50 | 0.50 | 16.0 | 132,742 |
| `json` | 8 | phpx-snapshot | 4,680 (4,641–4,749) | 1.65 | 2.28 | 2.69 | 0.92 | 15.4 | 70,335 |
| `json` | 32 | php-fpm-opcache | 42,001 (41,621–42,531) | 0.75 | 0.84 | 0.98 | 0.07 | 15.9 | 629,911 |
| `json` | 32 | phpx | 5,981 (5,958–6,001) | 5.27 | 6.14 | 7.13 | 0.71 | 16.0 | 89,819 |
| `json` | 32 | phpx-snapshot | 3,615 (3,580–3,639) | 8.71 | 10.23 | 12.23 | 1.21 | 15.4 | 54,267 |
| `db` | 1 | php-fpm-opcache | 4,540 (4,378–4,553) | 0.22 | 0.25 | 0.29 | 0.19 | 16.9 | 67,442 |
| `db` | 1 | phpx | 2,078 (2,056–2,094) | 0.48 | 0.54 | 0.61 | 0.46 | 16.4 | 31,115 |
| `db` | 1 | phpx-snapshot | 1,407 (1,389–1,432) | 0.70 | 0.78 | 0.96 | 0.69 | 16.2 | 21,116 |
| `db` | 8 | php-fpm-opcache | 11,450 (11,385–11,636) | 0.66 | 0.89 | 0.92 | 0.33 | 16.9 | 172,147 |
| `db` | 8 | phpx | 4,901 (4,776–4,940) | 1.58 | 2.18 | 2.55 | 0.88 | 16.4 | 73,193 |
| `db` | 8 | phpx-snapshot | 3,163 (3,154–3,203) | 2.46 | 3.38 | 3.97 | 1.34 | 16.3 | 47,665 |
| `db` | 32 | php-fpm-opcache | 11,295 (11,221–11,345) | 2.80 | 3.40 | 3.60 | 0.34 | 17.0 | 169,567 |
| `db` | 32 | phpx | 3,784 (3,685–3,810) | 8.37 | 9.52 | 11.29 | 1.17 | 16.4 | 56,597 |
| `db` | 32 | phpx-snapshot | 2,625 (2,589–2,652) | 12.06 | 13.67 | 15.18 | 1.68 | 16.2 | 39,458 |

PHPX serves fewer requests with 32 clients than with 8. The cause has not been looked for.

### Fixed arrival rate

Requests arrive at a fixed rate whatever the engine does, over 64 connections, and latency counts from the time a request was due. The lower rate is 60% of what the slowest engine managed with 8 clients, the higher one 80% of the fastest. At the higher rate only PHP-FPM keeps up. For the others the latency only shows a queue that grows until the round ends.

| Endpoint | Arriving/s | Engine | Served/s | p50 ms | p95 ms | p99 ms | Requests |
|---|---:|---|---:|---:|---:|---:|---:|
| `app` | 201 | php-fpm-opcache | 182 | 0.88 | 1.21 | 1.37 | 3,015 |
| `app` | 201 | php-fpm-preload | 182 | 0.77 | 1.05 | 1.17 | 3,015 |
| `app` | 201 | phpx | 182 | 7.15 | 7.49 | 9.45 | 3,015 |
| `app` | 201 | phpx-code-cache | 182 | 2.67 | 4.07 | 5.82 | 3,015 |
| `app` | 201 | phpx-preload | 182 | 2.73 | 3.98 | 4.52 | 3,015 |
| `app` | 201 | phpx-snapshot | 182 | 1.86 | 2.22 | 2.58 | 3,015 |
| `app` | 20,376 | php-fpm-opcache | 17,154 | 281.49 | 539.46 | 557.25 | 305,640 |
| `app` | 20,376 | php-fpm-preload | 20,353 | 0.24 | 0.87 | 5.24 | 305,640 |
| `app` | 20,376 | phpx | 313 | 3051.36 | 5804.97 | 6043.08 | 9,894 |
| `app` | 20,376 | phpx-code-cache | 941 | 2875.76 | 5495.62 | 5728.99 | 29,040 |
| `app` | 20,376 | phpx-preload | 1,266 | 2830.64 | 5391.78 | 5618.37 | 38,893 |
| `app` | 20,376 | phpx-snapshot | 2,830 | 2580.07 | 4931.62 | 5136.20 | 86,339 |
| `json` | 2,808 | php-fpm-opcache | 2,787 | 0.15 | 0.21 | 0.23 | 42,120 |
| `json` | 2,808 | phpx | 2,787 | 0.29 | 0.34 | 0.41 | 42,120 |
| `json` | 2,808 | phpx-snapshot | 2,787 | 0.58 | 0.69 | 0.93 | 42,120 |
| `json` | 35,233 | php-fpm-opcache | 35,209 | 0.24 | 3.54 | 7.01 | 528,495 |
| `json` | 35,233 | phpx | 4,209 | 2651.86 | 5040.23 | 5245.81 | 126,379 |
| `json` | 35,233 | phpx-snapshot | 2,825 | 2791.00 | 5249.30 | 5482.06 | 84,783 |
| `db` | 1,898 | php-fpm-opcache | 1,877 | 0.32 | 0.39 | 0.47 | 28,470 |
| `db` | 1,898 | phpx | 1,877 | 0.50 | 0.57 | 0.73 | 28,470 |
| `db` | 1,898 | phpx-snapshot | 1,877 | 0.84 | 1.00 | 1.30 | 28,470 |
| `db` | 9,160 | php-fpm-opcache | 9,138 | 0.40 | 0.52 | 1.16 | 137,400 |
| `db` | 9,160 | phpx | 2,934 | 2066.75 | 3889.05 | 4054.80 | 88,385 |
| `db` | 9,160 | phpx-snapshot | 2,149 | 2320.82 | 4390.38 | 4573.21 | 64,555 |

At the lower `app` rate, "served" is below "arriving" for every engine, although all 3,015 requests due were answered: the time after the last arrival counts too.

## Method

- **Machine:** 11th Gen Intel(R) Core(TM) i5-1145G7 @ 2.60GHz, 8 threads, 30 GiB, Linux 7.0.0-48-generic, `powersave` governor. The load generator, nginx and the engines shared it.
- **PHP:** 8.5.14, not thread-safe, built from source with default optimization. FPM: `pm=static`, OPcache with 128 MiB; `php-fpm-preload` also uses `opcache.preload`. JIT was enabled only in the command-line column that says so.
- **PHPX:** release build of this milestone's sources, SHA-256 `bc109af114c32604…`. It was built before the commit, so the JSON files name the previous commit and `tree_modified`.
- **Order:** engines took turns within each round, in alternating order.
- **Shorter than planned:** the project's protocol asks for 30 s of warm-up and five rounds of 60 s. These runs used 5 s and five rounds of 3 s. Differences of a few percent between two rows mean nothing.
- **Not measured:** memory after a long idle period, start-up with a cold disk cache, a Laravel application, and a persistent-worker PHP server.
- Other light work, such as editing files, went on during the HTTP runs.

```bash
cargo build --release --locked --example loadgen --bin phpx
python3 tools/bench/cli.py --php <php> --engine target/release/phpx --runs 30 --json cli.json
python3 tools/bench/serve.py --fpm <php-fpm> --php <php> --engine target/release/phpx \
  --loadgen target/release/examples/loadgen --json http.json
```

`serve.py` takes `--warmup 30 --seconds 60` for the full protocol.
