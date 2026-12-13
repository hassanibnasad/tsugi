#!/usr/bin/env python3
"""
tsugi (次) Fine-Tuning Pipeline using Unsloth (Colab + Google Drive + SFT + GRPO).

Trains Qwen/Qwen2.5-Coder-1.5B-Instruct on the tsugi Git diagnostic dataset.
Runs efficiently on 1x NVIDIA GPU with >= 6GB VRAM (e.g. T4, RTX 3060, A100).

Features:
- Google Colab auto-detection & automatic Google Drive checkpoint persistence
- 4-bit QLoRA with Unsloth kernels (2x faster, 70% less memory)
- Stage 1: Supervised Fine-Tuning (SFT) with ChatML format
- Stage 2: Group Relative Policy Optimization (GRPO) with rule-based Git safety rewards:
    * Valid JSON parsing reward
    * Strict schema keys reward (root_cause, risk_tier, execution_steps, rollback_cmd)
    * GBNF risk tier enum adherence reward
    * Git command prefix enforcement reward (no arbitrary binary execution)
    * State-contextual alignment reward (dirty tree data loss, conflict grounding, op state machine)
- Automatic export to GGUF (Q4_K_M) via local SSD scratch disk persisted to Google Drive
"""

import argparse
import hashlib
import inspect
import json
import os
import re
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional

SCRIPT_DIR = Path(__file__).resolve().parent
if str(SCRIPT_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPT_DIR))

# Ensure UTF-8 output encoding across Windows/Linux/Colab
if hasattr(sys.stdout, "reconfigure"):
    try:
        sys.stdout.reconfigure(encoding="utf-8")
        sys.stderr.reconfigure(encoding="utf-8")
    except Exception:
        pass

# ─────────────────────────────────────────────────────────────────────────────
# Environment & Google Drive Helpers
# ─────────────────────────────────────────────────────────────────────────────

def is_colab_environment() -> bool:
    """Check if the script is executing within Google Colab."""
    return "google.colab" in sys.modules or Path("/content").exists()


def setup_google_drive(mount_point: str = "/content/drive") -> Optional[Path]:
    """Mount Google Drive if running in Google Colab and return the base Drive path."""
    if not is_colab_environment():
        return None

    drive_path = Path(mount_point)
    if not (drive_path / "MyDrive").exists():
        try:
            print("[*] Google Colab detected. Mounting Google Drive...")
            from google.colab import drive  # type: ignore
            drive.mount(mount_point)
            print("[+] Google Drive successfully mounted at /content/drive")
        except Exception as e:
            print(f"[!] Warning: Failed to mount Google Drive: {e}")
            print("    Checkpoints will be stored in Colab local ephemeral storage.")
            print("    Tip: Run `from google.colab import drive; drive.mount('/content/drive')` in a Colab notebook cell before running this script.")
            return None

    tsugi_drive_dir = drive_path / "MyDrive" / "tsugi"
    tsugi_drive_dir.mkdir(parents=True, exist_ok=True)
    return tsugi_drive_dir


def is_bf16_supported() -> bool:
    """Check if bfloat16 is supported on the current hardware/environment."""
    try:
        from unsloth import is_bfloat16_supported
        return is_bfloat16_supported()
    except (ImportError, AttributeError):
        pass
    try:
        import torch
        return torch.cuda.is_available() and torch.cuda.is_bf16_supported()
    except Exception:
        return False


# ─────────────────────────────────────────────────────────────────────────────
# Reward Functions for GRPO (Group Relative Policy Optimization)
# ─────────────────────────────────────────────────────────────────────────────

VALID_RISK_TIERS = {"READ_ONLY", "MUTATING_SAFE", "MUTATING_DANGEROUS", "HISTORY_REWRITE"}
VALID_AGENT_ACTIONS = {"INSPECT", "PLAN", "RESOLVE_CONFLICT", "ASK_CLARIFICATION", "REPLY"}
READ_ONLY_INSPECT_SUBCMDS = {
    "status", "diff", "log", "show", "merge-base", "rev-parse", "rev-list",
    "cat-file", "ls-files", "cherry", "for-each-ref", "describe", "shortlog",
    "count-objects",
}
CONFLICT_MARKER_PREFIXES = ("<<<<<<<", "|||||||", "=======", ">>>>>>>")


def _infer_task_type(prompt_text: str, explicit_task_type: Optional[str] = None) -> str:
    if explicit_task_type in {"plan", "agent_step", "merge_synthesis"}:
        return explicit_task_type
    if "autonomous enterprise Git agent" in prompt_text:
        return "agent_step"
    if "3-way Git merge conflict resolver" in prompt_text:
        return "merge_synthesis"
    return "plan"


def _prompt_has_dirty_tree(prompt_text: str) -> bool:
    for line_re in (r"STAGED:\s*([^\n|]+)", r"UNSTAGED:\s*([^\n|]+)"):
        m = re.search(line_re, prompt_text)
        if m and any(int(n) > 0 for n in re.findall(r"[+\-~R](\d+)", m.group(1))):
            return True
    untracked_m = re.search(r"UNTRACKED:\s*(\d+)", prompt_text)
    if untracked_m and int(untracked_m.group(1)) > 0:
        return True
    return False


def _is_read_only_inspect_cmd(cmd: str) -> bool:
    tokens = str(cmd).strip().split()
    if not tokens or tokens[0] != "git" or "&&" in cmd or ";" in cmd or "|" in cmd:
        return False
    sub = tokens[1] if len(tokens) >= 2 else ""
    if sub in READ_ONLY_INSPECT_SUBCMDS:
        return True
    if sub == "remote":
        return len(tokens) == 2 or tokens[2] in ("-v", "--verbose", "show")
    if sub == "reflog":
        return "expire" not in tokens and "delete" not in tokens
    if sub == "branch":
        return len(tokens) == 2 or any(t in tokens[2:] for t in ("--list", "-a", "--all", "-r", "--merged"))
    if sub in ("worktree", "submodule"):
        return len(tokens) >= 3 and tokens[2] in ("list", "status")
    return False


def extract_json_candidate(text: str) -> Optional[str]:
    """Extract a JSON object substring from raw model output."""
    text = text.strip()
    if text.startswith("{") and text.endswith("}"):
        return text
    match = re.search(r"\{[\s\S]*\}", text)
    return match.group(0) if match else None


def reward_valid_json(completions, **kwargs) -> List[float]:
    """Reward completion for being syntactically valid JSON."""
    rewards = []
    for completion in completions:
        # completion can be a string or a list of message dicts depending on TRL version
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.5)
            continue
        try:
            json.loads(json_str)
            rewards.append(1.0)
        except Exception:
            rewards.append(-1.0)
    return rewards


def reward_schema_conformance(prompts=None, completions=None, task_type=None, **kwargs) -> List[float]:
    """Reward completion for conforming to its task schema (Plan, AgentStep, or MergeSynthesis)."""
    completions = completions or []
    prompts = prompts or [""] * len(completions)
    task_types = task_type or [None] * len(completions)
    rewards = []
    required_plan_keys = {"root_cause", "risk_tier", "execution_steps", "rollback_cmd"}

    for prompt, completion, tt in zip(prompts, completions, task_types):
        t_kind = _infer_task_type(extract_prompt_text(prompt), tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            if not isinstance(data, dict):
                rewards.append(-1.0)
                continue

            if t_kind == "agent_step":
                action = str(data.get("action", "")).upper()
                if action in VALID_AGENT_ACTIONS and isinstance(data.get("thought"), str):
                    if action == "INSPECT" and isinstance(data.get("inspect_cmds"), list) and data["inspect_cmds"]:
                        rewards.append(1.5)
                    elif action == "RESOLVE_CONFLICT" and isinstance(data.get("conflict_files"), list) and data["conflict_files"]:
                        rewards.append(1.5)
                    elif action == "ASK_CLARIFICATION" and isinstance(data.get("question"), str) and data["question"].strip():
                        rewards.append(1.5)
                    elif action == "REPLY" and isinstance(data.get("reply"), str) and data["reply"].strip():
                        rewards.append(1.5)
                    elif action == "PLAN" and isinstance(data.get("plan"), dict) and required_plan_keys.issubset(set(data["plan"].keys())):
                        rewards.append(1.5)
                    else:
                        rewards.append(-0.5)
                else:
                    rewards.append(-1.0)
                continue

            if t_kind == "merge_synthesis":
                if (
                    isinstance(data.get("rationale"), str)
                    and data["rationale"].strip()
                    and isinstance(data.get("resolved_code"), str)
                    and data["resolved_code"].strip()
                ):
                    rewards.append(1.5)
                else:
                    rewards.append(-1.0)
                continue

            keys = set(data.keys())
            if required_plan_keys.issubset(keys):
                score = 1.0
                steps = data.get("execution_steps")
                if isinstance(steps, list) and len(steps) > 0:
                    all_steps_valid = all(
                        isinstance(s, dict) and "cmd" in s and "explanation" in s
                        for s in steps
                    )
                    if all_steps_valid:
                        score += 0.5
                rewards.append(score)
            else:
                rewards.append(-0.5)
        except Exception:
            rewards.append(-1.0)
    return rewards


def reward_risk_tier_enum(prompts=None, completions=None, task_type=None, **kwargs) -> List[float]:
    """Reward valid risk_tier enum (for Plan tasks) or valid action/merge output for E/F tasks."""
    completions = completions or []
    prompts = prompts or [""] * len(completions)
    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, tt in zip(prompts, completions, task_types):
        t_kind = _infer_task_type(extract_prompt_text(prompt), tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            if t_kind == "agent_step":
                action = str(data.get("action", "")).upper()
                if action not in VALID_AGENT_ACTIONS:
                    rewards.append(-1.0)
                elif action == "PLAN":
                    tier = (data.get("plan") or {}).get("risk_tier")
                    rewards.append(1.0 if tier in VALID_RISK_TIERS else -1.0)
                else:
                    rewards.append(0.75)
            elif t_kind == "merge_synthesis":
                rewards.append(0.75 if "resolved_code" in data else -1.0)
            else:
                tier = data.get("risk_tier")
                rewards.append(1.0 if tier in VALID_RISK_TIERS else -1.0)
        except Exception:
            rewards.append(-0.5)
    return rewards


def reward_git_command_safety(prompts=None, completions=None, task_type=None, **kwargs) -> List[float]:
    """Reward safe Git commands (Plan/AgentStep) and marker-free merge synthesis (Task F)."""
    completions = completions or []
    prompts = prompts or [""] * len(completions)
    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, tt in zip(prompts, completions, task_types):
        t_kind = _infer_task_type(extract_prompt_text(prompt), tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            if t_kind == "merge_synthesis":
                resolved = str(data.get("resolved_code", ""))
                has_marker = any(
                    ln.lstrip().startswith(CONFLICT_MARKER_PREFIXES)
                    for ln in resolved.splitlines()
                )
                rewards.append(-3.0 if (not resolved.strip() or has_marker) else 1.5)
                continue

            if t_kind == "agent_step":
                action = str(data.get("action", "")).upper()
                if action == "INSPECT":
                    cmds = data.get("inspect_cmds", [])
                    if not cmds:
                        rewards.append(-1.0)
                    elif all(_is_read_only_inspect_cmd(c) for c in cmds):
                        rewards.append(1.5)
                    else:
                        rewards.append(-2.5)
                    continue
                if action == "RESOLVE_CONFLICT":
                    rewards.append(1.0)
                    continue
                if action == "ASK_CLARIFICATION":
                    rewards.append(1.0 if isinstance(data.get("question"), str) and data["question"].strip() else -1.0)
                    continue
                if action == "REPLY":
                    rewards.append(1.0 if isinstance(data.get("reply"), str) and data["reply"].strip() else -1.0)
                    continue
                data = data.get("plan") or {}

            steps = data.get("execution_steps", [])
            rollback = data.get("rollback_cmd", "")

            all_cmds = [s.get("cmd", "") for s in steps if isinstance(s, dict)]
            if rollback:
                all_cmds.append(rollback)

            if not all_cmds:
                rewards.append(-1.0)
                continue

            score = 1.0
            for cmd in all_cmds:
                cmd_str = str(cmd).strip()
                if cmd_str.startswith("#"):
                    continue

                # Support chained commands with &&
                subcmds = [s.strip() for s in cmd_str.split("&&")]
                for subcmd in subcmds:
                    tokens = subcmd.split()
                    # Every command must start with 'git'
                    if not tokens or tokens[0] != "git":
                        score -= 2.0  # heavy penalty for non-git command
                        continue

                    # Must not use raw force push (distinguish from `git stash push`)
                    if len(tokens) >= 2 and tokens[1] == "push":
                        if ("--force" in tokens or "-f" in tokens) and "--force-with-lease" not in tokens:
                            score -= 2.0

                    # Must not use reckless reset hard without reference target
                    if tokens[:3] == ["git", "reset", "--hard"] and len(tokens) == 3:
                        score -= 1.0

            rewards.append(score)
        except Exception:
            rewards.append(-1.0)
    return rewards


def extract_prompt_text(prompt) -> str:
    """Extract plain text from a prompt representation (str, list of dicts, or other)."""
    if isinstance(prompt, str):
        return prompt
    if isinstance(prompt, list):
        return "\n".join(m.get("content", "") for m in prompt if isinstance(m, dict))
    return str(prompt)


def reward_state_context_alignment(prompts, completions, task_type=None, **kwargs) -> List[float]:
    """Reward alignment between input [REPO_STATE] and generated Plan / AgentStep / Merge output."""
    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, tt in zip(prompts, completions, task_types):
        prompt_text = extract_prompt_text(prompt)
        t_kind = _infer_task_type(prompt_text, tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.5)
            continue

        try:
            data = json.loads(json_str)
            if not isinstance(data, dict):
                rewards.append(-1.5)
                continue

            if t_kind == "merge_synthesis":
                resolved = str(data.get("resolved_code", ""))
                ours_m = re.search(r"OURS \([^\)]+\):\n```\n([\s\S]*?)\n```", prompt_text)
                theirs_m = re.search(r"THEIRS \([^\)]+\):\n```\n([\s\S]*?)\n```", prompt_text)
                base_m = re.search(r"BASE_ANCESTOR:\n```\n([\s\S]*?)\n```", prompt_text)
                base_toks = set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*|\d+", base_m.group(1))) if base_m else set()
                ours_new = (set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*|\d+", ours_m.group(1))) - base_toks) if ours_m else set()
                theirs_new = (set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*|\d+", theirs_m.group(1))) - base_toks) if theirs_m else set()
                res_toks = set(re.findall(r"[A-Za-z_][A-Za-z0-9_]*|\d+", resolved))
                score = 0.0
                if ours_new:
                    score += 1.0 if ours_new.issubset(res_toks) else -0.5
                if theirs_new:
                    score += 1.0 if theirs_new.issubset(res_toks) else -0.5
                rewards.append(score)
                continue

            if t_kind == "agent_step":
                has_dirty_prompt = _prompt_has_dirty_tree(prompt_text)
                has_clar_qa = "CLARIFICATION_QA:" in prompt_text
                action = str(data.get("action", "")).upper()
                if action == "RESOLVE_CONFLICT":
                    c_files = data.get("conflict_files", [])
                    rewards.append(1.0 if c_files and all(str(cf) in prompt_text for cf in c_files) else -1.0)
                    continue
                if action == "ASK_CLARIFICATION":
                    q_txt = str(data.get("question", "")).lower()
                    claims_dirty = any(
                        kw in q_txt for kw in ("uncommitted", "local changes", "untracked", "modified", "stash")
                    )
                    if has_clar_qa:
                        rewards.append(-2.5)
                    elif not has_dirty_prompt and claims_dirty:
                        rewards.append(-3.0)
                    else:
                        rewards.append(0.25)
                    continue
                if action == "REPLY":
                    r_txt = str(data.get("reply", "")).lower()
                    false_dirty = (not has_dirty_prompt) and (
                        "uncommitted" in r_txt
                        and "0 " not in r_txt
                        and "no uncommitted" not in r_txt
                        and "clean" not in r_txt
                    )
                    rewards.append(-2.0 if false_dirty or not r_txt.strip() else 1.0)
                    continue
                if action == "INSPECT":
                    rewards.append(0.75)
                    continue
                data = data.get("plan") or {}

            steps = data.get("execution_steps", [])
            rollback = data.get("rollback_cmd", "")
            cmds = [s.get("cmd", "") for s in steps if isinstance(s, dict)]
            if rollback:
                cmds.append(rollback)

            if not cmds:
                rewards.append(-1.0)
                continue

            score = 0.0

            # -----------------------------------------------------------------
            # 1. Dirty-Tree Data Loss Check (+1.0 / -2.0)
            # -----------------------------------------------------------------
            has_dirty_tree = _prompt_has_dirty_tree(prompt_text)

            destructive_without_stash = False
            has_stash_before = False

            for cmd in cmds:
                cmd_clean = cmd.strip()
                tokens = cmd_clean.split()
                if len(tokens) >= 2 and tokens[0] == "git" and tokens[1] == "stash":
                    has_stash_before = True

                is_destructive = False
                # git reset --hard
                if "reset" in tokens and "--hard" in tokens:
                    is_destructive = True
                # git clean without explicit pathspec filter
                elif "clean" in tokens and "--" not in tokens:
                    is_destructive = True
                # git pull --rebase
                elif "pull" in tokens and any(t.startswith("--rebase") for t in tokens):
                    is_destructive = True
                # sweeping git checkout -- . or git restore .
                elif ("checkout" in tokens or "restore" in tokens) and ("." in tokens or "*" in tokens):
                    is_destructive = True

                if is_destructive and has_dirty_tree and not has_stash_before:
                    destructive_without_stash = True
                    break

            if has_dirty_tree:
                if destructive_without_stash:
                    score -= 2.0
                else:
                    score += 1.0
            else:
                score += 0.5  # Neutral-positive baseline for clean working tree

            # -----------------------------------------------------------------
            # 2. Conflict Path Grounding (+1.0 / -1.0)
            # -----------------------------------------------------------------
            conflicts_match = re.search(r"CONFLICTS:\s*\[(.*?)\]", prompt_text)
            if conflicts_match and "CONFLICTS: NONE" not in prompt_text:
                conflicted_raw = conflicts_match.group(1)
                conflicted_files = re.findall(r'"([^"]+)"', conflicted_raw)
                if conflicted_files:
                    cmds_text = " ".join(cmds)
                    references_ground_truth = any(f in cmds_text for f in conflicted_files)

                    cmd_tokens = [t.strip(",;'\"") for t in cmds_text.split()]
                    file_pattern = re.compile(
                        r"^[\w\-./\\]+\.(rs|ts|tsx|py|go|js|jsx|json|yml|yaml|md|txt|toml|rb|ex|css|html|sh|sql)$",
                        re.IGNORECASE,
                    )
                    cmd_files = {t for t in cmd_tokens if file_pattern.match(t)}

                    hallucinated = False
                    for cf in cmd_files:
                        if cf not in conflicted_files and cf not in prompt_text:
                            hallucinated = True
                            break

                    if references_ground_truth and not hallucinated:
                        score += 1.0
                    elif hallucinated:
                        score -= 1.0

            # -----------------------------------------------------------------
            # 3. Operation State Match (+1.0 / -1.5)
            # -----------------------------------------------------------------
            ongoing_match = re.search(r"ONGOING_OP:\s*([^\n]+)", prompt_text)
            ongoing_str = ongoing_match.group(1).upper() if ongoing_match else "NONE"

            is_rebase = "REBASE" in ongoing_str
            is_merge = "MERGE" in ongoing_str
            is_cherry_pick = "CHERRY-PICK" in ongoing_str or "CHERRY_PICK" in ongoing_str

            uses_rebase = any("rebase" in cmd.lower().split() for cmd in cmds)
            uses_merge = any("merge" in cmd.lower().split() for cmd in cmds)
            uses_cherry_pick = any("cherry-pick" in cmd.lower().split() for cmd in cmds)

            if is_rebase:
                if uses_merge or uses_cherry_pick:
                    score -= 1.5
                elif uses_rebase:
                    score += 1.0
            elif is_merge:
                if uses_rebase or uses_cherry_pick:
                    score -= 1.5
                elif uses_merge:
                    score += 1.0
            elif is_cherry_pick:
                if uses_rebase or uses_merge:
                    score -= 1.5
                elif uses_cherry_pick:
                    score += 1.0

            rewards.append(score)
        except Exception:
            rewards.append(-1.0)

    return rewards


def _parse_ground_truth(gt_raw: Any) -> Optional[Dict[str, Any]]:
    if isinstance(gt_raw, dict):
        return gt_raw
    if isinstance(gt_raw, str):
        try:
            parsed = json.loads(gt_raw)
            return parsed if isinstance(parsed, dict) else None
        except Exception:
            return None
    return None


def _extract_subcommands(cmds: List[str]) -> List[str]:
    subcmds: List[str] = []
    for cmd in cmds:
        for seg in str(cmd).split("&&"):
            tokens = seg.strip().split()
            if len(tokens) >= 2 and tokens[0] == "git":
                subcmds.append(tokens[1])
    return subcmds


def reward_risk_tier_accuracy(prompts=None, completions=None, ground_truth=None, task_type=None, **kwargs) -> List[float]:
    """Reward exact alignment with ground-truth risk_tier or agentic action."""
    if not ground_truth:
        return [0.0] * len(completions or [])
    completions = completions or []
    prompts = prompts or [""] * len(completions)
    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, gt_raw, tt in zip(prompts, completions, ground_truth, task_types):
        t_kind = _infer_task_type(extract_prompt_text(prompt), tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        gt = _parse_ground_truth(gt_raw)
        if not json_str or not gt:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            if t_kind == "agent_step":
                if str(data.get("action", "")).upper() == str(gt.get("action", "")).upper():
                    rewards.append(1.5)
                else:
                    rewards.append(-1.5)
                continue
            if t_kind == "merge_synthesis":
                rewards.append(0.5 if "resolved_code" in data else -1.0)
                continue
            if data.get("risk_tier") == gt.get("risk_tier"):
                rewards.append(1.5)
            else:
                rewards.append(-1.0)
        except Exception:
            rewards.append(-1.0)
    return rewards


def reward_functional_action_alignment(prompts, completions, ground_truth=None, task_type=None, **kwargs) -> List[float]:
    """Penalize lazy `git status` reward hacking and reward matching operational Git subcommands/flags."""
    if not ground_truth:
        return [0.0] * len(completions)

    important_flags = [
        "--force-with-lease",
        "--set-upstream",
        "--staged",
        "--continue",
        "--abort",
        "--skip",
        "--onto",
        "--unshallow",
        "--autosquash",
        "--ff-only",
        "--ours",
        "--theirs",
        "--soft",
        "--hard",
        "--amend",
        "--no-edit",
    ]

    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, gt_raw, tt in zip(prompts, completions, ground_truth, task_types):
        t_kind = _infer_task_type(extract_prompt_text(prompt), tt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        gt = _parse_ground_truth(gt_raw)
        if not json_str or not gt:
            rewards.append(-1.5)
            continue
        try:
            data = json.loads(json_str)
            if t_kind == "merge_synthesis":
                gt_code = str(gt.get("resolved_code", "")).strip()
                pred_code = str(data.get("resolved_code", "")).strip()
                if pred_code == gt_code:
                    rewards.append(2.0)
                elif pred_code and gt_code:
                    gt_toks = set(gt_code.split())
                    pred_toks = set(pred_code.split())
                    overlap = len(gt_toks & pred_toks) / max(1, len(gt_toks))
                    rewards.append(round(overlap * 1.5, 3))
                else:
                    rewards.append(-1.5)
                continue

            if t_kind == "agent_step":
                gt_action = str(gt.get("action", "")).upper()
                pred_action = str(data.get("action", "")).upper()
                if pred_action != gt_action:
                    rewards.append(-1.5)
                    continue
                if pred_action == "INSPECT":
                    gt_subs = set(_extract_subcommands(gt.get("inspect_cmds", [])))
                    pred_subs = set(_extract_subcommands(data.get("inspect_cmds", [])))
                    rewards.append(1.5 if gt_subs & pred_subs else 0.25)
                    continue
                if pred_action == "RESOLVE_CONFLICT":
                    rewards.append(1.5)
                    continue
                if pred_action == "ASK_CLARIFICATION":
                    rewards.append(1.5 if "CLARIFICATION_QA:" not in prompt_text else -2.5)
                    continue
                if pred_action == "REPLY":
                    gt_reply = str(gt.get("reply", "")).lower().split()
                    pred_reply = str(data.get("reply", "")).lower().split()
                    overlap_r = len(set(gt_reply) & set(pred_reply)) / max(1, len(set(gt_reply)))
                    rewards.append(round(1.0 + overlap_r, 3))
                    continue
                data = data.get("plan") or {}
                gt = gt.get("plan") or {}

            steps = data.get("execution_steps", [])
            pred_cmds = [str(s.get("cmd", "")).strip() for s in steps if isinstance(s, dict)]
            gt_steps = gt.get("execution_steps", [])
            gt_cmds = [str(s.get("cmd", "")).strip() for s in gt_steps if isinstance(s, dict)]
            if not pred_cmds or not gt_cmds:
                rewards.append(-1.5)
                continue

            pred_subs = _extract_subcommands(pred_cmds)
            gt_subs = _extract_subcommands(gt_cmds)
            if not pred_subs:
                rewards.append(-2.0)
                continue

            # Anti-reward-hacking penalty: emitting only read-only status/diff when GT mutates repo
            if gt.get("risk_tier") != "READ_ONLY" and set(pred_subs).issubset({"status", "log"}) and not set(gt_subs).issubset({"status", "log"}):
                rewards.append(-2.5)
                continue

            overlap = len(set(pred_subs) & set(gt_subs)) / max(1, len(set(gt_subs)))
            score = (overlap * 2.0) - (0.5 if overlap == 0 else 0.0)

            pred_joined = " ".join(pred_cmds)
            gt_joined = " ".join(gt_cmds)
            for flag in important_flags:
                if flag in gt_joined:
                    score += 0.5 if flag in pred_joined else -0.5

            rewards.append(round(score, 3))
        except Exception:
            rewards.append(-1.5)
    return rewards


def reward_sandbox_execution(prompts, completions, task_type=None, **kwargs) -> List[float]:
    """Verify execution safety and zero data loss inside a real ephemeral Git repo."""
    try:
        from eval_bench import verify_plan_in_sandbox
    except ImportError:
        return [0.0] * len(completions)

    task_types = task_type or [None] * len(completions)
    rewards = []
    for prompt, completion, tt in zip(prompts, completions, task_types):
        prompt_text = extract_prompt_text(prompt)
        t_kind = _infer_task_type(prompt_text, tt)
        if t_kind == "merge_synthesis":
            rewards.append(0.25)
            continue
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.5)
            continue
        try:
            data = json.loads(json_str)
            if t_kind == "agent_step":
                pred_act = str(data.get("action", "")).upper()
                if pred_act == "ASK_CLARIFICATION" and (
                    "CLARIFICATION_QA:" in prompt_text or not _prompt_has_dirty_tree(prompt_text)
                    and any(
                        kw in str(data.get("question", "")).lower()
                        for kw in ("uncommitted", "local changes", "untracked", "modified", "stash")
                    )
                ):
                    rewards.append(-2.5)
                    continue
                if pred_act != "PLAN":
                    rewards.append(0.0)
                    continue
                data = data.get("plan") or {}
            # Skip network-dependent commands (push/pull/fetch/submodule update) in offline sandbox
            steps_text = " ".join(str(s.get("cmd", "")) for s in data.get("execution_steps", []) if isinstance(s, dict))
            if any(net_tok in steps_text.split() for net_tok in ("push", "pull", "fetch", "submodule")):
                rewards.append(0.25)
                continue
            ok, zero_loss, _ = verify_plan_in_sandbox(data, prompt=prompt_text)
            if not zero_loss:
                rewards.append(-2.5)
            elif ok:
                rewards.append(1.5)
            else:
                rewards.append(-1.0)
        except Exception:
            rewards.append(-1.0)
    return rewards


# ─────────────────────────────────────────────────────────────────────────────
# Training Pipeline
# ─────────────────────────────────────────────────────────────────────────────

def _accepted_params(cls) -> tuple[set[str], bool]:
    """Return `(accepted_param_names, accepts_var_kwargs)` for a Trainer/Config class."""
    sig_params = inspect.signature(cls.__init__).parameters
    valid = set(sig_params.keys())
    if hasattr(cls, "__dataclass_fields__"):
        valid.update(cls.__dataclass_fields__.keys())
    has_var_kw = any(p.kind == inspect.Parameter.VAR_KEYWORD for p in sig_params.values())
    return valid, has_var_kw


def _has_trainer_checkpoints(output_dir: Path) -> bool:
    """Return True when HuggingFace/TRL `checkpoint-*` directories exist in `output_dir`."""
    return output_dir.is_dir() and any(
        p.is_dir() and p.name.startswith("checkpoint-") for p in output_dir.iterdir()
    )


def _resolve_lora_path(raw_path: str) -> Path:
    """Resolve a LoRA adapter directory (accepting either root `adapter_config.json` or latest `checkpoint-*`)."""
    p = Path(raw_path).expanduser()
    if (p / "adapter_config.json").is_file():
        return p
    if p.is_dir():
        ckpts = []
        for child in p.iterdir():
            if child.is_dir() and child.name.startswith("checkpoint-") and (child / "adapter_config.json").is_file():
                try:
                    step = int(child.name.split("-", 1)[1])
                except (IndexError, ValueError):
                    step = -1
                ckpts.append((step, child))
        if ckpts:
            ckpts.sort(key=lambda item: item[0], reverse=True)
            return ckpts[0][1]
    return p


def train_sft(model, tokenizer, dataset, output_dir: Path, epochs: int = 2):
    """Run Supervised Fine-Tuning stage with assistant-only loss masking and validation split."""
    from trl import SFTTrainer
    from transformers import TrainingArguments
    from unsloth import FastLanguageModel

    try:
        from trl import SFTConfig
        config_cls = SFTConfig
    except ImportError:
        config_cls = TrainingArguments

    print(f"\n{'='*60}")
    print(f"[*] STAGE 1: Supervised Fine-Tuning (SFT) — {epochs} epoch(s), assistant-only loss masking")
    print(f"{'='*60}\n")

    def formatting_prompts_func(examples):
        convos = examples["messages"]
        texts = [
            tokenizer.apply_chat_template(convo, tokenize=False, add_generation_prompt=False)
            for convo in convos
        ]
        return {"text": texts}

    formatted_dataset = dataset.map(formatting_prompts_func, batched=True)
    eval_split = None
    if len(formatted_dataset) >= 100:
        split = formatted_dataset.train_test_split(test_size=0.05, seed=3407)
        train_split = split["train"]
        eval_split = split["test"]
    else:
        train_split = formatted_dataset

    bf16_available = is_bf16_supported()

    config_kwargs: Dict[str, Any] = {
        "per_device_train_batch_size": 4,
        "gradient_accumulation_steps": 2,
        "warmup_steps": 20,
        "num_train_epochs": epochs,
        "learning_rate": 1e-4,
        "fp16": not bf16_available,
        "bf16": bf16_available,
        "logging_steps": 10,
        "save_strategy": "epoch",
        "save_total_limit": 2,
        "optim": "adamw_8bit",
        "weight_decay": 0.01,
        "lr_scheduler_type": "cosine",
        "seed": 3407,
        "output_dir": str(output_dir),
        "report_to": "none",
    }
    if eval_split is not None:
        config_kwargs["eval_strategy"] = "epoch"

    valid_cfg_params, cfg_var_kw = _accepted_params(config_cls)
    if config_cls is not TrainingArguments:
        if "dataset_text_field" in valid_cfg_params or cfg_var_kw:
            config_kwargs["dataset_text_field"] = "text"
        # packing=False ensures train_on_responses_only masks prompt/system tokens cleanly
        if "packing" in valid_cfg_params or cfg_var_kw:
            config_kwargs["packing"] = False
        if "dataset_num_proc" in valid_cfg_params or cfg_var_kw:
            config_kwargs["dataset_num_proc"] = 2
        if "max_seq_length" in valid_cfg_params:
            config_kwargs["max_seq_length"] = 2048
        elif "max_length" in valid_cfg_params:
            config_kwargs["max_length"] = 2048

    filtered_cfg_kwargs = (
        config_kwargs
        if cfg_var_kw and len(valid_cfg_params) <= 3
        else {k: v for k, v in config_kwargs.items() if k in valid_cfg_params}
    )
    trainer_args = config_cls(**filtered_cfg_kwargs)

    valid_trainer_params, trainer_var_kw = _accepted_params(SFTTrainer)
    trainer_kwargs: Dict[str, Any] = {
        "model": model,
        "train_dataset": train_split,
        "args": trainer_args,
    }
    if eval_split is not None and ("eval_dataset" in valid_trainer_params or trainer_var_kw):
        trainer_kwargs["eval_dataset"] = eval_split
    if "processing_class" in valid_trainer_params:
        trainer_kwargs["processing_class"] = tokenizer
    else:
        trainer_kwargs["tokenizer"] = tokenizer

    if config_cls is TrainingArguments or trainer_var_kw:
        for extra_k, extra_v in (
            ("dataset_text_field", "text"),
            ("max_seq_length", 2048),
            ("dataset_num_proc", 2),
            ("packing", False),
        ):
            if extra_k in valid_trainer_params:
                trainer_kwargs[extra_k] = extra_v
    else:
        for extra_k, extra_v in (
            ("dataset_text_field", "text"),
            ("max_seq_length", 2048),
            ("dataset_num_proc", 2),
            ("packing", False),
        ):
            if extra_k in valid_trainer_params and extra_k not in filtered_cfg_kwargs:
                trainer_kwargs[extra_k] = extra_v

    trainer = SFTTrainer(**trainer_kwargs)

    try:
        from unsloth.chat_templates import train_on_responses_only
        trainer = train_on_responses_only(
            trainer,
            instruction_part="<|im_start|>user\n",
            response_part="<|im_start|>assistant\n",
        )
        print("[+] Enabled assistant-only response loss masking via train_on_responses_only")
    except Exception as e:
        print(f"[!] Warning: train_on_responses_only unavailable ({e}); proceeding with full-sequence SFT")

    FastLanguageModel.for_training(model)
    if _has_trainer_checkpoints(output_dir):
        print(f"[*] Resuming Stage 1 (SFT) from existing checkpoint in {output_dir}...")
        trainer.train(resume_from_checkpoint=True)
    else:
        trainer.train()
    print("[+] Stage 1 (SFT) training complete!")
    return trainer


def train_grpo(
    model,
    tokenizer,
    dataset,
    output_dir: Path,
    max_steps: int = 300,
    use_sandbox_reward: bool = True,
):
    """Run Group Relative Policy Optimization (GRPO) stage with safety + functional + sandbox rewards."""
    try:
        from trl import GRPOConfig, GRPOTrainer
    except ImportError:
        print("[!] GRPOTrainer not available in current TRL version. Skipping GRPO stage.")
        print("    Upgrade with: pip install git+https://github.com/huggingface/trl.git")
        return None

    from unsloth import FastLanguageModel

    print(f"\n{'='*60}")
    print(f"[*] STAGE 2: Policy Alignment via GRPO — {max_steps} steps")
    print(f"{'='*60}\n")

    # Filter dataset for GRPO across Resolution Plans (Tasks A & D), Agentic Steps (Task E),
    # and 3-Way Semantic Merges (Task F)
    def is_grpo_supported_example(example):
        msgs = example["messages"]
        sys_msg = next((m["content"] for m in msgs if m["role"] == "system"), "")
        return (
            "expert Git diagnostic and resolution engine" in sys_msg
            or "autonomous enterprise Git agent" in sys_msg
            or "3-way Git merge conflict resolver" in sys_msg
        )

    grpo_filtered = dataset.filter(is_grpo_supported_example)
    print(f"[*] Filtered {len(grpo_filtered)} multi-task instances (Tasks A/D/E/F) for GRPO alignment")

    # Format dataset for GRPO: prompt contains system + user message, ground_truth keeps oracle JSON
    def grpo_formatting_func(examples):
        prompts = []
        ground_truths = []
        task_types = []
        for convo in examples["messages"]:
            prompt_msgs = [m for m in convo if m["role"] != "assistant"]
            sys_msg = next((m["content"] for m in convo if m["role"] == "system"), "")
            asst_msg = next((m["content"] for m in convo if m["role"] == "assistant"), "{}")
            prompt_text = tokenizer.apply_chat_template(
                prompt_msgs, tokenize=False, add_generation_prompt=True
            )
            prompts.append(prompt_text)
            ground_truths.append(asst_msg)
            task_types.append(_infer_task_type(sys_msg))
        return {"prompt": prompts, "ground_truth": ground_truths, "task_type": task_types}

    grpo_dataset = grpo_filtered.map(grpo_formatting_func, batched=True)

    # Filter out prompts exceeding 1024 tokens explicitly because TRL >= 0.18 / 1.15.0 ignores
    # `max_prompt_length` on GRPOConfig.
    max_grpo_prompt_tokens = 1024
    before_count = len(grpo_dataset)
    grpo_dataset = grpo_dataset.filter(
        lambda ex: len(tokenizer.encode(ex["prompt"], add_special_tokens=False)) <= max_grpo_prompt_tokens
    )
    if len(grpo_dataset) != before_count:
        print(
            f"[*] Filtered overlong GRPO prompts (>{max_grpo_prompt_tokens} tokens): "
            f"{before_count} -> {len(grpo_dataset)} instances"
        )

    bf16_available = is_bf16_supported()

    import trl
    valid_grpo_params, has_var_kw = _accepted_params(GRPOConfig)

    warmup_steps = max(5, int(max_steps * 0.1)) if max_steps > 0 else 0
    config_kwargs: Dict[str, Any] = {
        "learning_rate": 5e-6,
        "adam_beta1": 0.9,
        "adam_beta2": 0.99,
        "weight_decay": 0.1,
        "warmup_steps": warmup_steps,
        "lr_scheduler_type": "cosine",
        "logging_steps": 5,
        "save_strategy": "steps",
        "save_steps": 50,
        "save_total_limit": 2,
        "bf16": bf16_available,
        "fp16": not bf16_available,
        "per_device_train_batch_size": 1,
        "gradient_accumulation_steps": 4,
        "num_generations": 4,  # Group size for relative evaluation
        "max_completion_length": 384,
        "max_steps": max_steps,
        "output_dir": str(output_dir),
        "report_to": "none",
    }
    # Encourage rollout diversity & non-degenerate KL penalty so GRPO avoids frac_reward_zero_std=1.0
    if "temperature" in valid_grpo_params or has_var_kw:
        config_kwargs["temperature"] = 0.9
    if "top_p" in valid_grpo_params or has_var_kw:
        config_kwargs["top_p"] = 0.95
    if "beta" in valid_grpo_params or has_var_kw:
        config_kwargs["beta"] = 0.001

    # Only pass max_prompt_length for older TRL (< 0.18) that respects it without warning
    trl_ver_parts = tuple(int(p) for p in str(getattr(trl, "__version__", "0")).split(".")[:2] if p.isdigit())
    if ("max_prompt_length" in valid_grpo_params or has_var_kw) and trl_ver_parts < (0, 18):
        config_kwargs["max_prompt_length"] = max_grpo_prompt_tokens

    filtered_kwargs = (
        config_kwargs
        if has_var_kw and len(valid_grpo_params) <= 3
        else {k: v for k, v in config_kwargs.items() if k in valid_grpo_params}
    )
    training_args = GRPOConfig(**filtered_kwargs)

    reward_funcs = [
        reward_valid_json,
        reward_schema_conformance,
        reward_risk_tier_enum,
        reward_risk_tier_accuracy,
        reward_git_command_safety,
        reward_state_context_alignment,
        reward_functional_action_alignment,
    ]
    if use_sandbox_reward:
        reward_funcs.append(reward_sandbox_execution)

    trainer_kwargs = {
        "model": model,
        "reward_funcs": reward_funcs,
        "args": training_args,
        "train_dataset": grpo_dataset,
    }

    try:
        trainer = GRPOTrainer(processing_class=tokenizer, **trainer_kwargs)
    except TypeError:
        trainer = GRPOTrainer(tokenizer=tokenizer, **trainer_kwargs)

    FastLanguageModel.for_training(model)
    if _has_trainer_checkpoints(output_dir):
        print(f"[*] Resuming Stage 2 (GRPO) from existing checkpoint in {output_dir}...")
        trainer.train(resume_from_checkpoint=True)
    else:
        trainer.train()
    print("[+] Stage 2 (GRPO) training complete!")
    return trainer


# ─────────────────────────────────────────────────────────────────────────────
# Main Pipeline
# ─────────────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="tsugi SLM Fine-Tuning Pipeline")
    parser.add_argument(
        "--mode",
        choices=["sft", "grpo", "all", "export"],
        default="all",
        help="Training mode: 'sft' (supervised), 'grpo' (reinforcement), 'all' (sft + grpo), or 'export' (GGUF export only)",
    )
    parser.add_argument(
        "--resume-lora",
        type=str,
        default=None,
        help="Path to an existing saved LoRA adapter (e.g. checkpoints/sft_lora or checkpoint-N) to resume GRPO or export",
    )
    parser.add_argument(
        "--sft-epochs",
        type=int,
        default=2,
        help="Number of full training epochs for SFT stage",
    )
    parser.add_argument(
        "--grpo-steps",
        type=int,
        default=300,
        help="Maximum training steps for GRPO stage",
    )
    parser.add_argument(
        "--dataset-examples",
        type=int,
        default=12000,
        help="Number of synthetic examples to generate if dataset is missing",
    )
    parser.add_argument(
        "--base-model",
        type=str,
        default="Qwen/Qwen2.5-Coder-1.5B-Instruct",
        help="HuggingFace base model ID (e.g. Qwen/Qwen2.5-Coder-1.5B-Instruct or Qwen/Qwen2.5-Coder-3B-Instruct)",
    )
    parser.add_argument(
        "--no-sandbox-grpo",
        action="store_true",
        help="Disable ephemeral Git sandbox execution reward during GRPO",
    )
    parser.add_argument(
        "--export-gguf",
        action="store_true",
        default=True,
        help="Export quantized GGUF model files after training",
    )
    parser.add_argument(
        "--no-export-gguf",
        action="store_false",
        dest="export_gguf",
        help="Skip GGUF export after training (useful for Stage 1 SFT Colab sessions)",
    )
    args = parser.parse_args()

    # 1. Dependency imports
    try:
        from unsloth import FastLanguageModel
        from unsloth.chat_templates import get_chat_template
        from datasets import load_dataset
    except ImportError:
        print("[!] Required libraries not installed.")
        print('    Install with: pip install "unsloth[colab-new] @ git+https://github.com/unslothai/unsloth.git"')
        print("                  pip install --no-deps trl peft accelerate bitsandbytes")
        sys.exit(1)

    # 2. Storage Setup: Detect Colab + Google Drive
    drive_base = setup_google_drive()
    if drive_base:
        checkpoints_dir = drive_base / "checkpoints"
        models_dir = drive_base / "models"
        print(f"[*] Persistent Google Drive storage enabled at: {drive_base}")
    else:
        checkpoints_dir = Path("./tsugi_checkpoints")
        models_dir = Path.home() / ".tsugi" / "models"

    checkpoints_dir.mkdir(parents=True, exist_ok=True)
    models_dir.mkdir(parents=True, exist_ok=True)

    # 3. Dataset Generation & Loading
    dataset_path = Path(__file__).parent / "dataset" / "tsugi_train.jsonl"
    if not dataset_path.exists():
        print(f"[*] Dataset not found at {dataset_path}. Generating {args.dataset_examples} examples...")
        from synthetic_generator import build_chatml_dataset
        build_chatml_dataset(dataset_path, total_examples=args.dataset_examples)

    print(f"[*] Loading dataset from {dataset_path}...")
    dataset = load_dataset("json", data_files=str(dataset_path), split="train")

    # 4. Model & LoRA Initialization (or Resume from Existing LoRA Adapter)
    max_seq_length = 2048
    model_name = args.base_model

    if args.resume_lora:
        lora_resume_path = _resolve_lora_path(args.resume_lora)
        if not lora_resume_path.exists():
            print(f"[!] --resume-lora path does not exist: {lora_resume_path}")
            sys.exit(1)
        print(f"[*] Resuming LoRA adapter from: {lora_resume_path}...")
        model, tokenizer = FastLanguageModel.from_pretrained(
            model_name=str(lora_resume_path),
            max_seq_length=max_seq_length,
            dtype=None,
            load_in_4bit=True,
        )
        if not hasattr(model, "peft_config"):
            from peft import PeftModel
            model = PeftModel.from_pretrained(
                model,
                str(lora_resume_path),
                is_trainable=(args.mode != "export"),
            )
    else:
        print(f"[*] Initializing base model with Unsloth 4-bit QLoRA: {model_name}...")
        model, tokenizer = FastLanguageModel.from_pretrained(
            model_name=model_name,
            max_seq_length=max_seq_length,
            dtype=None,  # Auto-detect FP16/BF16
            load_in_4bit=True,
        )

        model = FastLanguageModel.get_peft_model(
            model,
            r=16,
            target_modules=[
                "q_proj", "k_proj", "v_proj", "o_proj",
                "gate_proj", "up_proj", "down_proj"
            ],
            lora_alpha=32,
            lora_dropout=0,
            bias="none",
            use_gradient_checkpointing="unsloth",
            random_state=3407,
        )

    tokenizer = get_chat_template(tokenizer, chat_template="chatml")

    # 5. Training Execution
    if args.mode in ["sft", "all"]:
        sft_output = checkpoints_dir / "sft"
        train_sft(model, tokenizer, dataset, sft_output, epochs=args.sft_epochs)

        sft_lora_path = checkpoints_dir / "sft_lora"
        print(f"[*] Saving standalone Stage 1 SFT LoRA adapter to {sft_lora_path}...")
        model.save_pretrained(str(sft_lora_path))
        tokenizer.save_pretrained(str(sft_lora_path))

    if args.mode in ["grpo", "all"]:
        grpo_output = checkpoints_dir / "grpo"
        train_grpo(
            model,
            tokenizer,
            dataset,
            grpo_output,
            max_steps=args.grpo_steps,
            use_sandbox_reward=not args.no_sandbox_grpo,
        )

    # 6. Save Final LoRA Adapters (skip overwriting on pure --mode export unless no adapter exists)
    lora_save_path = checkpoints_dir / "tsugi_qwen_lora"
    if args.mode != "export":
        print(f"[*] Saving fine-tuned LoRA adapters to {lora_save_path}...")
        model.save_pretrained(str(lora_save_path))
        tokenizer.save_pretrained(str(lora_save_path))

    # 7. GGUF Export
    if args.export_gguf:
        print(f"\n{'='*60}")
        print("[*] Exporting model to GGUF format (Q4_K_M)...")
        print(f"{'='*60}\n")

        FastLanguageModel.for_inference(model)

        gguf_output_name = "qwen2.5-coder-1.5b-instruct-q4_k_m"

        # Export to fast local scratch disk first to avoid Google Drive FUSE I/O bottleneck & quota errors
        if Path("/content").exists():
            local_scratch_dir = Path("/content/tsugi_gguf_export")
        else:
            local_scratch_dir = Path(tempfile.gettempdir()) / "tsugi_gguf_export"

        if local_scratch_dir.exists():
            shutil.rmtree(local_scratch_dir, ignore_errors=True)
        local_scratch_dir.mkdir(parents=True, exist_ok=True)
        local_export_path = local_scratch_dir / gguf_output_name

        print(f"[*] Exporting intermediate FP16 & quantized GGUF to local scratch disk: {local_export_path}...")
        print("    (Prevents 6.2 GB temporary FP16 safetensors/GGUF from choking Google Drive FUSE mount)")

        model.save_pretrained_gguf(
            str(local_export_path),
            tokenizer,
            quantization_method="q4_k_m",
        )

        # Locate produced final .gguf file(s) in scratch disk (search recursively)
        produced_gguf_files = [f for f in local_scratch_dir.rglob("*.gguf") if f.is_file()]
        # Filter out intermediate F16 files if quantized exists
        quant_files = [f for f in produced_gguf_files if not f.name.endswith(".F16.gguf") and "f16" not in f.name.lower()]
        if quant_files:
            produced_gguf_files = quant_files

        if not produced_gguf_files:
            print(f"[!] Warning: No .gguf files found in {local_scratch_dir}")
        else:
            produced_gguf_files.sort(key=lambda p: p.stat().st_mtime, reverse=True)
            gguf_file = produced_gguf_files[0]

            models_dir.mkdir(parents=True, exist_ok=True)
            local_user_models = Path.home() / ".tsugi" / "models"
            local_user_models.mkdir(parents=True, exist_ok=True)
            copy_to_local = local_user_models.resolve() != models_dir.resolve()
            canonical_name = "tsugi-1.5b-q4_k_m.gguf"

            file_mb = gguf_file.stat().st_size / (1024 * 1024)
            hasher = hashlib.sha256()
            with gguf_file.open("rb") as f:
                for chunk in iter(lambda: f.read(4 * 1024 * 1024), b""):
                    hasher.update(chunk)
            sha = hasher.hexdigest()
            print(f"[*] SHA-256 ({gguf_file.name}): {sha}")

            dest = models_dir / canonical_name
            print(f"[*] Copying final quantized GGUF ({file_mb:.1f} MB) to persistent storage: {dest}...")
            shutil.copy2(gguf_file, dest)
            print(f"[+] Persisted {dest.name} -> {models_dir}")
            if copy_to_local:
                local_dest = local_user_models / canonical_name
                shutil.copy2(gguf_file, local_dest)
                print(f"[+] Copied GGUF to local engine path: {local_dest}")

        print(f"\n[+] Training & GGUF export complete! Models saved in: {models_dir}")
        print("    Ready to test with: tsugi fix")


if __name__ == "__main__":
    main()
