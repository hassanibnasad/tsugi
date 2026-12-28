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
import train_unsloth as tu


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

    def test_emit_dpo_records_and_cli_flag(self) -> None:
        mmc.ensure_merge_tree_supported()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "fixture"
            repo.mkdir()
            _init_fixture_repo(repo)

            records, _ = mmc.mine_repository(repo, repo_label="fixture")
            dpo_path = Path(tmp) / "dpo.jsonl"
            count = mmc.emit_dpo_records(records, dpo_path)
            self.assertEqual(count, 1)

            row = json.loads(dpo_path.read_text(encoding="utf-8").strip())
            self.assertEqual([m["role"] for m in row["prompt"]], ["system", "user"])
            self.assertEqual([m["role"] for m in row["chosen"]], ["assistant"])
            self.assertEqual([m["role"] for m in row["rejected"]], ["assistant"])

            chosen_txt = row["chosen"][0]["content"]
            rejected_txt = row["rejected"][0]["content"]
            self.assertNotEqual(chosen_txt, rejected_txt)

            chosen_json = json.loads(chosen_txt)
            self.assertIn("int(a) + int(b)", chosen_json["resolved_code"])
            for marker in ("<<<<<<<", "=======", ">>>>>>>"):
                self.assertNotIn(marker, chosen_json["resolved_code"])

            rejected_json = json.loads(rejected_txt)
            self.assertIn("<<<<<<<", rejected_json["resolved_code"])
            self.assertIn("=======", rejected_json["resolved_code"])
            self.assertIn(">>>>>>>", rejected_json["resolved_code"])

            # Verify CLI `--emit-dpo-jsonl` produces equivalent valid DPO JSONL
            cli_records_path = Path(tmp) / "cli_records.jsonl"
            cli_dpo_path = Path(tmp) / "cli_dpo.jsonl"
            subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_DIR / "mine_merge_conflicts.py"),
                    "--repo",
                    str(repo),
                    "--out",
                    str(cli_records_path),
                    "--emit-dpo-jsonl",
                    str(cli_dpo_path),
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                check=True,
            )
            cli_rows = [
                json.loads(line)
                for line in cli_dpo_path.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
            self.assertEqual(len(cli_rows), 1)
            self.assertEqual(cli_rows[0]["chosen"], row["chosen"])

    def test_train_unsloth_dry_run_and_schema_validation(self) -> None:
        mmc.ensure_merge_tree_supported()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "fixture"
            repo.mkdir()
            _init_fixture_repo(repo)
            records, _ = mmc.mine_repository(repo, repo_label="fixture")

            sft_path = Path(tmp) / "fixture_sft.jsonl"
            dpo_path = Path(tmp) / "fixture_dpo.jsonl"
            self.assertEqual(mmc.emit_sft_records(records, sft_path), 1)
            self.assertEqual(mmc.emit_dpo_records(records, dpo_path), 1)

            self.assertEqual(tu.validate_sft_jsonl(sft_path)["count"], 1)
            self.assertEqual(tu.validate_dpo_jsonl(dpo_path)["count"], 1)

            # In-process dry-run for SFT + extra-sft
            import argparse

            ns = argparse.Namespace(
                mode="sft",
                extra_sft_jsonl=[str(sft_path)],
                dpo_jsonl=None,
                dpo_epochs=1,
                dpo_beta=0.1,
                sft_epochs=1,
                grpo_steps=200,
                dataset_examples=12000,
            )
            summary = tu.run_dry_run(ns, dataset_path=sft_path)
            self.assertEqual(summary["base_sft"]["count"], 1)
            self.assertEqual(len(summary["extra_sft"]), 1)
            self.assertGreater(summary["grpo_rewards"]["valid_json"][0], 0)

            # Subprocess CLI `--mode dpo --dry-run` works cleanly without GPU/Unsloth/TRL/Torch
            res = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_DIR / "train_unsloth.py"),
                    "--mode",
                    "dpo",
                    "--dpo-jsonl",
                    str(dpo_path),
                    "--extra-sft-jsonl",
                    str(sft_path),
                    "--dry-run",
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
                check=True,
            )
            self.assertIn("Dry-run validation PASSED", res.stdout)

            # Invalid DPO schema (`chosen == rejected`) must fail cleanly
            bad_dpo_path = Path(tmp) / "bad_dpo.jsonl"
            bad_row = json.loads(dpo_path.read_text(encoding="utf-8").strip())
            bad_row["rejected"] = bad_row["chosen"]
            bad_dpo_path.write_text(json.dumps(bad_row) + "\n", encoding="utf-8")

            with self.assertRaises(ValueError):
                tu.validate_dpo_jsonl(bad_dpo_path)

            bad_res = subprocess.run(
                [
                    sys.executable,
                    str(SCRIPT_DIR / "train_unsloth.py"),
                    "--mode",
                    "dpo",
                    "--dpo-jsonl",
                    str(bad_dpo_path),
                    "--dry-run",
                ],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                encoding="utf-8",
            )
            self.assertNotEqual(bad_res.returncode, 0)

    def test_normalize_sft_columns_and_differing_column_dry_run(self) -> None:
        class _SelectOnlyDs:
            def __init__(self, cols):
                self.column_names = list(cols)
                self.selected = None

            def select_columns(self, cols):
                self.selected = list(cols)
                return _SelectOnlyDs(cols)

        class _RemoveOnlyDs:
            def __init__(self, cols):
                self.column_names = list(cols)
                self.removed = None

            def remove_columns(self, cols):
                self.removed = list(cols)
                remaining = [c for c in self.column_names if c not in cols]
                return _RemoveOnlyDs(remaining)

        ds_sel = _SelectOnlyDs(["id", "messages"])
        norm_sel = tu._normalize_sft_columns(ds_sel)
        self.assertEqual(ds_sel.selected, ["messages"])
        self.assertEqual(norm_sel.column_names, ["messages"])

        ds_rem = _RemoveOnlyDs(["id", "messages"])
        norm_rem = tu._normalize_sft_columns(ds_rem)
        self.assertEqual(ds_rem.removed, ["id"])
        self.assertEqual(norm_rem.column_names, ["messages"])

        ds_clean = _SelectOnlyDs(["messages"])
        self.assertIs(tu._normalize_sft_columns(ds_clean), ds_clean)

        with tempfile.TemporaryDirectory() as tmp:
            base_sft = Path(tmp) / "base_with_id.jsonl"
            extra_sft = Path(tmp) / "extra_no_id.jsonl"
            sample_msgs = [
                {"role": "system", "content": "sys"},
                {"role": "user", "content": "usr"},
                {"role": "assistant", "content": "{}"},
            ]
            base_sft.write_text(
                json.dumps({"id": "tsugi-0001", "messages": sample_msgs}) + "\n",
                encoding="utf-8",
            )
            extra_sft.write_text(
                json.dumps({"messages": sample_msgs}) + "\n",
                encoding="utf-8",
            )

            import argparse
            import contextlib
            import io

            ns = argparse.Namespace(
                mode="sft",
                extra_sft_jsonl=[str(extra_sft)],
                dpo_jsonl=None,
                dpo_epochs=1,
                dpo_beta=0.1,
                sft_epochs=1,
                grpo_steps=200,
                dataset_examples=12000,
            )
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                summary = tu.run_dry_run(ns, dataset_path=base_sft)

            self.assertEqual(summary["base_sft"]["columns"], ["id", "messages"])
            self.assertEqual(summary["extra_sft"][0]["columns"], ["messages"])
            self.assertIn("SFT schemas differ", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
