<?php
declare(strict_types=1);
require __DIR__ . '/lib.php';

$token = $_GET['token'] ?? '';
if (Residue::$seen !== [] || isset($GLOBALS_LEAK)) {
    http_response_code(500);
    exit('state of an earlier request');
}
Residue::$seen[] = $token;
$cycle = new Residue();
$cycle->self = $cycle;
$GLOBALS_LEAK = str_repeat($token, 100);
ini_set('precision', '5');

$release = require __DIR__ . '/release.php';
header('Content-Type: application/json');

switch ($_GET['do'] ?? 'page') {
    case 'page':
        $items = array_map(fn (int $i): array => ['id' => $i, 'name' => "item $i"], range(1, 50));
        usort($items, fn (array $a, array $b): int => $b['id'] <=> $a['id']);
        echo json_encode(['token' => $token, 'release' => $release, 'items' => count($items), 'first' => $items[0]['id']]);
        break;
    case 'write':
    case 'refuse':
        $id = (new Store(getenv('SOAK_DB')))->add($_POST['token'], (int) $_POST['amount'], $_GET['do'] === 'refuse');
        echo json_encode(['token' => $_POST['token'], 'id' => $id]);
        break;
    case 'read':
        $rows = (new Store(getenv('SOAK_DB')))->last(20);
        echo json_encode(['token' => $token, 'rows' => count($rows)]);
        break;
    case 'session':
        session_start();
        $_SESSION['count'] = ($_SESSION['count'] ?? 0) + 1;
        echo json_encode(['token' => $token, 'count' => $_SESSION['count']]);
        break;
    case 'exit':
        echo json_encode(['token' => $token, 'exit' => true]);
        exit(3);
    case 'throw':
        throw new RuntimeException('expected by the soak test');
    case 'memory':
        $all = [];
        while (true) {
            $all[] = str_repeat('x', 100000);
        }
    case 'loop':
        while (true) {
        }
    case 'slow':
        usleep(200000);
        echo json_encode(['token' => $token]);
        break;
}
