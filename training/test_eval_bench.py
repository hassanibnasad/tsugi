#!/usr/bin/env python3
"""Unit tests for training/eval_bench.py M3 server/CLI configuration and inference wiring."""

import builtins
import json
import stat
import subprocess
import sys
import tempfile
import types
import unittest
from pathlib import Path
from unittest import mock

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

import eval_bench as eb
import synthetic_generator as sg


class TestEvalBenchServerAndCores(unittest.TestCase):
    def test_detect_physical_cores_returns_positive_int_and_handles_fallback(self) -> None:
        cores = eb._detect_physical_cores()
        self.assertIsInstance(cores, int)
        self.assertGreaterEqual(cores, 1)

        real_import = builtins.__import__

        def _no_psutil(name, *args, **kwargs):
            if name == "psutil":
                raise ImportError("psutil unavailable")
            return real_import(name, *args, **kwargs)

        with (
            mock.patch.object(builtins, "__import__", side_effect=_no_psutil),
            mock.patch.object(eb.os, "name", "nt"),
            mock.patch("shutil.which", return_value="powershell"),
            mock.patch("subprocess.run", side_effect=OSError("probe failed")),
            mock.patch.object(eb.os, "cpu_count", return_value=12),
        ):
            self.assertEqual(eb._detect_physical_cores(), 6)

        with (
            mock.patch.object(builtins, "__import__", side_effect=_no_psutil),
            mock.patch.object(eb.os, "name", "nt"),
            mock.patch("shutil.which", return_value="powershell"),
            mock.patch(
                "subprocess.run",
                return_value=types.SimpleNamespace(returncode=0, stdout="8\n", stderr=""),
            ),
        ):
            self.assertEqual(eb._detect_physical_cores(), 8)

    def test_detect_server_capabilities_parses_help_and_errors(self) -> None:
        cases = [
            (
                "--parallel N\n--cache-type-k TYPE\n--cache-type-v TYPE\n",
                {"kv_cache_type": True, "parallel": True},
            ),
            (
                "--parallel N\n--cache-type-k TYPE\n",
                {"kv_cache_type": False, "parallel": True},
            ),
            (
                "--ctx-size N\n",
                {"kv_cache_type": False, "parallel": False},
            ),
        ]
        for help_txt, expected in cases:
            with (
                self.subTest(help_txt=help_txt),
                mock.patch(
                    "subprocess.run",
                    return_value=types.SimpleNamespace(returncode=0, stdout=help_txt, stderr=""),
                ),
            ):
                self.assertEqual(eb._detect_server_capabilities("llama-server"), expected)

        with mock.patch("subprocess.run", side_effect=OSError("missing binary")):
            self.assertEqual(
                eb._detect_server_capabilities("missing-server"),
                {"kv_cache_type": False, "parallel": False},
            )

    def test_build_server_cmd_flags_matrix(self) -> None:
        cases = [
            (
                True,
                {"kv_cache_type": True, "parallel": True},
                False,
                ["-t", "6", "--parallel", "1", "--cache-type-k", "q8_0", "--cache-type-v", "q8_0"],
                ["-ngl"],
            ),
            (
                False,
                {"kv_cache_type": True, "parallel": True},
                False,
                ["-t", "6", "--parallel", "1"],
                ["--cache-type-k", "--cache-type-v", "-ngl"],
            ),
            (
                True,
                {"kv_cache_type": False, "parallel": False},
                True,
                ["-t", "6", "-ngl", "99"],
                ["--parallel", "--cache-type-k", "--cache-type-v"],
            ),
        ]
        for kv_quant, caps, gpu_avail, required_subseq, forbidden_toks in cases:
            with self.subTest(kv_quant=kv_quant, caps=caps, gpu_avail=gpu_avail):
                sess = eb._LlamaServerSession(
                    Path("model.gguf"),
                    "llama-server",
                    ctx_size=2048,
                    threads=6,
                    kv_cache_quant=kv_quant,
                )
                cmd = sess._build_server_cmd(caps, gpu_avail)
                for i in range(0, len(required_subseq), 2):
                    flag, val = required_subseq[i], required_subseq[i + 1]
                    idx = cmd.index(flag)
                    self.assertEqual(cmd[idx + 1], val)
                for tok in forbidden_toks:
                    self.assertNotIn(tok, cmd)

    def test_cli_help_exposes_threads_and_no_kv_cache_quant(self) -> None:
        res = subprocess.run(
            [sys.executable, str(SCRIPT_DIR / "eval_bench.py"), "--help"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=True,
        )
        self.assertIn("--threads", res.stdout)
        self.assertIn("--no-kv-cache-quant", res.stdout)

    def test_run_gguf_inference_on_samples_forwards_threads_and_kv_cache_quant(self) -> None:
        sample = {
            "messages": [
                {"role": "system", "content": "You are a diagnostic and explanation engine."},
                {"role": "user", "content": "Explain git status"},
                {"role": "assistant", "content": json.dumps({"summary": "ok"})},
            ]
        }

        created_sessions = []

        class _FakeSession:
            def __init__(self, gguf_path, server_bin, ctx_size=2048, threads=None, kv_cache_quant=True):
                created_sessions.append((gguf_path, server_bin, ctx_size, threads, kv_cache_quant))

            def __enter__(self):
                return self

            def __exit__(self, exc_type, exc_val, exc_tb):
                return None

            def complete(self, prompt, grammar_text=None, n_predict=384):
                return "Shows working tree status."

        with (
            mock.patch.object(eb, "_resolve_llama_server_bin", return_value="llama-server"),
            mock.patch.object(eb, "_LlamaServerSession", _FakeSession),
        ):
            out = eb.run_gguf_inference_on_samples(
                Path("fake.gguf"),
                [sample],
                threads=5,
                kv_cache_quant=False,
            )

        self.assertEqual(len(created_sessions), 1)
        self.assertEqual(created_sessions[0][3], 5)
        self.assertFalse(created_sessions[0][4])
        self.assertEqual(out, [("Explain git status", "Shows working tree status.", {"summary": "ok"})])

        recorded_cli_cmds = []

        def _fake_run(cmd, **kwargs):
            recorded_cli_cmds.append(cmd)
            if "--help" in cmd:
                return types.SimpleNamespace(returncode=0, stdout="--single-turn", stderr="")
            return types.SimpleNamespace(returncode=0, stdout="CLI explanation", stderr="")

        with mock.patch("subprocess.run", side_effect=_fake_run):
            cli_out = eb.run_gguf_inference_on_samples(
                Path("fake.gguf"),
                [sample],
                use_llama_cli=True,
                threads=3,
                kv_cache_quant=False,
            )

        self.assertEqual(cli_out, [("Explain git status", "CLI explanation", {"summary": "ok"})])
        infer_cmd = recorded_cli_cmds[1]
        idx = infer_cmd.index("--threads")
        self.assertEqual(infer_cmd[idx + 1], "3")

    def test_rmtree_force_clears_readonly_git_objects(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            target = Path(tmp) / "repo_tpl"
            obj_file = target / ".git" / "objects" / "aa" / "bbcc"
            obj_file.parent.mkdir(parents=True, exist_ok=True)
            obj_file.write_bytes(b"readonly-git-object")
            obj_file.chmod(stat.S_IREAD)

            eb._rmtree_force(target)
            self.assertFalse(target.exists())
            # Calling on an already-absent path is a clean no-op
            eb._rmtree_force(target)


class TestDatasetRiskTierInvariants(unittest.TestCase):
    READ_ONLY_SUBCMDS = {"diff", "status", "log", "show"}

    @staticmethod
    def _iter_plans(rows):
        for idx, row in enumerate(rows):
            row_id = row.get("id", f"row-{idx}")
            asst = next(
                (m["content"] for m in row.get("messages", []) if m.get("role") == "assistant"),
                "",
            )
            try:
                data = json.loads(asst)
            except Exception:
                continue
            if not isinstance(data, dict):
                continue
            if "execution_steps" in data and "risk_tier" in data:
                yield row_id, data
            elif str(data.get("action", "")).upper() == "PLAN" and isinstance(data.get("plan"), dict):
                yield row_id, data["plan"]

    @classmethod
    def _subcommands(cls, plan):
        subcmds = []
        for step in plan.get("execution_steps", []):
            if not isinstance(step, dict):
                continue
            cmd = str(step.get("cmd", "")).strip()
            if not cmd:
                continue
            for part in cmd.split("&&"):
                toks = part.strip().split()
                if toks:
                    subcmds.append(toks)
        return subcmds

    @classmethod
    def _is_strictly_read_only(cls, plan) -> bool:
        subcmds = cls._subcommands(plan)
        return bool(subcmds) and all(
            len(toks) >= 2 and toks[0] == "git" and toks[1] in cls.READ_ONLY_SUBCMDS
            for toks in subcmds
        )

    @classmethod
    def _contains_git_switch(cls, plan) -> bool:
        return any(len(toks) >= 2 and toks[0] == "git" and toks[1] == "switch" for toks in cls._subcommands(plan))

    def _assert_plan_invariants(self, rows, source_label: str) -> None:
        bad_read_only = []
        bad_switch = []
        plan_count = 0
        for row_id, plan in self._iter_plans(rows):
            plan_count += 1
            tier = plan.get("risk_tier")
            if self._is_strictly_read_only(plan) and tier != "READ_ONLY":
                bad_read_only.append((row_id, tier, plan.get("execution_steps")))
            if self._contains_git_switch(plan) and tier == "READ_ONLY":
                bad_switch.append((row_id, tier, plan.get("execution_steps")))
        self.assertGreater(plan_count, 0, f"Expected at least one plan in {source_label}")
        self.assertEqual(bad_read_only, [], f"Read-only plans mislabeled in {source_label}: {bad_read_only}")
        self.assertEqual(bad_switch, [], f"git switch plans labeled READ_ONLY in {source_label}: {bad_switch}")

    def test_dataset_risk_tier_invariants(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp) / "eval_batch.jsonl"
            sg.build_chatml_dataset(tmp_path, total_examples=120, seed=9999, plan_only=False)
            fresh_rows = [
                json.loads(line)
                for line in tmp_path.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
        self.assertEqual(len(fresh_rows), 120)
        self._assert_plan_invariants(fresh_rows, "generated batch (120, seed=9999)")

        eval_path = SCRIPT_DIR / "dataset" / "tsugi_eval.jsonl"
        if eval_path.is_file():
            eval_rows = [
                json.loads(line)
                for line in eval_path.read_text(encoding="utf-8").splitlines()
                if line.strip()
            ]
            self.assertEqual(len(eval_rows), 200)
            row0 = eval_rows[0]
            self.assertEqual(row0.get("id"), "tsugi-train-00000")
            row0_plan = json.loads(
                next(m["content"] for m in row0["messages"] if m["role"] == "assistant")
            )
            self.assertEqual(row0_plan.get("risk_tier"), "READ_ONLY")
            self._assert_plan_invariants(eval_rows, str(eval_path))


if __name__ == "__main__":
    unittest.main()
