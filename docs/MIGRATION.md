# Migrating to cuaPHP

This guide helps you decide whether an application can run on cuaPHP `0.1.0-rc.5`, and how to move it without risk. cuaPHP aims to run PHP 8.5 code unchanged. It does not run all of it yet: [COMPATIBILITY.md](../COMPATIBILITY.md) has the numbers.

**In short:** self-contained applications and services that use PDO (SQLite or PostgreSQL), sessions, JSON, and plain PHP are candidates. Laravel, Symfony, WordPress, and Composer itself are not, yet.

## 1. Check your application

```bash
cphp -m                                   # extensions cuaPHP has
cphp -r 'var_dump(function_exists("proc_open"));'
```

`function_exists()`, `class_exists()`, and `extension_loaded()` tell the truth. Compare them with what your code and its dependencies need: `composer show --platform` on your current installation lists the extensions.

cuaPHP reports what it lacks as an error with the file and line. It does not skip it. Run your test suite: calls that are never tested stay unknown.

## 2. Framework and library status

Tested by hand with the versions shown, by comparing the output of a small program with that of PHP 8.5.14. "Works" means that program, not the library's whole test suite.

| Package | Result | Reason |
|---|---|---|
| nikic/fast-route 1.3, guzzlehttp/psr7 2.8, symfony/yaml 7.3, erusev/parsedown 1.7, mustache/mustache 2.14, ramsey/uuid 4.9, doctrine/collections 2.3, doctrine/inflector 2.1, doctrine/lexer 3.0 | Works | |
| symfony/console 7.3, nesbot/carbon 3.10, vlucas/phpdotenv 5.6 | Fails | Missing parts of Reflection |
| symfony/string 7.3 | Fails | The `intl` polyfills need `PCRE_VERSION` |
| monolog/monolog 3.9 | Fails | `Fiber` |
| twig/twig 3.21 | Fails | `hash('xxh128')` |
| nikic/php-parser 5.6 | Fails | `tokenizer` extension |
| Composer 2, Laravel, Symfony, WordPress | **Not supported, not tested** | They need several of the above, and extensions cuaPHP lacks (Phar, cURL, DOM, OpenSSL functions, MySQL) |

Libraries installed with Composer on PHP can be loaded: `vendor/autoload.php` is ordinary PHP. Installing packages needs PHP.

## 3. Syntax

The syntax of PHP 8.5 is accepted, except:

| Missing | What happens | Instead |
|---|---|---|
| Property hooks | Parse error | Methods, or `__get()`/`__set()` |
| Fibers, lazy objects | `Class "Fiber" not found` | Generators |
| Aliasing the result of a function declared with `&` | A copy is assigned | Return an object |
| Making a static property a reference (`A::$x = &$y`) | Error | Assign the value |

## 4. Runtime semantics

These differ from a default PHP installation:

- **Errors** in the service go to the log, not to the client. `--display-errors` or `cphp -S` shows them.
- **No warm state.** Each request compiles its files and starts empty, as in PHP without OPcache. [Optimizations](OPTIMIZATIONS.md) are opt-in.
- **Speed.** cuaPHP starts faster than PHP but runs code more slowly: 6 to 28 times in our CPU-bound scripts, and PHP-FPM with OPcache serves 2 to 7 times as many pages. Time spent waiting for a database does not change. Measure your own pages. The measurements are in [reports/h8-benchmarks.md](../reports/h8-benchmarks.md).
- **Strings are copied** when assigned. Many copies of a long string need more memory than in PHP.
- **Time zones** use cuaPHP's embedded IANA main-format database (`tzdata 2026f`), matching PHP 8.5's bundled timelib without depending on host `/usr/share/zoneinfo`; updates ship with cuaPHP releases rather than `pecl/timezonedb`.
- **Object numbers** (`#3` in `var_dump()`) and `memory_get_usage()` differ.
- **Limits**: memory, CPU time, elapsed time, call depth, and open streams are limited separately. See [SERVICE.md](SERVICE.md#resource-budgets).

INI directives cuaPHP does not implement are ignored in the CLI, as PHP does with unknown ones. `cphp serve` logs each. There is no `php.ini`: pass settings with `-d`.

### Sessions

- The cookie is named `CPHPSESSID`, so PHP and cuaPHP can serve one host name without mixing up their sessions. Change it with `session_name()` or `-d session.name=...`.
- The cookie is `HttpOnly` by default.
- An ID sent in a client cookie that the server did not create is always replaced (`session.use_strict_mode`). Calling `session_id()` explicitly in a script still sets the ID, as in PHP; do not pass untrusted client data to `session_id()`.
- Session files are cuaPHP's own. PHP and cuaPHP do not share sessions: users log in again when they change runtime.
- `session_set_save_handler()` is not available.

### Database

- Drivers: `pdo_sqlite` and `pdo_pgsql`. There is no MySQL driver, `mysqli`, or `pgsql` extension.
- If a connection breaks during `COMMIT`, PDO throws with SQLSTATE `08006`, and `inTransaction()` is false. Whether the transaction took effect is unknown. cuaPHP never retries it. Check with an idempotency key before you do.
- PostgreSQL connection strings take `host`, `port`, `dbname`, `user`, `password`, `sslmode`, `sslrootcert`, and `require_auth`. Options about naming, keepalives, and timeouts of the connection are ignored. Any other is an error.
- The password is not sent in clear text (`password` in `pg_hba.conf`) to another machine unless `sslmode` is `verify-ca` or `verify-full`, or `sslrootcert` is set with `require`. Add `require_auth=password` to allow it. SCRAM and MD5 are not affected.
- Connections are not persistent. Use a pooler such as PgBouncer.

## 5. Standard library and extensions

| Extension | Status |
|---|---|
| Core, standard | Partial. Missing: processes (`exec()`, `proc_open()`), sockets, stream wrappers, contexts and filters, `mail()`, DNS, file uploads, images |
| ctype, json, pcre | Complete, apart from details in `COMPATIBILITY.md` |
| date | Complete, apart from `listAbbreviations()`, `strftime()`, and sunrise functions |
| SPL | Classes complete. Missing: `spl_autoload()`, `spl_classes()` |
| mbstring | UTF-8, UTF-16, UTF-32, ISO-8859-1, ISO-8859-15, Windows-1252, ASCII. Others are refused |
| hash | MD5, SHA-1, SHA-2, CRC32, HMAC, PBKDF2. No incremental hashing |
| filter | `filter_var()` and `filter_var_array()`. No `filter_input()` |
| session | Files only |
| zlib | Functions on strings. No `gzopen()` or incremental functions |
| PDO | SQLite and PostgreSQL. Emulated named parameters, common attributes only |
| Reflection | Enough for constructor injection and attributes. Much is missing |
| Not available | bcmath, curl, dom, fileinfo, gd, iconv, intl, mysqli, openssl, pcntl, phar, posix, simplexml, soap, sockets, sodium, tokenizer, xml, zip |

Extensions compiled for PHP (`.so`) cannot be loaded.

## 6. Development tools

| Tool | On cuaPHP |
|---|---|
| `cphp -r`, `-S`, `-m`, `-v` | As with `php` |
| Xdebug, profilers, PHPStan, Psalm, PHP-CS-Fixer, Rector | Run them on PHP. They read the same source |
| PHPUnit | Not verified |
| `cphp -l` | Checks what cuaPHP accepts. Use `php -l` as well |

Keep PHP 8.5 in development and CI. cuaPHP is an additional place to run the code, not a replacement for the tools.

## 7. Move traffic gradually

PHP and cuaPHP can run side by side. The rule that keeps this safe:

> **Choose the runtime before the request runs. Never send a request that failed on one runtime to the other.**

A request that failed may already have charged a card or sent an e-mail. cuaPHP does not retry requests, and the proxy must not either.

1. **Compare offline.** Run your tests, then the same read-only requests, against both. Use a copy of the database.
2. **Start with what cannot write.** Route a few read-only paths to cuaPHP.
3. **Then a fixed share of users**, chosen by a stable property such as a hash of the user ID. A user should not alternate between runtimes, because sessions are not shared.
4. **Raise the share** while error rate, latency, and business figures (orders, payments) stay the same as in the group on PHP.
5. **Keep PHP deployed** until cuaPHP has run through a full business cycle.

With nginx, choosing by client address:

```nginx
split_clients "$remote_addr" $runtime {
    5%      cuaphp;
    *       php;
}
map $runtime $backend {
    cuaphp  127.0.0.1:8000;
    php     127.0.0.1:8080;    # nginx or Apache in front of PHP-FPM
}
server {
    location / {
        proxy_pass http://$backend;
        proxy_set_header Host $host;
        proxy_next_upstream off;                 # never repeat a request elsewhere
    }
}
```

**To go back**, set the share to 0% and reload nginx. Requests in progress finish where they started. Code and database are the same for both runtimes, so nothing needs to be converted. To go back to an earlier version of cuaPHP or of the application, see [SERVICE.md](SERVICE.md#deploy-and-roll-back).

## 8. Report what does not work

A minimal script with the output of PHP and of cuaPHP is the most useful report. See [CONTRIBUTING.md](../CONTRIBUTING.md).
