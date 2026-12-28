#!/usr/bin/env python3
"""
Phase 4: Historical real-repo merge-conflict miner for tsugi.

Replays 2-parent merge commits from real Git repositories using
`git merge-tree --write-tree` (Git >= 2.38), extracts base/ours/theirs/human
resolution tuples with parent commit context, scrubs secrets, filters binary
and lockfile-only merges, and writes benchmark JSONL (plus optional SFT JSONL
aligned with `MERGE_SYSTEM_PROMPT`).
"""

import argparse
import hashlib
import json
import random
import re
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Sequence, Tuple

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

if hasattr(sys.stdout, "reconfigure"):
    try:
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    except Exception:
        pass

# Keep aligned with crates/tsugi-core/src/conflict_facts.rs::LOCKFILE_SPECS
LOCKFILE_NAMES = {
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
}

SECRET_PATTERNS = (
    re.compile(r"AKIA[0-9A-Z]{16}"),
    re.compile(r"(?:ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36}"),
    re.compile(r"github_pat_[A-Za-z0-9_]{22,}"),
    re.compile(r"-----BEGIN (?:RSA |EC |DSA |OPENSSH )?PRIVATE KEY-----"),
    re.compile(r"\bsk-[A-Za-z0-9]{20,}\b"),
    re.compile(r"\bAIza[0-9A-Za-z\-_]{35}\b"),
)


def _run_git(
    repo_path: Path,
    args: Sequence[str],
    check: bool = True,
    timeout: int = 30,
) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["git", *args],
        cwd=repo_path,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        check=check,
    )


def ensure_merge_tree_supported() -> None:
    """Verify local Git supports `git merge-tree --write-tree` (Git >= 2.38)."""
    proc = subprocess.run(
        ["git", "--version"],
        capture_output=True,
        text=True,
        timeout=5,
        check=True,
    )
    m = re.search(r"(\d+)\.(\d+)", proc.stdout)
    if not m or (int(m.group(1)), int(m.group(2))) < (2, 38):
        raise RuntimeError(
            f"Git >= 2.38 required for `git merge-tree --write-tree`, found: {proc.stdout.strip()}"
        )


def is_lockfile(rel_path: str) -> bool:
    return Path(rel_path).name in LOCKFILE_NAMES


def contains_secret(text: str) -> bool:
    return any(pat.search(text) for pat in SECRET_PATTERNS)


def detect_verify_hint(repo_path: Path, rev: str) -> Optional[str]:
    """Detect repo build/test verification hint from manifest files present at `rev`."""
    tree_proc = _run_git(repo_path, ["ls-tree", "--name-only", rev], check=False)
    if tree_proc.returncode != 0:
        return None
    root_entries = set(tree_proc.stdout.splitlines())
    if "Cargo.toml" in root_entries:
        return "cargo check --all-targets"
    if "package.json" in root_entries:
        return "npm test"
    if "pyproject.toml" in root_entries or "setup.py" in root_entries:
        return "pytest"
    if "go.mod" in root_entries:
        return "go test ./..."
    return None


def _read_blob_text(repo_path: Path, rev: str, rel_path: str, max_bytes: int) -> Tuple[Optional[str], bool]:
    """Read a text blob at `rev:rel_path`, returning `(text, skip_due_to_binary_or_size)`."""
    exists = _run_git(repo_path, ["cat-file", "-e", f"{rev}:{rel_path}"], check=False)
    if exists.returncode != 0:
        return None, False

    size_proc = _run_git(repo_path, ["cat-file", "-s", f"{rev}:{rel_path}"], check=False)
    if size_proc.returncode != 0:
        return None, True
    try:
        if int(size_proc.stdout.strip()) > max_bytes:
            return None, True
    except ValueError:
        return None, True

    raw = subprocess.run(
        ["git", "show", f"{rev}:{rel_path}"],
        cwd=repo_path,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        timeout=15,
        check=False,
    )
    if raw.returncode != 0:
        return None, True
    if b"\x00" in raw.stdout:
        return None, True
    try:
        return raw.stdout.decode("utf-8"), False
    except UnicodeDecodeError:
        return None, True


def _extract_conflicted_paths(merge_tree_stdout: str) -> List[str]:
    """Parse conflicted file paths emitted by `git merge-tree --write-tree --name-only`."""
    lines = [ln.strip() for ln in merge_tree_stdout.splitlines() if ln.strip()]
    if not lines:
        return []
    # Line 0 is the resulting tree OID; subsequent lines up to the blank separator are conflicted paths.
    paths: List[str] = []
    for ln in merge_tree_stdout.splitlines()[1:]:
        stripped = ln.strip()
        if not stripped:
            break
        if stripped.startswith(("Auto-merging ", "CONFLICT ")):
            break
        paths.append(stripped)
    return sorted(set(paths))


def _list_two_parent_merges(repo_path: Path, max_commits: int) -> List[Tuple[str, str, str, str]]:
    proc = _run_git(
        repo_path,
        ["log", "--merges", "--first-parent", "-n", str(max_commits), "--format=%H%x1f%P%x1f%s"],
        check=False,
    )
    if proc.returncode != 0:
        return []
    merges: List[Tuple[str, str, str, str]] = []
    for line in proc.stdout.splitlines():
        parts = line.split("\x1f")
        if len(parts) < 3:
            continue
        merge_sha, parents_raw, subject = parts[0].strip(), parts[1].strip(), parts[2].strip()
        parents = parents_raw.split()
        if len(parents) == 2:
            merges.append((merge_sha, parents[0], parents[1], subject))
    return merges


def _collect_commit_context(repo_path: Path, base_sha: str, p1: str, p2: str) -> Dict[str, List[str]]:
    ours = _run_git(repo_path, ["log", "--oneline", "-n", "5", f"{base_sha}..{p1}"], check=False)
    theirs = _run_git(repo_path, ["log", "--oneline", "-n", "5", f"{base_sha}..{p2}"], check=False)
    return {
        "ours_commits": [ln for ln in ours.stdout.splitlines() if ln.strip()],
        "theirs_commits": [ln for ln in theirs.stdout.splitlines() if ln.strip()],
    }


def _sha256_text(text: str) -> str:
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def mine_repository(
    repo_path: Path,
    repo_label: Optional[str] = None,
    max_commits: int = 300,
    max_files: int = 8,
    max_file_bytes: int = 65536,
    max_examples: Optional[int] = None,
) -> Tuple[List[Dict[str, Any]], Dict[str, int]]:
    """Mine real conflicting 2-parent merge commits from `repo_path`."""
    repo_path = repo_path.resolve()
    label = repo_label or repo_path.name
    stats = {
        "merges_scanned": 0,
        "clean_merges": 0,
        "skipped_too_many_files": 0,
        "skipped_lockfile_only": 0,
        "skipped_binary_or_large": 0,
        "skipped_secret": 0,
        "skipped_missing_base": 0,
        "mined": 0,
    }
    records: List[Dict[str, Any]] = []

    for merge_sha, p1, p2, subject in _list_two_parent_merges(repo_path, max_commits):
        if max_examples is not None and len(records) >= max_examples:
            break
        stats["merges_scanned"] += 1

        mt = _run_git(repo_path, ["merge-tree", "--write-tree", "--name-only", p1, p2], check=False)
        if mt.returncode == 0:
            stats["clean_merges"] += 1
            continue
        conflicted_paths = _extract_conflicted_paths(mt.stdout)
        if not conflicted_paths:
            continue
        if len(conflicted_paths) > max_files:
            stats["skipped_too_many_files"] += 1
            continue
        if all(is_lockfile(p) for p in conflicted_paths):
            stats["skipped_lockfile_only"] += 1
            continue

        mb = _run_git(repo_path, ["merge-base", p1, p2], check=False)
        base_sha = mb.stdout.strip()
        if mb.returncode != 0 or not base_sha:
            stats["skipped_missing_base"] += 1
            continue

        file_entries: List[Dict[str, Any]] = []
        skip_reason: Optional[str] = None
        for rel in conflicted_paths:
            if is_lockfile(rel):
                continue
            base_txt, bad_b = _read_blob_text(repo_path, base_sha, rel, max_file_bytes)
            ours_txt, bad_o = _read_blob_text(repo_path, p1, rel, max_file_bytes)
            theirs_txt, bad_t = _read_blob_text(repo_path, p2, rel, max_file_bytes)
            res_txt, bad_r = _read_blob_text(repo_path, merge_sha, rel, max_file_bytes)
            if bad_b or bad_o or bad_t or bad_r:
                skip_reason = "skipped_binary_or_large"
                break
            all_text = "\n".join(x for x in (base_txt, ours_txt, theirs_txt, res_txt) if x)
            if contains_secret(all_text):
                skip_reason = "skipped_secret"
                break
            file_entries.append({
                "path": rel,
                "base_content": base_txt,
                "ours_content": ours_txt,
                "theirs_content": theirs_txt,
                "resolved_content": res_txt,
                "resolved_sha256": _sha256_text(res_txt or ""),
            })

        if skip_reason is not None:
            stats[skip_reason] += 1
            continue
        if not file_entries:
            stats["skipped_lockfile_only"] += 1
            continue

        records.append({
            "repo_name": label,
            "repo_path": str(repo_path),
            "merge_sha": merge_sha,
            "merge_subject": subject,
            "parent_ours": p1,
            "parent_theirs": p2,
            "base_sha": base_sha,
            "conflict_files": conflicted_paths,
            "commit_context": _collect_commit_context(repo_path, base_sha, p1, p2),
            "verify_hint": detect_verify_hint(repo_path, merge_sha),
            "files": file_entries,
        })
        stats["mined"] += 1

    return records, stats


def _clip_block(text: Optional[str], max_chars: int = 4000) -> str:
    if not text:
        return "(absent)"
    return text if len(text) <= max_chars else text[:max_chars] + "\n... (truncated)"


def _build_merge_sft_prompt(rec: Dict[str, Any], fe: Dict[str, Any]) -> str:
    """Build the canonical user prompt for 3-way merge conflict SFT and DPO records."""
    incoming = "; ".join(rec.get("commit_context", {}).get("theirs_commits", [])[:5]) or "None recorded"
    return (
        f"FILE: {fe['path']}\n"
        "CONFLICT_TYPE: both_modified\n"
        "HUNK: 1/1\n"
        f"ONGOING_OP: MERGE ({rec['merge_subject']})\n"
        f"INCOMING_COMMITS: {incoming}\n\n"
        f"BASE_ANCESTOR:\n```\n{_clip_block(fe.get('base_content'))}\n```\n\n"
        f"OURS (HEAD):\n```\n{_clip_block(fe.get('ours_content'))}\n```\n\n"
        f"THEIRS (incoming):\n```\n{_clip_block(fe.get('theirs_content'))}\n```\n\n"
        "Return strict JSON with `rationale`, `resolved_code`, and `confidence`."
    )


def _has_conflict_markers(text: str) -> bool:
    return any(
        ln.lstrip().startswith(("<<<<<<<", "|||||||", "=======", ">>>>>>>"))
        for ln in text.splitlines()
    )


def emit_sft_records(records: Sequence[Dict[str, Any]], out_path: Path) -> int:
    """Convert mined merge records into ChatML examples aligned with `MERGE_SYSTEM_PROMPT`."""
    from synthetic_generator import MERGE_SYSTEM_PROMPT

    count = 0
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8", newline="\n") as f:
        for rec in records:
            for fe in rec.get("files", []):
                resolved = fe.get("resolved_content")
                if resolved is None:
                    continue
                user_prompt = _build_merge_sft_prompt(rec, fe)
                asst_json = {
                    "rationale": f"Real historical merge resolution from {rec['repo_name']} ({rec['merge_sha'][:8]}).",
                    "resolved_code": resolved,
                    "confidence": 0.95,
                }
                entry = {
                    "messages": [
                        {"role": "system", "content": MERGE_SYSTEM_PROMPT},
                        {"role": "user", "content": user_prompt},
                        {"role": "assistant", "content": json.dumps(asst_json, indent=2)},
                    ]
                }
                f.write(json.dumps(entry) + "\n")
                count += 1
    return count


def emit_dpo_records(records: Sequence[Dict[str, Any]], out_path: Path) -> int:
    """Convert mined merge records into TRL conversational preference (`prompt`/`chosen`/`rejected`) JSONL."""
    from synthetic_generator import MERGE_SYSTEM_PROMPT

    count = 0
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8", newline="\n") as f:
        for rec in records:
            for fe in rec.get("files", []):
                resolved = fe.get("resolved_content")
                if not resolved or _has_conflict_markers(resolved):
                    continue

                ours = fe.get("ours_content")
                theirs = fe.get("theirs_content")

                chosen_payload = {
                    "rationale": f"Real historical merge resolution from {rec['repo_name']} ({rec['merge_sha'][:8]}).",
                    "resolved_code": resolved,
                    "confidence": 0.95,
                }
                chosen_json_str = json.dumps(chosen_payload, indent=2)

                if ours is None and theirs is None:
                    continue

                conflict_snippet = (
                    f"<<<<<<< HEAD\n{ours or ''}\n=======\n{theirs or ''}\n>>>>>>> incoming"
                )
                rejected_payload = {
                    "rationale": f"Unresolved conflict markers left in {fe['path']}.",
                    "resolved_code": conflict_snippet,
                    "confidence": 0.25,
                }
                rejected_str = json.dumps(rejected_payload, indent=2)
                if rejected_str == chosen_json_str:
                    continue

                user_prompt = _build_merge_sft_prompt(rec, fe)
                entry = {
                    "prompt": [
                        {"role": "system", "content": MERGE_SYSTEM_PROMPT},
                        {"role": "user", "content": user_prompt},
                    ],
                    "chosen": [{"role": "assistant", "content": chosen_json_str}],
                    "rejected": [{"role": "assistant", "content": rejected_str}],
                }
                f.write(json.dumps(entry) + "\n")
                count += 1
    return count


def main() -> None:
    parser = argparse.ArgumentParser(description="Mine historical conflicting merge commits into JSONL")
    parser.add_argument("--repo", action="append", default=[], help="Local Git repository path (repeatable)")
    parser.add_argument("--clone-url", action="append", default=[], help="Opt-in remote Git URL to clone into temp dir")
    parser.add_argument("--max-commits", type=int, default=300, help="Max merge commits scanned per repo")
    parser.add_argument("--max-files", type=int, default=8, help="Skip merges with more conflicted files than this")
    parser.add_argument("--max-file-bytes", type=int, default=65536, help="Skip files larger than this byte count")
    parser.add_argument("--max-examples", type=int, default=None, help="Cap total mined records across all repos")
    parser.add_argument("--seed", type=int, default=42, help="Deterministic shuffle seed")
    parser.add_argument(
        "--out",
        type=str,
        default=str(SCRIPT_DIR / "dataset" / "tsugi_real_conflicts.jsonl"),
        help="Output benchmark JSONL path",
    )
    parser.add_argument("--emit-sft-jsonl", type=str, default=None, help="Optional ChatML SFT JSONL output path")
    parser.add_argument(
        "--emit-dpo-jsonl",
        type=str,
        default=None,
        help="Optional TRL conversational DPO JSONL output path",
    )
    args = parser.parse_args()

    if not args.repo and not args.clone_url:
        parser.error("Provide at least one --repo <path> (or opt-in --clone-url <url>).")

    ensure_merge_tree_supported()
    all_records: List[Dict[str, Any]] = []
    seen_keys = set()

    with tempfile.TemporaryDirectory(prefix="tsugi_mine_") as tmp_dir:
        sources: List[Tuple[Path, str]] = [(Path(r), Path(r).resolve().name) for r in args.repo]
        for idx, url in enumerate(args.clone_url):
            dest = Path(tmp_dir) / f"clone_{idx}"
            label = url.rstrip("/").rsplit("/", 1)[-1].removesuffix(".git")
            print(f"[*] Cloning opt-in repository {url}...")
            subprocess.run(["git", "clone", "--bare", "--filter=blob:none", url, str(dest)], check=True)
            sources.append((dest, label))

        for src_path, label in sources:
            remaining = None if args.max_examples is None else max(0, args.max_examples - len(all_records))
            if remaining == 0:
                break
            recs, stats = mine_repository(
                src_path,
                repo_label=label,
                max_commits=args.max_commits,
                max_files=args.max_files,
                max_file_bytes=args.max_file_bytes,
                max_examples=remaining,
            )
            print(f"[*] {label}: {stats}")
            for rec in recs:
                dedup_key = (
                    rec["merge_sha"],
                    tuple((fe["path"], fe["resolved_sha256"]) for fe in rec["files"]),
                )
                if dedup_key in seen_keys:
                    continue
                seen_keys.add(dedup_key)
                all_records.append(rec)

    rng = random.Random(args.seed)
    rng.shuffle(all_records)

    out_path = Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8", newline="\n") as f:
        for rec in all_records:
            f.write(json.dumps(rec) + "\n")
    print(f"[+] Wrote {len(all_records)} mined conflict record(s) -> {out_path}")

    if args.emit_sft_jsonl:
        sft_count = emit_sft_records(all_records, Path(args.emit_sft_jsonl))
        print(f"[+] Wrote {sft_count} SFT merge example(s) -> {args.emit_sft_jsonl}")

    if args.emit_dpo_jsonl:
        dpo_count = emit_dpo_records(all_records, Path(args.emit_dpo_jsonl))
        print(f"[+] Wrote {dpo_count} DPO preference example(s) -> {args.emit_dpo_jsonl}")


if __name__ == "__main__":
    main()
