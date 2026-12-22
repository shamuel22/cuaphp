"""The application served in the HTTP benchmarks: a front controller, a container, a router and
sixty small service classes in files of their own, plus a JSON and an SQLite endpoint."""

import sqlite3
from pathlib import Path

SERVICE = """<?php
declare(strict_types=1);

namespace Bench\\Service;

use Bench\\Service;

final class Service{n} implements Service
{{
    private array $options;

    public function __construct(array $options = [])
    {{
        $this->options = array_merge(['name' => 'service-{n}', 'weight' => {n}, 'tags' => ['a', 'b{n}']], $options);
    }}

    public function name(): string
    {{
        return $this->options['name'];
    }}

    public function weight(int $scale): int
    {{
        $total = 0;
        foreach ($this->options['tags'] as $i => $tag) {{
            $total += strlen($tag) * ($i + 1);
        }}
        return $total * $scale + $this->options['weight'];
    }}

    public function describe(string $prefix, ?string $suffix = null): string
    {{
        $parts = [$prefix, $this->name(), (string) $this->weight(3)];
        if ($suffix !== null) {{
            $parts[] = $suffix;
        }}
        return implode(' / ', $parts);
    }}

    public function summary(array $rows): array
    {{
        $out = [];
        foreach ($rows as $row) {{
            $key = $row['kind'] ?? 'none';
            $out[$key] = ($out[$key] ?? 0) + ($row['amount'] ?? 0);
        }}
        return $out;
    }}
}}
"""

FILES = {
    "src/Service.php": """<?php
namespace Bench;
interface Service { public function name(): string; public function weight(int $scale): int; }
""",
    "src/Container.php": """<?php
namespace Bench;
final class Container
{
    private array $made = [];
    public function __construct(private array $factories) {}
    public function get(string $id): object { return $this->made[$id] ??= ($this->factories[$id])($this); }
}
""",
    "src/Router.php": """<?php
namespace Bench;
final class Router
{
    private array $routes = [];
    public function add(string $path, string $handler): void { $this->routes[$path] = $handler; }
    public function match(string $path): ?string { return $this->routes[$path] ?? null; }
}
""",
    # What a framework does on every request before it looks at the request.
    "bootstrap.php": """<?php
if (!isset($app)) {
    spl_autoload_register(static function (string $class): void {
        require __DIR__ . '/src/' . str_replace(['Bench\\\\', '\\\\'], ['', '/'], $class) . '.php';
    });
    $config = require __DIR__ . '/config.php';
    $factories = [];
    foreach ($config['services'] as $id => $class) {
        $factories[$id] = static fn($c) => new $class(['name' => $id]);
    }
    $app = new Bench\\Container($factories);
    $router = new Bench\\Router();
    foreach ($config['routes'] as $path => $handler) { $router->add($path, $handler); }
    foreach ($config['services'] as $id => $class) { $app->get($id); }
}
""",
    "public/app.php": """<?php
require_once __DIR__ . '/../bootstrap.php';
$lines = [];
foreach (['s1', 's20', 's40', 's60'] as $id) { $lines[] = '<li>' . htmlspecialchars($app->get($id)->describe('<b>', 'x')) . '</li>'; }
echo '<h1>', $router->match('/route/77'), "</h1>\\n<ul>\\n", implode("\\n", $lines), "\\n</ul>\\n";
""",
    "public/json.php": """<?php
header('Content-Type: application/json');
$rows = [];
for ($i = 0; $i < 20; $i++) { $rows[] = ['id' => $i, 'name' => "item $i", 'price' => $i * 1.5, 'tags' => ['a', 'b']]; }
echo json_encode(['ok' => true, 'rows' => $rows]);
""",
    "public/db.php": """<?php
$db = new PDO('sqlite:' . __DIR__ . '/../invoices.sqlite');
$db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
$st = $db->prepare('SELECT i.id, i.customer, SUM(l.qty * l.cents) AS total FROM invoice i JOIN line l ON l.invoice = i.id WHERE i.id BETWEEN ? AND ? GROUP BY i.id ORDER BY i.id');
$st->execute([10, 29]);
foreach ($st->fetchAll(PDO::FETCH_ASSOC) as $row) { echo $row['id'], ' ', htmlspecialchars($row['customer']), ' ', number_format($row['total'] / 100, 2), "\\n"; }
""",
}


def build(root: Path):
    files = dict(FILES)
    for n in range(1, 61):
        files[f"src/Service/Service{n}.php"] = SERVICE.format(n=n)
    services = "".join(f"'s{n}' => 'Bench\\\\Service\\\\Service{n}',\n" for n in range(1, 61))
    routes = "".join(f"'/route/{n}' => 'handler{n}',\n" for n in range(200))
    files["config.php"] = f"<?php\nreturn ['services' => [\n{services}], 'routes' => [\n{routes}]];\n"
    names = ["Service", "Container", "Router", *(f"Service/Service{n}" for n in range(1, 61))]
    listed = "".join(f"require_once __DIR__ . '/src/{n}.php';\n" for n in names)
    files["preload.php"] = "<?php\n" + listed
    for name, text in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
    db = sqlite3.connect(root / "invoices.sqlite")
    db.executescript(
        "CREATE TABLE invoice (id INTEGER PRIMARY KEY, customer TEXT);"
        "CREATE TABLE line (invoice INTEGER, qty INTEGER, cents INTEGER);"
        "CREATE INDEX line_invoice ON line (invoice);"
    )
    db.executemany("INSERT INTO invoice VALUES (?, ?)", [(i, f"Customer <{i}>") for i in range(500)])
    rows = [(i, 1 + (i * k) % 5, 100 + (i * 37 + k * 11) % 9000) for i in range(500) for k in range(8)]
    db.executemany("INSERT INTO line VALUES (?, ?, ?)", rows)
    db.commit()
    db.close()
