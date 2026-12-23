#!/usr/bin/env python3
"""Unit tests for scripts/bump_version.py line-ending preservation and parity checks."""

import tempfile
import unittest
from pathlib import Path
import sys

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import bump_version as bv


class TestBumpVersion(unittest.TestCase):
    def _seed_workspace(self, root: Path, eol: bytes) -> None:
        cargo_toml = (
            b"[workspace]\nmembers = [\"crates/tsugi-core\", \"crates/tsugi-cli\"]\n\n"
            b"[workspace.package]\nversion = \"0.2.0\"\n"
        ).replace(b"\n", eol)
        cargo_lock = (
            b"[[package]]\nname = \"tsugi-core\"\nversion = \"0.2.0\"\n\n"
            b"[[package]]\nname = \"tsugi-cli\"\nversion = \"0.2.0\"\n"
        ).replace(b"\n", eol)
        changelog = (
            b"# Changelog\n\n## [Unreleased]\n\n## [0.2.0] - 2026-12-20\n"
        ).replace(b"\n", eol)
        (root / "Cargo.toml").write_bytes(cargo_toml)
        (root / "Cargo.lock").write_bytes(cargo_lock)
        (root / "CHANGELOG.md").write_bytes(changelog)

    def test_preserves_lf_line_endings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._seed_workspace(root, b"\n")
            bv.replace_workspace_version(root / "Cargo.toml", "0.3.0")
            bv.update_lockfile_versions(root / "Cargo.lock", "0.3.0")
            bv.update_changelog(root / "CHANGELOG.md", "0.3.0", "2026-12-23")

            for name in ("Cargo.toml", "Cargo.lock", "CHANGELOG.md"):
                data = (root / name).read_bytes()
                self.assertNotIn(b"\r\n", data, f"{name} gained CRLF bytes")
                self.assertIn(b"0.3.0", data)
            bv.check_parity(root, expected_tag="v0.3.0")

    def test_preserves_crlf_line_endings(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._seed_workspace(root, b"\r\n")
            bv.replace_workspace_version(root / "Cargo.toml", "0.3.0")
            bv.update_lockfile_versions(root / "Cargo.lock", "0.3.0")
            bv.update_changelog(root / "CHANGELOG.md", "0.3.0", "2026-12-23")

            for name in ("Cargo.toml", "Cargo.lock", "CHANGELOG.md"):
                data = (root / name).read_bytes()
                self.assertIn(b"\r\n", data, f"{name} lost CRLF bytes")
                self.assertNotIn(b"\n", data.replace(b"\r\n", b""), f"{name} has bare LF")
            bv.check_parity(root, expected_tag="v0.3.0")

    def test_check_parity_rejects_mismatches(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self._seed_workspace(root, b"\n")
            bv.replace_workspace_version(root / "Cargo.toml", "0.3.0")
            with self.assertRaises(ValueError):
                bv.check_parity(root, expected_tag="v0.3.0")

            bv.update_lockfile_versions(root / "Cargo.lock", "0.3.0")
            with self.assertRaises(ValueError):
                bv.check_parity(root, expected_tag="v0.3.0")

            bv.update_changelog(root / "CHANGELOG.md", "0.3.0", "2026-12-23")
            with self.assertRaises(ValueError):
                bv.check_parity(root, expected_tag="v0.9.9")
            bv.check_parity(root, expected_tag="v0.3.0")


if __name__ == "__main__":
    unittest.main()
