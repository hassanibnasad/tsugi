#!/usr/bin/env python3
"""Offline end-to-end tests for Phase 4 mine_merge_conflicts.py and eval_merge_bench.py."""

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import eval_merge_bench as emb
import mine_merge_conflicts as mmc


def _git(repo: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", *args],
        cwd=repo,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        check=check,
    )


def _init_fixture_repo(repo: Path) -> None:
    _git(repo, "init", "-b", "main")
    _git(repo, "config", "user.name", "Fixture")
    _git(repo, "config", "user.email", "fixture@tsugi.local")
    (repo / "pyproject.toml").write_text("[project]\nname = 'demo'\n", encoding="utf-8")
    (repo / "calc.py").write_text("def add(a, b):\n    return a + b\n", encoding="utf-8")
    _git(repo, "add", ".")
    _git(repo, "commit", "-m", "init")

    # 1. Real conflicting semantic merge (human resolves both changes cleanly)
    _git(repo, "checkout", "-b", "feat/theirs")
    (repo / "calc.py").write_text("def add(a, b):\n    return int(a) + int(b)\n", encoding="utf-8")
    _git(repo, "commit", "-am", "coerce inputs")
    _git(repo, "checkout", "main")
    (repo / "calc.py").write_text("def add(a, b):\n    return a + b  # sum\n", encoding="utf-8")
    _git(repo, "commit", "-am", "add comment")
    _git(repo, "merge", "--no-commit", "--no-ff", "feat/theirs", check=False)
    (repo / "calc.py").write_text("def add(a, b):\n    return int(a) + int(b)  # sum\n", encoding="utf-8")
    _git(repo, "add", "calc.py")
    _git(repo, "commit", "-m", "merge feat/theirs")

    # 2. Binary conflict merge (must be skipped)
    _git(repo, "checkout", "-b", "feat/bin")
    (repo / "blob.bin").write_bytes(b"\x00\x01\x02theirs")
    _git(repo, "add", "blob.bin")
    _git(repo, "commit", "-m", "theirs bin")
    _git(repo, "checkout", "main")
    (repo / "blob.bin").write_bytes(b"\x00\x01\x02ours")
    _git(repo, "add", "blob.bin")
    _git(repo, "commit", "-m", "ours bin")
    _git(repo, "merge", "--no-commit", "--no-ff", "feat/bin", check=False)
    (repo / "blob.bin").write_bytes(b"\x00\x01\x02merged")
    _git(repo, "add", "blob.bin")
    _git(repo, "commit", "-m", "merge feat/bin")

    # 3. Secret-bearing conflict merge (must be scrubbed/skipped)
    _git(repo, "checkout", "-b", "feat/secret")
    (repo / "cfg.py").write_text('KEY = "AKIA1234567890ABCDEF"\n', encoding="utf-8")
    _git(repo, "add", "cfg.py")
    _git(repo, "commit", "-m", "theirs secret")
    _git(repo, "checkout", "main")
    (repo / "cfg.py").write_text('KEY = "placeholder"\n', encoding="utf-8")
    _git(repo, "add", "cfg.py")
    _git(repo, "commit", "-m", "ours cfg")
    _git(repo, "merge", "--no-commit", "--no-ff", "feat/secret", check=False)
    (repo / "cfg.py").write_text('KEY = "AKIA1234567890ABCDEF"\n', encoding="utf-8")
    _git(repo, "add", "cfg.py")
    _git(repo, "commit", "-m", "merge feat/secret")


class TestPhase4Pipeline(unittest.TestCase):
    def test_lockfile_names_match_core_registry(self) -> None:
        self.assertEqual(
            mmc.LOCKFILE_NAMES,
            {
                "Cargo.lock",
                "package-lock.json",
                "pnpm-lock.yaml",
                "yarn.lock",
                "bun.lock",
                "bun.lockb",
                "poetry.lock",
                "Pipfile.lock",
                "uv.lock",
                "go.sum",
                "Gemfile.lock",
            },
        )

    def test_mine_filters_binary_and_secret_and_emits_sft(self) -> None:
        mmc.ensure_merge_tree_supported()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "fixture"
            repo.mkdir()
            _init_fixture_repo(repo)

            records, stats = mmc.mine_repository(repo, repo_label="fixture")
            self.assertEqual(stats["merges_scanned"], 3)
            self.assertEqual(stats["skipped_binary_or_large"], 1)
            self.assertEqual(stats["skipped_secret"], 1)
            self.assertEqual(stats["mined"], 1)
            rec = records[0]
            self.assertEqual(rec["conflict_files"], ["calc.py"])
            self.assertEqual(rec["verify_hint"], "pytest")
            self.assertIn("int(a) + int(b)", rec["files"][0]["resolved_content"])

            sft_path = Path(tmp) / "sft.jsonl"
            count = mmc.emit_sft_records(records, sft_path)
            self.assertEqual(count, 1)
            row = json.loads(sft_path.read_text(encoding="utf-8").strip())
            self.assertEqual(len(row["messages"]), 3)
            payload = json.loads(row["messages"][2]["content"])
            self.assertIn("int(a) + int(b)", payload["resolved_code"])

    def test_eval_merge_bench_pass_and_gate_fail(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "fixture"
            repo.mkdir()
            _init_fixture_repo(repo)
            records, _ = mmc.mine_repository(repo, repo_label="fixture")
            rec = records[0]
            verify_cmd = f"{sys.executable} -m py_compile calc.py"

            def _good_resolver(wt: Path, files: list) -> int:
                (wt / "calc.py").write_text(rec["files"][0]["resolved_content"], encoding="utf-8")
                _git(wt, "add", "calc.py")
                return 0

            good_res = emb.evaluate_single_merge(rec, None, _good_resolver, verify_cmd_override=verify_cmd)
            self.assertTrue(good_res["markers_clean"])
            self.assertTrue(good_res["unmerged_clear"])
            self.assertTrue(good_res["verify_pass"])
            self.assertTrue(good_res["zero_data_loss"])
            self.assertAlmostEqual(good_res["human_diff_similarity"], 1.0)
            good_metrics = emb.aggregate_metrics([good_res])
            self.assertTrue(emb.check_gate(good_metrics, 80.0)[0])

            def _broken_resolver(wt: Path, files: list) -> int:
                (wt / "calc.py").write_text("def add(:\n", encoding="utf-8")
                _git(wt, "add", "calc.py")
                return 0

            bad_res = emb.evaluate_single_merge(rec, None, _broken_resolver, verify_cmd_override=verify_cmd)
            self.assertTrue(bad_res["markers_clean"])
            self.assertFalse(bad_res["verify_pass"])
            bad_metrics = emb.aggregate_metrics([bad_res])
            self.assertFalse(emb.check_gate(bad_metrics, 80.0)[0])

            # Confirm ephemeral worktrees were cleaned up cleanly
            wt_list = _git(repo, "worktree", "list").stdout.strip().splitlines()
            self.assertEqual(len(wt_list), 1)


if __name__ == "__main__":
    unittest.main()
