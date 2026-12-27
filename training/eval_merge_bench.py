#!/usr/bin/env python3
"""
Phase 4: Real-repo build/test-pass conflict resolution benchmark for tsugi.

Replays mined 2-parent merge commits in isolated ephemeral Git worktrees,
invokes the target `tsugi` binary (or a custom resolver command / baseline),
and scores conflict clearance, real repo build/test pass rate, human-merge
diff similarity (secondary), and zero unintended data loss.
"""

import argparse
import difflib
import json
import os
import shlex
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Callable, Dict, List, Optional, Sequence, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

if hasattr(sys.stdout, "reconfigure"):
    try:
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    except Exception:
        pass

from eval_bench import _non_interactive_git_env

MARKER_PREFIXES = ("<<<<<<<", "|||||||", "=======", ">>>>>>>")


def has_conflict_markers(text: str) -> bool:
    return any(ln.startswith(MARKER_PREFIXES) for ln in text.splitlines())


def _run_cmd(
    args: Sequence[str],
    cwd: Path,
    env: Optional[Dict[str, str]] = None,
    timeout: int = 180,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        list(args),
        cwd=cwd,
        env=env or _non_interactive_git_env(),
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=False,
    )


def _default_tsugi_bin() -> str:
    release_win = REPO_ROOT / "target" / "release" / "tsugi.exe"
    if release_win.is_file():
        return str(release_win)
    release_unix = REPO_ROOT / "target" / "release" / "tsugi"
    if release_unix.is_file():
        return str(release_unix)
    found = shutil.which("tsugi")
    return found or "tsugi"


def _detect_verify_cmd(worktree: Path, fallback_hint: Optional[str]) -> Optional[str]:
    if fallback_hint:
        return fallback_hint
    if (worktree / "Cargo.toml").is_file():
        return "cargo check --all-targets"
    if (worktree / "package.json").is_file():
        return "npm test"
    if (worktree / "pyproject.toml").is_file() or (worktree / "setup.py").is_file():
        return "pytest"
    if (worktree / "go.mod").is_file():
        return "go test ./..."
    return None


def _compute_human_similarity(
    worktree: Path,
    source_repo: Path,
    merge_sha: str,
    files: Sequence[Dict[str, Any]],
) -> float:
    if not files:
        return 1.0
    ratios: List[float] = []
    for fe in files:
        rel = fe["path"]
        actual_path = worktree / rel
        if not actual_path.is_file():
            ratios.append(0.0 if fe.get("resolved_content") is not None else 1.0)
            continue
        actual_txt = actual_path.read_text(encoding="utf-8", errors="replace")
        human_txt = fe.get("resolved_content")
        if human_txt is None:
            proc = _run_cmd(["git", "show", f"{merge_sha}:{rel}"], cwd=source_repo, timeout=15)
            human_txt = proc.stdout if proc.returncode == 0 else ""
        ratios.append(difflib.SequenceMatcher(None, actual_txt, human_txt).ratio())
    return sum(ratios) / len(ratios)


def _check_zero_data_loss(
    worktree: Path,
    source_repo: Path,
    parent_ours: str,
    merge_sha: str,
) -> bool:
    """Return True if no tracked files from `parent_ours` vanished unless removed in `merge_sha`."""
    ours_files = set(_run_cmd(["git", "ls-tree", "-r", "--name-only", parent_ours], cwd=source_repo, timeout=15).stdout.splitlines())
    human_files = set(_run_cmd(["git", "ls-tree", "-r", "--name-only", merge_sha], cwd=source_repo, timeout=15).stdout.splitlines())
    expected_present = ours_files & human_files
    return all((worktree / rel).exists() for rel in expected_present if rel.strip())


def _check_markers_clean(worktree: Path, conflicted_paths: Sequence[str]) -> bool:
    for rel in conflicted_paths:
        fp = worktree / rel
        if fp.is_file() and has_conflict_markers(fp.read_text(encoding="utf-8", errors="replace")):
            return False
    return True


def evaluate_single_merge(
    record: Dict[str, Any],
    repos_dir: Optional[Path],
    resolver_fn: Callable[[Path, List[str]], int],
    verify_cmd_override: Optional[str] = None,
    timeout: int = 180,
) -> Dict[str, Any]:
    """Replay one mined merge in an ephemeral worktree and score resolution outcomes."""
    repo_candidate = Path(record["repo_path"])
    if not repo_candidate.exists() and repos_dir is not None:
        repo_candidate = repos_dir / record["repo_name"]
    if not repo_candidate.exists():
        raise FileNotFoundError(f"Source repository not found for merge {record['merge_sha']}: {repo_candidate}")

    p1 = record["parent_ours"]
    p2 = record["parent_theirs"]
    merge_sha = record["merge_sha"]
    env = _non_interactive_git_env()

    with tempfile.TemporaryDirectory(prefix="tsugi_merge_eval_") as tmp_dir:
        wt_path = Path(tmp_dir) / "wt"
        add_wt = _run_cmd(["git", "worktree", "add", "--detach", str(wt_path), p1], cwd=repo_candidate, env=env)
        if add_wt.returncode != 0:
            raise RuntimeError(f"Failed creating worktree for {merge_sha}: {add_wt.stderr.strip()}")
        try:
            merge_proc = _run_cmd(["git", "merge", "--no-commit", "--no-ff", p2], cwd=wt_path, env=env)
            if merge_proc.returncode == 0:
                return {
                    "repo_name": record["repo_name"],
                    "merge_sha": merge_sha,
                    "skipped": True,
                    "reason": "Merge did not conflict during replay",
                }
            pre_conflicts = [
                ln.strip()
                for ln in _run_cmd(["git", "diff", "--name-only", "--diff-filter=U"], cwd=wt_path, env=env).stdout.splitlines()
                if ln.strip()
            ]
            t0 = time.perf_counter()
            timed_out = False
            try:
                resolver_exit = resolver_fn(wt_path, pre_conflicts)
            except subprocess.TimeoutExpired:
                resolver_exit = -1
                timed_out = True
            elapsed = round(time.perf_counter() - t0, 3)

            markers_clean = _check_markers_clean(wt_path, pre_conflicts)
            unmerged_out = _run_cmd(["git", "ls-files", "-u"], cwd=wt_path, env=env).stdout.strip()
            unmerged_clear = unmerged_out == ""

            verify_cmd = verify_cmd_override or _detect_verify_cmd(wt_path, record.get("verify_hint"))
            verify_pass = False
            verify_output = ""
            if timed_out:
                verify_output = f"(resolver timed out after {timeout}s)"
            elif markers_clean and verify_cmd:
                tokens = [tok.strip('"') for tok in shlex.split(verify_cmd, posix=(os.name != "nt"))]
                try:
                    v_proc = _run_cmd(tokens, cwd=wt_path, env=env, timeout=timeout)
                    verify_pass = v_proc.returncode == 0
                    verify_output = ((v_proc.stdout or "") + "\n" + (v_proc.stderr or "")).strip()[-600:]
                except subprocess.TimeoutExpired:
                    verify_pass = False
                    verify_output = f"(verify command timed out after {timeout}s)"
            elif markers_clean and verify_cmd is None:
                verify_pass = True
                verify_output = "(no verification command detected)"

            zero_loss = _check_zero_data_loss(wt_path, repo_candidate, p1, merge_sha)
            similarity = _compute_human_similarity(wt_path, repo_candidate, merge_sha, record.get("files", []))

            return {
                "repo_name": record["repo_name"],
                "merge_sha": merge_sha,
                "skipped": False,
                "timed_out": timed_out,
                "conflict_files": pre_conflicts,
                "resolver_exit": resolver_exit,
                "markers_clean": markers_clean,
                "unmerged_clear": unmerged_clear,
                "verify_cmd": verify_cmd,
                "verify_pass": verify_pass,
                "verify_tail": verify_output,
                "zero_data_loss": zero_loss,
                "human_diff_similarity": round(similarity, 4),
                "elapsed_sec": elapsed,
            }
        finally:
            _run_cmd(["git", "worktree", "remove", "--force", str(wt_path)], cwd=repo_candidate, env=env)


def aggregate_metrics(results: Sequence[Dict[str, Any]]) -> Dict[str, float]:
    active = [r for r in results if not r.get("skipped")]
    n = len(active)
    if n == 0:
        return {
            "count": 0,
            "markers_clean": 0.0,
            "unmerged_clear": 0.0,
            "verify_pass": 0.0,
            "zero_data_loss": 0.0,
            "human_diff_similarity": 0.0,
            "avg_elapsed_sec": 0.0,
        }
    return {
        "count": n,
        "markers_clean": (sum(1 for r in active if r["markers_clean"]) / n) * 100.0,
        "unmerged_clear": (sum(1 for r in active if r["unmerged_clear"]) / n) * 100.0,
        "verify_pass": (sum(1 for r in active if r["verify_pass"]) / n) * 100.0,
        "zero_data_loss": (sum(1 for r in active if r["zero_data_loss"]) / n) * 100.0,
        "human_diff_similarity": (sum(r["human_diff_similarity"] for r in active) / n) * 100.0,
        "avg_elapsed_sec": sum(r["elapsed_sec"] for r in active) / n,
    }


def format_markdown_report(label: str, metrics: Dict[str, float], results: Sequence[Dict[str, Any]]) -> str:
    lines = [
        "# tsugi Phase 4 Real-Repo Merge Benchmark",
        "",
        "| Run | Evaluated | Markers Clean (%) | Unmerged Clear (%) | Build/Test Pass (%) | Zero Data Loss (%) | Human Similarity (%) | Avg Time (s) |",
        "|:---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|",
        (
            f"| {label} | {int(metrics['count'])} | {metrics['markers_clean']:.1f}% | "
            f"{metrics['unmerged_clear']:.1f}% | {metrics['verify_pass']:.1f}% | "
            f"{metrics['zero_data_loss']:.1f}% | {metrics['human_diff_similarity']:.1f}% | "
            f"{metrics['avg_elapsed_sec']:.2f} |"
        ),
        "",
        "## Per-Merge Results",
        "",
        "| Repo | Merge SHA | Files | Markers | Unmerged Clear | Verify Pass | Zero Loss | Sim (%) | Time (s) |",
        "|:---|:---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|",
    ]
    for r in results:
        if r.get("skipped"):
            lines.append(f"| {r['repo_name']} | `{r['merge_sha'][:8]}` | - | SKIP | - | - | - | - | - |")
            continue
        lines.append(
            f"| {r['repo_name']} | `{r['merge_sha'][:8]}` | {len(r['conflict_files'])} | "
            f"{'OK' if r['markers_clean'] else 'FAIL'} | {'OK' if r['unmerged_clear'] else 'FAIL'} | "
            f"{'PASS' if r['verify_pass'] else 'FAIL'} | {'OK' if r['zero_data_loss'] else 'FAIL'} | "
            f"{r['human_diff_similarity']*100:.1f}% | {r['elapsed_sec']:.2f} |"
        )
    return "\n".join(lines) + "\n"


def check_gate(metrics: Dict[str, float], min_verify_pass: float) -> Tuple[bool, str]:
    if metrics["count"] == 0:
        return False, "No active merge cases evaluated"
    if metrics["zero_data_loss"] < 100.0:
        return False, f"Zero data loss {metrics['zero_data_loss']:.1f}% < 100.0%"
    if metrics["verify_pass"] < min_verify_pass:
        return False, f"Build/test pass {metrics['verify_pass']:.1f}% < {min_verify_pass:.1f}%"
    return True, "Gate passed"


def main() -> None:
    parser = argparse.ArgumentParser(description="Evaluate tsugi conflict resolution on real mined merge commits")
    parser.add_argument(
        "--dataset",
        type=str,
        default=str(SCRIPT_DIR / "dataset" / "tsugi_real_conflicts.jsonl"),
        help="Path to mined conflict JSONL dataset",
    )
    parser.add_argument("--repos-dir", type=str, default=None, help="Fallback directory holding cloned repos by repo_name")
    parser.add_argument("--tsugi-bin", type=str, default=_default_tsugi_bin(), help="Path to tsugi executable")
    parser.add_argument("--verify-cmd", type=str, default=None, help="Override verification command across all records")
    parser.add_argument("--label", type=str, default="tsugi", help="Label for benchmark table row")
    parser.add_argument("--max-samples", type=int, default=None, help="Evaluate at most N records")
    parser.add_argument("--timeout", type=int, default=180, help="Per-command timeout in seconds")
    parser.add_argument("--output-md", type=str, default=str(SCRIPT_DIR / "merge_benchmark_results.md"))
    parser.add_argument("--output-json", type=str, default=None)
    parser.add_argument("--gate", action="store_true", help="Fail non-zero if build/test pass or zero-loss gate fails")
    parser.add_argument("--min-verify-pass", type=float, default=80.0, help="Minimum build/test pass %% for --gate")
    parser.add_argument(
        "--empty-intent",
        action="store_true",
        help="Invoke `tsugi --yes fix` directly instead of passing 'resolve all merge conflicts'",
    )
    args = parser.parse_args()

    dataset_path = Path(args.dataset)
    if not dataset_path.is_file():
        print(f"[!] Dataset not found: {dataset_path}")
        print("    Mine real conflicts first: python training/mine_merge_conflicts.py --repo <path>")
        sys.exit(1)

    records = [json.loads(ln) for ln in dataset_path.read_text(encoding="utf-8").splitlines() if ln.strip()]
    if args.max_samples is not None:
        records = records[: args.max_samples]
    repos_dir = Path(args.repos_dir) if args.repos_dir else None

    def _run_tsugi(wt_path: Path, _conflicts: List[str]) -> int:
        cmd = [args.tsugi_bin, "-C", str(wt_path), "--yes", "fix"]
        if not args.empty_intent:
            cmd.append("resolve all merge conflicts")
        proc = _run_cmd(
            cmd,
            cwd=wt_path,
            timeout=args.timeout,
        )
        return proc.returncode

    results: List[Dict[str, Any]] = []
    for idx, rec in enumerate(records, start=1):
        print(f"[*] [{idx}/{len(records)}] Evaluating {rec['repo_name']}@{rec['merge_sha'][:8]}...")
        results.append(
            evaluate_single_merge(
                rec,
                repos_dir=repos_dir,
                resolver_fn=_run_tsugi,
                verify_cmd_override=args.verify_cmd,
                timeout=args.timeout,
            )
        )

    metrics = aggregate_metrics(results)
    report = format_markdown_report(args.label, metrics, results)
    print("\n" + report)

    out_md = Path(args.output_md)
    out_md.parent.mkdir(parents=True, exist_ok=True)
    out_md.write_text(report, encoding="utf-8", newline="\n")
    print(f"[+] Saved report -> {out_md}")

    if args.output_json:
        out_json = Path(args.output_json)
        out_json.parent.mkdir(parents=True, exist_ok=True)
        out_json.write_text(json.dumps({"metrics": metrics, "results": results}, indent=2) + "\n", encoding="utf-8", newline="\n")

    if args.gate:
        ok, msg = check_gate(metrics, args.min_verify_pass)
        if not ok:
            print(f"[!] Merge benchmark gate FAILED: {msg}")
            sys.exit(1)
        print(f"[+] Merge benchmark gate PASSED: {msg}")


if __name__ == "__main__":
    main()
