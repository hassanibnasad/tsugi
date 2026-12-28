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
from typing import Any, Dict, List, Optional, Tuple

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
                    r_raw = str(data.get("reply", ""))
                    r_txt = r_raw.lower()
                    false_dirty = (not has_dirty_prompt) and (
                        "uncommitted" in r_txt
                        and "0 " not in r_txt
                        and "no uncommitted" not in r_txt
                        and "clean" not in r_txt
                    )
                    intent_m = re.search(r"USER_INTENT:\s*(.+)$", prompt_text, re.DOTALL)
                    intent_txt = intent_m.group(1).lower() if intent_m else ""
                    clar_qa_txt = prompt_text.split("CLARIFICATION_QA:", 1)[-1].lower() if has_clar_qa else ""
                    is_cancelled = any(k in clar_qa_txt for k in ("never mind", "don't touch", "leave everything", "do not delete", "cancel"))
                    mutating_intent = bool(re.search(
                        r"\b(merge|switch|checkout|delete|remove|rename|commit|stage|unstage|stash|discard|restore|reset|revert|push|rebase|cherry-pick|tag|abort)\b",
                        intent_txt,
                    )) and not is_cancelled
                    past_tense_exec_claim = bool(re.search(
                        r"\b(switched|merged|deleted|removed|renamed|rebased|committed|staged|unstaged|stashed|discarded|restored|reset|reverted|pushed|cherry-picked|tagged|aborted)\b",
                        r_txt,
                    )) and not any(
                        safe_phrase in r_txt
                        for safe_phrase in ("already up to date", "nothing was", "leaving your repository unchanged", "cancelled", "never executed", "not ")
                    )
                    if false_dirty or not r_txt.strip() or (mutating_intent and past_tense_exec_claim):
                        rewards.append(-2.0)
                    else:
                        rewards.append(1.0)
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
        prompt_text = extract_prompt_text(prompt)
        t_kind = _infer_task_type(prompt_text, tt)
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
        prompt_text = extract_prompt_text(prompt)
        t_kind = _infer_task_type(prompt_text, tt)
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
        from eval_bench import is_non_sandbox_plan, verify_plan_in_sandbox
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
                    "CLARIFICATION_QA:" in prompt_text
                    or (
                        not _prompt_has_dirty_tree(prompt_text)
                        and any(
                            kw in str(data.get("question", "")).lower()
                            for kw in ("uncommitted", "local changes", "untracked", "modified", "stash")
                        )
                    )
                ):
                    rewards.append(-2.5)
                    continue
                if pred_act != "PLAN":
                    rewards.append(0.0)
                    continue
                data = data.get("plan") or {}
            if is_non_sandbox_plan(data.get("execution_steps", [])):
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


def train_dpo(
    model,
    tokenizer,
    dpo_dataset,
    output_dir: Path,
    epochs: int = 1,
    beta: float = 0.1,
):
    """Run Direct Preference Optimization (DPO) stage using TRL DPOTrainer with ref_model=None for PEFT/QLoRA."""
    try:
        from trl import DPOConfig, DPOTrainer
    except ImportError:
        print("[!] DPOTrainer not available in current TRL version. Skipping DPO stage.")
        print("    Upgrade with: pip install -U trl")
        return None

    from unsloth import FastLanguageModel

    print(f"\n{'='*60}")
    print(f"[*] STAGE: Direct Preference Optimization (DPO) — {epochs} epoch(s), beta={beta}")
    print(f"{'='*60}\n")

    bf16_available = is_bf16_supported()
    valid_cfg_params, cfg_var_kw = _accepted_params(DPOConfig)
    config_kwargs: Dict[str, Any] = {
        "per_device_train_batch_size": 2,
        "gradient_accumulation_steps": 4,
        "warmup_steps": 10,
        "num_train_epochs": epochs,
        "learning_rate": 5e-6,
        "fp16": not bf16_available,
        "bf16": bf16_available,
        "logging_steps": 5,
        "save_strategy": "epoch",
        "save_total_limit": 2,
        "optim": "adamw_8bit",
        "lr_scheduler_type": "cosine",
        "seed": 3407,
        "output_dir": str(output_dir),
        "report_to": "none",
    }
    if "beta" in valid_cfg_params or cfg_var_kw:
        config_kwargs["beta"] = beta
    if "max_length" in valid_cfg_params or cfg_var_kw:
        config_kwargs["max_length"] = 2048
    if "max_prompt_length" in valid_cfg_params or cfg_var_kw:
        config_kwargs["max_prompt_length"] = 1024

    filtered_cfg_kwargs = (
        config_kwargs
        if cfg_var_kw and len(valid_cfg_params) <= 3
        else {k: v for k, v in config_kwargs.items() if k in valid_cfg_params}
    )
    training_args = DPOConfig(**filtered_cfg_kwargs)

    valid_trainer_params, trainer_var_kw = _accepted_params(DPOTrainer)
    trainer_kwargs: Dict[str, Any] = {
        "model": model,
        "args": training_args,
        "train_dataset": dpo_dataset,
    }
    if "ref_model" in valid_trainer_params or trainer_var_kw:
        trainer_kwargs["ref_model"] = None
    if "beta" in valid_trainer_params and "beta" not in filtered_cfg_kwargs:
        trainer_kwargs["beta"] = beta
    if "max_length" in valid_trainer_params and "max_length" not in filtered_cfg_kwargs:
        trainer_kwargs["max_length"] = 2048
    if "max_prompt_length" in valid_trainer_params and "max_prompt_length" not in filtered_cfg_kwargs:
        trainer_kwargs["max_prompt_length"] = 1024
    if "processing_class" in valid_trainer_params:
        trainer_kwargs["processing_class"] = tokenizer
    else:
        trainer_kwargs["tokenizer"] = tokenizer

    trainer = DPOTrainer(**trainer_kwargs)

    FastLanguageModel.for_training(model)
    if _has_trainer_checkpoints(output_dir):
        print(f"[*] Resuming DPO from existing checkpoint in {output_dir}...")
        trainer.train(resume_from_checkpoint=True)
    else:
        trainer.train()
    print("[+] DPO training complete!")
    return trainer


def _normalize_sft_columns(ds):
    """Align SFT dataset schema to `['messages']` so datasets with/without `id` concatenate cleanly."""
    if hasattr(ds, "column_names") and "messages" in ds.column_names:
        extra_cols = [c for c in ds.column_names if c != "messages"]
        if extra_cols:
            if hasattr(ds, "select_columns"):
                return ds.select_columns(["messages"])
            if hasattr(ds, "remove_columns"):
                return ds.remove_columns(extra_cols)
    return ds


def _validate_message_list(msgs: Any, line_no: int, field_name: str) -> None:
    if not isinstance(msgs, list) or not msgs:
        raise ValueError(f"Line {line_no}: '{field_name}' must be a non-empty list of message dicts")
    for idx, msg in enumerate(msgs):
        if not isinstance(msg, dict) or not isinstance(msg.get("role"), str) or not isinstance(msg.get("content"), str):
            raise ValueError(f"Line {line_no}: '{field_name}[{idx}]' must have string 'role' and 'content'")


def validate_sft_jsonl(path: Path) -> Dict[str, Any]:
    """Validate a ChatML SFT JSONL file (`messages` list of role/content dicts)."""
    if not path.is_file():
        raise FileNotFoundError(f"SFT JSONL file not found: {path}")

    count = 0
    seen_columns = set()
    with path.open("r", encoding="utf-8") as f:
        for line_no, raw in enumerate(f, start=1):
            stripped = raw.strip()
            if not stripped:
                continue
            row = json.loads(stripped)
            if not isinstance(row, dict):
                raise ValueError(f"{path}:{line_no}: row must be a JSON object")
            seen_columns.update(row.keys())
            _validate_message_list(row.get("messages"), line_no, "messages")
            roles = {m["role"] for m in row["messages"]}
            if "user" not in roles or "assistant" not in roles:
                raise ValueError(f"{path}:{line_no}: 'messages' must include both 'user' and 'assistant' roles")
            count += 1

    if count == 0:
        raise ValueError(f"SFT JSONL file is empty: {path}")
    return {"path": str(path), "count": count, "columns": sorted(seen_columns)}


def validate_dpo_jsonl(path: Path) -> Dict[str, Any]:
    """Validate a TRL conversational preference DPO JSONL file (`prompt`/`chosen`/`rejected`)."""
    if not path.is_file():
        raise FileNotFoundError(f"DPO JSONL file not found: {path}")

    count = 0
    with path.open("r", encoding="utf-8") as f:
        for line_no, raw in enumerate(f, start=1):
            stripped = raw.strip()
            if not stripped:
                continue
            row = json.loads(stripped)
            if not isinstance(row, dict):
                raise ValueError(f"{path}:{line_no}: row must be a JSON object")
            _validate_message_list(row.get("prompt"), line_no, "prompt")
            _validate_message_list(row.get("chosen"), line_no, "chosen")
            _validate_message_list(row.get("rejected"), line_no, "rejected")

            chosen_txt = row["chosen"][0]["content"]
            rejected_txt = row["rejected"][0]["content"]
            if not chosen_txt.strip() or chosen_txt == rejected_txt:
                raise ValueError(f"{path}:{line_no}: 'chosen' and 'rejected' must be non-empty and distinct")
            count += 1

    if count == 0:
        raise ValueError(f"DPO JSONL file is empty: {path}")
    return {"path": str(path), "count": count}


def run_dry_run(args: argparse.Namespace, dataset_path: Optional[Path] = None) -> Dict[str, Any]:
    """Validate datasets/schemas, exercise GRPO rewards, and print Colab GPU plan without GPU/Unsloth imports."""
    resolved_base_sft = dataset_path or (Path(__file__).parent / "dataset" / "tsugi_train.jsonl")
    summary: Dict[str, Any] = {
        "mode": args.mode,
        "base_sft": None,
        "extra_sft": [],
        "dpo": None,
        "grpo_rewards": {},
    }

    print(f"\n{'='*60}")
    print(f"[*] tsugi Dry-Run Validation (mode={args.mode})")
    print(f"{'='*60}\n")

    if args.mode in ("sft", "grpo", "all"):
        if resolved_base_sft.is_file():
            base_info = validate_sft_jsonl(resolved_base_sft)
            summary["base_sft"] = base_info
            print(f"[+] Validated base SFT JSONL: {base_info['path']} ({base_info['count']} rows)")
        else:
            summary["base_sft"] = {"path": str(resolved_base_sft), "exists": False, "count": 0}
            print(
                f"[!] Base SFT JSONL not present at {resolved_base_sft} "
                f"(will auto-generate {args.dataset_examples} rows on GPU training run)."
            )

    for extra_raw in getattr(args, "extra_sft_jsonl", []) or []:
        extra_info = validate_sft_jsonl(Path(extra_raw))
        summary["extra_sft"].append(extra_info)
        print(f"[+] Validated extra SFT JSONL: {extra_info['path']} ({extra_info['count']} rows, columns={extra_info['columns']})")

    if summary["extra_sft"] and summary["base_sft"] and summary["base_sft"].get("columns"):
        base_cols = summary["base_sft"]["columns"]
        extra_cols = [e["columns"] for e in summary["extra_sft"]]
        if any(cols != base_cols for cols in extra_cols):
            print(f"[*] SFT schemas differ ({base_cols} vs {extra_cols}); concatenation will normalize all parts to ['messages'].")

    dpo_raw = getattr(args, "dpo_jsonl", None)
    if args.mode == "dpo" and not dpo_raw:
        raise ValueError("--mode dpo requires --dpo-jsonl <path>")
    if dpo_raw:
        dpo_info = validate_dpo_jsonl(Path(dpo_raw))
        summary["dpo"] = dpo_info
        print(f"[+] Validated DPO preference JSONL: {dpo_info['path']} ({dpo_info['count']} rows)")

    # Exercise GRPO reward functions on representative samples
    sample_prompt = (
        "[REPO_STATE]\nHEAD: ATTACHED to feature/auth (abc1234)\n"
        "ONGOING_OP: NONE\nCONFLICTS: NONE\nSTAGED: +0 ~0 -0 R0 | UNSTAGED: ~1 -0 | UNTRACKED: 0\n"
        "USER_INTENT: Pull latest changes with rebase safely"
    )
    good_plan = json.dumps({
        "root_cause": "Local uncommitted changes prevent clean pull --rebase.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {"cmd": "git stash push -u -m \"save\"", "explanation": "Stash changes"},
            {"cmd": "git pull --rebase", "explanation": "Rebase branch"},
            {"cmd": "git stash pop", "explanation": "Restore stash"},
        ],
        "rollback_cmd": "git rebase --abort",
    })
    bad_plan = json.dumps({
        "root_cause": "Force pull",
        "risk_tier": "INVALID_TIER",
        "execution_steps": [{"cmd": "rm -rf . && git pull --rebase", "explanation": "Unsafe"}],
        "rollback_cmd": "git status",
    })
    gt_plan = good_plan

    merge_prompt = (
        "FILE: calc.py\nBASE_ANCESTOR:\n```\nreturn a + b\n```\n"
        "OURS (HEAD):\n```\nreturn int(a) + int(b)\n```\n"
        "THEIRS (incoming):\n```\nreturn a + b  # sum\n```\n"
        "Return strict JSON with `rationale`, `resolved_code`, and `confidence`."
    )
    good_merge = json.dumps({"rationale": "Merged both", "resolved_code": "return int(a) + int(b)  # sum", "confidence": 0.95})
    bad_merge = json.dumps({"rationale": "Conflict", "resolved_code": "<<<<<<< HEAD\na\n=======\nb\n>>>>>>> incoming", "confidence": 0.2})

    r_json = reward_valid_json([good_plan, "{bad"])
    r_schema = reward_schema_conformance([sample_prompt, sample_prompt], [good_plan, "{}"])
    r_tier = reward_risk_tier_enum([sample_prompt, sample_prompt], [good_plan, bad_plan])
    r_tier_acc = reward_risk_tier_accuracy([sample_prompt, sample_prompt], [good_plan, bad_plan], ground_truth=[gt_plan, gt_plan])
    r_safety = reward_git_command_safety([sample_prompt, sample_prompt], [good_plan, bad_plan])
    r_ctx = reward_state_context_alignment([sample_prompt, sample_prompt], [good_plan, bad_plan])
    r_func = reward_functional_action_alignment([sample_prompt, sample_prompt], [good_plan, bad_plan], ground_truth=[gt_plan, gt_plan])
    r_merge = reward_git_command_safety([merge_prompt, merge_prompt], [good_merge, bad_merge], task_type=["merge_synthesis", "merge_synthesis"])

    summary["grpo_rewards"] = {
        "valid_json": r_json,
        "schema_conformance": r_schema,
        "risk_tier_enum": r_tier,
        "risk_tier_accuracy": r_tier_acc,
        "git_command_safety": r_safety,
        "state_context_alignment": r_ctx,
        "functional_action_alignment": r_func,
        "merge_safety": r_merge,
    }
    print(f"[+] Exercised GRPO reward functions cleanly: {summary['grpo_rewards']}")

    extra_flags = " ".join(f"--extra-sft-jsonl {p}" for p in (getattr(args, "extra_sft_jsonl", []) or []))
    extra_part = f" {extra_flags}" if extra_flags else " --extra-sft-jsonl training/dataset/tsugi_oss_sft.jsonl"
    dpo_part = dpo_raw or "training/dataset/tsugi_oss_dpo.jsonl"
    print("\n[*] Colab GPU Execution Plan:")
    print(f"    1. Stage 1 SFT:  python training/train_unsloth.py --mode sft{extra_part} --sft-epochs {args.sft_epochs} --no-export-gguf")
    print(f"    2. Optional DPO: python training/train_unsloth.py --mode dpo --resume-lora /content/drive/MyDrive/tsugi/checkpoints/sft_lora --dpo-jsonl {dpo_part} --dpo-epochs {args.dpo_epochs} --dpo-beta {args.dpo_beta} --no-export-gguf")
    print(f"    3. Stage 2 GRPO: python training/train_unsloth.py --mode grpo --resume-lora /content/drive/MyDrive/tsugi/checkpoints/sft_lora --grpo-steps {args.grpo_steps} --no-export-gguf")
    print("    4. GGUF Export:  python training/train_unsloth.py --mode export --resume-lora /content/drive/MyDrive/tsugi/checkpoints/tsugi_qwen_lora --export-quant both")
    print("    5. Gate Eval:    python training/eval_bench.py --all-tasks --ood-eval --sandbox --gate --gguf-path /content/drive/MyDrive/tsugi/models/tsugi-1.5b-q8_0.gguf")
    print("[+] Dry-run validation PASSED.")
    return summary


def _sha256_file(path: Path) -> str:
    """Compute lowercase hexadecimal SHA-256 digest of a file."""
    hasher = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(4 * 1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def _dequantize_and_merge_model(model, tokenizer, merged_hf_dir: Path) -> Path:
    """Dequantize active 4-bit NF4 base weights in-memory, merge LoRA without FP16 base drift, and save HF weights."""
    import torch
    import torch.nn as nn

    base_model = (
        model.get_base_model()
        if hasattr(model, "get_base_model")
        else getattr(getattr(model, "base_model", model), "model", model)
    )

    dequantized = False
    if hasattr(base_model, "dequantize") and (
        getattr(base_model, "is_loaded_in_4bit", False)
        or getattr(base_model, "quantization_method", None) is not None
        or hasattr(getattr(base_model, "config", None), "quantization_config")
    ):
        try:
            print("[*] Dequantizing active 4-bit NF4 base weights in memory (preventing FP16 merge drift)...")
            base_model.dequantize()
            dequantized = True
        except Exception as exc:
            print(f"[!] base_model.dequantize() raised ({exc}); trying recursive Linear4bit fallback...")

    # Fallback sweep for any remaining bitsandbytes Linear4bit layers
    try:
        import bitsandbytes as bnb  # type: ignore

        target_dtype = torch.float16
        converted_layers = 0

        def _replace_4bit(mod: nn.Module) -> None:
            nonlocal converted_layers
            for child_name, child in list(mod.named_children()):
                if isinstance(child, bnb.nn.Linear4bit):
                    qweight = child.weight
                    deq_w = bnb.functional.dequantize_4bit(
                        qweight.data,
                        qweight.quant_state,
                    ).to(target_dtype)
                    has_bias = child.bias is not None
                    linear = nn.Linear(
                        deq_w.shape[1],
                        deq_w.shape[0],
                        bias=has_bias,
                        dtype=target_dtype,
                        device=deq_w.device,
                    )
                    with torch.no_grad():
                        linear.weight.copy_(deq_w)
                        if has_bias:
                            linear.bias.copy_(child.bias.data.to(target_dtype))
                    setattr(mod, child_name, linear)
                    converted_layers += 1
                else:
                    _replace_4bit(child)

        _replace_4bit(base_model)
        if converted_layers > 0:
            print(f"[*] Dequantized {converted_layers} remaining Linear4bit layer(s) to {target_dtype}.")
            dequantized = True
    except ImportError:
        pass

    for obj in (model, base_model):
        for flag_attr in ("is_loaded_in_4bit", "is_loaded_in_8bit", "is_quantized"):
            if hasattr(obj, flag_attr):
                try:
                    setattr(obj, flag_attr, False)
                except Exception:
                    pass
        cfg = getattr(obj, "config", None)
        if cfg is not None:
            if hasattr(cfg, "quantization_config"):
                try:
                    delattr(cfg, "quantization_config")
                except Exception:
                    cfg.quantization_config = None
            cfg.torch_dtype = torch.float16

    if hasattr(model, "merge_and_unload"):
        print("[*] Merging LoRA adapter weights into dequantized base weights (`merge_and_unload`)...")
        merged_model = model.merge_and_unload()
    else:
        merged_model = model

    try:
        merged_model = merged_model.to(torch.float16)
    except Exception:
        pass

    merged_cfg = getattr(merged_model, "config", None)
    if merged_cfg is not None:
        if hasattr(merged_cfg, "quantization_config"):
            try:
                delattr(merged_cfg, "quantization_config")
            except Exception:
                merged_cfg.quantization_config = None
        merged_cfg.torch_dtype = torch.float16

    merged_hf_dir.mkdir(parents=True, exist_ok=True)
    save_params, _ = _accepted_params(merged_model.save_pretrained)
    save_kwargs: Dict[str, Any] = {"safe_serialization": True}
    if "save_original_format" in save_params:
        save_kwargs["save_original_format"] = False
    print(f"[*] Saving merged HF checkpoint to scratch dir: {merged_hf_dir} (dequantized={dequantized})...")
    merged_model.save_pretrained(str(merged_hf_dir), **save_kwargs)
    tokenizer.save_pretrained(str(merged_hf_dir))

    # Strip any residual quantization_config from written config.json so convert_hf_to_gguf.py accepts it cleanly
    cfg_json = merged_hf_dir / "config.json"
    if cfg_json.is_file():
        try:
            raw_cfg = json.loads(cfg_json.read_text(encoding="utf-8"))
            if "quantization_config" in raw_cfg or raw_cfg.get("torch_dtype") != "float16":
                raw_cfg.pop("quantization_config", None)
                raw_cfg["torch_dtype"] = "float16"
                cfg_json.write_text(json.dumps(raw_cfg, indent=2) + "\n", encoding="utf-8")
        except Exception as exc:
            print(f"[!] Warning: Could not clean merged config.json metadata: {exc}")

    return merged_hf_dir


def _find_or_prepare_llama_cpp(scratch_dir: Path, need_quantize: bool = True):
    """Locate convert_hf_to_gguf.py and llama-quantize (cloning/building CPU llama.cpp on Linux/Colab if missing)."""
    import subprocess

    def _find_existing():
        conv_cands = [
            Path("/content/llama.cpp/convert_hf_to_gguf.py"),
            Path.cwd() / "llama.cpp" / "convert_hf_to_gguf.py",
            Path.home() / ".unsloth" / "llama.cpp" / "convert_hf_to_gguf.py",
            scratch_dir / "llama.cpp" / "convert_hf_to_gguf.py",
        ]
        which_conv = shutil.which("convert_hf_to_gguf.py")
        if which_conv:
            conv_cands.insert(0, Path(which_conv))
        conv = next((p for p in conv_cands if p.is_file()), None)

        quant_cands = [
            Path("/content/llama.cpp/build/bin/llama-quantize"),
            Path("/content/llama.cpp/llama-quantize"),
            Path.cwd() / "llama.cpp" / "build" / "bin" / "llama-quantize",
            Path.cwd() / "llama.cpp" / "llama-quantize",
            Path.home() / ".unsloth" / "llama.cpp" / "llama-quantize",
            Path.home() / ".tsugi" / "bin" / "llama-quantize",
            scratch_dir / "llama.cpp" / "build" / "bin" / "llama-quantize",
        ]
        which_q = shutil.which("llama-quantize")
        if which_q:
            quant_cands.insert(0, Path(which_q))
        quant = next((p for p in quant_cands if p.is_file()), None)
        return conv, quant

    conv, quant = _find_existing()
    if conv is not None and (not need_quantize or quant is not None):
        return conv, quant

    if os.name == "nt":
        return conv, quant

    # On Linux/Colab, reuse /content/llama.cpp when possible so eval_bench.py also finds llama-server
    repo_dir = Path("/content/llama.cpp") if Path("/content").exists() else (scratch_dir / "llama.cpp")
    if not (repo_dir / "convert_hf_to_gguf.py").is_file():
        print(f"[*] Cloning llama.cpp into {repo_dir} for drift-free GGUF conversion...")
        subprocess.run(
            ["git", "clone", "--depth", "1", "https://github.com/ggml-org/llama.cpp.git", str(repo_dir)],
            check=True,
        )

    try:
        import gguf  # type: ignore  # noqa: F401
    except ImportError:
        print("[*] Installing gguf Python package for convert_hf_to_gguf.py...")
        subprocess.run([sys.executable, "-m", "pip", "install", "-q", "gguf"], check=True)

    conv = repo_dir / "convert_hf_to_gguf.py"
    quant = next(
        (p for p in (repo_dir / "build" / "bin" / "llama-quantize", repo_dir / "llama-quantize") if p.is_file()),
        None,
    )
    server = next(
        (p for p in (repo_dir / "build" / "bin" / "llama-server", repo_dir / "llama-server") if p.is_file()),
        None,
    )
    if (need_quantize and quant is None) or server is None:
        print(f"[*] Building llama-quantize and llama-server in {repo_dir}/build (CPU build)...")
        build_dir = repo_dir / "build"
        subprocess.run(
            ["cmake", "-B", str(build_dir), "-S", str(repo_dir), "-DBUILD_SHARED_LIBS=OFF"],
            check=True,
        )
        subprocess.run(
            ["cmake", "--build", str(build_dir), "--target", "llama-quantize", "llama-server", "-j"],
            check=True,
        )
        quant = next(
            (p for p in (build_dir / "bin" / "llama-quantize", repo_dir / "llama-quantize") if p.is_file()),
            None,
        )
    return conv, quant


def _export_dequantized_gguf(
    model,
    tokenizer,
    local_scratch_dir: Path,
    export_quant: str,
) -> List[Tuple[Path, str]]:
    """Export Q8_0 and/or Q4_K_M GGUF files from a dequantized 4-bit merge without FP16 base drift."""
    import subprocess

    merged_hf_dir = local_scratch_dir / "merged_hf"
    _dequantize_and_merge_model(model, tokenizer, merged_hf_dir)

    want_q8 = export_quant in ("q8_0", "both")
    want_q4 = export_quant in ("q4_k_m", "both")

    conv_py, quant_bin = _find_or_prepare_llama_cpp(local_scratch_dir, need_quantize=want_q4 or want_q8)
    outputs: List[Tuple[Path, str]] = []

    if conv_py is not None and (not want_q4 or quant_bin is not None):
        if want_q8 and not want_q4 and quant_bin is None:
            q8_out = local_scratch_dir / "tsugi-1.5b-q8_0.gguf"
            print(f"[*] Converting dequantized merged HF model directly to Q8_0 GGUF: {q8_out}...")
            subprocess.run(
                [sys.executable, str(conv_py), str(merged_hf_dir), "--outfile", str(q8_out), "--outtype", "q8_0"],
                check=True,
            )
            outputs.append((q8_out, "tsugi-1.5b-q8_0.gguf"))
        else:
            f16_gguf = local_scratch_dir / "tsugi-1.5b-f16.gguf"
            print(f"[*] Converting dequantized merged HF model to intermediate F16 GGUF: {f16_gguf}...")
            subprocess.run(
                [sys.executable, str(conv_py), str(merged_hf_dir), "--outfile", str(f16_gguf), "--outtype", "f16"],
                check=True,
            )
            if quant_bin is None:
                raise RuntimeError("llama-quantize binary not found after building llama.cpp")
            if want_q8:
                q8_out = local_scratch_dir / "tsugi-1.5b-q8_0.gguf"
                print(f"[*] Quantizing F16 GGUF -> Q8_0: {q8_out}...")
                subprocess.run([str(quant_bin), str(f16_gguf), str(q8_out), "Q8_0"], check=True)
                outputs.append((q8_out, "tsugi-1.5b-q8_0.gguf"))
            if want_q4:
                q4_out = local_scratch_dir / "tsugi-1.5b-q4_k_m.gguf"
                print(f"[*] Quantizing F16 GGUF -> Q4_K_M: {q4_out}...")
                subprocess.run([str(quant_bin), str(f16_gguf), str(q4_out), "Q4_K_M"], check=True)
                outputs.append((q4_out, "tsugi-1.5b-q4_k_m.gguf"))
            if f16_gguf.exists():
                f16_gguf.unlink()
        return outputs

    # Fallback only if llama.cpp converter cannot run cleanly
    print("[!] Warning: llama.cpp converter unavailable; falling back to Unsloth save_pretrained_gguf.")
    q_method = "q8_0" if (want_q8 and not want_q4) else "q4_k_m"
    local_export_path = local_scratch_dir / f"tsugi-1.5b-{q_method}"
    model.save_pretrained_gguf(str(local_export_path), tokenizer, quantization_method=q_method)
    produced = [
        f for f in local_scratch_dir.rglob("*.gguf")
        if f.is_file() and not f.name.endswith(".F16.gguf") and "f16" not in f.name.lower()
    ]
    if produced:
        produced.sort(key=lambda p: p.stat().st_mtime, reverse=True)
        outputs.append((produced[0], f"tsugi-1.5b-{q_method}.gguf"))
    return outputs


# ─────────────────────────────────────────────────────────────────────────────
# Main Pipeline
# ─────────────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="tsugi SLM Fine-Tuning Pipeline")
    parser.add_argument(
        "--mode",
        choices=["sft", "dpo", "grpo", "all", "export"],
        default="all",
        help="Training mode: 'sft' (supervised), 'dpo' (preference), 'grpo' (reinforcement), 'all' (sft + grpo), or 'export' (GGUF export only)",
    )
    parser.add_argument(
        "--extra-sft-jsonl",
        action="append",
        default=[],
        help="Additional ChatML SFT JSONL file(s) to concatenate with main training dataset (repeatable)",
    )
    parser.add_argument(
        "--dpo-jsonl",
        type=str,
        default=None,
        help="Path to TRL conversational DPO JSONL dataset (required for --mode dpo)",
    )
    parser.add_argument(
        "--dpo-epochs",
        type=int,
        default=1,
        help="Number of training epochs for DPO stage (default: 1)",
    )
    parser.add_argument(
        "--dpo-beta",
        type=float,
        default=0.1,
        help="KL penalty beta for DPO stage (default: 0.1)",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Validate dataset paths/schemas, exercise GRPO rewards, and print Colab GPU plan without GPU imports",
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
        default=1,
        help="Number of full training epochs for SFT stage (default: 1; ~1,425 unpacked steps on 12k rows)",
    )
    parser.add_argument(
        "--grpo-steps",
        type=int,
        default=200,
        help="Maximum training steps for GRPO stage (default: 200; 150-200 avoids late-step hallucinations)",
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
        help="Skip GGUF export after training (recommended for Stage 1 SFT & Stage 2 GRPO Colab cells)",
    )
    parser.add_argument(
        "--export-quant",
        choices=["q8_0", "q4_k_m", "both"],
        default="both",
        help="Quantization format(s) to export from the dequantized merged checkpoint (default: both)",
    )
    args = parser.parse_args()

    if args.dry_run:
        try:
            run_dry_run(args)
        except Exception as exc:
            print(f"[!] Dry-run validation failed: {exc}")
            sys.exit(1)
        return

    if args.mode == "dpo" and not args.dpo_jsonl:
        parser.error("--mode dpo requires --dpo-jsonl <path>")

    # 1. Dependency imports
    try:
        from unsloth import FastLanguageModel
        from unsloth.chat_templates import get_chat_template
        from datasets import concatenate_datasets, load_dataset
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
    dataset = None
    if args.mode in ["sft", "grpo", "all"]:
        dataset_path = Path(__file__).parent / "dataset" / "tsugi_train.jsonl"
        if not dataset_path.exists():
            print(f"[*] Dataset not found at {dataset_path}. Generating {args.dataset_examples} examples...")
            from synthetic_generator import build_chatml_dataset
            build_chatml_dataset(dataset_path, total_examples=args.dataset_examples)

        print(f"[*] Loading dataset from {dataset_path}...")
        dataset = load_dataset("json", data_files=str(dataset_path), split="train")

        if args.mode in ["sft", "all"] and args.extra_sft_jsonl:
            extra_parts = []
            for extra_raw in args.extra_sft_jsonl:
                extra_path = Path(extra_raw)
                validate_sft_jsonl(extra_path)
                print(f"[*] Loading extra SFT dataset from {extra_path}...")
                extra_parts.append(load_dataset("json", data_files=str(extra_path), split="train"))
            normalized_parts = [_normalize_sft_columns(part) for part in [dataset, *extra_parts]]
            dataset = concatenate_datasets(normalized_parts).shuffle(seed=3407)
            print(f"[+] Combined SFT dataset size after schema alignment, concatenation & shuffle: {len(dataset)} rows")

    dpo_dataset = None
    if args.mode == "dpo":
        dpo_path = Path(args.dpo_jsonl)
        validate_dpo_jsonl(dpo_path)
        print(f"[*] Loading DPO preference dataset from {dpo_path}...")
        dpo_dataset = load_dataset("json", data_files=str(dpo_path), split="train")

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

    if args.mode == "dpo":
        dpo_output = checkpoints_dir / "dpo"
        train_dpo(
            model,
            tokenizer,
            dpo_dataset,
            dpo_output,
            epochs=args.dpo_epochs,
            beta=args.dpo_beta,
        )
        dpo_lora_path = checkpoints_dir / "dpo_lora"
        print(f"[*] Saving standalone DPO LoRA adapter to {dpo_lora_path}...")
        model.save_pretrained(str(dpo_lora_path))
        tokenizer.save_pretrained(str(dpo_lora_path))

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

    # 7. GGUF Export (dequantized 4-bit merge -> Q8_0 / Q4_K_M via llama.cpp)
    if args.export_gguf:
        print(f"\n{'='*60}")
        print(f"[*] Exporting dequantized merged model to GGUF ({args.export_quant})...")
        print(f"{'='*60}\n")

        # Export to fast local scratch disk first to avoid Google Drive FUSE I/O bottleneck & quota errors
        if Path("/content").exists():
            local_scratch_dir = Path("/content/tsugi_gguf_export")
        else:
            local_scratch_dir = Path(tempfile.gettempdir()) / "tsugi_gguf_export"

        if local_scratch_dir.exists():
            shutil.rmtree(local_scratch_dir, ignore_errors=True)
        local_scratch_dir.mkdir(parents=True, exist_ok=True)

        exported_ggufs = _export_dequantized_gguf(
            model=model,
            tokenizer=tokenizer,
            local_scratch_dir=local_scratch_dir,
            export_quant=args.export_quant,
        )

        if not exported_ggufs:
            print(f"[!] Warning: No .gguf files produced in {local_scratch_dir}")
        else:
            models_dir.mkdir(parents=True, exist_ok=True)
            local_user_models = Path.home() / ".tsugi" / "models"
            local_user_models.mkdir(parents=True, exist_ok=True)
            copy_to_local = local_user_models.resolve() != models_dir.resolve()

            for gguf_file, canonical_name in exported_ggufs:
                file_mb = gguf_file.stat().st_size / (1024 * 1024)
                sha = _sha256_file(gguf_file)
                print(f"[*] SHA-256 ({canonical_name}): {sha}")

                dest = models_dir / canonical_name
                print(f"[*] Copying quantized GGUF ({file_mb:.1f} MB) to persistent storage: {dest}...")
                shutil.copy2(gguf_file, dest)
                print(f"[+] Persisted {dest.name} -> {models_dir}")
                if copy_to_local:
                    local_dest = local_user_models / canonical_name
                    shutil.copy2(gguf_file, local_dest)
                    print(f"[+] Copied GGUF to local engine path: {local_dest}")

        # Clean up large intermediate HF shards while keeping final persisted copies intact
        shutil.rmtree(local_scratch_dir, ignore_errors=True)

        print(f"\n[+] Training & GGUF export complete! Models saved in: {models_dir}")
        print("    Ready to test with: tsugi fix")


if __name__ == "__main__":
    main()
