"""Unit tests for the strict partial PHPT adapter (TEST/FILE/EXPECT only)."""
import unittest
from phpt import normalize_phpt_output, parse_phpt


class TestPartialPhpt(unittest.TestCase):
    def test_valid_minimal_phpt(self):
        raw = b"--TEST--\nSimple\n--FILE--\n<?php echo 1;\n--EXPECT--\n1\n"
        sec = parse_phpt(raw)
        self.assertEqual(sec["TEST"], b"Simple")
        self.assertEqual(sec["FILE"], b"<?php echo 1;")
        self.assertEqual(sec["EXPECT"], b"1")

    def test_rejects_unknown_section(self):
        raw = b"--TEST--\nWith INI\n--INI--\nfoo=1\n--FILE--\n<?php echo 1;\n--EXPECT--\n1\n"
        with self.assertRaisesRegex(ValueError, "Unsupported PHPT section: --INI--"):
            parse_phpt(raw)

    def test_rejects_expectf_section(self):
        raw = b"--TEST--\nExpectf\n--FILE--\n<?php echo 1;\n--EXPECTF--\n%d\n"
        with self.assertRaisesRegex(ValueError, "Unsupported PHPT section: --EXPECTF--"):
            parse_phpt(raw)

    def test_rejects_missing_section(self):
        raw = b"--TEST--\nMissing expect\n--FILE--\n<?php echo 1;\n"
        with self.assertRaisesRegex(ValueError, "Missing required PHPT section"):
            parse_phpt(raw)

    def test_normalization_crlf(self):
        self.assertEqual(normalize_phpt_output(b"hello\r\nworld\r\n"), b"hello\nworld")


if __name__ == "__main__":
    unittest.main()
