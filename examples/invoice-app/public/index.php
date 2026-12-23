<?php
declare(strict_types=1);

/**
 * cuaPHP Reference Transactional Invoice HTTP Application (Brief §1 & §8).
 *
 * Runs unmodified on both official PHP 8.5.14 (`php -S`) and cuaPHP (`cphp -S` / `cphp serve`)
 * against SQLite and real PostgreSQL.
 */

function open_db(): PDO {
    $dsn = getenv('INVOICE_DB_DSN');
    if ($dsn === false || $dsn === '') {
        $dsn = 'sqlite::memory:';
    }
    $user = getenv('INVOICE_DB_USER');
    $pass = getenv('INVOICE_DB_PASS');
    $pdo = new PDO(
        $dsn,
        $user === false ? '' : $user,
        $pass === false ? '' : $pass
    );
    $pdo->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
    return $pdo;
}

function is_pgsql(string $dsn): bool {
    return str_starts_with($dsn, 'pgsql:');
}

function json_response(int $status, array $payload): void {
    http_response_code($status);
    header('Content-Type: application/json');
    echo json_encode($payload, JSON_UNESCAPED_SLASHES);
}

$method = $_SERVER['REQUEST_METHOD'] ?? 'GET';
$path = $_SERVER['PATH_INFO'] ?? '';
if ($path === '') {
    $uri = $_SERVER['REQUEST_URI'] ?? '/';
    $qpos = strpos($uri, '?');
    $path = $qpos === false ? $uri : substr($uri, 0, $qpos);
}

if ($method === 'GET' && $path === '/') {
    $company = $_GET['company'] ?? 'Acme';
    header('Content-Type: text/html; charset=UTF-8');
    setcookie('theme', 'dark', 0, '/', '', false, true);
    setcookie('locale', 'en', 0, '/', '', false, false);
    echo '<h1>Invoices for ' . htmlspecialchars($company) . '</h1>';
    return;
}

if ($method === 'GET' && $path === '/redirect') {
    header('Location: /', true, 302);
    return;
}

if ($path === '/session') {
    session_start();
    if ($method === 'POST') {
        $raw = file_get_contents('php://input');
        $data = json_decode($raw === false ? '' : $raw, true);
        if (is_array($data) && isset($data['company'])) {
            $_SESSION['company'] = $data['company'];
        }
    }
    json_response(200, [
        'company' => $_SESSION['company'] ?? null,
    ]);
    return;
}

if ($method === 'GET' && $path === '/inventory') {
    $productId = intval($_GET['product_id'] ?? '1');
    $pdo = open_db();
    $pStmt = $pdo->prepare('SELECT id, stock_qty, unit_price_cents FROM products WHERE id = :id');
    $pStmt->execute([':id' => $productId]);
    $prod = $pStmt->fetch(PDO::FETCH_ASSOC);
    if ($prod === false) {
        json_response(404, ['error' => 'product_not_found']);
        return;
    }
    $invCount = intval($pdo->query('SELECT COUNT(*) FROM invoices')->fetchColumn());
    $lineCount = intval($pdo->query('SELECT COUNT(*) FROM invoice_lines')->fetchColumn());
    json_response(200, [
        'product_id' => intval($prod['id']),
        'stock_qty' => intval($prod['stock_qty']),
        'unit_price_cents' => intval($prod['unit_price_cents']),
        'invoice_count' => $invCount,
        'line_count' => $lineCount,
    ]);
    return;
}

if ($method === 'POST' && $path === '/invoices') {
    $raw = file_get_contents('php://input');
    $data = json_decode($raw === false ? '' : $raw, true);
    if (!is_array($data)) {
        json_response(422, ['error' => 'invalid_json']);
        return;
    }

    $companyId = intval($data['company_id'] ?? 0);
    $productId = intval($data['product_id'] ?? 0);
    $qty = intval($data['qty'] ?? 0);
    $idemKey = strval($data['idempotency_key'] ?? '');
    $failBeforeCommit = boolval($data['fail_before_commit'] ?? false);
    $holdMs = intval($data['hold_ms'] ?? 0);

    if ($companyId <= 0 || $productId <= 0 || $qty <= 0 || $idemKey === '') {
        json_response(422, ['error' => 'validation_failed']);
        return;
    }

    $dsn = getenv('INVOICE_DB_DSN');
    $pg = is_pgsql($dsn === false ? '' : $dsn);
    $pdo = open_db();

    // Check idempotency key before starting a new write transaction.
    $check = $pdo->prepare(
        'SELECT id, company_id, idempotency_key, total_cents, qty FROM invoices WHERE company_id = :cid AND idempotency_key = :key'
    );
    $check->execute([':cid' => $companyId, ':key' => $idemKey]);
    $existing = $check->fetch(PDO::FETCH_ASSOC);
    if ($existing !== false) {
        $stockStmt = $pdo->prepare('SELECT stock_qty FROM products WHERE id = :pid');
        $stockStmt->execute([':pid' => $productId]);
        $rem = intval($stockStmt->fetchColumn());
        json_response(200, [
            'id' => intval($existing['id']),
            'company_id' => intval($existing['company_id']),
            'idempotency_key' => $existing['idempotency_key'],
            'total_cents' => intval($existing['total_cents']),
            'qty' => intval($existing['qty']),
            'remaining_stock' => $rem,
            'idempotent_replay' => true,
        ]);
        return;
    }

    $pdo->beginTransaction();
    try {
        $selectSql = $pg
            ? 'SELECT id, stock_qty, unit_price_cents FROM products WHERE id = :pid AND company_id = :cid FOR UPDATE'
            : 'SELECT id, stock_qty, unit_price_cents FROM products WHERE id = :pid AND company_id = :cid';
        $pStmt = $pdo->prepare($selectSql);
        $pStmt->execute([':pid' => $productId, ':cid' => $companyId]);
        $prod = $pStmt->fetch(PDO::FETCH_ASSOC);
        if ($prod === false) {
            $pdo->rollBack();
            json_response(404, ['error' => 'product_not_found']);
            return;
        }

        $stock = intval($prod['stock_qty']);
        $unitPriceCents = intval($prod['unit_price_cents']);

        if ($holdMs > 0) {
            usleep($holdMs * 1000);
        }

        if ($stock < $qty) {
            $pdo->rollBack();
            json_response(409, [
                'error' => 'insufficient_stock',
                'available' => $stock,
            ]);
            return;
        }

        $upd = $pdo->prepare(
            'UPDATE products SET stock_qty = stock_qty - :qty WHERE id = :pid AND stock_qty >= :qty2'
        );
        $upd->execute([':qty' => $qty, ':pid' => $productId, ':qty2' => $qty]);
        if ($upd->rowCount() === 0) {
            $pdo->rollBack();
            json_response(409, ['error' => 'insufficient_stock']);
            return;
        }

        $totalCents = $qty * $unitPriceCents;

        if ($pg) {
            $insInv = $pdo->prepare(
                'INSERT INTO invoices (company_id, idempotency_key, total_cents, qty) VALUES (:cid, :key, :total, :qty) RETURNING id'
            );
            $insInv->execute([
                ':cid' => $companyId,
                ':key' => $idemKey,
                ':total' => $totalCents,
                ':qty' => $qty,
            ]);
            $invoiceId = intval($insInv->fetchColumn());
        } else {
            $insInv = $pdo->prepare(
                'INSERT INTO invoices (company_id, idempotency_key, total_cents, qty) VALUES (:cid, :key, :total, :qty)'
            );
            $insInv->execute([
                ':cid' => $companyId,
                ':key' => $idemKey,
                ':total' => $totalCents,
                ':qty' => $qty,
            ]);
            $invoiceId = intval($pdo->lastInsertId());
        }

        $insLine = $pdo->prepare(
            'INSERT INTO invoice_lines (invoice_id, product_id, qty, unit_price_cents, line_total_cents) VALUES (:iid, :pid, :qty, :price, :total)'
        );
        $insLine->execute([
            ':iid' => $invoiceId,
            ':pid' => $productId,
            ':qty' => $qty,
            ':price' => $unitPriceCents,
            ':total' => $totalCents,
        ]);

        if ($failBeforeCommit) {
            throw new RuntimeException('Simulated failure after inventory deduction');
        }

        $pdo->commit();

        json_response(201, [
            'id' => $invoiceId,
            'company_id' => $companyId,
            'idempotency_key' => $idemKey,
            'total_cents' => $totalCents,
            'qty' => $qty,
            'remaining_stock' => $stock - $qty,
            'idempotent_replay' => false,
        ]);
        return;
    } catch (PDOException $e) {
        if ($pdo->inTransaction()) {
            $pdo->rollBack();
        }
        $sqlstate = strval($e->getCode());
        if ($sqlstate === '08006') {
            json_response(503, [
                'error' => 'commit_uncertain',
                'sqlstate' => $sqlstate,
            ]);
            return;
        }
        if ($sqlstate === '23000' || $sqlstate === '23505') {
            json_response(409, [
                'error' => 'duplicate_idempotency_key',
                'sqlstate' => $sqlstate,
            ]);
            return;
        }
        json_response(500, ['error' => $e->getMessage()]);
        return;
    } catch (Throwable $e) {
        if ($pdo->inTransaction()) {
            $pdo->rollBack();
        }
        json_response(500, [
            'error' => 'transaction_rolled_back',
            'detail' => $e->getMessage(),
        ]);
        return;
    }
}

json_response(404, ['error' => 'not_found']);
