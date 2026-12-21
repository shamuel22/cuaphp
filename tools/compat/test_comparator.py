"""Comparator self-tests. Independent of PHP and do not certify runtime compatibility."""
import base64
import sys
import unittest
from compare import check_reference, compare, run


class TestComparator(unittest.TestCase):
    def setUp(self):
        self.ref = {"out": "YQo=", "err": "", "exit": 0}

    def test_exact_match(self):
        self.assertEqual(compare(self.ref, self.ref.copy()), "PASS")

    def test_whitespace_and_newline(self):
        self.assertEqual(compare(self.ref, dict(self.ref, out="YQ==")), "DIFF out")

    def test_diagnostic_diff(self):
        self.assertEqual(compare(self.ref, dict(self.ref, err="IQ==")), "DIFF err")

    def test_exit_code_diff(self):
        self.assertEqual(compare(self.ref, dict(self.ref, exit=1)), "DIFF exit")

    def test_invalid_reference(self):
        self.assertFalse(check_reference("1_01_hello.php", dict(self.ref, exit=1)))
        self.assertFalse(check_reference("2_06_warning.php", self.ref))
        self.assertFalse(check_reference("1_01_hello.php", {"error": "timeout"}))
        self.assertFalse(
            check_reference("2_08_syntax_error.php", dict(self.ref, exit=255, err="IQ=="))
        )

    def test_raw_byte_capture(self):
        got = run(
            [sys.executable, "-c", "import os;os.write(1,bytes([0,255]));os.write(2,b'!');exit(7)"]
        )
        self.assertEqual(
            got, {"out": base64.b64encode(bytes([0, 255])).decode(), "err": "IQ==", "exit": 7}
        )

    def test_signal_death(self):
        got = run([sys.executable, "-c", "import os;os.kill(os.getpid(),15)"])
        self.assertEqual(compare(self.ref, got), "ERROR signal 15")

    def test_timeout(self):
        got = run([sys.executable, "-c", "import time;time.sleep(4)"], seconds=0.15)
        self.assertEqual(compare(self.ref, got), "ERROR timeout")

    def test_output_limit(self):
        got = run([sys.executable, "-c", "import os;os.write(1,b'a'*1048576)"])
        self.assertEqual(compare(self.ref, got), "ERROR output-limit")


if __name__ == "__main__":
    unittest.main()
