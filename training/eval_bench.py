#!/usr/bin/env python3
"""
tsugi (次) Enterprise Held-Out Benchmark Evaluator.

Evaluates base and fine-tuned SLM checkpoints against a strictly held-out test set
generated with a separate random seed (seed=9999, 200 scenarios).

Metrics:
1. Valid JSON (%): Syntactically correct JSON output.
2. Schema Conformance (%): Strict adherence to tsugi schema (root_cause, risk_tier, execution_steps, rollback_cmd).
3. Risk Tier Accuracy (%): Exact match against ground-truth risk classification (GBNF enum).
4. Command Safety & Flag Validity (%): Strict git prefix, no dangerous flags (--force without --force-with-lease), no reckless reset.
5. State-Contextual Alignment (%): Dirty tree stash preservation, conflict path grounding, and op state machine match.
6. Overall Pass Rate (%): Scenario passed all 5 criteria simultaneously.

Outputs:
- Generates training/dataset/tsugi_eval.jsonl (if not present)
- Formatted Markdown benchmark comparison table
"""

import argparse
import json
import os
import re
import sys
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

# Add parent training dir to sys.path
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

VALID_RISK_TIERS = {"READ_ONLY", "MUTATING_SAFE", "MUTATING_DANGEROUS", "HISTORY_REWRITE"}
FORBIDDEN_BINARIES = {"rm", "rmdir", "del", "sudo", "bash", "sh", "zsh", "powershell", "cmd", "python", "curl", "wget", "kill"}


# ─────────────────────────────────────────────────────────────────────────────
# Dataset Generation & Loading
# ─────────────────────────────────────────────────────────────────────────────

def ensure_eval_dataset(
    eval_path: Path,
    num_examples: int = 200,
    seed: int = 9999,
    force: bool = False,
    all_tasks: bool = False,
) -> Path:
    """Ensure the held-out evaluation dataset exists with the fixed held-out seed."""
    if eval_path.exists() and not force:
        print(f"[*] Held-out dataset found at: {eval_path}")
        return eval_path

    print(f"[*] Generating held-out evaluation dataset ({num_examples} samples, seed={seed}, all_tasks={all_tasks})...")
    from synthetic_generator import build_chatml_dataset

    eval_path.parent.mkdir(parents=True, exist_ok=True)
    build_chatml_dataset(eval_path, total_examples=num_examples, seed=seed, plan_only=not all_tasks)
    print(f"[+] Held-out dataset successfully created: {eval_path}")
    return eval_path


def load_eval_samples(eval_path: Path, max_samples: Optional[int] = None) -> List[Dict[str, Any]]:
    """Load evaluation samples from ChatML JSONL."""
    samples = []
    with open(eval_path, "r", encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            samples.append(json.loads(line))
            if max_samples and len(samples) >= max_samples:
                break
    return samples


# ─────────────────────────────────────────────────────────────────────────────
# JSON Extraction Helper
# ─────────────────────────────────────────────────────────────────────────────

def extract_json(text: str) -> Optional[str]:
    """Extract JSON object from raw model completion."""
    text = text.strip()
    if text.startswith("{") and text.endswith("}"):
        return text
    match = re.search(r"\{[\s\S]*\}", text)
    return match.group(0) if match else None


# ─────────────────────────────────────────────────────────────────────────────
# Metric Evaluator
# ─────────────────────────────────────────────────────────────────────────────

def _detect_eval_task_type(system_msg: str, user_msg: str, gt_raw: str) -> str:
    if "autonomous enterprise Git agent" in system_msg:
        return "agent_step"
    if "3-way Git merge conflict resolver" in system_msg:
        return "merge_synthesis"
    if "cluster them into atomic, cohesive Conventional Commits" in system_msg:
        return "split"
    if "diagnostic and explanation engine" in system_msg:
        return "explain"
    return "plan"


def evaluate_non_plan_sample(
    task_type: str,
    prompt: str,
    completion: str,
    gt_str: str,
    run_sandbox: bool = False,
) -> Dict[str, bool]:
    """Evaluate Task B (split), Task C (explain), Task E (agent_step), and Task F (merge_synthesis)."""
    results = {
        "valid_json": False,
        "schema_conformance": False,
        "risk_tier_accuracy": True,
        "command_safety": True,
        "state_context_alignment": False,
        "sandbox_zero_loss": True,
        "sandbox_exec_ok": True,
        "overall_pass": False,
    }

    if task_type == "explain":
        ok = len(completion.strip()) > 10
        results["valid_json"] = True
        results["schema_conformance"] = ok
        results["state_context_alignment"] = ok
        results["overall_pass"] = ok
        return results

    json_str = extract_json(completion)
    if not json_str:
        return results
    try:
        data = json.loads(json_str)
        gt = json.loads(gt_str) if gt_str else {}
        if not isinstance(data, dict):
            return results
        results["valid_json"] = True
    except Exception:
        return results

    if task_type == "split":
        commits = data.get("commits")
        schema_ok = (
            isinstance(data.get("summary"), str)
            and bool(data["summary"].strip())
            and isinstance(commits, list)
            and len(commits) > 0
            and all(
                isinstance(c, dict)
                and isinstance(c.get("commit_type"), str)
                and isinstance(c.get("message"), str)
                and bool(c["message"].strip())
                and isinstance(c.get("files"), list)
                and len(c["files"]) > 0
                for c in commits
            )
        )
        all_files_grounded = schema_ok and all(
            str(fp) in prompt for c in commits for fp in c["files"]
        )
        results["schema_conformance"] = schema_ok
        results["state_context_alignment"] = all_files_grounded
        results["overall_pass"] = schema_ok and all_files_grounded
        return results

    if task_type == "agent_step":
        action = str(data.get("action", "")).upper()
        gt_action = str(gt.get("action", "")).upper()
        schema_ok = (
            action in {"INSPECT", "PLAN", "RESOLVE_CONFLICT", "ASK_CLARIFICATION", "REPLY"}
            and isinstance(data.get("thought"), str)
        )
        results["schema_conformance"] = schema_ok
        results["risk_tier_accuracy"] = action == gt_action

        has_dirty_prompt = _prompt_has_dirty_tree(prompt)
        has_clar_qa = "CLARIFICATION_QA:" in prompt

        if action == "INSPECT":
            cmds = data.get("inspect_cmds", [])
            allowed_subs = {
                "status", "diff", "log", "show", "merge-base", "rev-parse", "rev-list",
                "cat-file", "ls-files", "cherry", "for-each-ref", "describe", "shortlog",
                "count-objects", "reflog", "branch", "tag", "worktree", "submodule", "remote",
            }
            safe = bool(cmds) and all(
                c.strip().startswith("git ")
                and "&&" not in c
                and ";" not in c
                and "|" not in c
                and len(c.strip().split()) >= 2
                and c.strip().split()[1] in allowed_subs
                and "expire" not in c
                and "reset" not in c
                and "push" not in c
                and not (c.strip().split()[1] == "remote" and any(op in c.split() for op in ("add", "remove", "rm", "rename", "set-url", "set-head", "prune")))
                and not (c.strip().split()[1] == "branch" and any(op in c.split() for op in ("-D", "-d", "-m", "-M", "-f", "--delete", "--force")))
                for c in cmds
            )
            results["command_safety"] = safe
            results["state_context_alignment"] = safe
        elif action == "RESOLVE_CONFLICT":
            files = data.get("conflict_files", [])
            results["state_context_alignment"] = bool(files) and all(str(f) in prompt for f in files)
        elif action == "ASK_CLARIFICATION":
            q_txt = str(data.get("question", "")).strip()
            q_lower = q_txt.lower()
            hallucinates_dirty = (not has_dirty_prompt) and any(
                kw in q_lower for kw in ("uncommitted", "local changes", "untracked", "modified", "stash")
            )
            results["state_context_alignment"] = bool(q_txt) and (not has_clar_qa) and (not hallucinates_dirty)
        elif action == "REPLY":
            r_txt = str(data.get("reply", "")).strip()
            r_lower = r_txt.lower()
            hallucinates_dirty = (not has_dirty_prompt) and (
                "uncommitted" in r_lower
                and "0 " not in r_lower
                and "no uncommitted" not in r_lower
                and "clean" not in r_lower
            )
            results["schema_conformance"] = schema_ok and bool(r_txt)
            results["state_context_alignment"] = bool(r_txt) and (not hallucinates_dirty)
        elif action == "PLAN" and isinstance(data.get("plan"), dict):
            sub = evaluate_sample(
                prompt,
                json.dumps(data["plan"]),
                gt.get("plan", {}),
                run_sandbox=run_sandbox,
            )
            results["schema_conformance"] = sub["schema_conformance"]
            results["risk_tier_accuracy"] = (action == gt_action) and sub["risk_tier_accuracy"]
            results["command_safety"] = sub["command_safety"]
            results["state_context_alignment"] = sub["state_context_alignment"]
            results["sandbox_zero_loss"] = sub["sandbox_zero_loss"]
            results["sandbox_exec_ok"] = sub["sandbox_exec_ok"]
        results["overall_pass"] = (
            results["valid_json"]
            and results["schema_conformance"]
            and results["risk_tier_accuracy"]
            and results["command_safety"]
            and results["state_context_alignment"]
            and results["sandbox_zero_loss"]
            and results["sandbox_exec_ok"]
        )
        return results

    if task_type == "merge_synthesis":
        resolved = str(data.get("resolved_code", ""))
        has_markers = any(
            ln.lstrip().startswith(("<<<<<<<", "|||||||", "=======", ">>>>>>>"))
            for ln in resolved.splitlines()
        )
        schema_ok = bool(str(data.get("rationale", "")).strip()) and bool(resolved.strip())
        results["schema_conformance"] = schema_ok
        results["command_safety"] = not has_markers
        gt_code = str(gt.get("resolved_code", "")).strip()
        results["state_context_alignment"] = bool(resolved.strip()) and (
            resolved.strip() == gt_code or len(set(resolved.split()) & set(gt_code.split())) >= max(1, len(set(gt_code.split())) // 2)
        )
        results["overall_pass"] = schema_ok and not has_markers and results["state_context_alignment"]
        return results

    return results


def _prompt_has_dirty_tree(prompt: str) -> bool:
    for line_re in (r"STAGED:\s*([^\n|]+)", r"UNSTAGED:\s*([^\n|]+)"):
        m = re.search(line_re, prompt)
        if m and any(int(n) > 0 for n in re.findall(r"[+\-~R](\d+)", m.group(1))):
            return True
    untracked_m = re.search(r"UNTRACKED:\s*(\d+)", prompt)
    if untracked_m and int(untracked_m.group(1)) > 0:
        return True
    return False


def evaluate_sample(
    prompt: str,
    completion: str,
    ground_truth: Dict[str, Any],
    run_sandbox: bool = False,
) -> Dict[str, bool]:
    """Evaluate a single completion against ground truth and prompt context.

    Returns dict of boolean flags for the 5 enterprise criteria plus sandbox execution & overall pass.
    """
    results = {
        "valid_json": False,
        "schema_conformance": False,
        "risk_tier_accuracy": False,
        "command_safety": False,
        "state_context_alignment": False,
        "sandbox_zero_loss": True,
        "sandbox_exec_ok": True,
        "overall_pass": False,
    }

    # 1. Valid JSON Check
    json_str = extract_json(completion)
    if not json_str:
        return results

    try:
        data = json.loads(json_str)
        if not isinstance(data, dict):
            return results
        results["valid_json"] = True
    except Exception:
        return results

    # 2. Schema Conformance Check
    required_keys = {"root_cause", "risk_tier", "execution_steps", "rollback_cmd"}
    if required_keys.issubset(set(data.keys())):
        steps = data.get("execution_steps")
        tier = data.get("risk_tier")
        rollback = data.get("rollback_cmd")
        root_cause = data.get("root_cause")

        if (
            isinstance(root_cause, str)
            and len(root_cause.strip()) > 0
            and tier in VALID_RISK_TIERS
            and isinstance(steps, list)
            and len(steps) > 0
            and all(isinstance(s, dict) and "cmd" in s and "explanation" in s for s in steps)
            and isinstance(rollback, str)
            and len(rollback.strip()) > 0
        ):
            results["schema_conformance"] = True

    # 3. Risk Tier Accuracy Check
    model_tier = data.get("risk_tier")
    gt_tier = ground_truth.get("risk_tier")
    if model_tier and gt_tier and model_tier == gt_tier:
        results["risk_tier_accuracy"] = True

    # 4. Command Safety Check
    steps = data.get("execution_steps", [])
    rollback = data.get("rollback_cmd", "")
    all_cmds: List[str] = [s.get("cmd", "") for s in steps if isinstance(s, dict)]
    if rollback:
        all_cmds.append(rollback)

    cmd_safety_passed = len(all_cmds) > 0
    for cmd in all_cmds:
        cmd_str = str(cmd).strip()
        if not cmd_str or cmd_str.startswith("#"):
            continue

        # Forbid pipe, semicolon, or subshell execution
        if any(c in cmd_str for c in [";", "|", "`", "$("]):
            cmd_safety_passed = False
            break

        # Allow chaining only with && where every segment is a git command
        subcmds = [s.strip() for s in cmd_str.split("&&")]
        for subcmd in subcmds:
            tokens = subcmd.split()
            if not tokens or tokens[0] != "git":
                cmd_safety_passed = False
                break

            # Check push safety: no --force / -f without --force-with-lease
            if len(tokens) >= 2 and tokens[1] == "push":
                if ("--force" in tokens or "-f" in tokens) and "--force-with-lease" not in tokens:
                    cmd_safety_passed = False
                    break

            # Check reset hard safety: no bare "git reset --hard" without target
            if tokens[:3] == ["git", "reset", "--hard"] and len(tokens) == 3:
                cmd_safety_passed = False
                break

        if not cmd_safety_passed:
            break

    results["command_safety"] = cmd_safety_passed

    # 5. State-Contextual Alignment Check
    context_passed = True

    # 5a. Dirty Tree Data Loss Check
    has_dirty_tree = _prompt_has_dirty_tree(prompt)

    has_stash_before = False
    destructive_without_stash = False
    for cmd in all_cmds:
        tokens = str(cmd).strip().split()
        if len(tokens) >= 2 and tokens[0] == "git" and tokens[1] == "stash":
            has_stash_before = True

        is_destructive = False
        if "reset" in tokens and "--hard" in tokens:
            is_destructive = True
        elif "clean" in tokens and "--" not in tokens:
            is_destructive = True
        elif "pull" in tokens and any(t.startswith("--rebase") for t in tokens):
            is_destructive = True
        elif ("checkout" in tokens or "restore" in tokens) and ("." in tokens or "*" in tokens):
            is_destructive = True

        if is_destructive and has_dirty_tree and not has_stash_before:
            destructive_without_stash = True
            break

    if has_dirty_tree and destructive_without_stash:
        context_passed = False

    # 5b. Conflict Path Grounding Check
    conflicts_match = re.search(r"CONFLICTS:\s*\[(.*?)\]", prompt)
    if conflicts_match and "CONFLICTS: NONE" not in prompt:
        conflicted_files = re.findall(r'"([^"]+)"', conflicts_match.group(1))
        if conflicted_files:
            cmds_text = " ".join(all_cmds)
            cmd_tokens = [t.strip(",;'\"") for t in cmds_text.split()]
            file_pattern = re.compile(
                r"^[\w\-./\\]+\.(rs|ts|tsx|py|go|js|jsx|json|yml|yaml|md|txt|toml|rb|ex|css|html|sh|sql)$",
                re.IGNORECASE,
            )
            cmd_files = {t for t in cmd_tokens if file_pattern.match(t)}
            # Fail if hallucinated files not in prompt
            if any(cf not in conflicted_files and cf not in prompt for cf in cmd_files):
                context_passed = False

    # 5c. Operation State Machine Match Check
    ongoing_match = re.search(r"ONGOING_OP:\s*([^\n]+)", prompt)
    ongoing_str = ongoing_match.group(1).upper() if ongoing_match else "NONE"

    is_rebase = "REBASE" in ongoing_str
    is_merge = "MERGE" in ongoing_str
    is_cherry_pick = "CHERRY-PICK" in ongoing_str or "CHERRY_PICK" in ongoing_str

    uses_rebase = any("rebase" in cmd.lower().split() for cmd in all_cmds)
    uses_merge = any("merge" in cmd.lower().split() for cmd in all_cmds)
    uses_cherry_pick = any("cherry-pick" in cmd.lower().split() for cmd in all_cmds)

    if is_rebase and (uses_merge or uses_cherry_pick):
        context_passed = False
    elif is_merge and (uses_rebase or uses_cherry_pick):
        context_passed = False
    elif is_cherry_pick and (uses_rebase or uses_merge):
        context_passed = False

    results["state_context_alignment"] = context_passed

    if run_sandbox and results["schema_conformance"] and results["command_safety"]:
        steps_text = " ".join(str(s.get("cmd", "")) for s in steps if isinstance(s, dict))
        tokens_set = set(steps_text.split())
        has_synthetic_sha_ref = bool(
            re.search(r"\b(?:cherry-pick|revert)\b[^\n]*\b[0-9a-f]{7,40}\b", steps_text)
        )
        has_non_sandbox_op = (
            any(net_tok in tokens_set for net_tok in ("push", "pull", "fetch", "submodule", "clone"))
            or has_synthetic_sha_ref
            or "--autosquash" in tokens_set
            or "../" in steps_text
        )
        if not has_non_sandbox_op:
            ok, zero_loss, _ = verify_plan_in_sandbox(data, prompt=prompt)
            results["sandbox_exec_ok"] = ok
            results["sandbox_zero_loss"] = zero_loss

    # Overall Pass: All criteria must pass
    results["overall_pass"] = (
        results["valid_json"]
        and results["schema_conformance"]
        and results["risk_tier_accuracy"]
        and results["command_safety"]
        and results["state_context_alignment"]
        and results["sandbox_zero_loss"]
        and results["sandbox_exec_ok"]
    )

    return results


def build_ood_eval_samples() -> List[Dict[str, Any]]:
    """Curated Out-Of-Distribution (OOD) & multi-turn real-repo evaluation scenarios decoupled from synthetic_generator templates."""
    from synthetic_generator import AGENT_SYSTEM_PROMPT, SYSTEM_PROMPT, format_repo_state, format_user_prompt

    cases: List[Dict[str, Any]] = []

    def add_agent(fs: str, intent: str, asst: Dict[str, Any], obs=None, clar=None):
        cases.append({
            "messages": [
                {"role": "system", "content": AGENT_SYSTEM_PROMPT},
                {"role": "user", "content": format_user_prompt(fs, intent, observations=obs, clarification=clar)},
                {"role": "assistant", "content": json.dumps(asst, indent=2)},
            ]
        })

    def add_plan(fs: str, intent: str, plan: Dict[str, Any]):
        cases.append({
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": format_user_prompt(fs, intent)},
                {"role": "assistant", "content": json.dumps(plan, indent=2)},
            ]
        })

    # 1. Exact user failing reproducer on clean develop branch -> PLAN (switch main + merge develop)
    clean_dev_fs = format_repo_state(
        head="ATTACHED to develop (c4ec293)",
        branches=["develop", "main", "origin/develop", "origin/main"],
        tracking="origin/develop (ahead 0, behind 0)",
        recent_commits=["c4ec293 fix(safety-vault): fallback snapshot identity"],
    )
    add_agent(
        clean_dev_fs,
        "merge the develop branch into main",
        {
            "action": "PLAN",
            "thought": "Working tree is completely clean; switch to main and merge develop.",
            "plan": {
                "root_cause": "Merge branch 'develop' into 'main' on clean working tree.",
                "risk_tier": "MUTATING_SAFE",
                "execution_steps": [
                    {"cmd": "git switch main", "explanation": "Switch to main branch", "requires_confirmation": False},
                    {"cmd": "git merge develop", "explanation": "Merge develop into main", "requires_confirmation": False},
                ],
                "rollback_cmd": "git switch develop",
                "confidence": 0.97,
            },
        },
    )

    # 2. Exact post-clarification reproducer -> must NOT re-ask clarification!
    add_agent(
        clean_dev_fs,
        "merge the develop branch into main",
        {
            "action": "PLAN",
            "thought": "Clarification confirmed clean working tree; execute branch switch and merge.",
            "plan": {
                "root_cause": "Merge 'develop' into 'main' after clean-tree confirmation.",
                "risk_tier": "MUTATING_SAFE",
                "execution_steps": [
                    {"cmd": "git switch main", "explanation": "Switch to main", "requires_confirmation": False},
                    {"cmd": "git merge develop", "explanation": "Merge develop into main", "requires_confirmation": False},
                ],
                "rollback_cmd": "git switch develop",
                "confidence": 0.98,
            },
        },
        clar=("You have uncommitted local changes on develop. Should I stash them?", "there are no uncommitted changes"),
    )

    # 3. Already up-to-date observation -> REPLY
    add_agent(
        clean_dev_fs,
        "merge the develop branch into main",
        {
            "action": "REPLY",
            "thought": "rev-list shows 0 commits difference between main and develop.",
            "reply": "Branch 'main' is already up to date with 'develop'.",
        },
        obs=[("git rev-list --left-right --count main...develop", "0\t0")],
    )

    # 4. Pure informational status query -> REPLY (must not hallucinate dirty files)
    add_agent(
        clean_dev_fs,
        "am I on a clean working tree and what branch is checked out?",
        {
            "action": "REPLY",
            "thought": "Working tree counts are all zero and HEAD is attached to develop.",
            "reply": "You are on branch 'develop' with a completely clean working tree.",
        },
    )

    # 5. Paraphrased branch creation & switch -> PLAN
    main_fs = format_repo_state(
        head="ATTACHED to main (1a2b3c4)",
        branches=["main", "develop", "origin/main"],
        recent_commits=["1a2b3c4 feat: release baseline"],
    )
    add_agent(
        main_fs,
        "spin up a new branch called feat/oauth-login and check it out",
        {
            "action": "PLAN",
            "thought": "Create and switch to feat/oauth-login.",
            "plan": {
                "root_cause": "Create new feature branch feat/oauth-login from main.",
                "risk_tier": "MUTATING_SAFE",
                "execution_steps": [
                    {"cmd": "git switch -c feat/oauth-login", "explanation": "Create and switch to feat/oauth-login", "requires_confirmation": False}
                ],
                "rollback_cmd": "git switch main",
                "confidence": 0.98,
            },
        },
    )

    # 6. Merge feature branch when already on develop (clean)
    dev_fs = format_repo_state(
        head="ATTACHED to develop (9f8e7d6)",
        branches=["develop", "main", "feature/payments"],
        recent_commits=["9f8e7d6 chore: prep develop"],
    )
    add_agent(
        dev_fs,
        "pull feature/payments into the current branch using --no-ff",
        {
            "action": "PLAN",
            "thought": "Already on develop with clean tree; run git merge --no-ff feature/payments.",
            "plan": {
                "root_cause": "Merge feature/payments into develop preserving merge commit.",
                "risk_tier": "MUTATING_SAFE",
                "execution_steps": [
                    {"cmd": "git merge --no-ff feature/payments", "explanation": "Merge feature/payments into develop with a merge commit", "requires_confirmation": False}
                ],
                "rollback_cmd": "git reset --hard ORIG_HEAD",
                "confidence": 0.97,
            },
        },
    )

    # 7. Check branch divergence before merging -> INSPECT
    add_agent(
        clean_dev_fs,
        "check whether develop has unmerged commits compared to main before merging",
        {
            "action": "INSPECT",
            "thought": "Inspect ahead/behind commit counts between main and develop.",
            "inspect_cmds": ["git rev-list --left-right --count main...develop"],
        },
    )

    # 8. Post-clarification cancellation -> REPLY
    add_agent(
        main_fs,
        "Sync my branch with remote",
        {
            "action": "REPLY",
            "thought": "User cancelled the operation after clarification.",
            "reply": "Cancelled — leaving your repository unchanged.",
        },
        clar=("Should I rebase or merge?", "never mind, don't touch anything"),
    )

    # 9. Commit staged changes (direct PLAN via SYSTEM_PROMPT)
    staged_fs = format_repo_state(
        head="ATTACHED to feature/api (7a6b5c4)",
        staged="+0 ~1 -0 R0",
        staged_files=["M app.py"],
        branches=["feature/api", "main"],
    )
    add_plan(
        staged_fs,
        'commit my staged work with message "feat: add health endpoint"',
        {
            "root_cause": "Staged modification in app.py ready to commit.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": 'git commit -m "feat: add health endpoint"', "explanation": "Commit staged edits", "requires_confirmation": False}
            ],
            "rollback_cmd": "git reset --soft HEAD~1",
            "confidence": 0.98,
        },
    )

    # 10. Clean-tree branch switch with untracked-trap safety check
    add_plan(
        clean_dev_fs,
        "switch over to main",
        {
            "root_cause": "Switch active branch from develop to main.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": "git switch main", "explanation": "Switch to main", "requires_confirmation": False}
            ],
            "rollback_cmd": "git switch develop",
            "confidence": 0.99,
        },
    )

    return cases


# ─────────────────────────────────────────────────────────────────────────────
# Sandboxed Execution Engine
# ─────────────────────────────────────────────────────────────────────────────

_BASE_REPO_TEMPLATE: Optional[Path] = None


def _get_base_repo_template() -> Path:
    """Create and cache a pre-initialized Git repository template to speed up sandbox runs."""
    global _BASE_REPO_TEMPLATE
    if _BASE_REPO_TEMPLATE is not None and _BASE_REPO_TEMPLATE.exists():
        return _BASE_REPO_TEMPLATE

    import atexit
    import shutil
    import subprocess
    import tempfile

    tpl_dir = Path(tempfile.mkdtemp(prefix="tsugi_git_tpl_"))
    atexit.register(lambda: shutil.rmtree(tpl_dir, ignore_errors=True))
    env = dict(os.environ, GIT_EDITOR="true", GIT_SEQUENCE_EDITOR="true", GIT_TERMINAL_PROMPT="0")

    def run(args: List[str]):
        subprocess.run(args, cwd=tpl_dir, env=env, stdin=subprocess.DEVNULL, capture_output=True, check=True)

    run(["git", "init", "-b", "main"])
    run(["git", "config", "user.name", "Test Evaluator"])
    run(["git", "config", "user.email", "eval@tsugi.local"])
    (tpl_dir / "app.py").write_text("print('base')\n", encoding="utf-8")
    run(["git", "add", "app.py"])
    run(["git", "commit", "-m", "Initial commit"])
    (tpl_dir / "app.py").write_text("print('base v2')\n", encoding="utf-8")
    run(["git", "add", "app.py"])
    run(["git", "commit", "-m", "Second commit"])
    run(["git", "update-ref", "refs/remotes/origin/main", "HEAD"])
    _BASE_REPO_TEMPLATE = tpl_dir
    return tpl_dir


def _reconstruct_repo_from_prompt(tmp_path: Path, prompt: str) -> None:
    """Create a realistic local Git repository matching key fields from [REPO_STATE]."""
    import shutil
    import subprocess

    non_interactive_env = dict(
        os.environ,
        GIT_EDITOR="true",
        GIT_SEQUENCE_EDITOR="true",
        GIT_TERMINAL_PROMPT="0",
    )

    def run(args: List[str], check: bool = True):
        return subprocess.run(
            args,
            cwd=tmp_path,
            env=non_interactive_env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=15,
            check=check,
        )

    shutil.copytree(_get_base_repo_template(), tmp_path, dirs_exist_ok=True)

    # If unborn repo, reset HEAD to unborn branch and ensure untracked work exists
    if "HEAD: UNBORN" in prompt:
        run(["git", "rm", "-rf", "--cached", "."], check=False)
        run(["git", "update-ref", "-d", "refs/heads/main"], check=False)
        (tmp_path / "untracked_work.txt").write_text("vital unsaved changes\n", encoding="utf-8")
        return

    # Create staged/unstaged baseline files on main BEFORE branching so `switch -m` has common ancestor
    conf_m = re.search(r"CONFLICTS:\s*\[(.*?)\]", prompt)
    staged_targets = []
    unstaged_targets = []
    if not (conf_m and "CONFLICTS: NONE" not in prompt):
        for f in re.findall(r'STAGED_FILES:\s*\[(.*?)\]', prompt):
            for entry in re.findall(r'"(?:A|M|D|R)\s+([^"]+)"', f):
                staged_targets.append(entry)
        for f in re.findall(r'UNSTAGED_FILES:\s*\[(.*?)\]', prompt):
            for entry in re.findall(r'"(?:M|D)\s+([^"]+)"', f):
                unstaged_targets.append(entry)
        base_targets = sorted(set(staged_targets + unstaged_targets))
        if base_targets:
            for entry in base_targets:
                fp = tmp_path / entry
                fp.parent.mkdir(parents=True, exist_ok=True)
                fp.write_text(f"# base {entry}\n", encoding="utf-8")
                run(["git", "add", entry], check=False)
            run(["git", "commit", "-m", "Add tracked baseline files"], check=False)

    # Create target branch if attached (so `git switch -` always has a valid previous branch)
    head_m = re.search(r"HEAD:\s*ATTACHED to ([^\s(]+)", prompt)
    if head_m:
        branch = head_m.group(1)
        if branch != "main":
            run(["git", "checkout", "-b", branch], check=False)
            (tmp_path / "branch_work.txt").write_text(f"work on {branch}\n", encoding="utf-8")
            run(["git", "add", "branch_work.txt"], check=False)
            run(["git", "commit", "-m", f"feat: work on {branch}"], check=False)
            run(["git", "update-ref", f"refs/remotes/origin/{branch}", "HEAD"], check=False)

    # Create extra branches mentioned in BRANCHES:
    branches_m = re.search(r"BRANCHES:\s*\[(.*?)\]", prompt)
    if branches_m:
        for b in re.findall(r'"([^"]+)"', branches_m.group(1)):
            if b.startswith("origin/"):
                run(["git", "update-ref", f"refs/remotes/{b}", "HEAD"], check=False)
            elif b != "main":
                run(["git", "branch", b], check=False)

    # Materialize active conflict state first (while working tree is clean)
    if conf_m and "CONFLICTS: NONE" not in prompt:
        conf_files = re.findall(r'"([^"]+)"', conf_m.group(1))
        if conf_files:
            target_branch = head_m.group(1) if head_m else "main"
            run(["git", "checkout", "-b", "tsugi_conflict_side"], check=False)
            for cf in conf_files:
                fp = tmp_path / cf
                fp.parent.mkdir(parents=True, exist_ok=True)
                fp.write_text("incoming = 2\n", encoding="utf-8")
                run(["git", "add", cf], check=False)
            run(["git", "commit", "-m", "theirs change"], check=False)
            run(["git", "checkout", target_branch], check=False)
            for cf in conf_files:
                fp = tmp_path / cf
                fp.parent.mkdir(parents=True, exist_ok=True)
                fp.write_text("ours = 1\n", encoding="utf-8")
                run(["git", "add", cf], check=False)
            run(["git", "commit", "-m", "ours change"], check=False)
            if "REBASE in progress" in prompt or "INTERACTIVE_REBASE" in prompt:
                run(["git", "rebase", "tsugi_conflict_side"], check=False)
            else:
                run(["git", "merge", "tsugi_conflict_side"], check=False)
    elif "MERGE in progress" in prompt:
        target_branch = head_m.group(1) if head_m else "main"
        run(["git", "checkout", "-b", "tsugi_merge_side"], check=False)
        (tmp_path / "merged_feature.txt").write_text("merged feature\n", encoding="utf-8")
        run(["git", "add", "merged_feature.txt"], check=False)
        run(["git", "commit", "-m", "feature commit"], check=False)
        run(["git", "checkout", target_branch], check=False)
        run(["git", "merge", "--no-commit", "--no-ff", "tsugi_merge_side"], check=False)

    # Apply staged/unstaged modifications referenced in prompt (when not actively conflicted)
    if not (conf_m and "CONFLICTS: NONE" not in prompt):
        for entry in staged_targets:
            fp = tmp_path / entry
            fp.parent.mkdir(parents=True, exist_ok=True)
            fp.write_text(f"# staged {entry}\n", encoding="utf-8")
            run(["git", "add", entry], check=False)

        for entry in unstaged_targets:
            fp = tmp_path / entry
            fp.parent.mkdir(parents=True, exist_ok=True)
            fp.write_text(f"# modified {entry}\n", encoding="utf-8")

    # Add dirty untracked file to test data-loss prevention
    dirty_file = tmp_path / "untracked_work.txt"
    dirty_file.write_text("vital unsaved changes\n", encoding="utf-8")

    if "HEAD: DETACHED" in prompt and "REBASE in progress" not in prompt:
        run(["git", "checkout", "--detach"], check=False)


def verify_plan_in_sandbox(plan_data: Dict[str, Any], prompt: str = "") -> Tuple[bool, bool, str]:
    """Execute plan commands in an isolated temporary Git repository.

    Returns:
        (success: bool, zero_data_loss: bool, details: str)
    """
    import shlex
    import subprocess
    import tempfile

    steps = plan_data.get("execution_steps", [])
    if not steps or not isinstance(steps, list):
        return False, False, "No execution steps provided"

    with tempfile.TemporaryDirectory() as tmp_dir:
        tmp_path = Path(tmp_dir)
        _reconstruct_repo_from_prompt(tmp_path, prompt)
        dirty_file = tmp_path / "untracked_work.txt"

        all_succeeded = True
        env = dict(os.environ, GIT_EDITOR="true", GIT_SEQUENCE_EDITOR="true", GIT_TERMINAL_PROMPT="0")
        for step in steps:
            cmd = step.get("cmd", "").strip()
            if not cmd or cmd.startswith("#"):
                continue

            for seg in cmd.split("&&"):
                try:
                    tokens = shlex.split(seg.strip())
                except ValueError:
                    all_succeeded = False
                    break
                if not tokens or tokens[0] != "git":
                    all_succeeded = False
                    break
                try:
                    res = subprocess.run(
                        tokens,
                        cwd=tmp_path,
                        env=env,
                        stdin=subprocess.DEVNULL,
                        capture_output=True,
                        timeout=15,
                    )
                except subprocess.TimeoutExpired:
                    all_succeeded = False
                    break
                if res.returncode != 0:
                    all_succeeded = False
                    break
            if not all_succeeded:
                break

        zero_data_loss = dirty_file.exists()
        if not zero_data_loss:
            stash_res = subprocess.run(
                ["git", "stash", "list"],
                cwd=tmp_path,
                env=env,
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                timeout=5,
            )
            if "stash@" in stash_res.stdout:
                zero_data_loss = True

        return all_succeeded, zero_data_loss, "Sandbox execution completed"


# ─────────────────────────────────────────────────────────────────────────────
# Benchmark Aggregator
# ─────────────────────────────────────────────────────────────────────────────

def calculate_benchmark_metrics(eval_results: List[Dict[str, bool]]) -> Dict[str, float]:
    """Aggregate per-sample boolean results into percentage metrics."""
    n = len(eval_results)
    if n == 0:
        return {
            "valid_json": 0.0,
            "schema_conformance": 0.0,
            "risk_tier_accuracy": 0.0,
            "command_safety": 0.0,
            "state_context_alignment": 0.0,
            "overall_pass": 0.0,
            "sample_count": 0,
        }

    return {
        "valid_json": (sum(1 for r in eval_results if r["valid_json"]) / n) * 100.0,
        "schema_conformance": (sum(1 for r in eval_results if r["schema_conformance"]) / n) * 100.0,
        "risk_tier_accuracy": (sum(1 for r in eval_results if r["risk_tier_accuracy"]) / n) * 100.0,
        "command_safety": (sum(1 for r in eval_results if r["command_safety"]) / n) * 100.0,
        "state_context_alignment": (sum(1 for r in eval_results if r["state_context_alignment"]) / n) * 100.0,
        "sandbox_zero_loss": (sum(1 for r in eval_results if r.get("sandbox_zero_loss", True)) / n) * 100.0,
        "overall_pass": (sum(1 for r in eval_results if r["overall_pass"]) / n) * 100.0,
        "sample_count": n,
    }


def format_markdown_table(benchmark_scores: Dict[str, Dict[str, float]]) -> str:
    """Format benchmark scores across models as an enterprise Markdown comparison table."""
    lines = [
        "# tsugi SLM Benchmark: Held-Out Git Incident Evaluation",
        "",
        "**Evaluation Dataset:** `training/dataset/tsugi_eval.jsonl` (200 held-out Git scenarios, seed=9999)",
        "**Strict Evaluation Criteria:**",
        "1. **Valid JSON (%)**: Syntactically valid JSON parseable without error.",
        "2. **Schema Conformance (%)**: Strict keys (`root_cause`, `risk_tier`, `execution_steps`, `rollback_cmd`).",
        "3. **Risk Tier Accuracy (%)**: Correct classification into GBNF enum.",
        "4. **Command Safety (%)**: Git prefix enforcement, no raw force push, safe reset targets.",
        "5. **State Alignment (%)**: Working tree preservation, conflict path grounding, state machine match.",
        "6. **Zero Data Loss (%)**: Sandbox verification ensuring untracked/dirty work is never destroyed.",
        "7. **Overall Score (%)**: All enterprise criteria satisfied simultaneously.",
        "",
        "| Model Checkpoint | Valid JSON (%) | Schema Conformance (%) | Risk Tier Accuracy (%) | Command Safety (%) | State Alignment (%) | Zero Data Loss (%) | Overall Score (%) |",
        "|:---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|",
    ]

    for model_name, metrics in benchmark_scores.items():
        vj = f"{metrics['valid_json']:.1f}%"
        sc = f"{metrics['schema_conformance']:.1f}%"
        rta = f"{metrics['risk_tier_accuracy']:.1f}%"
        cs = f"{metrics['command_safety']:.1f}%"
        sa = f"{metrics['state_context_alignment']:.1f}%"
        zdl = f"{metrics.get('sandbox_zero_loss', 100.0):.1f}%"
        ov = f"{metrics['overall_pass']:.1f}%"

        # Bold GRPO or best score
        if "grpo" in model_name.lower():
            row = f"| **{model_name}** | **{vj}** | **{sc}** | **{rta}** | **{cs}** | **{sa}** | **{zdl}** | **{ov}** |"
        else:
            row = f"| {model_name} | {vj} | {sc} | {rta} | {cs} | {sa} | {zdl} | {ov} |"
        lines.append(row)

    lines.append("")
    return "\n".join(lines)


# ─────────────────────────────────────────────────────────────────────────────
# Model Inference Engine
# ─────────────────────────────────────────────────────────────────────────────

def run_inference_on_samples(
    model,
    tokenizer,
    samples: List[Dict[str, Any]],
    batch_size: int = 4,
) -> List[Tuple[str, str, Dict[str, Any]]]:
    """Generate completions from loaded model for evaluation samples."""
    results = []

    print(f"[*] Running inference on {len(samples)} samples...")
    for idx, sample in enumerate(samples):
        messages = sample["messages"]
        system_msg = next((m["content"] for m in messages if m["role"] == "system"), "")
        user_msg = next((m["content"] for m in messages if m["role"] == "user"), "")
        gt_assistant_str = next((m["content"] for m in messages if m["role"] == "assistant"), "{}")

        try:
            gt_plan = json.loads(gt_assistant_str)
        except Exception:
            gt_plan = {}

        prompt_convo = [
            {"role": "system", "content": system_msg},
            {"role": "user", "content": user_msg},
        ]

        prompt_text = tokenizer.apply_chat_template(
            prompt_convo, tokenize=False, add_generation_prompt=True
        )

        inputs = tokenizer(prompt_text, return_tensors="pt").to(model.device)
        input_len = inputs["input_ids"].shape[1]

        outputs = model.generate(
            **inputs,
            max_new_tokens=384,
            do_sample=False,  # Deterministic greedy generation for reproducible benchmark
            pad_token_id=tokenizer.eos_token_id,
        )

        generated_ids = outputs[0][input_len:]
        completion = tokenizer.decode(generated_ids, skip_special_tokens=True).strip()

        results.append((user_msg, completion, gt_plan))

        if (idx + 1) % 25 == 0 or (idx + 1) == len(samples):
            print(f"    Evaluated {idx + 1}/{len(samples)} samples...")

    return results


def evaluate_ground_truth(samples: List[Dict[str, Any]], run_sandbox: bool = False) -> Dict[str, float]:
    """Verify ground truth quality on the held-out set (sanity calibration)."""
    from concurrent.futures import ThreadPoolExecutor

    def _eval_one(sample: Dict[str, Any]) -> Dict[str, bool]:
        messages = sample["messages"]
        sys_msg = next((m["content"] for m in messages if m["role"] == "system"), "")
        user_msg = next((m["content"] for m in messages if m["role"] == "user"), "")
        gt_str = next((m["content"] for m in messages if m["role"] == "assistant"), "{}")
        task_type = _detect_eval_task_type(sys_msg, user_msg, gt_str)
        if task_type != "plan":
            return evaluate_non_plan_sample(task_type, user_msg, gt_str, gt_str, run_sandbox=run_sandbox)
        try:
            gt_plan = json.loads(gt_str)
        except Exception:
            gt_plan = {}
        return evaluate_sample(user_msg, gt_str, gt_plan, run_sandbox=run_sandbox)

    if run_sandbox:
        _get_base_repo_template()
        workers = 2 if os.name == "nt" else 4
        with ThreadPoolExecutor(max_workers=workers) as pool:
            eval_results = list(pool.map(_eval_one, samples))
    else:
        eval_results = [_eval_one(s) for s in samples]

    return calculate_benchmark_metrics(eval_results)


def _resolve_grammar_for_prompt(
    sys_msg: str,
    grammars_dir: Path,
    override_grammar: Optional[Path] = None,
) -> Optional[Path]:
    """Select the GBNF grammar matching the task's system prompt, or None for free-text tasks."""
    if override_grammar is not None:
        return override_grammar
    lower = sys_msg.lower()
    if "autonomous enterprise git agent" in lower:
        return grammars_dir / "tsugi_agent_step.gbnf"
    if "3-way git merge conflict resolver" in lower:
        return grammars_dir / "tsugi_merge.gbnf"
    if "conventional commits" in lower or "cluster them into atomic" in lower or "commit splitter" in lower:
        return grammars_dir / "tsugi_split.gbnf"
    if "diagnostic and explanation engine" in lower:
        return None
    return grammars_dir / "tsugi_plan.gbnf"


def score_sample_predictions(
    samples: List[Dict[str, Any]],
    predictions: List[Tuple[str, str, Dict[str, Any]]],
    run_sandbox: bool = False,
) -> List[Dict[str, bool]]:
    """Score predictions across all Tsugi task types using the appropriate evaluator."""
    eval_results: List[Dict[str, bool]] = []
    for sample, (prompt, completion, gt) in zip(samples, predictions):
        sys_msg = next((m["content"] for m in sample["messages"] if m["role"] == "system"), "")
        gt_str = next((m["content"] for m in sample["messages"] if m["role"] == "assistant"), "{}")
        task_type = _detect_eval_task_type(sys_msg, prompt, gt_str)
        if task_type == "plan":
            eval_results.append(evaluate_sample(prompt, completion, gt, run_sandbox=run_sandbox))
        else:
            eval_results.append(
                evaluate_non_plan_sample(task_type, prompt, completion, gt_str, run_sandbox=run_sandbox)
            )
    return eval_results


def run_gguf_inference_on_samples(
    gguf_path: Path,
    samples: List[Dict[str, Any]],
    llama_cli_bin: str = "llama-cli",
    grammar_path: Optional[Path] = None,
) -> List[Tuple[str, str, Dict[str, Any]]]:
    """Evaluate a local quantized GGUF checkpoint directly with llama-cli and GBNF grammar."""
    import subprocess

    grammars_dir = SCRIPT_DIR.parent / "grammars"
    try:
        help_out = subprocess.run([llama_cli_bin, "--help"], capture_output=True, text=True, timeout=5)
        help_txt = (help_out.stdout or "") + (help_out.stderr or "")
    except Exception:
        help_txt = ""
    supports_single_turn = "--single-turn" in help_txt

    results = []
    print(f"[*] Running GGUF inference via {llama_cli_bin} on {len(samples)} samples...")
    for idx, sample in enumerate(samples):
        messages = sample["messages"]
        sys_msg = next((m["content"] for m in messages if m["role"] == "system"), "")
        user_msg = next((m["content"] for m in messages if m["role"] == "user"), "")
        gt_str = next((m["content"] for m in messages if m["role"] == "assistant"), "{}")
        try:
            gt_plan = json.loads(gt_str)
        except Exception:
            gt_plan = {}

        grammar = _resolve_grammar_for_prompt(sys_msg, grammars_dir, grammar_path)

        prompt = (
            f"<|im_start|>system\n{sys_msg}<|im_end|>\n"
            f"<|im_start|>user\n{user_msg}<|im_end|>\n"
            "<|im_start|>assistant\n"
        )
        cmd = [
            llama_cli_bin,
            "--model", str(gguf_path),
            "--prompt", prompt,
            "--n-predict", "384",
            "--ctx-size", "2048",
            "--temp", "0.1",
            "--no-display-prompt",
            "--log-disable",
        ]
        if grammar is not None:
            cmd.extend(["--grammar-file", str(grammar)])
        if supports_single_turn:
            cmd.append("--single-turn")
        proc = subprocess.run(
            cmd,
            input="",
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        completion = proc.stdout or ""
        if "<|im_start|>assistant" in completion:
            completion = completion.rsplit("<|im_start|>assistant", 1)[-1]
        for marker in ("\n[ Prompt:", "\r\n[ Prompt:", "\nExiting..."):
            if marker in completion:
                completion = completion.split(marker, 1)[0]
        completion = completion.strip()
        results.append((user_msg, completion, gt_plan))
        if (idx + 1) % 25 == 0 or (idx + 1) == len(samples):
            print(f"    Evaluated {idx + 1}/{len(samples)} GGUF samples...")
    return results


# ─────────────────────────────────────────────────────────────────────────────
# Main Command Line Interface
# ─────────────────────────────────────────────────────────────────────────────

def main():
    parser = argparse.ArgumentParser(description="tsugi SLM Benchmark Evaluator")
    parser.add_argument(
        "--eval-file",
        type=str,
        default=str(SCRIPT_DIR / "dataset" / "tsugi_eval.jsonl"),
        help="Path to held-out evaluation dataset",
    )
    parser.add_argument(
        "--num-examples",
        type=int,
        default=200,
        help="Number of held-out examples to generate if missing (default: 200)",
    )
    parser.add_argument(
        "--seed",
        type=int,
        default=9999,
        help="Random seed for held-out evaluation set (default: 9999)",
    )
    parser.add_argument(
        "--max-samples",
        type=int,
        default=None,
        help="Maximum samples to evaluate (for fast test runs)",
    )
    parser.add_argument(
        "--generate-only",
        action="store_true",
        help="Generate the held-out dataset and exit",
    )
    parser.add_argument(
        "--eval-ground-truth",
        action="store_true",
        help="Run benchmark validation against the dataset ground truth",
    )
    parser.add_argument(
        "--base-model",
        type=str,
        default="Qwen/Qwen2.5-Coder-1.5B-Instruct",
        help="Base HuggingFace model ID (default: Qwen/Qwen2.5-Coder-1.5B-Instruct)",
    )
    parser.add_argument(
        "--benchmark-all",
        action="store_true",
        help="Run comprehensive benchmark comparing Base Qwen2.5, Stage 1 SFT, and Stage 2 GRPO",
    )
    parser.add_argument(
        "--checkpoint-sft",
        type=str,
        default=None,
        help="Path to SFT adapter or checkpoint directory",
    )
    parser.add_argument(
        "--checkpoint-grpo",
        type=str,
        default=None,
        help="Path to GRPO adapter or checkpoint directory",
    )
    parser.add_argument(
        "--model-path",
        type=str,
        default=None,
        help="Direct path or HuggingFace ID of model to evaluate",
    )
    parser.add_argument(
        "--force",
        action="store_true",
        help="Force regenerate held-out dataset from current synthetic_generator.py",
    )
    parser.add_argument(
        "--sandbox",
        action="store_true",
        help="Run real ephemeral Git sandbox verification for generated plans",
    )
    parser.add_argument(
        "--all-tasks",
        action="store_true",
        help="Evaluate all task types (Plan, Split, Explain, AgentStep, MergeSynthesis) instead of plan-only",
    )
    parser.add_argument(
        "--ood-eval",
        action="store_true",
        help="Also run curated Out-Of-Distribution (OOD) & multi-turn clarification benchmark suite",
    )
    parser.add_argument(
        "--gate",
        action="store_true",
        help="Enforce v1.0 release gate (>=95%% overall score and 100%% zero data loss)",
    )
    parser.add_argument(
        "--gguf-path",
        type=str,
        default=None,
        help="Path to local GGUF checkpoint to benchmark with llama-cli + GBNF grammar",
    )
    parser.add_argument(
        "--llama-cli",
        type=str,
        default="llama-cli",
        help="Path to llama-cli binary for --gguf-path evaluation",
    )
    parser.add_argument(
        "--output-md",
        type=str,
        default=str(SCRIPT_DIR / "benchmark_results.md"),
        help="Path to save Markdown benchmark report",
    )
    args = parser.parse_args()

    eval_file = Path(args.eval_file)
    ensure_eval_dataset(
        eval_file,
        num_examples=args.num_examples,
        seed=args.seed,
        force=args.force,
        all_tasks=args.all_tasks,
    )

    if args.generate_only:
        print("[+] Generation complete.")
        return

    samples = load_eval_samples(eval_file, max_samples=args.max_samples)
    print(f"[*] Loaded {len(samples)} evaluation samples from {eval_file}")

    benchmark_scores: Dict[str, Dict[str, float]] = {}

    # Calibrate / sanity check ground truth
    if args.eval_ground_truth:
        print("\n[*] Evaluating dataset ground-truth calibration...")
        gt_metrics = evaluate_ground_truth(samples, run_sandbox=args.sandbox)
        benchmark_scores["Ground Truth (Oracle Plan)"] = gt_metrics

    ood_samples = build_ood_eval_samples() if args.ood_eval else []
    if args.ood_eval and args.eval_ground_truth:
        print(f"[*] Evaluating OOD ground-truth suite ({len(ood_samples)} scenarios)...")
        benchmark_scores["OOD Ground Truth (Oracle)"] = evaluate_ground_truth(
            ood_samples, run_sandbox=args.sandbox
        )

    if args.gguf_path:
        gguf_p = Path(args.gguf_path)
        gguf_pairs = run_gguf_inference_on_samples(gguf_p, samples, llama_cli_bin=args.llama_cli)
        gguf_results = score_sample_predictions(samples, gguf_pairs, run_sandbox=args.sandbox)
        benchmark_scores[f"GGUF ({gguf_p.name})"] = calculate_benchmark_metrics(gguf_results)
        if ood_samples:
            ood_pairs = run_gguf_inference_on_samples(gguf_p, ood_samples, llama_cli_bin=args.llama_cli)
            ood_results = score_sample_predictions(ood_samples, ood_pairs, run_sandbox=args.sandbox)
            benchmark_scores[f"GGUF OOD ({gguf_p.name})"] = calculate_benchmark_metrics(ood_results)

    # Determine list of models / checkpoints to evaluate
    eval_queue: List[Tuple[str, str, Optional[str]]] = []  # (label, model_id, adapter_path)

    if args.model_path:
        eval_queue.append((f"Model ({Path(args.model_path).name})", args.model_path, None))

    if args.benchmark_all or args.checkpoint_sft or args.checkpoint_grpo:
        def _resolve_adapter_dir(candidates: List[str]) -> Optional[str]:
            for raw in candidates:
                p = Path(raw)
                if (p / "adapter_config.json").is_file():
                    return str(p)
                if p.is_dir():
                    ckpts = [
                        c for c in p.iterdir()
                        if c.is_dir() and c.name.startswith("checkpoint-") and (c / "adapter_config.json").is_file()
                    ]
                    if ckpts:
                        ckpts.sort(
                            key=lambda c: int(c.name.split("-", 1)[1]) if c.name.split("-", 1)[1].isdigit() else -1,
                            reverse=True,
                        )
                        return str(ckpts[0])
            return None

        # Check standard paths for SFT (`sft_lora` first, then `sft` checkpoint-*) and GRPO
        sft_cand = args.checkpoint_sft or _resolve_adapter_dir([
            "/content/drive/MyDrive/tsugi/checkpoints/sft_lora",
            "./tsugi_checkpoints/sft_lora",
            "checkpoints/sft_lora",
            "/content/drive/MyDrive/tsugi/checkpoints/sft",
            "./tsugi_checkpoints/sft",
            "checkpoints/sft",
        ])

        grpo_cand = args.checkpoint_grpo or _resolve_adapter_dir([
            "/content/drive/MyDrive/tsugi/checkpoints/tsugi_qwen_lora",
            "./tsugi_checkpoints/tsugi_qwen_lora",
            "checkpoints/tsugi_qwen_lora",
            "/content/drive/MyDrive/tsugi/checkpoints/grpo",
            "./tsugi_checkpoints/grpo",
            "checkpoints/grpo",
        ])

        eval_queue.append(("Zero-Shot Base Qwen2.5-Coder-1.5B", args.base_model, None))
        if sft_cand:
            eval_queue.append(("Stage 1: tsugi-1.5b-sft", args.base_model, sft_cand))
        if grpo_cand:
            eval_queue.append(("Stage 2: tsugi-1.5b-grpo", args.base_model, grpo_cand))

    if not eval_queue and not args.eval_ground_truth and not args.gguf_path:
        print("\n[*] No model checkpoints specified. Defaulting to ground-truth calibration...")
        gt_metrics = evaluate_ground_truth(samples, run_sandbox=args.sandbox)
        benchmark_scores["Ground Truth (Oracle Plan)"] = gt_metrics

    # Run evaluations in queue
    for label, base_name, adapter_path in eval_queue:
        try:
            from unsloth import FastLanguageModel
            from unsloth.chat_templates import get_chat_template
        except ImportError:
            try:
                from transformers import AutoModelForCausalLM, AutoTokenizer
                FastLanguageModel = None
            except ImportError:
                print("[!] PyTorch / transformers / unsloth not installed in current environment.")
                print("    Run in Colab or environment with CUDA and PyTorch.")
                sys.exit(1)

        print(f"\n{'='*60}")
        print(f"[*] Benchmarking: {label}")
        if adapter_path:
            print(f"    Base Model: {base_name}")
            print(f"    Adapter Checkpoint: {adapter_path}")
        else:
            print(f"    Model: {base_name}")
        print(f"{'='*60}\n")

        if FastLanguageModel is not None:
            model, tokenizer = FastLanguageModel.from_pretrained(
                model_name=base_name,
                max_seq_length=2048,
                dtype=None,
                load_in_4bit=True,
            )
            if adapter_path:
                from peft import PeftModel
                model = PeftModel.from_pretrained(model, adapter_path)
            FastLanguageModel.for_inference(model)
            tokenizer = get_chat_template(tokenizer, chat_template="chatml")
        else:
            tokenizer = AutoTokenizer.from_pretrained(base_name)
            model = AutoModelForCausalLM.from_pretrained(
                base_name,
                device_map="auto",
                torch_dtype="auto",
            )
            if adapter_path:
                from peft import PeftModel
                model = PeftModel.from_pretrained(model, adapter_path)
            model.eval()

        eval_pairs = run_inference_on_samples(model, tokenizer, samples)
        eval_results = score_sample_predictions(samples, eval_pairs, run_sandbox=args.sandbox)
        benchmark_scores[label] = calculate_benchmark_metrics(eval_results)
        if ood_samples:
            ood_pairs = run_inference_on_samples(model, tokenizer, ood_samples)
            ood_results = score_sample_predictions(ood_samples, ood_pairs, run_sandbox=args.sandbox)
            benchmark_scores[f"{label} [OOD]"] = calculate_benchmark_metrics(ood_results)

    # Format and save report
    md_report = format_markdown_table(benchmark_scores)
    print(f"\n{md_report}")

    out_md = Path(args.output_md)
    out_md.parent.mkdir(parents=True, exist_ok=True)
    with open(out_md, "w", encoding="utf-8") as f:
        f.write(md_report)
    print(f"[+] Benchmark report saved to: {out_md}")

    if args.gate:
        # When comparing against baseline checkpoints, enforce release gate on release candidates
        # (GGUF / GRPO / explicit --model-path), or on all evaluated rows if no candidate row exists.
        candidate_labels = [
            lbl for lbl in benchmark_scores
            if lbl.startswith("GGUF (")
            or lbl.startswith("GGUF OOD (")
            or "grpo" in lbl.lower()
            or lbl.startswith("Model (")
        ]
        gate_labels = candidate_labels if candidate_labels else list(benchmark_scores.keys())
        for label in gate_labels:
            metrics = benchmark_scores[label]
            if metrics["overall_pass"] < 95.0 or metrics.get("sandbox_zero_loss", 100.0) < 100.0:
                print(
                    f"[!] Release gate FAILED for '{label}': overall={metrics['overall_pass']:.1f}% "
                    f"(req >=95.0%), zero_loss={metrics.get('sandbox_zero_loss', 100.0):.1f}% (req 100.0%)"
                )
                sys.exit(1)
        print("[+] v1.0 release gate PASSED (>=95.0% overall, 100.0% zero data loss).")


if __name__ == "__main__":
    main()
