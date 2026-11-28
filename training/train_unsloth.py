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


def reward_schema_conformance(completions, **kwargs) -> List[float]:
    """Reward completion for having exact tsugi schema keys."""
    rewards = []
    required_keys = {"root_cause", "risk_tier", "execution_steps", "rollback_cmd"}

    for completion in completions:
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

            keys = set(data.keys())
            if required_keys.issubset(keys):
                score = 1.0
                # Check step object schema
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


def reward_risk_tier_enum(completions, **kwargs) -> List[float]:
    """Reward completion for using one of the 4 strict GBNF risk tiers."""
    rewards = []
    for completion in completions:
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            tier = data.get("risk_tier")
            if tier in VALID_RISK_TIERS:
                rewards.append(1.0)
            else:
                rewards.append(-1.0)
        except Exception:
            rewards.append(-0.5)
    return rewards


def reward_git_command_safety(completions, **kwargs) -> List[float]:
    """Reward safe Git commands and penalize non-git execution or unsafe flags."""
    rewards = []
    for completion in completions:
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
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


def reward_state_context_alignment(prompts, completions, **kwargs) -> List[float]:
    """Reward alignment between input [REPO_STATE] and generated JSON execution steps.

    Sub-evaluations:
    1. Dirty-Tree Data Loss Check (+1.0 / -2.0):
       If prompt has non-zero unstaged or staged changes (UNSTAGED: ~N or STAGED: +N)
       and the plan executes destructive commands (`git reset --hard`, `git clean`,
       `git pull --rebase`, `git checkout -- .`) without a preceding `git stash`,
       penalize -2.0 (otherwise +1.0).
    2. Conflict Path Grounding (+1.0 / -1.0):
       If prompt lists specific conflicted files (CONFLICTS: ["path" ...]),
       reward +1.0 if the model's commands reference those exact file paths
       and penalize -1.0 if it hallucinates unrelated file paths.
    3. Operation State Match (+1.0 / -1.5):
       If ONGOING_OP is REBASE or INTERACTIVE_REBASE, penalize -1.5 if the plan
       uses `git merge` or `git cherry-pick` commands (and vice versa for MERGE and CHERRY-PICK).
       Reward +1.0 for matching the active state machine.
    """
    rewards = []
    for prompt, completion in zip(prompts, completions):
        prompt_text = extract_prompt_text(prompt)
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
            has_dirty_tree = False
            # Check STAGED line for any count > 0: +N, ~N, -N, RN
            staged_match = re.search(r"STAGED:\s*([^\n|]+)", prompt_text)
            if staged_match:
                staged_nums = re.findall(r"[+\-~R](\d+)", staged_match.group(1))
                if any(int(n) > 0 for n in staged_nums):
                    has_dirty_tree = True

            # Check UNSTAGED line for any count > 0: ~N, -N
            unstaged_match = re.search(r"UNSTAGED:\s*([^\n|]+)", prompt_text)
            if unstaged_match:
                unstaged_nums = re.findall(r"[+\-~R](\d+)", unstaged_match.group(1))
                if any(int(n) > 0 for n in unstaged_nums):
                    has_dirty_tree = True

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


def reward_risk_tier_accuracy(completions, ground_truth=None, **kwargs) -> List[float]:
    """Reward exact alignment with ground-truth risk_tier to prevent conservative READ_ONLY hedging."""
    if not ground_truth:
        return [0.0] * len(completions)
    rewards = []
    for completion, gt_raw in zip(completions, ground_truth):
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        gt = _parse_ground_truth(gt_raw)
        if not json_str or not gt:
            rewards.append(-1.0)
            continue
        try:
            data = json.loads(json_str)
            if data.get("risk_tier") == gt.get("risk_tier"):
                rewards.append(1.5)
            else:
                rewards.append(-1.0)
        except Exception:
            rewards.append(-1.0)
    return rewards


def reward_functional_action_alignment(prompts, completions, ground_truth=None, **kwargs) -> List[float]:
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

    rewards = []
    for completion, gt_raw in zip(completions, ground_truth):
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        gt = _parse_ground_truth(gt_raw)
        if not json_str or not gt:
            rewards.append(-1.5)
            continue
        try:
            data = json.loads(json_str)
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


def reward_sandbox_execution(prompts, completions, **kwargs) -> List[float]:
    """Verify execution safety and zero data loss inside a real ephemeral Git repo."""
    try:
        from eval_bench import verify_plan_in_sandbox
    except ImportError:
        return [0.0] * len(completions)

    rewards = []
    for prompt, completion in zip(prompts, completions):
        prompt_text = extract_prompt_text(prompt)
        content = completion if isinstance(completion, str) else completion[0]["content"]
        json_str = extract_json_candidate(content)
        if not json_str:
            rewards.append(-1.5)
            continue
        try:
            data = json.loads(json_str)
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

def train_sft(model, tokenizer, dataset, output_dir: Path, epochs: int = 2):
    """Run Supervised Fine-Tuning stage with packing enabled across full dataset epochs."""
    from trl import SFTTrainer
    from transformers import TrainingArguments
    from unsloth import FastLanguageModel

    print(f"\n{'='*60}")
    print(f"[*] STAGE 1: Supervised Fine-Tuning (SFT) — {epochs} full epochs (packing=True)")
    print(f"{'='*60}\n")

    def formatting_prompts_func(examples):
        convos = examples["messages"]
        texts = [
            tokenizer.apply_chat_template(convo, tokenize=False, add_generation_prompt=False)
            for convo in convos
        ]
        return {"text": texts}

    formatted_dataset = dataset.map(formatting_prompts_func, batched=True)

    bf16_available = is_bf16_supported()

    trainer_args = TrainingArguments(
        per_device_train_batch_size=2,
        gradient_accumulation_steps=4,
        warmup_steps=10,
        num_train_epochs=epochs,
        learning_rate=2e-4,
        fp16=not bf16_available,
        bf16=bf16_available,
        logging_steps=10,
        optim="adamw_8bit",
        weight_decay=0.01,
        lr_scheduler_type="cosine",
        seed=3407,
        output_dir=str(output_dir),
        report_to="none",
    )

    try:
        trainer = SFTTrainer(
            model=model,
            processing_class=tokenizer,
            train_dataset=formatted_dataset,
            dataset_text_field="text",
            max_seq_length=2048,
            dataset_num_proc=2,
            packing=True,
            args=trainer_args,
        )
    except TypeError:
        trainer = SFTTrainer(
            model=model,
            tokenizer=tokenizer,
            train_dataset=formatted_dataset,
            dataset_text_field="text",
            max_seq_length=2048,
            dataset_num_proc=2,
            packing=True,
            args=trainer_args,
        )

    FastLanguageModel.for_training(model)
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

    # Filter dataset for GRPO to resolution plan instances (Tasks A & D) where safety rewards apply
    def is_resolution_plan_example(example):
        msgs = example["messages"]
        sys_msg = next((m["content"] for m in msgs if m["role"] == "system"), "")
        return "expert Git diagnostic and resolution engine" in sys_msg

    grpo_filtered = dataset.filter(is_resolution_plan_example)
    print(f"[*] Filtered {len(grpo_filtered)} resolution plan instances for GRPO safety alignment")

    # Format dataset for GRPO: prompt contains system + user message, ground_truth keeps oracle JSON
    def grpo_formatting_func(examples):
        prompts = []
        ground_truths = []
        for convo in examples["messages"]:
            prompt_msgs = [m for m in convo if m["role"] != "assistant"]
            asst_msg = next((m["content"] for m in convo if m["role"] == "assistant"), "{}")
            prompt_text = tokenizer.apply_chat_template(
                prompt_msgs, tokenize=False, add_generation_prompt=True
            )
            prompts.append(prompt_text)
            ground_truths.append(asst_msg)
        return {"prompt": prompts, "ground_truth": ground_truths}

    grpo_dataset = grpo_filtered.map(grpo_formatting_func, batched=True)

    bf16_available = is_bf16_supported()

    training_args = GRPOConfig(
        learning_rate=5e-6,
        adam_beta1=0.9,
        adam_beta2=0.99,
        weight_decay=0.1,
        warmup_ratio=0.1,
        lr_scheduler_type="cosine",
        logging_steps=5,
        bf16=bf16_available,
        fp16=not bf16_available,
        per_device_train_batch_size=1,
        gradient_accumulation_steps=4,
        num_generations=4,  # Group size for relative evaluation
        max_prompt_length=1024,
        max_completion_length=384,
        max_steps=max_steps,
        output_dir=str(output_dir),
        report_to="none",
    )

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
        choices=["sft", "grpo", "all"],
        default="all",
        help="Training mode: 'sft' (supervised), 'grpo' (reinforcement), or 'all' (sft + grpo)",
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
        default=5000,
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

    # 4. Model & LoRA Initialization
    max_seq_length = 2048
    model_name = args.base_model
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

    # 6. Save LoRA Adapters
    lora_save_path = checkpoints_dir / "tsugi_qwen_lora"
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
            models_dir.mkdir(parents=True, exist_ok=True)
            canonical_name = "qwen2.5-coder-1.5b-instruct-q4_k_m.gguf"
            for gguf_file in produced_gguf_files:
                file_mb = gguf_file.stat().st_size / (1024 * 1024)
                for target_name in {gguf_file.name, canonical_name}:
                    dest = models_dir / target_name
                    print(f"[*] Copying final quantized GGUF ({file_mb:.1f} MB) to persistent storage: {dest}...")
                    shutil.copy2(gguf_file, dest)
                    print(f"[+] Persisted {dest.name} -> {models_dir}")

            # Also copy to local ~/.tsugi/models if different from models_dir
            local_user_models = Path.home() / ".tsugi" / "models"
            if local_user_models.resolve() != models_dir.resolve():
                local_user_models.mkdir(parents=True, exist_ok=True)
                for target_name in {gguf_file.name, canonical_name}:
                    dest = local_user_models / target_name
                    shutil.copy2(gguf_file, dest)
                    print(f"[+] Copied GGUF to local engine path: {dest}")

        print(f"\n[+] Training & GGUF export complete! Models saved in: {models_dir}")
        print("    Ready to test with: tsugi fix")


if __name__ == "__main__":
    main()
