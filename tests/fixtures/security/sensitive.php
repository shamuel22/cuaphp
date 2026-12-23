<?php
// Stack traces of failed calls that were given secrets.
$trace = function (callable $f) { try { $f(); } catch (Throwable $e) { foreach ($e->getTrace() as $i => $x) if ($i < 1) echo $x['function'], '(', implode(', ', array_map(fn ($a) => is_object($a) ? get_class($a) : json_encode($a), $x['args'] ?? [])), ') '; echo str_contains($e->getTraceAsString() . print_r($e->getTrace(), true), 's3cret') ? "LEAK\n" : "hidden\n"; } };
$trace(fn () => password_hash('s3cret', 'nope'));
$trace(fn () => call_user_func('password_hash', 's3cret', 'nope'));
$trace(fn () => password_hash(...['s3cret', 'nope']));
$trace(fn () => hash_hmac('nope', 'data', 's3cret'));
$trace(fn () => hash_pbkdf2('nope', 's3cret', 'salt', 1));
$trace(fn () => hash_equals('s3cret', 5));
$trace(fn () => new PDO('nope:x', 'user', 's3cret'));
$trace(fn () => new PDO('pgsql:host=127.0.0.1;port=1', 'user', 's3cret'));
function typed(#[SensitiveParameter] string $p, int $n) {}
$trace(fn () => typed('s3cret', 'x'));
$trace(fn () => typed('s3cret'));
