#!/usr/bin/env python3
"""Stdlib unit tests for `extract_7z_ipa.py` path & file-type guards."""

import os
from pathlib import Path
import tempfile
import unittest

import extract_7z_ipa as ex


class SafeExtractionTests(unittest.TestCase):
    def test_accepts_normal_ipa_name(self):
        self.assertEqual(ex.safe_member_name("com.example.app_v1.ipa"), "com.example.app_v1.ipa")

    def test_rejects_traversal_absolute_nested_and_non_ipa(self):
        for bad in [
            "../evil.ipa",
            "/tmp/evil.ipa",
            "Payload/evil.ipa",
            "./../evil.ipa",
            "..\\evil.ipa",
            "app.zip",
            "",
            "bad\nname.ipa",
        ]:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    ex.safe_member_name(bad)

    def test_rejects_symlink_and_size_cap(self):
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            real = root / "real.ipa"
            real.write_bytes(b"PK\x03\x04test")
            ex.assert_regular_output(real, expected_size=8)
            with self.assertRaises(ValueError):
                ex.assert_regular_output(real, expected_size=9)

            link = root / "link.ipa"
            os.symlink(real, link)
            with self.assertRaises(ValueError):
                ex.assert_regular_output(link)

            old_cap = ex.MAX_IPA_BYTES
            try:
                ex.MAX_IPA_BYTES = 4
                with self.assertRaises(ValueError):
                    ex.assert_regular_output(real)
            finally:
                ex.MAX_IPA_BYTES = old_cap


if __name__ == "__main__":
    unittest.main()
