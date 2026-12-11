#!/usr/bin/env python3
"""
tsugi (次) Synthetic Dataset Generator for SLM Fine-Tuning.

Generates ground-truth pairs of:
  (RepoState fact sheet + User Intent) -> Strict JSON ResolutionPlan

Guaranteed 100% schema alignment with Rust runtime (types.rs, engine.rs, tsugi_plan.gbnf):
1. Fact Sheet Header: [REPO_STATE] ...
2. User Intent Prefix: USER_INTENT: <intent>
3. Risk Tier Enum: "READ_ONLY", "MUTATING_SAFE", "MUTATING_DANGEROUS", "HISTORY_REWRITE"
4. Step Object Keys: {"cmd": "...", "explanation": "..."}
5. Rollback Field: "rollback_cmd": "<single git command>"
6. System Prompt: Exactly mirrors engine.rs system prompt.

Parametric generation prevents memorization/overfitting across 5,000+ diverse training examples.
Outputs in standard ChatML format ready for Unsloth / HuggingFace fine-tuning.
"""

import json
import random
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple

SYSTEM_PROMPT = """You are tsugi, an expert Git diagnostic and resolution engine. You receive a structured Git repository state and a user's description of their issue. You must output a JSON resolution plan.

Rules:
1. Diagnose the root cause from the repository state.
2. Classify the risk tier: READ_ONLY, MUTATING_SAFE, MUTATING_DANGEROUS, or HISTORY_REWRITE.
3. Output the minimum sequence of Git commands to resolve the issue.
4. Include a rollback command that fully reverses the operation.
5. Never use `git push --force` — always use `git push --force-with-lease`.
6. Never use `git reset --hard` without a prior backup step.
7. Prefer `git switch` over `git checkout` for branch operations.
8. Always preserve uncommitted work — stash before destructive operations."""

SPLIT_SYSTEM_PROMPT = """You are tsugi (次), an expert Git assistant. Your task is to inspect uncommitted changes and cluster them into atomic, cohesive Conventional Commits (feat, fix, docs, test, refactor, chore, style, perf, ci).
Output strictly conforms to the JSON schema with summary and commits array."""

EXPLAIN_SYSTEM_PROMPT = """You are tsugi, an expert Git diagnostic and explanation engine. Provide clear, accurate, and contextual explanations of Git commands and strategies."""

AGENT_SYSTEM_PROMPT = """You are tsugi, an autonomous enterprise Git agent. You receive [REPO_STATE], optional OBSERVATIONS from previous read-only Git inspections, and USER_INTENT.
Choose the next action as strict JSON:
1. "INSPECT": emit `inspect_cmds` (1-3 strictly read-only git commands like `git log --oneline -n 10`, `git merge-base HEAD origin/main`, `git show :1:<file>`, `git reflog -n 10`) when you need more graph/patch context before deciding.
2. "RESOLVE_CONFLICT": emit `conflict_files` when active semantic code conflicts require 3-way merge synthesis rather than blind `--ours`/`--theirs`.
3. "ASK_CLARIFICATION": emit `question` if user intent is ambiguous before rewriting shared history.
4. "PLAN": emit `plan` (`root_cause`, `risk_tier`, `execution_steps`, `rollback_cmd`, `confidence`) once ready to act.

Safety rules:
- Never use `git push --force` — always use `git push --force-with-lease`.
- Never use `git reset --hard` without a prior backup branch or stash.
- Stash uncommitted changes before destructive operations."""

MERGE_SYSTEM_PROMPT = """You are tsugi, an enterprise-grade 3-way Git merge conflict resolver.
You receive a conflicted hunk with surrounding file context, optional ancestor/ours/theirs snippets, and commit context.
Synthesize the exact merged replacement lines for the conflicted region so both intents work together cleanly.

Rules:
1. Output strict JSON: {"rationale": "<short explanation>", "resolved_code": "<exact merged lines without conflict markers>", "confidence": 0.9}
2. NEVER include `<<<<<<<`, `|||||||`, `=======`, or `>>>>>>>` markers in `resolved_code`.
3. Preserve surrounding indentation and syntax. Do not invent unrelated code."""

# ─────────────────────────────────────────────────────────────────────────────
# Randomization Pools for Generalization
# ─────────────────────────────────────────────────────────────────────────────

BRANCH_PREFIXES = ["feature", "feat", "fix", "bugfix", "refactor", "chore", "hotfix", "perf", "test"]

BRANCH_TOPICS = [
    "payments", "auth-pkce", "user-profiles", "login-race", "checkout-crash",
    "database-pool", "upgrade-deps", "dark-mode", "search-indexer", "cors-headers",
    "file-upload", "token-refresh", "analytics-pipeline", "router-migration",
    "multi-tenancy", "deadlock-worker", "notifications-ws", "api-client-v2",
    "billing-webhook", "memory-leak-fix", "session-store", "sso-saml",
    "rate-limiter", "graphql-schema", "audit-logs", "redis-cluster",
    "image-resizer", "metrics-collector", "tenant-isolation", "email-templates",
    "export-csv", "import-job", "websocket-heartbeat", "grpc-service"
]

FILES = [
    "src/auth.ts", "src/api/handler.rs", "package.json", "Cargo.toml", "src/models/user.py",
    "config/database.yml", "go.mod", "src/components/Header.tsx", "README.md", "Dockerfile",
    "src/lib.rs", "server/index.js", "src/services/payment.ts", "src/routes/api.ts",
    "config/settings.json", "src/middleware/auth.go", "tests/integration_test.rs",
    "src/views/Dashboard.vue", "crates/core/src/state.rs", "app/controllers/users_controller.rb",
    "lib/cache.ex", "src/styles/theme.css", "scripts/deploy.sh", "docker-compose.yml",
    "migrations/0002_add_index.sql", "src/client/http.go", "internal/server/server.go",
    "frontend/src/App.tsx", "backend/main.py", "pkg/storage/s3.go"
]

SECRET_FILES = [
    ".env", ".env.local", ".env.production", "client_secrets.json", "id_rsa",
    "credentials.json", "certs/server.key", "secrets.toml", "aws_credentials",
    "config/master.key", "service-account.json"
]

COMMIT_SUMMARIES = [
    "Integrate payment gateway", "Fix race condition in worker pool", "Add OAuth2 validation",
    "Bump dependencies to latest", "Initial skeleton layout", "Refactor elasticsearch client",
    "Add error handling middleware", "Update documentation and readme", "Fix null pointer dereference",
    "Optimize database queries", "Add integration test suite", "Implement password reset flow",
    "Clean up legacy configuration", "Add Prometheus metrics endpoint", "Fix memory leak in buffer pool",
    "Support dark mode theme", "Migrate authentication to JWT", "Add rate limiting on public routes",
    "Improve test coverage in billing module", "Validate webhook signature correctly"
]

CONFLICT_TYPES = [
    "both_modified", "deleted_by_us", "deleted_by_them", "both_added", "renamed_modified"
]


def random_sha(rng: random.Random) -> str:
    return f"{rng.randint(0x1000000, 0xfffffff):07x}"


def random_branch(rng: random.Random) -> str:
    prefix = rng.choice(BRANCH_PREFIXES)
    topic = rng.choice(BRANCH_TOPICS)
    if rng.random() < 0.2:
        return f"{prefix}/PROJ-{rng.randint(100, 999)}-{topic}"
    return f"{prefix}/{topic}"


def format_repo_state(
    head: str,
    ongoing_op: str = "NONE",
    conflicts: Optional[List[str]] = None,
    staged: str = "+0 ~0 -0 R0",
    unstaged: str = "~0 -0",
    untracked: int = 0,
    tracking: Optional[str] = None,
    stashes: int = 0,
    safe_rollback_target: Optional[str] = None,
    recent_commits: Optional[List[str]] = None,
    reflog: Optional[List[str]] = None,
    staged_files: Optional[List[str]] = None,
    unstaged_files: Optional[List[str]] = None,
    untracked_files: Optional[List[str]] = None,
    incoming_commits: Optional[List[str]] = None,
    conflict_previews: Optional[List[str]] = None,
    branches: Optional[List[str]] = None,
    is_shallow: bool = False,
    remotes: Optional[List[str]] = None,
    submodules: Optional[str] = None,
    worktrees: int = 0,
    large_files: Optional[List[str]] = None,
    graph_signal: Optional[str] = None,
) -> str:
    """Formats Symbolic State Fact Sheet in exact format expected by Rust runtime."""
    lines = ["[REPO_STATE]"]
    lines.append(f"HEAD: {head}")
    if branches:
        branch_strs = ", ".join(f'"{b}"' for b in branches[:20])
        lines.append(f"BRANCHES: [{branch_strs}]")
    lines.append(f"ONGOING_OP: {ongoing_op}")

    if not conflicts:
        lines.append("CONFLICTS: NONE")
    else:
        conflict_strs = []
        for c in conflicts:
            if "(" in c:
                conflict_strs.append(c)
            else:
                conflict_strs.append(f'"{c}" (both_modified)')
        lines.append(f"CONFLICTS: [{', '.join(conflict_strs)}]")

        if conflict_previews:
            lines.append("CONFLICT_HUNKS:")
            for prev in conflict_previews[:5]:
                lines.append(prev)

    lines.append(f"STAGED: {staged} | UNSTAGED: {unstaged} | UNTRACKED: {untracked}")

    if staged_files:
        quoted = [f'"{f}"' for f in staged_files[:20]]
        lines.append(f"STAGED_FILES: [{', '.join(quoted)}]")

    if unstaged_files:
        quoted = [f'"{f}"' for f in unstaged_files[:20]]
        lines.append(f"UNSTAGED_FILES: [{', '.join(quoted)}]")

    if untracked_files:
        quoted = [f'"{f}"' for f in untracked_files[:20]]
        lines.append(f"UNTRACKED_FILES: [{', '.join(quoted)}]")

    if tracking:
        lines.append(f"TRACKING: {tracking}")

    if stashes > 0:
        lines.append(f"STASHES: {stashes}")

    if safe_rollback_target:
        lines.append(f"SAFE_ROLLBACK_TARGET: {safe_rollback_target}")

    if is_shallow:
        lines.append("SHALLOW_CLONE: true (history is truncated)")

    if remotes:
        lines.append(f"REMOTES: [{', '.join(remotes)}]")

    if submodules:
        lines.append(f"SUBMODULES: {submodules}")

    if worktrees > 1:
        lines.append(f"WORKTREES: {worktrees} active linked worktrees")

    if large_files:
        lines.append(f"LARGE_FILES_STAGED: [{', '.join(large_files)}]")

    if graph_signal:
        lines.append(f"GRAPH_SIGNAL: {graph_signal}")

    if incoming_commits:
        lines.append("INCOMING_COMMITS:")
        for c in incoming_commits[:5]:
            lines.append(f"  {c}")

    if recent_commits:
        lines.append("RECENT_COMMITS:")
        for c in recent_commits[:5]:
            lines.append(f"  {c}")

    if reflog and ongoing_op != "NONE":
        lines.append("REFLOG:")
        for r in reflog[:5]:
            lines.append(f"  {r}")

    return "\n".join(lines)


def format_user_prompt(
    fact_sheet: str,
    intent: str,
    history: Optional[List[Tuple[str, str]]] = None,
    observations: Optional[List[Tuple[str, str]]] = None,
) -> str:
    """Byte-for-byte exact alignment with engine.rs build_prompt_parts."""
    history_str = ""
    if history:
        history_lines = ["\nPREVIOUS_TURNS:"]
        for h_user, h_asst in history[-3:]:
            history_lines.append(f"- USER: {h_user}\n  ASSISTANT: {h_asst}")
        history_str = "\n".join(history_lines) + "\n"
    obs_str = ""
    if observations:
        obs_lines = ["\nOBSERVATIONS:"]
        for cmd, out in observations[-5:]:
            obs_lines.append(f"$ {cmd}\n{out.strip()}")
        obs_str = "\n".join(obs_lines) + "\n"
    return f"{fact_sheet}\n{history_str}{obs_str}USER_INTENT: {intent}"


def normalize_plan(plan: Dict[str, Any]) -> Dict[str, Any]:
    """Ensures 100% schema alignment with Rust runtime, GBNF grammar, and confidence scoring."""
    risk_tier = plan.get("risk_tier", "MUTATING_SAFE")
    steps = []
    for step in plan.get("execution_steps", []):
        cmd = step["cmd"]
        is_dangerous = any(d in cmd for d in [
            "--hard", "--force", "-D", "clean -f", "prune", "drop"
        ]) or risk_tier in ("MUTATING_DANGEROUS", "HISTORY_REWRITE")
        req_conf = step.get("requires_confirmation", is_dangerous)
        steps.append({
            "cmd": cmd,
            "explanation": step["explanation"],
            "requires_confirmation": req_conf,
        })
    return {
        "root_cause": plan["root_cause"],
        "risk_tier": risk_tier,
        "execution_steps": steps,
        "rollback_cmd": plan.get("rollback_cmd", "git status"),
        "confidence": plan.get("confidence", 0.95),
    }


# ─────────────────────────────────────────────────────────────────────────────
# Incident Generators (Combinatorial & Procedural)
# ─────────────────────────────────────────────────────────────────────────────

def incident_merge_conflict(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    other_sha = random_sha(rng)
    num_conf = rng.randint(1, 3)
    files = rng.sample(FILES, num_conf)
    conf_list = [f'"{f}" ({rng.choice(CONFLICT_TYPES)})' for f in files]

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op=f"MERGE in progress (merging {other_sha})",
        conflicts=conf_list,
        staged=f"+{rng.randint(0, 2)} ~0 -0 R0",
        unstaged=f"~{num_conf} -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 1, behind 2)",
        recent_commits=[
            f"{sha} {rng.choice(COMMIT_SUMMARIES)}",
            f"{random_sha(rng)} {rng.choice(COMMIT_SUMMARIES)}"
        ],
        reflog=[
            f"0: {sha} merge origin/main: Fast-forward",
            f"1: {other_sha} commit: {rng.choice(COMMIT_SUMMARIES)}"
        ]
    )

    intents = [
        f"Merge conflict in {', '.join(files)}, how do I inspect and fix?",
        "Automatic merge failed, fix conflicts and continue",
        f"I have merge conflicts while merging into {branch}",
        "Merge stopped with conflicts, show me what to resolve",
    ]

    plan = {
        "root_cause": f"Active merge conflict between {branch} and merged commit in {', '.join(files)}.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git status --short",
                "explanation": "List conflicted files to inspect resolution state."
            },
            {
                "cmd": "git diff --name-only --diff-filter=U",
                "explanation": "Isolate all paths containing unresolved conflict markers."
            }
        ],
        "rollback_cmd": "git merge --abort"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_rebase_conflict(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    conf_file = rng.choice(FILES)
    step_cur = rng.randint(1, 4)
    step_total = step_cur + rng.randint(1, 3)
    interactive = rng.choice([True, False])
    mode = "INTERACTIVE_REBASE" if interactive else "REBASE"

    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op=f"{mode} in progress (step {step_cur}/{step_total}) onto origin/main",
        conflicts=[f'"{conf_file}" (both_modified)'],
        staged="+0 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 3, behind 2)",
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        reflog=[f"0: {sha} rebase (step {step_cur}): conflict"]
    )

    intents = [
        f"Rebase is paused due to conflict in {conf_file}",
        "Fix rebase conflict and tell me how to inspect or abort",
        "Could not apply commit during git rebase",
        f"Rebase paused with conflict markers in {conf_file}",
    ]

    plan = {
        "root_cause": f"Git rebase paused at step {step_cur}/{step_total} due to conflict in {conf_file}.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git diff {conf_file}",
                "explanation": f"Inspect conflict markers (<<<<<<< / ======= / >>>>>>>) in {conf_file}."
            }
        ],
        "rollback_cmd": "git rebase --abort"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_rebase_clean_continue(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    step_cur = rng.randint(2, 5)
    step_total = step_cur + rng.randint(0, 2)
    resolved_file = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op=f"REBASE in progress (step {step_cur}/{step_total}) onto origin/main",
        conflicts=None,
        staged="+0 ~1 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 2, behind 1)",
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        reflog=[f"0: {sha} rebase (step {step_cur}): continue"]
    )

    intents = [
        f"I resolved the conflict in {resolved_file} and staged it, now continue the rebase",
        "Conflicts are resolved, resume rebase",
        "Continue git rebase after resolving conflicts",
        "Finish current rebase step and proceed",
    ]

    plan = {
        "root_cause": f"Rebase conflicts resolved and staged; rebase is ready to proceed to step {step_cur + 1}.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git rebase --continue",
                "explanation": "Continue the rebase operation now that all conflicts are resolved."
            }
        ],
        "rollback_cmd": "git rebase --abort"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_merge_clean_continue(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    merge_sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op=f"MERGE in progress (merging {merge_sha})",
        conflicts=None,
        staged="+0 ~2 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        reflog=[f"0: {sha} merge commit in progress"]
    )

    intents = [
        "All merge conflicts are resolved and staged, complete the merge",
        "Finish merge commit",
        "Complete merge in progress",
    ]

    plan = {
        "root_cause": f"Merge from {merge_sha} has all changes staged with zero conflicts remaining.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git commit --no-edit",
                "explanation": "Complete the in-progress merge commit using the default merge message."
            }
        ],
        "rollback_cmd": "git merge --abort"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_cherry_pick_conflict(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    cp_sha = random_sha(rng)
    conf_file = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op=f"CHERRY-PICK in progress ({cp_sha})",
        conflicts=[f'"{conf_file}" (both_modified)'],
        staged="+0 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"Cherry-pick of {cp_sha[:7]} failed with conflict in {conf_file}",
        "Conflict while cherry-picking commit",
        f"Cherry pick stopped on conflict, show diff or abort",
    ]

    plan = {
        "root_cause": f"Cherry-pick of {cp_sha[:7]} paused due to conflict in {conf_file}.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git diff {conf_file}",
                "explanation": f"View conflicting lines in {conf_file}."
            }
        ],
        "rollback_cmd": "git cherry-pick --abort"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_detached_head_dirty(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    sha = random_sha(rng)
    rec_branch = f"recovery/{sha}"

    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged=f"~{rng.randint(1, 3)} -0",
        untracked=rng.randint(0, 2),
        stashes=rng.randint(0, 1),
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        "I accidentally made changes in detached HEAD state, how do I save them?",
        "You are in 'detached HEAD' state, turn this into a new branch",
        "Save my work from detached HEAD",
        "Keep detached HEAD commits on a real branch",
    ]

    plan = {
        "root_cause": f"Working in detached HEAD at {sha} with uncommitted modifications.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git switch -c {rec_branch}",
                "explanation": f"Create and switch to branch '{rec_branch}' to preserve all work."
            }
        ],
        "rollback_cmd": f"git switch - && git branch -D {rec_branch}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_detached_head_clean(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        "I am in detached HEAD, take me back to my previous branch",
        "How do I exit detached HEAD mode?",
        "Get me out of detached HEAD",
        "Return to the branch I was working on before",
    ]

    plan = {
        "root_cause": f"HEAD is detached at commit {sha} with a clean working tree.",
        "risk_tier": "READ_ONLY",
        "execution_steps": [
            {
                "cmd": "git switch -",
                "explanation": "Switch back to the previously checked-out branch."
            }
        ],
        "rollback_cmd": f"git checkout {sha}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_dirty_tree_preventing_pull(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    mod_file = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~2 -0",
        untracked=1,
        tracking=f"origin/{branch} (ahead 0, behind {rng.randint(2, 5)})",
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"Your local changes to {mod_file} would be overwritten by merge, please commit or stash them",
        "Git pull fails because I have uncommitted local changes",
        "Cannot pull upstream because of modified files",
        "Safely update branch while keeping local uncommitted changes",
    ]

    plan = {
        "root_cause": "Local uncommitted changes prevent fast-forward or rebase pull from remote.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": 'git stash push -u -m "tsugi: auto-stash before pull"',
                "explanation": "Safely stash modified and untracked files away."
            },
            {
                "cmd": "git pull --rebase",
                "explanation": "Replay local branch on top of updated upstream."
            },
            {
                "cmd": "git stash pop",
                "explanation": "Re-apply stashed modifications on top of updated code."
            }
        ],
        "rollback_cmd": "git reset --hard HEAD@{1} && git stash pop"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_accidental_commit_on_main(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    sha = random_sha(rng)
    feat_branch = random_branch(rng)
    main_name = rng.choice(["main", "master"])

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {main_name} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        tracking=f"origin/{main_name} (ahead 1, behind 0)",
        recent_commits=[
            f"{sha} {rng.choice(COMMIT_SUMMARIES)}",
            f"{random_sha(rng)} Previous stable commit"
        ]
    )

    intents = [
        f"I committed directly to {main_name} by accident, move this commit to {feat_branch}",
        f"Accidentally committed on {main_name}, move commit to new feature branch",
        f"Move latest commit from {main_name} to {feat_branch} and reset {main_name} to match origin",
    ]

    plan = {
        "root_cause": f"1 unpushed commit made on protected '{main_name}' branch that belongs on a feature branch.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git branch {feat_branch}",
                "explanation": f"Create '{feat_branch}' at current HEAD so commit is preserved."
            },
            {
                "cmd": f"git reset --hard origin/{main_name}",
                "explanation": f"Reset local {main_name} back to match remote origin/{main_name} cleanly."
            },
            {
                "cmd": f"git switch {feat_branch}",
                "explanation": f"Switch to '{feat_branch}' where the commit is now located."
            }
        ],
        "rollback_cmd": f"git switch {main_name} && git reset --hard {feat_branch}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_diverged_branch(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    ahead = rng.randint(1, 3)
    behind = rng.randint(2, 6)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead {ahead}, behind {behind})",
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        "Updates were rejected because the tip of your current branch is behind its remote counterpart",
        "Git push rejected non fast forward",
        f"How do I sync diverged {branch} with origin without destroying my commits?",
        "Branch diverged, pull changes cleanly",
    ]

    plan = {
        "root_cause": f"Local branch and remote tracking branch have diverged ({ahead} ahead, {behind} behind).",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git pull --rebase origin {branch}",
                "explanation": f"Fetch remote commits and replay local {ahead} commit(s) on top for clean linear history."
            }
        ],
        "rollback_cmd": "git reset --hard ORIG_HEAD"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_reflog_hard_reset_recovery(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    current_sha = random_sha(rng)
    lost_sha = random_sha(rng)
    rec_branch = f"recovered-work-{current_sha[:4]}"

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({current_sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        safe_rollback_target=f"HEAD@{{1}} ({lost_sha})",
        recent_commits=[f"{current_sha} Old commit"],
        reflog=[
            f"0: {current_sha} reset: moving to HEAD~3",
            f"1: {lost_sha} commit: {rng.choice(COMMIT_SUMMARIES)}"
        ]
    )

    intents = [
        "I accidentally ran git reset --hard and lost my unpushed commits, can I get them back?",
        "Recover lost commits after hard reset",
        "Undo git reset --hard HEAD~3",
        "Reflog recovery for deleted commits",
    ]

    plan = {
        "root_cause": f"Hard reset displaced branch HEAD from {lost_sha} to {current_sha}; commits still exist in reflog.",
        "risk_tier": "MUTATING_DANGEROUS",
        "execution_steps": [
            {
                "cmd": f"git branch {rec_branch} HEAD@{{1}}",
                "explanation": f"Create safety branch '{rec_branch}' pointing to lost commit {lost_sha}."
            },
            {
                "cmd": "git reset --hard HEAD@{1}",
                "explanation": f"Restore current branch HEAD back to pre-reset commit {lost_sha}."
            }
        ],
        "rollback_cmd": f"git reset --hard {current_sha}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_sensitive_staged_file(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    secret = rng.choice(SECRET_FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+1 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"I staged {secret} with API keys by mistake, unstage it before commit",
        f"Unstage {secret} without deleting the file from disk",
        "How do I unstage sensitive credentials before committing?",
        f"Remove {secret} from git index",
    ]

    plan = {
        "root_cause": f"Sensitive file '{secret}' was inadvertently staged for commit.",
        "risk_tier": "READ_ONLY",
        "execution_steps": [
            {
                "cmd": f"git restore --staged {secret}",
                "explanation": f"Remove '{secret}' from the Git staging index while keeping disk contents intact."
            }
        ],
        "rollback_cmd": f"git add {secret}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_untracked_collision_switch(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    target = rng.choice(["main", "develop", "staging"])
    sha = random_sha(rng)
    file_name = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=1,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"The following untracked working tree files would be overwritten by checkout: {file_name}",
        f"Cannot switch to {target} because untracked file exists",
        "Branch switch blocked by untracked file",
    ]

    plan = {
        "root_cause": f"Untracked local file '{file_name}' collides with a tracked file in target branch.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": 'git stash push -u -m "tsugi: stash untracked before switch"',
                "explanation": "Safely stash untracked files into stash storage instead of deleting."
            },
            {
                "cmd": f"git switch {target}",
                "explanation": f"Switch to target branch '{target}' cleanly."
            }
        ],
        "rollback_cmd": f"git switch {branch} && git stash pop"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_no_upstream_push(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        "The current branch has no upstream branch. To push, use git push --set-upstream",
        "How do I push a newly created local branch?",
        "Git push fails with fatal: The current branch has no upstream branch",
        "Publish new branch to remote origin",
    ]

    plan = {
        "root_cause": f"Local branch '{branch}' has no remote tracking branch configured.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git push --set-upstream origin {branch}",
                "explanation": f"Push '{branch}' to origin and configure upstream tracking."
            }
        ],
        "rollback_cmd": f"git push origin --delete {branch}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_undo_last_commit(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        "Undo last commit but keep my changes in the working directory",
        "Uncommit previous commit without losing edits",
        "How do I undo my last commit?",
        "Soft reset last commit",
    ]

    plan = {
        "root_cause": "User requested to reverse the last commit while preserving changes as unstaged edits.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git reset HEAD~1",
                "explanation": "Move HEAD back one commit; changes are preserved as unstaged modifications."
            }
        ],
        "rollback_cmd": "git commit -C ORIG_HEAD"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_force_push_lease(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 1, behind 1)",
        recent_commits=[f"{sha} Rebased feature commit"]
    )

    intents = [
        "Force push my rebased feature branch to remote",
        f"I rebased {branch}, how do I push safely?",
        "Update remote branch after interactive rebase",
        "Force push without overwriting teammates' work",
    ]

    plan = {
        "root_cause": f"Rebased history on '{branch}' requires force push to remote.",
        "risk_tier": "HISTORY_REWRITE",
        "execution_steps": [
            {
                "cmd": f"git push --force-with-lease origin {branch}",
                "explanation": f"Push rewritten history to '{branch}' using --force-with-lease to protect remote commits."
            }
        ],
        "rollback_cmd": f"git push origin {branch} --force-with-lease"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_amend_last_commit(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    staged_file = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~1 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"I forgot to include {staged_file} in the previous commit, add it without making a new commit",
        "Amend last commit with staged changes",
        "Combine staged change into the most recent commit",
        "Add missed file to last commit",
    ]

    plan = {
        "root_cause": f"Staged modification in '{staged_file}' intended for absorption into previous commit.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git commit --amend --no-edit",
                "explanation": "Incorporate currently staged changes into the HEAD commit without editing the commit message."
            }
        ],
        "rollback_cmd": "git reset --soft HEAD@{1}"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_unborn_repo_first_commit(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = rng.choice(["main", "master"])

    fact_sheet = format_repo_state(
        head=f"UNBORN ({branch}, no commits yet)",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=rng.randint(2, 5),
    )

    intents = [
        "Brand new repository, create the initial commit",
        "How do I make my first commit in this empty repo?",
        "Initial commit with project files",
        "Track files and commit in unborn repo",
    ]

    plan = {
        "root_cause": "Empty Git repository with untracked files awaiting initial commit.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git add .",
                "explanation": "Stage all workspace files for the initial commit."
            },
            {
                "cmd": 'git commit -m "Initial commit"',
                "explanation": "Create the root commit of the repository."
            }
        ],
        "rollback_cmd": "git rm -r --cached ."
    }

    return fact_sheet, rng.choice(intents), plan


def incident_discard_unstaged_file(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    file_name = rng.choice(FILES)

    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )

    intents = [
        f"Discard changes in {file_name} and revert it back to HEAD",
        f"Undo unstaged edits in {file_name}",
        f"Revert {file_name} to clean version",
        f"Throw away modifications in {file_name}",
    ]

    plan = {
        "root_cause": f"Unstaged modifications in '{file_name}' to be discarded.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git restore {file_name}",
                "explanation": f"Discard unstaged working directory changes in '{file_name}', restoring it to HEAD."
            }
        ],
        "rollback_cmd": "git status"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_bisect_abort(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    sha = random_sha(rng)

    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op="BISECT in progress",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        recent_commits=[f"{sha} Testing bisect step"]
    )

    intents = [
        "Stop git bisect and return to my branch",
        "Cancel bisect session",
        "Abort git bisect",
        "End bisecting",
    ]

    plan = {
        "root_cause": "Active git bisect session that user wishes to cancel.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git bisect reset",
                "explanation": "End the bisect session and return HEAD to the original branch before bisecting."
            }
        ],
        "rollback_cmd": "git bisect reset"
    }

    return fact_sheet, rng.choice(intents), plan


def incident_repl_keep_unstaged_instead(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    files = rng.sample(FILES, 2)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~2 -0",
        untracked=0,
        unstaged_files=[f"M {f}" for f in files],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )
    history = [
        ("Switch to main and pull latest changes", "Stash modified files and switch to main")
    ]
    intents = [
        "Wait, keep my unstaged changes instead without stashing them",
        "Don't stash, keep my working directory edits and switch branch",
        "Instead of stashing, bring my unstaged modifications along to main",
    ]
    plan = {
        "root_cause": "User requested switching branches while carrying over unstaged working directory changes.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git switch -m main",
                "explanation": "Switch to branch 'main' and merge local uncommitted changes into the destination tree.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": f"git switch -m {branch}",
        "confidence": 0.96
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_only_stage_auth_and_stash_rest(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    chosen = rng.sample(FILES, 3)
    target_file = chosen[0]
    other_files = chosen[1:]
    all_files = [target_file] + other_files
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged=f"~{len(all_files)} -0",
        untracked=0,
        unstaged_files=[f"M {f}" for f in all_files],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )
    history = [
        ("Prepare commit for all modified files", "Stage all working modifications into index")
    ]
    intents = [
        f"Wait, only stage {target_file} and stash the rest",
        f"Only stage {target_file} and stash other unstaged modifications",
        f"Don't stage everything—only stage {target_file} and stash the remaining files",
    ]
    plan = {
        "root_cause": f"Selective staging of {target_file} while stashing remaining modified files.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git add {target_file}",
                "explanation": f"Stage {target_file} for commit.",
                "requires_confirmation": False
            },
            {
                "cmd": f"git stash push -m \"wip: stash remaining edits\" -- {' '.join(other_files)}",
                "explanation": "Stash the remaining unstaged files into stash storage.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": f"git restore --staged {target_file} && git stash pop",
        "confidence": 0.95
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_skip_rebase_instead_of_abort(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    conf_file = rng.choice(FILES)
    step_cur = rng.randint(2, 4)
    step_total = step_cur + 2
    fact_sheet = format_repo_state(
        head=f"DETACHED at {sha}",
        ongoing_op=f"REBASE in progress (step {step_cur}/{step_total}) onto origin/main",
        conflicts=[f'"{conf_file}" (both_modified)'],
        staged="+0 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 3, behind 2)",
        unstaged_files=[f"M {conf_file}"],
        conflict_previews=[
            f"CONFLICT_PREVIEW for \"{conf_file}\" (ours<HEAD> vs theirs<origin/main>):\n<<<<<<< HEAD\n  old_impl();\n=======\n  new_impl();\n>>>>>>> origin/main"
        ],
        incoming_commits=[f"{random_sha(rng)} {rng.choice(COMMIT_SUMMARIES)}"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )
    history = [
        ("Rebase conflict encountered", "Conflict in " + conf_file + "; abort or resolve")
    ]
    intents = [
        "Don't abort the rebase—I want to skip this commit and keep rebasing onto main",
        "Skip this conflicting commit and continue rebase instead of aborting",
        "Do not abort, skip this commit and proceed with the rest of the rebase",
    ]
    plan = {
        "root_cause": f"User elected to drop/skip conflicted commit at step {step_cur}/{step_total} and continue rebase.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": "git rebase --skip",
                "explanation": "Skip applying current commit and continue rebasing remaining commits onto main.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": "git rebase --abort",
        "confidence": 0.98
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_restore_file_without_resetting_staged(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    staged_file = rng.choice(FILES)
    target_file = "src/api/handler.rs"
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~1 -0 R0",
        unstaged="~1 -0",
        untracked=0,
        staged_files=[f"M {staged_file}"],
        unstaged_files=[f"M {target_file}"],
        recent_commits=[
            f"{sha} {rng.choice(COMMIT_SUMMARIES)}",
            f"{random_sha(rng)} {rng.choice(COMMIT_SUMMARIES)}",
            f"{random_sha(rng)} {rng.choice(COMMIT_SUMMARIES)}"
        ]
    )
    history = [
        ("Review my staged work", f"1 file staged ({staged_file}), 1 unstaged ({target_file})")
    ]
    intents = [
        f"Undo the changes in {target_file} from 2 commits ago without resetting my staged work",
        f"Restore {target_file} from HEAD~2 but keep my staged {staged_file} intact",
        f"Revert changes in {target_file} to 2 commits ago without affecting staged changes",
    ]
    plan = {
        "root_cause": f"Restoring specific file '{target_file}' from revision HEAD~2 while keeping staged '{staged_file}' intact.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git restore --source=HEAD~2 --worktree {target_file}",
                "explanation": f"Restore working tree version of '{target_file}' to HEAD~2 state without touching staged index.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": f"git checkout HEAD -- {target_file}",
        "confidence": 0.96
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_take_incoming_for_config_keep_ours_for_code(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    merge_sha = random_sha(rng)
    cfg_file, code_file = rng.sample(FILES, 2)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op=f"MERGE in progress (merging {merge_sha})",
        conflicts=[f'"{cfg_file}" (both_modified)', f'"{code_file}" (both_modified)'],
        staged="+0 ~0 -0 R0",
        unstaged="~2 -0",
        untracked=0,
        unstaged_files=[f"M {cfg_file}", f"M {code_file}"],
        incoming_commits=[f"{merge_sha} Update {cfg_file}"],
        conflict_previews=[
            f"CONFLICT_PREVIEW for \"{cfg_file}\" (ours<HEAD> vs theirs<incoming>):\n<<<<<<< HEAD\n  old_val = 1\n=======\n  new_val = 2\n>>>>>>> incoming"
        ]
    )
    history = [
        ("Automatic merge stopped on conflicts", f"Conflicts in {cfg_file} and {code_file}")
    ]
    intents = [
        f"Take incoming changes from upstream for {cfg_file}, but keep our changes for {code_file}",
        f"For {cfg_file} use theirs, but for {code_file} use ours",
        f"Accept theirs for {cfg_file} and accept ours for {code_file}",
    ]
    plan = {
        "root_cause": f"Granular multi-file conflict resolution: accept upstream version of {cfg_file} and local version of {code_file}.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git checkout --theirs {cfg_file}",
                "explanation": f"Accept upstream version of {cfg_file} to resolve conflict.",
                "requires_confirmation": False
            },
            {
                "cmd": f"git add {cfg_file}",
                "explanation": f"Stage resolved {cfg_file}.",
                "requires_confirmation": False
            },
            {
                "cmd": f"git checkout --ours {code_file}",
                "explanation": f"Retain local working branch version of {code_file}.",
                "requires_confirmation": False
            },
            {
                "cmd": f"git add {code_file}",
                "explanation": f"Stage resolved {code_file}.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": "git merge --abort",
        "confidence": 0.98
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_clean_untracked_logs_keep_code(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    code_file = rng.choice(FILES)
    log_files = ["debug.log", "test_output.log"]
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~1 -0",
        untracked=2,
        unstaged_files=[f"M {code_file}"],
        untracked_files=log_files,
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )
    history = [
        ("Check git status", f"Modified {code_file} and 2 untracked log files")
    ]
    intents = [
        "Only discard the untracked log files, don't touch my modified code",
        "Delete untracked log files without resetting my modified source files",
        "Clean only debug.log and test_output.log, keep working tree edits",
    ]
    plan = {
        "root_cause": "Targeted deletion of untracked log files while strictly protecting modified code.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git clean -f -- {' '.join(log_files)}",
                "explanation": "Force remove specified untracked log files while leaving modified files untouched.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": "git status",
        "confidence": 0.95
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_repl_fast_forward_upstream(rng: random.Random) -> Tuple[str, str, Dict[str, Any], List[Tuple[str, str]]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    inc_sha1 = random_sha(rng)
    inc_sha2 = random_sha(rng)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op="NONE",
        staged="+0 ~0 -0 R0",
        unstaged="~0 -0",
        untracked=0,
        tracking=f"origin/{branch} (ahead 0, behind 2)",
        incoming_commits=[
            f"{inc_sha1} {rng.choice(COMMIT_SUMMARIES)}",
            f"{inc_sha2} {rng.choice(COMMIT_SUMMARIES)}"
        ],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"]
    )
    history = [
        ("Check tracking status", "Branch is 2 commits behind origin/" + branch)
    ]
    intents = [
        "Fast-forward the branch without creating a merge commit",
        "Update branch with upstream using fast-forward only",
        "Fast forward my branch to match upstream remote",
    ]
    plan = {
        "root_cause": f"Branch '{branch}' is strictly 2 commits behind upstream; fast-forward merge is possible without merge commit.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git merge --ff-only origin/{branch}",
                "explanation": f"Fast-forward branch to match origin/{branch} without creating a merge commit.",
                "requires_confirmation": False
            }
        ],
        "rollback_cmd": f"git reset --hard {sha}",
        "confidence": 0.97
    }
    return fact_sheet, rng.choice(intents), plan, history


def incident_submodule_uninit_or_dirty(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    total = rng.randint(1, 3)
    uninit = rng.randint(1, total)
    dirty = 0 if uninit == total else rng.randint(0, total - uninit)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        submodules=f"{total} total ({uninit} uninitialized, {dirty} dirty)",
        remotes=["origin:https://github.com/enterprise/monorepo.git"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        "Submodule directory is empty after pulling, initialize and update submodules",
        "Fix uninitialized submodules recursively",
        "Sync and fetch missing submodule commits",
    ]
    plan = {
        "root_cause": f"{uninit} submodule(s) are uninitialized after checkout or pull.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {"cmd": "git submodule sync --recursive", "explanation": "Synchronize submodule remote URLs from .gitmodules."},
            {"cmd": "git submodule update --init --recursive", "explanation": "Initialize and check out all nested submodules at recorded SHAs."},
        ],
        "rollback_cmd": "git submodule status --recursive",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_worktree_prune_or_create(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    hotfix_branch = f"hotfix/urgent-{rng.randint(10, 99)}"
    wt_count = rng.randint(2, 4)
    dirty = rng.randint(1, 3)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        unstaged=f"~{dirty} -0",
        worktrees=wt_count,
        branches=[branch, "main", "develop", f"origin/{branch}"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    if rng.random() < 0.5:
        intents = [
            "Prune deleted linked worktree metadata",
            "Clean up stale worktrees that were deleted from disk",
        ]
        plan = {
            "root_cause": "Stale worktree administrative entries remain after directory removal.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": "git worktree prune -v", "explanation": "Prune stale worktree metadata without affecting active directories."}
            ],
            "rollback_cmd": "git worktree list",
        }
    else:
        intents = [
            f"I need to inspect main in parallel without disturbing my dirty worktree on {branch}",
            "Create a linked worktree for main while keeping my uncommitted edits here",
        ]
        plan = {
            "root_cause": f"Active dirty working tree on {branch}; linked worktree avoids stashing or branch switching.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git worktree add ../{hotfix_branch.replace('/', '-')} main", "explanation": "Check out main in a sibling linked worktree directory."}
            ],
            "rollback_cmd": f"git worktree remove ../{hotfix_branch.replace('/', '-')}",
        }
    return fact_sheet, rng.choice(intents), plan


def incident_shallow_clone_unshallow(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        is_shallow=True,
        remotes=["origin:https://github.com/enterprise/service.git"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        "Merge base not found because repository is a shallow clone, fetch full history",
        "Convert shallow CI clone into full commit history",
        "Unshallow this repository so I can run git bisect and merge-base",
    ]
    plan = {
        "root_cause": "Repository is a shallow clone with truncated commit history preventing merge-base and history analysis.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {"cmd": "git fetch --unshallow", "explanation": "Fetch complete commit history from origin."}
        ],
        "rollback_cmd": "git status",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_large_file_staged_unstage(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    big_file = rng.choice(["artifacts/model.bin", "data/dump.sql", "dist/bundle.tar.gz"])
    size_mb = rng.randint(18, 120)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        staged="+1 ~0 -0 R0",
        staged_files=[f"A {big_file}"],
        large_files=[f"{big_file} ({size_mb}MB)"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        f"GitHub rejected push or pre-commit warned about large staged file {big_file}, unstage it",
        f"Remove oversized binary {big_file} from staging without deleting from disk",
    ]
    plan = {
        "root_cause": f"Oversized file '{big_file}' ({size_mb}MB) staged in index without Git LFS.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {"cmd": f"git restore --staged {big_file}", "explanation": f"Unstage '{big_file}' while keeping file intact on disk."}
        ],
        "rollback_cmd": f"git add {big_file}",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_revert_conflict(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    rev_sha = random_sha(rng)
    conf_file = rng.choice(FILES)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        ongoing_op=f"REVERT in progress ({rev_sha})",
        conflicts=[f'"{conf_file}" (both_modified)'],
        unstaged="~1 -0",
        unstaged_files=[f"M {conf_file}"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    if rng.random() < 0.5:
        intents = [f"Git revert of {rev_sha} stopped with conflict in {conf_file}", "Inspect revert conflict"]
        plan = {
            "root_cause": f"Active git revert of {rev_sha} paused on conflict in {conf_file}.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [{"cmd": f"git diff {conf_file}", "explanation": f"Inspect conflict markers in {conf_file}."}],
            "rollback_cmd": "git revert --abort",
        }
    else:
        intents = ["Abort the failed git revert and return to clean branch", "Cancel revert in progress"]
        plan = {
            "root_cause": f"Aborting conflicted git revert of {rev_sha}.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [{"cmd": "git revert --abort", "explanation": "Abort revert and restore pre-revert HEAD."}],
            "rollback_cmd": "git status",
        }
    return fact_sheet, rng.choice(intents), plan


def incident_rebase_onto_moved_base(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    old_base = f"feature/parent-{rng.randint(1, 50)}"
    new_base = rng.choice(["main", "origin/main", "develop"])
    sha = random_sha(rng)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        branches=[branch, old_base, new_base, f"origin/{branch}"],
        tracking=f"origin/{branch} (ahead 2, behind 0)",
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        f"Move my commits on {branch} off {old_base} and transplant them onto {new_base}",
        f"Rebase {branch} onto {new_base} excluding old parent {old_base}",
    ]
    plan = {
        "root_cause": f"Branch '{branch}' carries commits from '{old_base}' that should be excluded while replaying onto '{new_base}'.",
        "risk_tier": "HISTORY_REWRITE",
        "execution_steps": [
            {
                "cmd": f"git rebase --onto {new_base} {old_base} {branch}",
                "explanation": f"Transplant commits unique to {branch} since {old_base} onto {new_base}.",
                "requires_confirmation": True,
            }
        ],
        "rollback_cmd": "git reset --hard ORIG_HEAD",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_wip_cleanup_before_pr(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    base_branch = rng.choice(["main", "origin/main"])
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        branches=[branch, "main", "origin/main"],
        graph_signal="WIP/fixup commits detected in recent history",
        recent_commits=[
            f"{sha} WIP: debugging auth",
            f"{random_sha(rng)} fixup! implement handler",
            f"{random_sha(rng)} feat: implement handler",
        ],
    )
    intents = [
        f"Clean up WIP and fixup commits on {branch} by autosquashing against {base_branch}",
        f"Squash fixup commits on {branch} before opening PR to {base_branch}",
    ]
    plan = {
        "root_cause": "Branch contains WIP/fixup commits requiring autosquash before PR review.",
        "risk_tier": "HISTORY_REWRITE",
        "execution_steps": [
            {
                "cmd": f"git rebase -i --autosquash {base_branch}",
                "explanation": f"Automatically fold fixup!/squash! commits against {base_branch}.",
                "requires_confirmation": True,
            }
        ],
        "rollback_cmd": "git reset --hard ORIG_HEAD",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_multi_remote_sync(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    remote = rng.choice(["upstream", "fork", "company"])
    ahead = rng.randint(1, 3)
    behind = rng.randint(1, 4)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        tracking=f"{remote}/{branch} (ahead {ahead}, behind {behind})",
        remotes=[
            f"origin:https://github.com/dev/fork.git",
            f"{remote}:https://github.com/org/core.git",
        ],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        f"Sync {branch} with its tracked remote {remote} without losing local commits",
        f"Pull latest changes from {remote}/{branch} cleanly using rebase",
    ]
    plan = {
        "root_cause": f"Branch '{branch}' tracks non-origin remote '{remote}/{branch}' ({ahead} ahead, {behind} behind).",
        "risk_tier": "HISTORY_REWRITE",
        "execution_steps": [
            {
                "cmd": f"git pull --rebase {remote} {branch}",
                "explanation": f"Replay local commits onto updated {remote}/{branch}.",
                "requires_confirmation": True,
            }
        ],
        "rollback_cmd": "git rebase --abort",
    }
    return fact_sheet, rng.choice(intents), plan


def incident_shallow_clone_normal_work(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    target = rng.choice(FILES)
    fact_sheet = format_repo_state(
        head=f"ATTACHED to {branch} ({sha})",
        is_shallow=True,
        staged="+1 ~0 -0 R0",
        staged_files=[f"A {target}"],
        remotes=["origin:https://github.com/enterprise/monorepo.git"],
        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
    )
    intents = [
        f"Unstage {target} without changing clone depth",
        f"Remove {target} from staging area in this shallow repo",
    ]
    plan = {
        "root_cause": f"User wants to unstage '{target}' in a shallow clone without fetching full history.",
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": [
            {
                "cmd": f"git restore --staged {target}",
                "explanation": f"Unstage {target} while preserving edits on disk and keeping shallow clone intact.",
                "requires_confirmation": False,
            }
        ],
        "rollback_cmd": f"git add {target}",
    }
    return fact_sheet, rng.choice(intents), plan


INCIDENT_GENERATORS = [
    incident_merge_conflict,
    incident_rebase_conflict,
    incident_rebase_clean_continue,
    incident_merge_clean_continue,
    incident_cherry_pick_conflict,
    incident_detached_head_dirty,
    incident_detached_head_clean,
    incident_dirty_tree_preventing_pull,
    incident_accidental_commit_on_main,
    incident_diverged_branch,
    incident_reflog_hard_reset_recovery,
    incident_sensitive_staged_file,
    incident_untracked_collision_switch,
    incident_no_upstream_push,
    incident_undo_last_commit,
    incident_force_push_lease,
    incident_amend_last_commit,
    incident_unborn_repo_first_commit,
    incident_discard_unstaged_file,
    incident_bisect_abort,
    incident_repl_keep_unstaged_instead,
    incident_repl_only_stage_auth_and_stash_rest,
    incident_repl_skip_rebase_instead_of_abort,
    incident_repl_restore_file_without_resetting_staged,
    incident_repl_take_incoming_for_config_keep_ours_for_code,
    incident_repl_clean_untracked_logs_keep_code,
    incident_repl_fast_forward_upstream,
    incident_submodule_uninit_or_dirty,
    incident_worktree_prune_or_create,
    incident_shallow_clone_unshallow,
    incident_large_file_staged_unstage,
    incident_revert_conflict,
    incident_rebase_onto_moved_base,
    incident_wip_cleanup_before_pr,
    incident_multi_remote_sync,
    incident_shallow_clone_normal_work,
]


# ─────────────────────────────────────────────────────────────────────────────
# Task B: Atomic Commit Splitting Generator (tsugi_split.gbnf schema)
# ─────────────────────────────────────────────────────────────────────────────

def generate_split_task(rng: random.Random) -> Dict[str, Any]:
    """Generates atomic commit splitting training examples conforming to tsugi_split.gbnf."""
    num_commits = rng.randint(2, 3)
    mod_suffix = rng.choice(["v2", "core", "service", "handler", "client", "util"])
    categories = [
        ("feat", "auth", ["src/auth.ts", "src/services/payment.ts", f"src/auth/{mod_suffix}.ts"], f"feat(auth): implement authentication and {mod_suffix} validation"),
        ("feat", "api", [f"src/routes/{mod_suffix}.ts", "src/api/handler.rs", f"app/api/{mod_suffix}.py"], f"feat(api): add {mod_suffix} endpoint and request handling"),
        ("docs", "readme", ["README.md", "docs/api.md", "docs/architecture.md"], "docs(readme): update API documentation and getting started guide"),
        ("test", "core", ["tests/integration_test.rs", f"tests/{mod_suffix}_test.py", f"src/{mod_suffix}.test.ts"], f"test(core): add {mod_suffix} unit and integration test coverage"),
        ("chore", "deps", ["package.json", "Cargo.toml", "pyproject.toml"], "chore(deps): bump dependencies and build configuration"),
        ("style", "ui", ["src/styles/theme.css", "src/components/Header.tsx", "frontend/src/App.tsx"], "style(ui): adjust dark mode styling and theme variables"),
        ("refactor", "storage", ["pkg/storage/s3.go", "internal/server/server.go", f"lib/{mod_suffix}.rs"], f"refactor(storage): modularize {mod_suffix} storage layer"),
        ("ci", "actions", [".github/workflows/ci.yml", "Dockerfile", "docker-compose.yml"], "ci(actions): streamline build and containerization workflows"),
        ("feat", "db", ["migrations/0002_add_index.sql", f"migrations/0003_{mod_suffix}.sql"], f"feat(db): add {mod_suffix} schema migration"),
    ]
    chosen = rng.sample(categories, num_commits)
    all_files = []
    commits_json = []

    for c_type, scope, files, msg in chosen:
        commit_files = rng.sample(files, rng.randint(1, min(2, len(files))))
        for f in commit_files:
            status = rng.choice(["modified", "added", "deleted"])
            adds = rng.randint(5, 50)
            dels = rng.randint(0, 20)
            all_files.append({
                "path": f,
                "status": status,
                "additions": adds,
                "deletions": dels,
                "preview": f"// Changes in {f}\n+// Added {scope} functionality\n-// Legacy code"
            })
        commits_json.append({
            "commit_type": c_type,
            "scope": scope,
            "message": msg,
            "explanation": f"Cluster related {c_type} changes for {scope} subsystem.",
            "files": commit_files
        })

    if rng.random() < 0.2:
        unassigned = rng.choice([".env.local", "debug.log", "scratch.tmp"])
        all_files.append({
            "path": unassigned,
            "status": "untracked",
            "additions": 3,
            "deletions": 0,
            "preview": "+DEBUG=true"
        })

    user_lines = ["Cluster these changed files into logical, atomic commits:\n"]
    for f in all_files:
        user_lines.append(f'- file: "{f["path"]}" ({f["status"]}, +{f["additions"]}, -{f["deletions"]})')
        user_lines.append("  diff preview:")
        for pl in f["preview"].split("\n")[:4]:
            user_lines.append(f"    {pl}")

    assistant_json = {
        "summary": f"Split working tree changes into {len(commits_json)} logical Conventional Commits",
        "commits": commits_json
    }

    return {
        "messages": [
            {"role": "system", "content": SPLIT_SYSTEM_PROMPT},
            {"role": "user", "content": "\n".join(user_lines)},
            {"role": "assistant", "content": json.dumps(assistant_json, indent=2)}
        ]
    }


# ─────────────────────────────────────────────────────────────────────────────
# Task C: Contextual Command Explanations Generator (tsugi explain)
# ─────────────────────────────────────────────────────────────────────────────

def _generate_parametric_explain_entry(rng: random.Random) -> Tuple[str, str, str, str]:
    """Generate diverse parameterized Git commands and explanations."""
    branch = random_branch(rng)
    base_branch = rng.choice(["main", "develop", "origin/main"])
    file_path = rng.choice(FILES)
    sha = random_sha(rng)
    depth = rng.randint(1, 5)
    remote = rng.choice(["origin", "upstream"])
    tag_or_ref = rng.choice([f"v1.{rng.randint(0, 9)}.0", sha])
    wt_dir = f"../wt-{rng.choice(['hotfix', 'review', 'patch'])}-{rng.randint(10, 99)}"

    templates = [
        (
            f"git rebase -i HEAD~{depth}",
            f"Interactive rebase for the last {depth} commits. Opens an editor allowing you to reorder, squash, edit commit messages, or drop commits before pushing.",
            "HISTORY_REWRITE",
            "git rebase --abort",
        ),
        (
            f"git rebase --onto {base_branch} {branch} feature/next",
            f"Transplants commits on feature/next created after {branch} directly onto {base_branch}, excluding intermediate {branch} commits.",
            "HISTORY_REWRITE",
            "git reset --hard ORIG_HEAD",
        ),
        (
            f"git push --force-with-lease {remote} {branch}",
            f"Safe force push to {remote}/{branch}. Updates the remote branch only if the remote ref still matches your last fetched ref, preventing accidental overwrites of teammate commits.",
            "HISTORY_REWRITE",
            "git reflog / git reset",
        ),
        (
            f"git reset --soft HEAD~{depth}",
            f"Soft reset moves HEAD back {depth} commit(s) while keeping all changes staged in the index, allowing you to amend or recombine commits.",
            "MUTATING_SAFE",
            "git commit -C ORIG_HEAD",
        ),
        (
            f"git reset --hard HEAD~{depth}",
            f"Hard reset moves HEAD back {depth} commit(s) and discards all staged and unstaged changes in tracked files. WARNING: uncommitted edits will be lost.",
            "MUTATING_DANGEROUS",
            "git reset --hard ORIG_HEAD",
        ),
        (
            f"git restore --staged {file_path}",
            f"Unstages changes in {file_path} from the Git index while preserving your edits in the working tree.",
            "MUTATING_SAFE",
            f"git add {file_path}",
        ),
        (
            f"git restore {file_path}",
            f"Discards unstaged working tree modifications in {file_path}, restoring it to match HEAD.",
            "MUTATING_DANGEROUS",
            f"git checkout HEAD -- {file_path}",
        ),
        (
            f"git worktree add {wt_dir} {branch}",
            f"Creates a linked worktree at '{wt_dir}' with '{branch}' checked out, enabling parallel work without switching branches or stashing.",
            "MUTATING_SAFE",
            f"git worktree remove {wt_dir}",
        ),
        (
            "git clean -fd",
            "Permanently deletes all untracked files and untracked directories from your working tree without moving them to trash.",
            "MUTATING_DANGEROUS",
            "None (permanently removed)",
        ),
        (
            "git submodule update --init --recursive",
            "Initializes, fetches, and checks out all registered submodules and nested submodules at the commit SHAs recorded by the parent repository.",
            "MUTATING_SAFE",
            "git submodule deinit -f --all",
        ),
        (
            f"git cherry-pick {sha}",
            f"Applies the exact patch introduced by commit {sha} onto your active branch as a new commit.",
            "MUTATING_SAFE",
            "git cherry-pick --abort",
        ),
        (
            f"git bisect start HEAD {tag_or_ref}",
            f"Begins a binary search between bad commit HEAD and known-good reference {tag_or_ref} to isolate the commit that introduced a regression.",
            "READ_ONLY",
            "git bisect reset",
        ),
        (
            f"git merge --squash {branch}",
            f"Applies all changes from {branch} and stages them as a single commit in your working tree without recording a merge commit.",
            "MUTATING_SAFE",
            "git reset --hard HEAD",
        ),
        (
            f"git fetch --prune {remote}",
            f"Fetches updates from {remote} and prunes stale remote-tracking branches deleted on the server.",
            "MUTATING_SAFE",
            f"git fetch {remote}",
        ),
    ]
    return rng.choice(templates)


def generate_explain_task(rng: random.Random) -> Dict[str, Any]:
    """Generates contextual command explanation training pairs aligned with explain.rs."""
    cmd, explanation, tier, rollback = _generate_parametric_explain_entry(rng)
    if rng.random() < 0.45:
        branch = random_branch(rng)
        sha = random_sha(rng)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            tracking=f"origin/{branch} (ahead {rng.randint(0, 3)}, behind {rng.randint(0, 3)})",
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        user_content = f"{fact_sheet}\n\nExplain what this command does and its risk in this repository: `{cmd}`"
    else:
        intents = [
            f"Explain what this command does and what is the risk: `{cmd}`",
            f"Explain what this command does: {cmd}",
            f"What does `{cmd}` do and what is the risk?",
            f"explain {cmd}",
        ]
        user_content = rng.choice(intents)

    answer = f"Command: `{cmd}`\nRisk Tier: {tier}\n\nExplanation:\n{explanation}\n\nRollback / Recovery: `{rollback}`"

    return {
        "messages": [
            {"role": "system", "content": EXPLAIN_SYSTEM_PROMPT},
            {"role": "user", "content": user_content},
            {"role": "assistant", "content": answer}
        ]
    }


# ─────────────────────────────────────────────────────────────────────────────
# Task D: File-Specific Operations (STAGED_FILES, UNSTAGED_FILES, CONFLICT_HUNKS)
# ─────────────────────────────────────────────────────────────────────────────

def generate_file_specific_task(rng: random.Random) -> Dict[str, Any]:
    """Generates file-specific Git resolution operations using repository state visibility."""
    branch = random_branch(rng)
    sha = random_sha(rng)
    staged_sample = rng.sample(FILES, rng.randint(2, 4))
    unstaged_sample = rng.sample([f for f in FILES if f not in staged_sample], rng.randint(2, 3))
    untracked_sample = rng.sample(SECRET_FILES + ["notes.txt", "scratch.rs"], rng.randint(1, 2))

    staged_files = [f"M {f}" for f in staged_sample]
    unstaged_files = [f"M {f}" for f in unstaged_sample]

    op_type = rng.choice(["unstage_specific", "restore_unstaged", "stage_specific", "conflict_ours_theirs"])

    if op_type == "unstage_specific":
        target = staged_sample[0]
        intent = f"Unstage {target} but keep other files staged"
        plan = {
            "root_cause": f"User requested selective unstaging of {target} while preserving remainder of staged index.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {
                    "cmd": f"git restore --staged {target}",
                    "explanation": f"Remove {target} from the index staging area while preserving working tree edits.",
                    "requires_confirmation": False
                }
            ],
            "rollback_cmd": f"git add {target}",
            "confidence": 0.98
        }
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            staged=f"+0 ~{len(staged_files)} -0 R0",
            unstaged=f"~{len(unstaged_files)} -0",
            untracked=len(untracked_sample),
            staged_files=staged_files,
            unstaged_files=unstaged_files,
            untracked_files=untracked_sample,
            branches=[branch, "main", f"origin/{branch}"]
        )

    elif op_type == "restore_unstaged":
        target = unstaged_sample[0]
        intent = f"Discard unstaged edits to {target}"
        plan = {
            "root_cause": f"User requested discarding working tree modifications for file {target}.",
            "risk_tier": "MUTATING_DANGEROUS",
            "execution_steps": [
                {
                    "cmd": f"git restore {target}",
                    "explanation": f"Permanently discard uncommitted modifications in {target}.",
                    "requires_confirmation": True
                }
            ],
            "rollback_cmd": "git status",
            "confidence": 0.96
        }
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            staged=f"+0 ~{len(staged_files)} -0 R0",
            unstaged=f"~{len(unstaged_files)} -0",
            untracked=len(untracked_sample),
            staged_files=staged_files,
            unstaged_files=unstaged_files,
            untracked_files=untracked_sample,
            branches=[branch, "main", f"origin/{branch}"]
        )

    elif op_type == "stage_specific":
        target = unstaged_sample[0]
        intent = f"Stage only {target}"
        plan = {
            "root_cause": f"User requested adding {target} to the staging area.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {
                    "cmd": f"git add {target}",
                    "explanation": f"Add {target} to index staging area.",
                    "requires_confirmation": False
                }
            ],
            "rollback_cmd": f"git restore --staged {target}",
            "confidence": 0.99
        }
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            staged=f"+0 ~{len(staged_files)} -0 R0",
            unstaged=f"~{len(unstaged_files)} -0",
            untracked=len(untracked_sample),
            staged_files=staged_files,
            unstaged_files=unstaged_files,
            untracked_files=untracked_sample,
            branches=[branch, "main", f"origin/{branch}"]
        )

    else:  # conflict_ours_theirs
        conf_file = rng.choice(FILES)
        choose_ours = rng.choice([True, False])
        side = "ours" if choose_ours else "theirs"
        intent = f"In {conf_file} resolve the conflict by keeping {side} version"
        plan = {
            "root_cause": f"Active merge conflict in {conf_file}. User resolved conflict in favor of --{side}.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {
                    "cmd": f"git checkout --{side} {conf_file}",
                    "explanation": f"Check out the {side} version of {conf_file} to resolve conflict markers.",
                    "requires_confirmation": False
                },
                {
                    "cmd": f"git add {conf_file}",
                    "explanation": f"Stage {conf_file} to mark conflict as resolved.",
                    "requires_confirmation": False
                }
            ],
            "rollback_cmd": f"git checkout --merge {conf_file}",
            "confidence": 0.98
        }
        hunk_preview = [
            f'CONFLICT_PREVIEW for "{conf_file}" (ours<HEAD> vs theirs<origin/main>):',
            "  <<<<<<< HEAD",
            "  const timeoutMs = 5000;",
            "  =======",
            "  const timeoutMs = 10000;",
            "  >>>>>>> origin/main"
        ]
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            ongoing_op=f"MERGE in progress (merging {random_sha(rng)})",
            conflicts=[f'"{conf_file}" (both_modified)'],
            staged="+0 ~0 -0 R0",
            unstaged="~1 -0",
            untracked=0,
            conflict_previews=hunk_preview,
            branches=[branch, "main", "origin/main"]
        )

    user_content = format_user_prompt(fact_sheet, intent)
    return {
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": user_content},
            {"role": "assistant", "content": json.dumps(plan, indent=2)}
        ]
    }


# ─────────────────────────────────────────────────────────────────────────────
# Task E: Agentic INSPECT -> PLAN / RESOLVE_CONFLICT / ASK_CLARIFICATION Generator
# ─────────────────────────────────────────────────────────────────────────────

def _find_tsugi_binary() -> Optional[Path]:
    repo_root = Path(__file__).resolve().parent.parent
    for cand in (
        repo_root / "target" / "release" / "tsugi.exe",
        repo_root / "target" / "release" / "tsugi",
        repo_root / "target" / "debug" / "tsugi.exe",
        repo_root / "target" / "debug" / "tsugi",
    ):
        if cand.exists():
            return cand
    return None


def _probe_real_repo_fact_sheet(repo_dir: Path, tsugi_bin: Optional[Path] = None) -> Optional[str]:
    """Use compiled `tsugi diagnose --json` (when available) to verify real Git repo topology."""
    import subprocess

    if tsugi_bin is None:
        return None
    try:
        res = subprocess.run(
            [str(tsugi_bin), "-C", str(repo_dir), "diagnose", "--json"],
            capture_output=True,
            text=True,
            timeout=5,
            check=True,
        )
        data = json.loads(res.stdout)
        head_info = data.get("head", {})
        if "Attached" in head_info:
            a = head_info["Attached"]
            head_str = f"ATTACHED to {a['branch']} ({a['commit_sha'][:7]})"
        elif "Detached" in head_info:
            d = head_info["Detached"]
            head_str = f"DETACHED at {d['commit_sha'][:7]}"
        else:
            u = head_info.get("Unborn", {"branch": "main"})
            head_str = f"UNBORN ({u['branch']}, no commits yet)"

        op_str = "NONE"
        op_data = data.get("ongoing_operation")
        if isinstance(op_data, dict):
            if "Merge" in op_data:
                op_str = f"MERGE in progress (merging {op_data['Merge']['merge_head'][:7]})"
            elif "Rebase" in op_data:
                r = op_data["Rebase"]
                mode = "INTERACTIVE_REBASE" if r.get("interactive") else "REBASE"
                cur, tot = r.get("current_step"), r.get("total_steps")
                prog = f" (step {cur}/{tot})" if cur and tot else ""
                onto = f" onto {r['onto_branch']}" if r.get("onto_branch") else ""
                op_str = f"{mode} in progress{prog}{onto}"
            elif "CherryPick" in op_data:
                op_str = f"CHERRY-PICK in progress ({op_data['CherryPick']['cherry_pick_head'][:7]})"
            elif "Revert" in op_data:
                op_str = f"REVERT in progress ({op_data['Revert']['revert_head'][:7]})"

        wt = data.get("working_tree", {})
        staged = f"+{wt.get('staged_new', 0)} ~{wt.get('staged_modified', 0)} -{wt.get('staged_deleted', 0)} R{wt.get('staged_renamed', 0)}"
        unstaged = f"~{wt.get('unstaged_modified', 0)} -{wt.get('unstaged_deleted', 0)}"
        conflicts = [
            f'"{c["path"]}" ({c.get("conflict_type", "both_modified").lower()})'
            for c in data.get("conflicts", [])
        ]
        tr = data.get("tracking")
        tracking_str = f"{tr['upstream']} (ahead {tr['ahead']}, behind {tr['behind']})" if tr else None
        commits = [f"{c['sha_short']} {c['message_oneline']}" for c in data.get("recent_commits", [])[:5]]

        return format_repo_state(
            head=head_str,
            ongoing_op=op_str,
            conflicts=conflicts or None,
            staged=staged,
            unstaged=unstaged,
            untracked=wt.get("untracked", 0),
            staged_files=wt.get("staged_files") or None,
            unstaged_files=wt.get("unstaged_files") or None,
            untracked_files=wt.get("untracked_files") or None,
            tracking=tracking_str,
            branches=data.get("branches") or None,
            recent_commits=commits or None,
        )
    except Exception:
        return None


def generate_real_git_incidents(rng: random.Random) -> List[Tuple[str, str, Dict[str, Any]]]:
    """Create ephemeral real Git repositories and extract verified fault-injected scenarios."""
    import subprocess
    import tempfile
    import os

    tsugi_bin = _find_tsugi_binary()
    results: List[Tuple[str, str, Dict[str, Any]]] = []
    env = dict(os.environ, GIT_EDITOR="true", GIT_SEQUENCE_EDITOR="true", GIT_TERMINAL_PROMPT="0")

    def run_git(cwd: Path, args: List[str], check: bool = True):
        return subprocess.run(
            ["git", *args], cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=check
        )

    try:
        with tempfile.TemporaryDirectory(prefix="tsugi_gen_") as tmp_dir:
            root = Path(tmp_dir)

            # 1. Real merge conflict repo
            r1 = root / "merge_conf"
            r1.mkdir()
            run_git(r1, ["init", "-b", "main"])
            run_git(r1, ["config", "user.name", "Gen"])
            run_git(r1, ["config", "user.email", "gen@tsugi.local"])
            target_f = rng.choice(["src/auth.ts", "src/api.rs", "app/config.py"])
            (r1 / target_f).parent.mkdir(parents=True, exist_ok=True)
            (r1 / target_f).write_text("timeout = 1000\n", encoding="utf-8")
            run_git(r1, ["add", target_f])
            run_git(r1, ["commit", "-m", "base commit"])
            run_git(r1, ["checkout", "-b", "feature/timeout"])
            (r1 / target_f).write_text("timeout = 5000\n", encoding="utf-8")
            run_git(r1, ["commit", "-am", "raise timeout on feature"])
            run_git(r1, ["checkout", "main"])
            (r1 / target_f).write_text("timeout = 2500\n", encoding="utf-8")
            run_git(r1, ["commit", "-am", "adjust timeout on main"])
            run_git(r1, ["merge", "feature/timeout"], check=False)

            fs1 = _probe_real_repo_fact_sheet(r1, tsugi_bin)
            if fs1:
                results.append((
                    fs1,
                    f"Resolve merge conflict in {target_f} or inspect markers",
                    {
                        "root_cause": f"Real merge conflict detected in {target_f} during branch merge.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [{"cmd": f"git diff {target_f}", "explanation": f"Inspect conflict markers in {target_f}."}],
                        "rollback_cmd": "git merge --abort",
                    },
                ))

            # 2. Real detached HEAD with dirty edits
            r2 = root / "detached_dirty"
            r2.mkdir()
            run_git(r2, ["init", "-b", "main"])
            run_git(r2, ["config", "user.name", "Gen"])
            run_git(r2, ["config", "user.email", "gen@tsugi.local"])
            (r2 / "main.py").write_text("v = 1\n", encoding="utf-8")
            run_git(r2, ["add", "main.py"])
            run_git(r2, ["commit", "-m", "init"])
            (r2 / "main.py").write_text("v = 2\n", encoding="utf-8")
            run_git(r2, ["commit", "-am", "v2"])
            run_git(r2, ["checkout", "HEAD~1"])
            (r2 / "main.py").write_text("v = 99\n", encoding="utf-8")
            fs2 = _probe_real_repo_fact_sheet(r2, tsugi_bin)
            if fs2:
                rec_branch = f"recovery/{random_sha(rng)}"
                results.append((
                    fs2,
                    "I accidentally checked out an older commit and edited files in detached HEAD, save my work to a branch",
                    {
                        "root_cause": "HEAD is detached with uncommitted edits in main.py.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [{"cmd": f"git switch -c {rec_branch}", "explanation": "Create and switch to a recovery branch preserving uncommitted edits."}],
                        "rollback_cmd": "git switch -",
                    },
                ))
    except Exception:
        pass

    return results


def generate_agent_step_task(rng: random.Random) -> Dict[str, Any]:
    """Generate multi-step agentic training trajectories (INSPECT, RESOLVE_CONFLICT, ASK_CLARIFICATION, PLAN)."""
    branch = random_branch(rng)
    sha = random_sha(rng)
    mode = rng.choice([
        "inspect_diverged",
        "inspect_conflict_stages",
        "inspect_reflog",
        "resolve_conflict",
        "ask_clarification",
        "plan_after_inspect",
    ])

    if mode == "inspect_diverged":
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            tracking=f"origin/{branch} (ahead 4, behind 3)",
            branches=[branch, "main", "origin/main", f"origin/{branch}"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        user_content = format_user_prompt(
            fact_sheet,
            "My commits look duplicated after someone force-pushed main. Inspect the commit graph before acting.",
        )
        asst_json = {
            "action": "INSPECT",
            "thought": "Need merge-base and recent commit graph to distinguish unique local commits from rewritten upstream commits.",
            "inspect_cmds": [
                "git merge-base HEAD origin/main",
                f"git log --oneline -n 8 {branch} origin/main",
            ],
        }
    elif mode == "inspect_conflict_stages":
        conf_file = rng.choice(FILES)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            ongoing_op="MERGE in progress onto origin/main",
            conflicts=[f'"{conf_file}" (both_modified)'],
            unstaged="~1 -0",
            unstaged_files=[f"M {conf_file}"],
        )
        user_content = format_user_prompt(
            fact_sheet,
            f"Before resolving {conf_file}, inspect ancestor base vs ours vs theirs versions.",
        )
        asst_json = {
            "action": "INSPECT",
            "thought": f"Inspect stage :1:, :2:, and :3: blobs for {conf_file} to verify ancestor intent.",
            "inspect_cmds": [
                f"git show :1:{conf_file}",
                f"git diff --ours {conf_file}",
                f"git diff --theirs {conf_file}",
            ],
        }
    elif mode == "inspect_reflog":
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            branches=[branch, "main"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        user_content = format_user_prompt(
            fact_sheet,
            "My commits disappeared after a bad reset earlier today. Find where HEAD was before recovering.",
        )
        asst_json = {
            "action": "INSPECT",
            "thought": "Inspect reflog to locate the exact pre-reset SHA before creating a recovery branch.",
            "inspect_cmds": [
                "git reflog -n 15",
                "git status --short",
            ],
        }
    elif mode == "resolve_conflict":
        conf_files = rng.sample(FILES, rng.randint(1, 2))
        fact_sheet = format_repo_state(
            head=f"DETACHED at {sha}",
            ongoing_op="REBASE in progress (step 2/4) onto origin/main",
            conflicts=[f'"{cf}" (both_modified)' for cf in conf_files],
            unstaged=f"~{len(conf_files)} -0",
            unstaged_files=[f"M {cf}" for cf in conf_files],
            conflict_previews=[
                f'CONFLICT_PREVIEW for "{conf_files[0]}" (ours<HEAD> vs theirs<origin/main>):\n<<<<<<< HEAD\n  validate_local(req);\n=======\n  validate_remote(req, strict=true);\n>>>>>>> origin/main'
            ],
        )
        user_content = format_user_prompt(
            fact_sheet,
            f"Combine both changes in {', '.join(conf_files)} so neither side's logic is lost and continue.",
        )
        asst_json = {
            "action": "RESOLVE_CONFLICT",
            "thought": f"Both sides introduced distinct changes in {', '.join(conf_files)}; delegate to 3-way semantic merge synthesizer.",
            "conflict_files": conf_files,
        }
    elif mode == "ask_clarification":
        dirty_file = rng.choice(FILES)
        scenario = rng.choice([
            (
                format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    tracking=f"origin/{branch} (ahead 3, behind 2)",
                    branches=[branch, "main", f"origin/{branch}"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                ),
                "Sync my branch with remote",
                "Your branch has diverged (3 ahead, 2 behind). Should I rebase your local commits onto upstream (rewriting history) or merge origin into your branch?",
            ),
            (
                format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    unstaged="~2 -0",
                    untracked=1,
                    unstaged_files=[f"M {dirty_file}"],
                    untracked_files=["notes.txt"],
                ),
                "Clean up my working directory",
                "You have uncommitted edits and untracked files. Should I stash them safely (`git stash push -u`) or discard them permanently?",
            ),
        ])
        fact_sheet, intent, question = scenario
        user_content = format_user_prompt(fact_sheet, intent)
        asst_json = {
            "action": "ASK_CLARIFICATION",
            "thought": "User intent is ambiguous between non-destructive preservation and history rewrite or discard.",
            "question": question,
        }
    else:
        base_sha = random_sha(rng)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            tracking=f"origin/{branch} (ahead 2, behind 3)",
            branches=[branch, "main", "origin/main"],
            recent_commits=[f"{sha} feat: local work"],
        )
        obs = [
            ("git merge-base HEAD origin/main", base_sha),
            ("git log --oneline -n 4 origin/main", f"{random_sha(rng)} feat: upstream refactor\n{base_sha} base commit"),
        ]
        user_content = format_user_prompt(
            fact_sheet,
            "Safely transplant my branch onto origin/main now that merge-base is confirmed.",
            observations=obs,
        )
        asst_json = {
            "action": "PLAN",
            "thought": f"Merge base {base_sha} verified; replay branch cleanly onto origin/main.",
            "plan": normalize_plan({
                "root_cause": f"Branch '{branch}' diverged from origin/main at {base_sha}.",
                "risk_tier": "HISTORY_REWRITE",
                "execution_steps": [
                    {
                        "cmd": "git rebase origin/main",
                        "explanation": "Replay local branch commits linearly onto updated origin/main.",
                        "requires_confirmation": True,
                    }
                ],
                "rollback_cmd": "git rebase --abort",
                "confidence": 0.96,
            }),
        }

    return {
        "messages": [
            {"role": "system", "content": AGENT_SYSTEM_PROMPT},
            {"role": "user", "content": user_content},
            {"role": "assistant", "content": json.dumps(asst_json, indent=2)},
        ]
    }


# ─────────────────────────────────────────────────────────────────────────────
# Task F: 3-Way Semantic Conflict Synthesis Generator (Multi-Language + Parameterized)
# ─────────────────────────────────────────────────────────────────────────────

MERGE_SCENARIOS = [
    (
        "src/auth.ts",
        "const timeout = 3000;\nreturn verifyJwt(token, { timeout });",
        "const timeout = 5000;\nreturn verifyJwt(token, { timeout });",
        "const timeout = 3000;\nreturn verifyJwt(token, { timeout, issuer: 'tsugi' });",
        "const timeout = 5000;\nreturn verifyJwt(token, { timeout, issuer: 'tsugi' });",
        "Preserved the increased 5000ms timeout from ours and added the issuer verification option from theirs.",
    ),
    (
        "src/api/handler.rs",
        "    let limit = 100;\n    fetch_items(limit)",
        "    let limit = 250;\n    fetch_items(limit)",
        "    let limit = 100;\n    fetch_items_with_cursor(limit, cursor)",
        "    let limit = 250;\n    fetch_items_with_cursor(limit, cursor)",
        "Kept the raised limit=250 from ours while migrating to cursor pagination from theirs.",
    ),
    (
        "src/models/user.py",
        "class UserConfig:\n    retries: int = 3",
        "class UserConfig:\n    retries: int = 3\n    strict_mode: bool = True",
        "class UserConfig:\n    retries: int = 3\n    audit_log: bool = True",
        "class UserConfig:\n    retries: int = 3\n    strict_mode: bool = True\n    audit_log: bool = True",
        "Merged both non-conflicting configuration fields (`strict_mode` and `audit_log`) onto `UserConfig`.",
    ),
    (
        "src/client/http.go",
        "client := &http.Client{\n    Timeout: 5 * time.Second,\n}",
        "client := &http.Client{\n    Timeout: 15 * time.Second,\n}",
        "client := &http.Client{\n    Timeout: 5 * time.Second,\n    Transport: customTransport,\n}",
        "client := &http.Client{\n    Timeout: 15 * time.Second,\n    Transport: customTransport,\n}",
        "Applied the 15s timeout from ours along with customTransport from theirs.",
    ),
    (
        "Cargo.toml",
        "[dependencies]\nserde = \"1.0\"",
        "[dependencies]\nserde = { version = \"1.0\", features = [\"derive\"] }\nanyhow = \"1.0\"",
        "[dependencies]\nserde = \"1.0\"\nthiserror = \"2.0\"",
        "[dependencies]\nserde = { version = \"1.0\", features = [\"derive\"] }\nanyhow = \"1.0\"\nthiserror = \"2.0\"",
        "Retained serde derive feature and anyhow from ours while adding thiserror from theirs.",
    ),
    (
        "package.json",
        "  \"scripts\": {\n    \"build\": \"tsc\"\n  }",
        "  \"scripts\": {\n    \"build\": \"tsc --strict\",\n    \"lint\": \"eslint .\"\n  }",
        "  \"scripts\": {\n    \"build\": \"tsc\",\n    \"test\": \"vitest run\"\n  }",
        "  \"scripts\": {\n    \"build\": \"tsc --strict\",\n    \"lint\": \"eslint .\",\n    \"test\": \"vitest run\"\n  }",
        "Kept strict TypeScript build and lint script from ours while adding vitest test script from theirs.",
    ),
    (
        "migrations/0002_add_index.sql",
        "CREATE INDEX idx_users_email ON users(email);",
        "CREATE INDEX CONCURRENTLY idx_users_email ON users(email);",
        "CREATE INDEX idx_users_email ON users(email);\nCREATE INDEX idx_users_org ON users(org_id);",
        "CREATE INDEX CONCURRENTLY idx_users_email ON users(email);\nCREATE INDEX idx_users_org ON users(org_id);",
        "Preserved CONCURRENTLY index creation from ours and added the org_id index from theirs.",
    ),
    (
        "config/database.yml",
        "pool: 5\ntimeout: 5000",
        "pool: 20\ntimeout: 5000",
        "pool: 5\ntimeout: 5000\nsslmode: require",
        "pool: 20\ntimeout: 5000\nsslmode: require",
        "Combined increased connection pool size=20 from ours with sslmode=require from theirs.",
    ),
]


def _generate_parametric_merge_case(rng: random.Random) -> Tuple[str, str, str, str, str, str]:
    """Generate parameterized multi-language 3-way merge conflicts beyond static examples."""
    lang = rng.choice(["rust_imports", "ts_options", "py_dataclass", "go_opts"])
    if lang == "rust_imports":
        mod_a = rng.choice(["tracing::info", "tracing::warn", "anyhow::Context", "serde::Serialize"])
        mod_b = rng.choice(["std::path::PathBuf", "std::sync::Arc", "tokio::time::Duration", "chrono::Utc"])
        fp = rng.choice(["crates/core/src/state.rs", "src/lib.rs", "src/api/handler.rs"])
        base = "use std::collections::HashMap;"
        ours = f"use std::collections::HashMap;\nuse {mod_a};"
        theirs = f"use std::collections::HashMap;\nuse {mod_b};"
        merged = f"use std::collections::HashMap;\nuse {mod_a};\nuse {mod_b};"
        return fp, base, ours, theirs, merged, f"Included both new imports (`{mod_a}` and `{mod_b}`)."
    if lang == "ts_options":
        retries = rng.randint(2, 6)
        cache_ttl = rng.choice([60, 120, 300])
        fp = rng.choice(["src/services/payment.ts", "src/routes/api.ts", "src/auth.ts"])
        base = "export const clientOpts = { retries: 1 };"
        ours = f"export const clientOpts = {{ retries: {retries} }};"
        theirs = f"export const clientOpts = {{ retries: 1, cacheTtlSec: {cache_ttl} }};"
        merged = f"export const clientOpts = {{ retries: {retries}, cacheTtlSec: {cache_ttl} }};"
        return fp, base, ours, theirs, merged, f"Merged updated retries={retries} from ours and cacheTtlSec={cache_ttl} from theirs."
    if lang == "py_dataclass":
        flag_a = rng.choice(["enable_cache", "verify_tls", "dry_run"])
        flag_b = rng.choice(["emit_metrics", "trace_sql", "strict_auth"])
        fp = rng.choice(["src/models/user.py", "backend/main.py"])
        base = "class Settings:\n    debug: bool = False"
        ours = f"class Settings:\n    debug: bool = False\n    {flag_a}: bool = True"
        theirs = f"class Settings:\n    debug: bool = False\n    {flag_b}: bool = True"
        merged = f"class Settings:\n    debug: bool = False\n    {flag_a}: bool = True\n    {flag_b}: bool = True"
        return fp, base, ours, theirs, merged, f"Combined both boolean settings (`{flag_a}` and `{flag_b}`)."
    timeout_s = rng.randint(10, 45)
    max_conns = rng.choice([32, 64, 128])
    fp = rng.choice(["pkg/storage/s3.go", "internal/server/server.go", "src/client/http.go"])
    base = "cfg := Config{TimeoutSec: 5}"
    ours = f"cfg := Config{{TimeoutSec: {timeout_s}}}"
    theirs = f"cfg := Config{{TimeoutSec: 5, MaxConns: {max_conns}}}"
    merged = f"cfg := Config{{TimeoutSec: {timeout_s}, MaxConns: {max_conns}}}"
    return fp, base, ours, theirs, merged, f"Preserved TimeoutSec={timeout_s} from ours and MaxConns={max_conns} from theirs."


def generate_merge_synthesis_task(rng: random.Random) -> Dict[str, Any]:
    """Generate 3-way semantic code conflict synthesis examples aligned with merge_resolver.rs."""
    if rng.random() < 0.45:
        file_path, base_code, ours_code, theirs_code, merged_code, rationale = rng.choice(MERGE_SCENARIOS)
    else:
        file_path, base_code, ours_code, theirs_code, merged_code, rationale = _generate_parametric_merge_case(rng)
    sha1, sha2 = random_sha(rng), random_sha(rng)
    hunk_idx = rng.randint(1, 2)
    hunk_tot = max(hunk_idx, rng.randint(1, 2))
    user_prompt = (
        f"FILE: {file_path}\n"
        "CONFLICT_TYPE: both_modified\n"
        f"HUNK: {hunk_idx}/{hunk_tot}\n"
        "ONGOING_OP: REBASE in progress (step 1/2) onto origin/main\n"
        f"INCOMING_COMMITS: {sha1} {rng.choice(COMMIT_SUMMARIES)}; {sha2} {rng.choice(COMMIT_SUMMARIES)}\n\n"
        "CONTEXT_BEFORE:\n```\n// module header\n```\n\n"
        f"BASE_ANCESTOR:\n```\n{base_code}\n```\n\n"
        f"OURS (HEAD):\n```\n{ours_code}\n```\n\n"
        f"THEIRS (origin/main):\n```\n{theirs_code}\n```\n\n"
        "CONTEXT_AFTER:\n```\n// module footer\n```\n\n"
        "Return strict JSON with `rationale`, `resolved_code`, and `confidence`."
    )
    assistant_json = {
        "rationale": rationale,
        "resolved_code": merged_code,
        "confidence": 0.94,
    }
    return {
        "messages": [
            {"role": "system", "content": MERGE_SYSTEM_PROMPT},
            {"role": "user", "content": user_prompt},
            {"role": "assistant", "content": json.dumps(assistant_json, indent=2)},
        ]
    }


# ─────────────────────────────────────────────────────────────────────────────
# Dataset Generation Entry Point
# ─────────────────────────────────────────────────────────────────────────────

def build_chatml_dataset(
    output_file: Path,
    total_examples: int = 5000,
    seed: int = 42,
    plan_only: bool = False,
) -> None:
    """Generate high-diversity, multi-task schema-aligned ChatML training dataset."""
    rng = random.Random(seed)
    dataset = []
    seen_prompts = set()

    # Seed dataset with real fault-injected Git repository scenarios grounded against probe
    real_incidents = generate_real_git_incidents(rng)
    for fact_sheet, intent, raw_plan in real_incidents:
        if len(dataset) >= total_examples:
            break
        plan = normalize_plan(raw_plan)
        user_content = format_user_prompt(fact_sheet, intent, [])
        if user_content in seen_prompts:
            continue
        seen_prompts.add(user_content)
        dataset.append({
            "id": f"tsugi-train-{len(dataset):05d}",
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": user_content},
                {"role": "assistant", "content": json.dumps(plan, indent=2)},
            ],
        })

    # Target multi-task distribution:
    # Task A (Single & multi-turn + enterprise resolution plans): ~35%
    # Task B (Atomic commit splitting plans): ~13%
    # Task C (Command explanations): ~10%
    # Task D (File-specific operations): ~20%
    # Task E (Bounded agentic INSPECT / RESOLVE_CONFLICT / ASK_CLARIFICATION / PLAN): ~12%
    # Task F (3-way semantic conflict synthesis): ~10%

    for _ in range(total_examples * 3):
        if len(dataset) >= total_examples:
            break

        if plan_only:
            roll = 0.15 if rng.random() < 0.70 else 0.70
        else:
            roll = rng.random()
        if roll < 0.35:
            generator = rng.choice(INCIDENT_GENERATORS)
            gen_res = generator(rng)
            if len(gen_res) == 4:
                fact_sheet, intent, raw_plan, history = gen_res
            else:
                fact_sheet, intent, raw_plan = gen_res
                history = []
            plan = normalize_plan(raw_plan)
            user_content = format_user_prompt(fact_sheet, intent, history)
            assistant_content = json.dumps(plan, indent=2)
            entry = {
                "id": f"tsugi-train-{len(dataset):05d}",
                "messages": [
                    {"role": "system", "content": SYSTEM_PROMPT},
                    {"role": "user", "content": user_content},
                    {"role": "assistant", "content": assistant_content}
                ]
            }
        elif roll < 0.48:
            entry = generate_split_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        elif roll < 0.58:
            entry = generate_explain_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        elif roll < 0.78:
            entry = generate_file_specific_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        elif roll < 0.90:
            entry = generate_agent_step_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        else:
            entry = generate_merge_synthesis_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"

        prompt_key = entry["messages"][1]["content"]
        if prompt_key in seen_prompts:
            continue
        seen_prompts.add(prompt_key)
        dataset.append(entry)

    output_file.parent.mkdir(parents=True, exist_ok=True)
    with open(output_file, "w", encoding="utf-8") as f:
        for entry in dataset:
            f.write(json.dumps(entry) + "\n")

    print(f"Generated {len(dataset)} multi-task training examples -> {output_file}")


if __name__ == "__main__":
    out_path = Path(__file__).parent / "dataset" / "tsugi_train.jsonl"
    build_chatml_dataset(out_path, total_examples=5000)
