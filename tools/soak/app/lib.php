<?php
// Shared by every page of the soak application.
declare(strict_types=1);

final class Store
{
    private PDO $db;

    public function __construct(string $file)
    {
        $this->db = new PDO('sqlite:' . $file);
        $this->db->setAttribute(PDO::ATTR_ERRMODE, PDO::ERRMODE_EXCEPTION);
        $this->db->exec('PRAGMA busy_timeout = 5000');
        // No unique key on `token`: a request that ran twice must show.
        $this->db->exec('CREATE TABLE IF NOT EXISTS entries (n INTEGER PRIMARY KEY, token TEXT NOT NULL, amount INTEGER NOT NULL)');
    }

    public function add(string $token, int $amount, bool $fail): int
    {
        $this->db->beginTransaction();
        try {
            $insert = $this->db->prepare('INSERT INTO entries (token, amount) VALUES (?, ?)');
            $insert->execute([$token, $amount]);
            if ($fail) {
                throw new DomainException('refused after the insert');
            }
            $id = (int) $this->db->lastInsertId();
            $this->db->commit();
            return $id;
        } catch (Throwable $e) {
            $this->db->rollBack();
            throw $e;
        }
    }

    public function last(int $n): array
    {
        $rows = $this->db->prepare('SELECT n, token, amount FROM entries ORDER BY n DESC LIMIT ' . $n);
        $rows->execute();
        return $rows->fetchAll(PDO::FETCH_ASSOC);
    }
}

// Left behind by every request on purpose: the next one must not see it.
final class Residue
{
    public static array $seen = [];
    public ?Residue $self = null;
}
