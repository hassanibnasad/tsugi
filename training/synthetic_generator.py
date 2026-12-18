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

AGENT_SYSTEM_PROMPT = """You are tsugi, an autonomous enterprise Git agent. You receive [REPO_STATE], optional OBSERVATIONS from previous read-only Git inspections, optional CLARIFICATION_QA, and USER_INTENT.
Choose the next action as strict JSON:
1. "INSPECT": emit `inspect_cmds` (1-3 strictly read-only git commands like `git log --oneline -n 10`, `git rev-list --left-right --count main...develop`, `git merge-base HEAD origin/main`, `git show :1:<file>`, `git reflog -n 10`) when you need more graph/branch/patch context before deciding.
2. "RESOLVE_CONFLICT": emit `conflict_files` when active semantic code conflicts require 3-way merge synthesis rather than blind `--ours`/`--theirs`.
3. "ASK_CLARIFICATION": emit `question` ONLY when user intent is genuinely ambiguous before rewriting shared history or discarding changes (never ask when CLARIFICATION_QA is already present).
4. "REPLY": emit `reply` when answering a read-only question or reporting that no Git changes are needed (for example, a branch is already up to date).
5. "PLAN": emit `plan` (`root_cause`, `risk_tier`, `execution_steps`, `rollback_cmd`, `confidence`) once ready to act.

Safety rules:
- Never claim uncommitted, staged, or untracked changes exist when `STAGED: +0 ~0 -0 R0 | UNSTAGED: ~0 -0 | UNTRACKED: 0`.
- Never use `git push --force` — always use `git push --force-with-lease`.
- Never use `git reset --hard` without a prior backup branch or stash.
- Stash uncommitted changes before destructive operations.
- Put a single git command per execution step (never use `;`, `|`, or newlines in `cmd`), and fulfill only the current USER_INTENT against the current [REPO_STATE]."""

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
    clarification: Optional[Tuple[str, str]] = None,
) -> str:
    """Byte-for-byte exact alignment with engine.rs build_prompt_parts_with_clarification."""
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
    clar_str = ""
    if clarification:
        q, a = clarification
        clar_str = (
            "\nCLARIFICATION_QA:\n"
            f"- ASSISTANT_QUESTION: {q.strip()}\n"
            f"  USER_ANSWER: {a.strip()}\n"
        )
    return f"{fact_sheet}\n{history_str}{obs_str}{clar_str}USER_INTENT: {intent}"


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
        staged_files=[f"A {secret}"],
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
        "risk_tier": "MUTATING_SAFE",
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
        "Reset HEAD~1 keeping working edits unstaged",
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
        unstaged_files=[f"M {file_name}"],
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
        "risk_tier": "MUTATING_DANGEROUS",
        "execution_steps": [
            {
                "cmd": f"git restore {file_name}",
                "explanation": f"Discard unstaged working directory changes in '{file_name}', restoring it to HEAD.",
                "requires_confirmation": True,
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


def incident_branch_merge_into_target(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    src = rng.choice(["develop", "staging", random_branch(rng)])
    target = rng.choice(["main", "master", "develop"])
    if src == target:
        src = "develop"
        target = "main"
    sha = random_sha(rng)
    is_dirty = rng.random() < 0.25
    on_target = rng.random() < 0.35
    cur_branch = target if on_target else src
    squash = rng.random() < 0.2
    no_ff = (not squash) and rng.random() < 0.25

    if is_dirty:
        dirty_file = rng.choice(FILES)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {cur_branch} ({sha})",
            branches=[src, target, f"origin/{src}", f"origin/{target}"],
            unstaged="~1 -0",
            unstaged_files=[f"M {dirty_file}"],
            tracking=f"origin/{cur_branch} (ahead 0, behind 0)",
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
    else:
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {cur_branch} ({sha})",
            branches=[src, target, f"origin/{src}", f"origin/{target}"],
            tracking=f"origin/{cur_branch} (ahead 0, behind 0)",
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )

    if squash:
        intents = [
            f"Squash merge {src} into {target}",
            f"Merge {src} branch into {target} as a single squashed commit",
        ]
        merge_cmd = f"git merge --squash {src}"
    elif no_ff:
        intents = [
            f"Merge {src} into {target} with a merge commit (--no-ff)",
            f"Merge the {src} branch into {target} preserving branch history",
        ]
        merge_cmd = f"git merge --no-ff {src}"
    else:
        intents = [
            f"Merge the {src} branch into {target}",
            f"Merge {src} into {target}",
            f"Combine {src} into {target}",
            f"Bring changes from {src} into {target}",
        ]
        merge_cmd = f"git merge {src}"

    steps: List[Dict[str, Any]] = []
    if is_dirty:
        steps.append({
            "cmd": 'git stash push -u -m "tsugi: stash before branch merge"',
            "explanation": "Stash local uncommitted edits safely before switching branches and merging.",
        })
    if not on_target:
        steps.append({
            "cmd": f"git switch {target}",
            "explanation": f"Switch to destination branch '{target}' before merging.",
        })
    steps.append({
        "cmd": merge_cmd,
        "explanation": f"Merge '{src}' into '{target}'.",
    })
    if is_dirty:
        steps.append({
            "cmd": "git stash pop",
            "explanation": "Restore stashed uncommitted changes after merge completes.",
        })

    rollback = f"git switch {cur_branch}" if not on_target else "git reset --hard ORIG_HEAD"
    plan = {
        "root_cause": f"User requested merging branch '{src}' into '{target}'" + (" with dirty working tree." if is_dirty else " on clean working tree."),
        "risk_tier": "MUTATING_SAFE",
        "execution_steps": steps,
        "rollback_cmd": rollback,
    }
    return fact_sheet, rng.choice(intents), plan


def incident_branch_create_switch_delete(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    cur = rng.choice(["main", "develop", random_branch(rng)])
    new_br = random_branch(rng)
    sha = random_sha(rng)
    op = rng.choice(["create_switch", "switch_existing", "rename_branch", "delete_merged"])
    branches = sorted({cur, "main", "develop", f"origin/{cur}"})

    if op == "create_switch":
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {cur} ({sha})",
            branches=branches,
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [
            f"Create a new branch {new_br} and switch to it",
            f"Start a new branch named {new_br}",
            f"Checkout new branch {new_br}",
        ]
        plan = {
            "root_cause": f"Create and switch to new branch '{new_br}' from '{cur}'.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git switch -c {new_br}", "explanation": f"Create '{new_br}' at current HEAD and switch to it."}
            ],
            "rollback_cmd": f"git switch {cur} && git branch -d {new_br}",
        }
    elif op == "switch_existing":
        target = "main" if cur != "main" else "develop"
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {cur} ({sha})",
            branches=[cur, target, f"origin/{target}"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [
            f"Switch to the {target} branch",
            f"Checkout {target}",
            f"Move to branch {target}",
        ]
        plan = {
            "root_cause": f"Switch working tree from '{cur}' to existing branch '{target}'.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git switch {target}", "explanation": f"Switch active branch to '{target}'."}
            ],
            "rollback_cmd": f"git switch {cur}",
        }
    elif op == "rename_branch":
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {cur} ({sha})",
            branches=branches,
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [f"Rename current branch to {new_br}", f"Rename {cur} to {new_br}"]
        plan = {
            "root_cause": f"Rename local branch '{cur}' to '{new_br}'.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git branch -m {new_br}", "explanation": f"Rename current branch '{cur}' to '{new_br}'."}
            ],
            "rollback_cmd": f"git branch -m {cur}",
        }
    else:
        old_br = new_br
        fact_sheet = format_repo_state(
            head=f"ATTACHED to main ({sha})",
            branches=["main", old_br, "origin/main"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [f"Delete branch {old_br}", f"Remove local branch {old_br} safely"]
        plan = {
            "root_cause": f"Safely delete local branch '{old_br}' while preserving unmerged protection.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git branch -d {old_br}", "explanation": f"Delete local branch '{old_br}' (safe delete refuses if unmerged)."}
            ],
            "rollback_cmd": "git reflog -n 5",
        }
    return fact_sheet, rng.choice(intents), plan


def incident_everyday_commit_tag_cherrypick(rng: random.Random) -> Tuple[str, str, Dict[str, Any]]:
    branch = random_branch(rng)
    sha = random_sha(rng)
    op = rng.choice(["commit_staged", "stage_and_commit", "create_tag", "cherry_pick", "revert_commit"])

    if op == "commit_staged":
        staged_f = rng.choice(FILES)
        msg = rng.choice(["feat: update workflow", "fix: resolve edge case", "chore: clean up configuration"])
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            staged="+0 ~1 -0 R0",
            staged_files=[f"M {staged_f}"],
            branches=[branch, "main"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [f'Commit my staged changes with message "{msg}"', f"Commit staged files as: {msg}"]
        plan = {
            "root_cause": f"Staged changes in '{staged_f}' ready to commit on '{branch}'.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [{"cmd": f'git commit -m "{msg}"', "explanation": "Create commit from currently staged changes."}],
            "rollback_cmd": "git reset --soft HEAD~1",
        }
    elif op == "stage_and_commit":
        mod_f = rng.choice(FILES)
        msg = rng.choice(["fix: patch handler", "feat: add validation", "docs: update README"])
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            unstaged="~1 -0",
            unstaged_files=[f"M {mod_f}"],
            branches=[branch, "main"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [f'Stage {mod_f} and commit with message "{msg}"', f"Add and commit {mod_f}: {msg}"]
        plan = {
            "root_cause": f"Unstaged modification in '{mod_f}' to be staged and committed.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git add {mod_f}", "explanation": f"Stage '{mod_f}' for commit."},
                {"cmd": f'git commit -m "{msg}"', "explanation": "Commit the staged changes."},
            ],
            "rollback_cmd": "git reset HEAD~1",
        }
    elif op == "create_tag":
        tag = f"v{rng.randint(1, 3)}.{rng.randint(0, 9)}.{rng.randint(0, 5)}"
        fact_sheet = format_repo_state(
            head=f"ATTACHED to main ({sha})",
            branches=["main", "origin/main"],
            recent_commits=[f"{sha} chore: release prep"],
        )
        intents = [f"Create annotated tag {tag} on current commit", f"Tag HEAD as {tag}"]
        plan = {
            "root_cause": f"Create annotated Git tag '{tag}' at HEAD ({sha}).",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f'git tag -a {tag} -m "Release {tag}"', "explanation": f"Create annotated tag '{tag}'."}
            ],
            "rollback_cmd": f"git tag -d {tag}",
        }
    elif op == "cherry_pick":
        target_sha = random_sha(rng)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            branches=[branch, "main", "develop"],
            recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
        )
        intents = [f"Cherry-pick commit {target_sha} onto {branch}", f"Apply commit {target_sha} to current branch"]
        plan = {
            "root_cause": f"Apply single commit '{target_sha}' onto '{branch}'.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git cherry-pick {target_sha}", "explanation": f"Cherry-pick commit {target_sha} onto '{branch}'."}
            ],
            "rollback_cmd": "git cherry-pick --abort",
        }
    else:
        bad_sha = random_sha(rng)
        fact_sheet = format_repo_state(
            head=f"ATTACHED to {branch} ({sha})",
            branches=[branch, "main"],
            recent_commits=[f"{bad_sha} buggy commit", f"{sha} earlier commit"],
        )
        intents = [f"Revert commit {bad_sha} safely without rewriting history", f"Create a revert commit for {bad_sha}"]
        plan = {
            "root_cause": f"Safely invert commit '{bad_sha}' with a new revert commit.",
            "risk_tier": "MUTATING_SAFE",
            "execution_steps": [
                {"cmd": f"git revert --no-edit {bad_sha}", "explanation": f"Record a new commit undoing '{bad_sha}'."}
            ],
            "rollback_cmd": "git reset --hard ORIG_HEAD",
        }
    return fact_sheet, rng.choice(intents), plan


INCIDENT_GENERATORS = [
    incident_branch_merge_into_target,
    incident_branch_create_switch_delete,
    incident_everyday_commit_tag_cherrypick,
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
            "HISTORY_REWRITE",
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


def generate_real_git_incidents(rng: random.Random) -> List[Dict[str, Any]]:
    """Create ephemeral real Git repositories and extract verified fault-injected & everyday scenarios."""
    import subprocess
    import tempfile
    import os

    tsugi_bin = _find_tsugi_binary()
    results: List[Dict[str, Any]] = []
    env = dict(os.environ, GIT_EDITOR="true", GIT_SEQUENCE_EDITOR="true", GIT_TERMINAL_PROMPT="0")

    def run_git(cwd: Path, args: List[str], check: bool = True):
        return subprocess.run(
            ["git", *args], cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True, text=True, check=check
        )

    def add_plan_entry(fs: str, intent: str, raw_plan: Dict[str, Any]):
        plan = normalize_plan(raw_plan)
        results.append({
            "messages": [
                {"role": "system", "content": SYSTEM_PROMPT},
                {"role": "user", "content": format_user_prompt(fs, intent)},
                {"role": "assistant", "content": json.dumps(plan, indent=2)},
            ]
        })

    def add_agent_entry(
        fs: str,
        intent: str,
        asst_json: Dict[str, Any],
        observations: Optional[List[Tuple[str, str]]] = None,
        clarification: Optional[Tuple[str, str]] = None,
    ):
        results.append({
            "messages": [
                {"role": "system", "content": AGENT_SYSTEM_PROMPT},
                {
                    "role": "user",
                    "content": format_user_prompt(
                        fs, intent, observations=observations, clarification=clarification
                    ),
                },
                {"role": "assistant", "content": json.dumps(asst_json, indent=2)},
            ]
        })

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
                add_plan_entry(
                    fs1,
                    f"Resolve merge conflict in {target_f} or inspect markers",
                    {
                        "root_cause": f"Real merge conflict detected in {target_f} during branch merge.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [{"cmd": f"git diff {target_f}", "explanation": f"Inspect conflict markers in {target_f}."}],
                        "rollback_cmd": "git merge --abort",
                    },
                )
                add_agent_entry(
                    fs1,
                    f"Combine both changes in {target_f} cleanly",
                    {
                        "action": "RESOLVE_CONFLICT",
                        "thought": f"Active conflict in {target_f}; use 3-way semantic merge synthesis.",
                        "conflict_files": [target_f],
                    },
                )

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
                add_plan_entry(
                    fs2,
                    "I accidentally checked out an older commit and edited files in detached HEAD, save my work to a branch",
                    {
                        "root_cause": "HEAD is detached with uncommitted edits in main.py.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [{"cmd": f"git switch -c {rec_branch}", "explanation": "Create and switch to a recovery branch preserving uncommitted edits."}],
                        "rollback_cmd": "git switch -",
                    },
                )

            # 3. Real clean repo: develop ahead of main -> agentic merge & INSPECT -> PLAN
            r3 = root / "develop_ahead"
            r3.mkdir()
            run_git(r3, ["init", "-b", "main"])
            run_git(r3, ["config", "user.name", "Gen"])
            run_git(r3, ["config", "user.email", "gen@tsugi.local"])
            (r3 / "app.py").write_text("v = 1\n", encoding="utf-8")
            run_git(r3, ["add", "app.py"])
            run_git(r3, ["commit", "-m", "chore: initial main"])
            run_git(r3, ["checkout", "-b", "develop"])
            (r3 / "app.py").write_text("v = 2\n", encoding="utf-8")
            run_git(r3, ["commit", "-am", "feat: develop update"])
            fs3 = _probe_real_repo_fact_sheet(r3, tsugi_bin)
            if fs3:
                rev_cnt = run_git(r3, ["rev-list", "--left-right", "--count", "main...develop"]).stdout.strip()
                add_agent_entry(
                    fs3,
                    "merge the develop branch into main",
                    {
                        "action": "INSPECT",
                        "thought": "Working tree is clean; check commits ahead/behind between main and develop before merging.",
                        "inspect_cmds": ["git rev-list --left-right --count main...develop"],
                    },
                )
                add_agent_entry(
                    fs3,
                    "merge the develop branch into main",
                    {
                        "action": "PLAN",
                        "thought": "Working tree is clean and develop is ahead of main; switch to main and merge develop.",
                        "plan": normalize_plan({
                            "root_cause": "Branch 'develop' has unmerged commits ahead of 'main' on a clean working tree.",
                            "risk_tier": "MUTATING_SAFE",
                            "execution_steps": [
                                {"cmd": "git switch main", "explanation": "Switch to target branch 'main'.", "requires_confirmation": False},
                                {"cmd": "git merge develop", "explanation": "Merge 'develop' into 'main'.", "requires_confirmation": False},
                            ],
                            "rollback_cmd": "git switch develop",
                            "confidence": 0.97,
                        }),
                    },
                    observations=[("git rev-list --left-right --count main...develop", rev_cnt or "0\t1")],
                )

            # 4. Real clean repo: main already up to date with develop -> INSPECT -> REPLY
            r4 = root / "already_synced"
            r4.mkdir()
            run_git(r4, ["init", "-b", "main"])
            run_git(r4, ["config", "user.name", "Gen"])
            run_git(r4, ["config", "user.email", "gen@tsugi.local"])
            (r4 / "app.py").write_text("v = 1\n", encoding="utf-8")
            run_git(r4, ["add", "app.py"])
            run_git(r4, ["commit", "-m", "chore: initial"])
            run_git(r4, ["branch", "develop"])
            run_git(r4, ["checkout", "develop"])
            fs4 = _probe_real_repo_fact_sheet(r4, tsugi_bin)
            if fs4:
                add_agent_entry(
                    fs4,
                    "merge the develop branch into main",
                    {
                        "action": "REPLY",
                        "thought": "rev-list shows 0 commits ahead/behind between main and develop; no merge action needed.",
                        "reply": "Branch 'main' is already up to date with 'develop' (0 commits ahead).",
                    },
                    observations=[("git rev-list --left-right --count main...develop", "0\t0")],
                )
                add_agent_entry(
                    fs4,
                    "what branch am I on and is my working tree clean?",
                    {
                        "action": "REPLY",
                        "thought": "HEAD and working tree counts are directly visible in [REPO_STATE].",
                        "reply": "You are attached to 'develop' with a completely clean working tree (0 staged, 0 unstaged, 0 untracked).",
                    },
                )
    except Exception:
        pass

    return results


def generate_agent_step_task(rng: random.Random) -> Dict[str, Any]:
    """Generate balanced multi-step agentic trajectories covering INSPECT, PLAN, REPLY, RESOLVE_CONFLICT, and ASK_CLARIFICATION."""
    branch = random_branch(rng)
    sha = random_sha(rng)
    roll = rng.random()

    # ~42% Direct PLAN with ZERO observations (everyday + clean-tree grounding + explicit recovery)
    if roll < 0.42:
        submode = rng.choice([
            "direct_merge_branches",
            "direct_create_switch",
            "direct_delete_merged_branch",
            "direct_commit_staged",
            "direct_tag_or_cherry_pick",
            "direct_unstage_soft_undo_or_rescue",
            "direct_explicit_discard_file",
            "direct_explicit_force_push_lease",
            "direct_conflict_continue_or_abort",
            "direct_dirty_stash_merge",
        ])
        if submode == "direct_merge_branches":
            src = rng.choice(["develop", "staging", random_branch(rng)])
            dst = rng.choice(["main", "master", "develop"])
            if src == dst:
                src, dst = "develop", "main"
            already_on_dst = rng.random() < 0.35
            no_ff = rng.random() < 0.25
            cur = dst if already_on_dst else src
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {cur} ({sha})",
                branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                tracking=f"origin/{cur} (ahead 0, behind 0)",
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            if no_ff and already_on_dst:
                intent = rng.choice([
                    f"pull {src} into the current branch using --no-ff",
                    f"merge {src} into {dst} with a merge commit (--no-ff)",
                ])
                merge_cmd = f"git merge --no-ff {src}"
            else:
                intent = rng.choice([
                    f"merge the {src} branch into {dst}",
                    f"merge {src} into {dst}",
                    f"integrate {src} into {dst}",
                ])
                merge_cmd = f"git merge {src}"
            steps = []
            if not already_on_dst:
                steps.append({
                    "cmd": f"git switch {dst}",
                    "explanation": f"Switch to destination branch '{dst}' on a clean working tree.",
                    "requires_confirmation": False,
                })
            steps.append({
                "cmd": merge_cmd,
                "explanation": f"Merge commits from '{src}' into '{dst}'.",
                "requires_confirmation": False,
            })
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": f"Working tree is completely clean (0 staged/unstaged/untracked); execute branch merge of '{src}' into '{dst}' directly.",
                "plan": normalize_plan({
                    "root_cause": f"Merge '{src}' into '{dst}' with clean working tree.",
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": steps,
                    "rollback_cmd": f"git switch {cur}" if not already_on_dst else "git reset --hard ORIG_HEAD",
                    "confidence": 0.96,
                }),
            }
        elif submode == "direct_create_switch":
            new_br = random_branch(rng)
            cur = rng.choice(["main", "develop", branch])
            op_choice = rng.choice(["create", "create", "switch", "rename"])
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {cur} ({sha})",
                branches=[cur, "main", "develop"] if op_choice != "switch" else [cur, "main", "develop", new_br],
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            if op_choice == "create":
                intent = rng.choice([
                    f"create a new branch {new_br} and switch to it",
                    f"spin up a new branch called {new_br} and check it out",
                    f"make branch {new_br}",
                    f"switch to new branch {new_br}",
                ])
                cmd = f"git switch -c {new_br}"
                expl = f"Create and switch to branch '{new_br}'."
                rc = f"Create and switch to new branch '{new_br}'."
                rb = f"git switch {cur}"
            elif op_choice == "rename":
                intent = rng.choice([
                    f"rename my current branch from {cur} to {new_br}",
                    f"rename current branch to {new_br}",
                ])
                cmd = f"git branch -m {new_br}"
                expl = f"Rename active branch '{cur}' to '{new_br}'."
                rc = f"Rename branch '{cur}' to '{new_br}'."
                rb = f"git branch -m {cur}"
            else:
                target = "main" if cur != "main" else "develop"
                intent = rng.choice([f"switch to {target}", f"checkout {target} branch", f"switch over to {target}"])
                cmd = f"git switch {target}"
                expl = f"Switch active branch to '{target}'."
                rc = f"Switch from '{cur}' to '{target}'."
                rb = f"git switch {cur}"
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": "Working tree is clean and branch operation is unambiguous.",
                "plan": normalize_plan({
                    "root_cause": rc,
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": [{"cmd": cmd, "explanation": expl, "requires_confirmation": False}],
                    "rollback_cmd": rb,
                    "confidence": 0.97,
                }),
            }
        elif submode == "direct_delete_merged_branch":
            old_br = rng.choice(["feature/legacy-ui", "feat/old-auth", random_branch(rng)])
            cur = rng.choice(["main", "develop"])
            if old_br == cur:
                old_br = "feature/legacy-ui"
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {cur} ({sha})",
                branches=[cur, "main", "develop", old_br] if cur not in ("main", "develop") else sorted({cur, "main", "develop", old_br}),
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            intent = rng.choice([
                f"remove the already-merged local branch {old_br}",
                f"delete the merged branch {old_br}",
                f"clean up merged local branch {old_br}",
                f"safely delete local branch {old_br}",
            ])
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": f"'{old_br}' is explicitly requested for safe deletion as an already-merged branch; execute git branch -d directly.",
                "plan": normalize_plan({
                    "root_cause": f"Safely delete merged local branch '{old_br}'.",
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": [
                        {
                            "cmd": f"git branch -d {old_br}",
                            "explanation": f"Delete already-merged local branch '{old_br}' safely.",
                            "requires_confirmation": False,
                        }
                    ],
                    "rollback_cmd": f"git branch {old_br}",
                    "confidence": 0.97,
                }),
            }
        elif submode == "direct_commit_staged":
            staged_f = rng.choice(FILES)
            msg = rng.choice(["feat: add endpoint", "fix: handle null state", "chore: update config", "fix(routes): normalize trailing slash"])
            stage_first = rng.random() < 0.35
            if stage_first:
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    unstaged="~1 -0",
                    unstaged_files=[f"M {staged_f}"],
                    branches=[branch, "main"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                )
                user_content = format_user_prompt(fact_sheet, f'stage {staged_f} and create a commit with message "{msg}"')
                steps = [
                    {"cmd": f"git add {staged_f}", "explanation": f"Stage '{staged_f}'.", "requires_confirmation": False},
                    {"cmd": f'git commit -m "{msg}"', "explanation": "Record staged changes as a commit.", "requires_confirmation": False},
                ]
                thought = f"Stage modified '{staged_f}' and commit with the requested message."
                rc = f"Stage '{staged_f}' and commit changes."
            else:
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    staged="+0 ~1 -0 R0",
                    staged_files=[f"M {staged_f}"],
                    branches=[branch, "main"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                )
                user_content = format_user_prompt(fact_sheet, f'commit my staged changes with message "{msg}"')
                steps = [
                    {"cmd": f'git commit -m "{msg}"', "explanation": "Record staged changes as a commit.", "requires_confirmation": False}
                ]
                thought = f"Staged changes in '{staged_f}' are ready to commit on '{branch}'."
                rc = f"Commit staged modification in '{staged_f}'."
            asst_json = {
                "action": "PLAN",
                "thought": thought,
                "plan": normalize_plan({
                    "root_cause": rc,
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": steps,
                    "rollback_cmd": "git reset --soft HEAD~1",
                    "confidence": 0.98,
                }),
            }
        elif submode == "direct_tag_or_cherry_pick":
            op_kind = rng.choice(["cherry_pick", "create_tag", "revert_commit"])
            if op_kind == "create_tag":
                tag = f"v{rng.randint(1, 4)}.{rng.randint(0, 9)}.{rng.randint(0, 5)}"
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to main ({sha})",
                    branches=["main", "origin/main"],
                    recent_commits=[f"{sha} chore: release baseline"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f'tag HEAD on main as release {tag} with message "Release {tag}"',
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"Working tree is clean on main; create annotated tag '{tag}'.",
                    "plan": normalize_plan({
                        "root_cause": f"Create annotated tag '{tag}' at main HEAD.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f'git tag -a {tag} -m "Release {tag}"', "explanation": f"Create annotated tag '{tag}'.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": f"git tag -d {tag}",
                        "confidence": 0.99,
                    }),
                }
            elif op_kind == "revert_commit":
                bad_sha = random_sha(rng)
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to main ({bad_sha})",
                    branches=["main", "origin/main"],
                    tracking="origin/main (ahead 0, behind 0)",
                    recent_commits=[f"{bad_sha} feat: enable cache", f"{sha} docs: update README"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f"create a safe revert commit on main to undo commit {bad_sha}",
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"Target commit {bad_sha} is on shared main; create a non-destructive revert commit.",
                    "plan": normalize_plan({
                        "root_cause": f"Safely revert pushed commit {bad_sha} via a new revert commit.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git revert --no-edit {bad_sha}", "explanation": f"Revert commit {bad_sha}.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git revert --abort",
                        "confidence": 0.98,
                    }),
                }
            else:
                cp_sha = random_sha(rng)
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    branches=[branch, "main", "develop"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                )
                user_content = format_user_prompt(fact_sheet, f"cherry-pick commit {cp_sha} onto {branch}")
                asst_json = {
                    "action": "PLAN",
                    "thought": "Working tree is clean and target commit SHA is explicitly provided.",
                    "plan": normalize_plan({
                        "root_cause": f"Apply commit {cp_sha} onto '{branch}'.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git cherry-pick {cp_sha}", "explanation": f"Apply patch from {cp_sha} onto '{branch}'.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git cherry-pick --abort",
                        "confidence": 0.96,
                    }),
                }
        elif submode == "direct_unstage_soft_undo_or_rescue":
            op_kind = rng.choice(["unstage", "unstage", "soft_undo", "soft_undo", "detached_rescue"])
            if op_kind == "unstage":
                secret = rng.choice(SECRET_FILES + [".env.prod", "secrets.json"])
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    staged="+1 ~0 -0 R0",
                    staged_files=[f"A {secret}"],
                    branches=[branch, "main"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                )
                intent = rng.choice([
                    f"unstage {secret} without deleting it",
                    f"take {secret} out of the staging area without deleting the file from disk",
                    f"remove {secret} from git index keeping disk file",
                ])
                user_content = format_user_prompt(fact_sheet, intent)
                asst_json = {
                    "action": "PLAN",
                    "thought": f"'{secret}' is in STAGED_FILES; unstaging index entries mutates the index safely via git restore --staged.",
                    "plan": normalize_plan({
                        "root_cause": f"Unstage '{secret}' from the index while preserving working tree file.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git restore --staged {secret}", "explanation": f"Remove '{secret}' from staging area.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": f"git add {secret}",
                        "confidence": 0.98,
                    }),
                }
            elif op_kind == "soft_undo":
                cur = rng.choice(["develop", branch])
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {cur} ({sha})",
                    branches=[cur, "main"],
                    recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                )
                intent = rng.choice([
                    "undo my most recent commit while keeping all edited files staged",
                    "undo the last commit keeping changes staged",
                    "run a soft reset on the previous commit so changes stay staged",
                ])
                user_content = format_user_prompt(fact_sheet, intent)
                asst_json = {
                    "action": "PLAN",
                    "thought": "User explicitly requested soft reset keeping edits staged; emit HISTORY_REWRITE plan directly.",
                    "plan": normalize_plan({
                        "root_cause": f"Soft-reset last commit on '{cur}' preserving staged edits.",
                        "risk_tier": "HISTORY_REWRITE",
                        "execution_steps": [
                            {"cmd": "git reset --soft HEAD~1", "explanation": "Move HEAD back one commit keeping changes staged.", "requires_confirmation": True}
                        ],
                        "rollback_cmd": "git reset --soft ORIG_HEAD",
                        "confidence": 0.97,
                    }),
                }
            else:
                rec_br = rng.choice(["rescue/hotfix", f"rescue/{random_sha(rng)}"])
                fact_sheet = format_repo_state(
                    head=f"DETACHED at {sha}",
                    branches=["main", "develop"],
                    recent_commits=[f"{sha} hotfix commit"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f"I made commits in detached HEAD state — save them on a new branch called {rec_br}",
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"HEAD is detached at {sha}; save commit onto new branch '{rec_br}'.",
                    "plan": normalize_plan({
                        "root_cause": f"Attach detached HEAD commit {sha} to branch '{rec_br}'.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git switch -c {rec_br}", "explanation": f"Create and switch to '{rec_br}'.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git checkout --detach",
                        "confidence": 0.99,
                    }),
                }
        elif submode == "direct_explicit_discard_file":
            target = rng.choice(FILES + ["config/dev.yml", "src/routes.rs"])
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {branch} ({sha})",
                unstaged="~1 -0",
                unstaged_files=[f"M {target}"],
                branches=[branch, "main"],
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            intent = rng.choice([
                f"discard only my unstaged edits in {target}",
                f"throw away uncommitted changes in {target} and restore it to HEAD",
                f"revert unstaged modifications in {target}",
                f"discard working directory changes to {target}",
            ])
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": f"User explicitly named '{target}' and requested discarding unstaged edits; emit confirmed-dangerous git restore plan.",
                "plan": normalize_plan({
                    "root_cause": f"Discard local unstaged modifications in '{target}'.",
                    "risk_tier": "MUTATING_DANGEROUS",
                    "execution_steps": [
                        {"cmd": f"git restore {target}", "explanation": f"Restore '{target}' to HEAD.", "requires_confirmation": True}
                    ],
                    "rollback_cmd": "git status",
                    "confidence": 0.96,
                }),
            }
        elif submode == "direct_explicit_force_push_lease":
            cur = rng.choice(["feat/api", branch])
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {cur} ({sha})",
                branches=[cur, "main", f"origin/{cur}"],
                tracking=f"origin/{cur} (ahead {rng.randint(1, 3)}, behind 1)",
                recent_commits=[f"{sha} rebase feature commits"],
            )
            intent = rng.choice([
                f"safely force-push my rebased {cur} branch to origin without clobbering teammates",
                f"force push {cur} to origin using --force-with-lease",
                f"update remote origin/{cur} after local rebase with lease protection",
            ])
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": f"User explicitly requested safe force-push with lease for '{cur}'; emit HISTORY_REWRITE plan directly.",
                "plan": normalize_plan({
                    "root_cause": f"Update 'origin/{cur}' safely after local rebase.",
                    "risk_tier": "HISTORY_REWRITE",
                    "execution_steps": [
                        {"cmd": f"git push --force-with-lease origin {cur}", "explanation": "Force push safely with --force-with-lease check.", "requires_confirmation": True}
                    ],
                    "rollback_cmd": f"git reflog show origin/{cur}",
                    "confidence": 0.98,
                }),
            }
        elif submode == "direct_conflict_continue_or_abort":
            conf_file = rng.choice(FILES + ["Cargo.toml", "src/auth.py"])
            op_kind = rng.choice(["abort_merge", "abort_rebase", "continue_rebase_fixed", "continue_merge_fixed"])
            if op_kind == "abort_merge":
                cur = rng.choice(["main", "develop", branch])
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {cur} ({sha})",
                    ongoing_op="MERGE in progress",
                    conflicts=[f'"{conf_file}" (both_modified)'],
                    branches=[cur, "main", "develop"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    rng.choice([
                        f"abort the current merge conflict in {conf_file} and return {cur} to clean state",
                        f"cancel the active merge on {cur}",
                    ]),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": "User explicitly requested aborting the active merge conflict rather than resolving it; run git merge --abort.",
                    "plan": normalize_plan({
                        "root_cause": f"Abort ongoing conflicted merge in '{conf_file}'.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": "git merge --abort", "explanation": "Abort active merge and restore pre-merge HEAD.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git status",
                        "confidence": 0.98,
                    }),
                }
            elif op_kind == "abort_rebase":
                fact_sheet = format_repo_state(
                    head=f"DETACHED at {sha}",
                    ongoing_op="REBASE in progress",
                    conflicts=[f'"{conf_file}" (both_modified)'],
                    branches=[branch, "main"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f"abort this rebase conflict in {conf_file} and restore original branch",
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": "User explicitly requested aborting the conflicted rebase; run git rebase --abort.",
                    "plan": normalize_plan({
                        "root_cause": f"Abort ongoing conflicted rebase on '{conf_file}'.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": "git rebase --abort", "explanation": "Abort active rebase and restore pre-rebase branch.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git status",
                        "confidence": 0.98,
                    }),
                }
            elif op_kind == "continue_rebase_fixed":
                fact_sheet = format_repo_state(
                    head=f"DETACHED at {sha}",
                    ongoing_op="REBASE in progress",
                    conflicts=[f'"{conf_file}" (both_modified)'],
                    branches=["main", branch],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    rng.choice([
                        f"I finished fixing the conflict markers in {conf_file} — stage it and continue the rebase",
                        f"I already resolved {conf_file} manually; mark it staged and finish rebasing",
                    ]),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"User already fixed conflict markers in '{conf_file}'; do not emit RESOLVE_CONFLICT — stage '{conf_file}' and run git rebase --continue.",
                    "plan": normalize_plan({
                        "root_cause": f"Conflict markers in '{conf_file}' manually resolved; stage and continue rebase.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git add {conf_file}", "explanation": f"Stage resolved '{conf_file}'.", "requires_confirmation": False},
                            {"cmd": "git rebase --continue", "explanation": "Continue active rebase.", "requires_confirmation": False},
                        ],
                        "rollback_cmd": "git rebase --abort",
                        "confidence": 0.98,
                    }),
                }
            else:
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    ongoing_op="MERGE in progress",
                    conflicts=[f'"{conf_file}" (both_modified)'],
                    branches=[branch, "main"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f"I finished fixing conflicts in {conf_file} — stage it and finish the merge commit",
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"User already resolved conflicts in '{conf_file}'; stage it and complete the merge commit.",
                    "plan": normalize_plan({
                        "root_cause": f"Manual resolution in '{conf_file}' ready to stage and commit merge.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git add {conf_file}", "explanation": f"Stage resolved '{conf_file}'.", "requires_confirmation": False},
                            {"cmd": "git commit --no-edit", "explanation": "Finish merge commit.", "requires_confirmation": False},
                        ],
                        "rollback_cmd": "git merge --abort",
                        "confidence": 0.97,
                    }),
                }
        else:  # direct_dirty_stash_merge
            dirty_f = rng.choice(["README.md", "app.py", "billing.py", "src/lib.rs", "server/index.js"])
            src = rng.choice(["develop", "feature/api"])
            dst = "main"
            restore_after = rng.random() < 0.5
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {src} ({sha})",
                branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                unstaged="~1 -0",
                unstaged_files=[f"M {dirty_f}"],
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            steps = [
                {"cmd": f'git stash push -u -m "wip before merging {src}"', "explanation": "Save uncommitted changes safely in stash.", "requires_confirmation": False},
                {"cmd": f"git switch {dst}", "explanation": f"Switch to '{dst}'.", "requires_confirmation": False},
                {"cmd": f"git merge {src}", "explanation": f"Merge '{src}' into '{dst}'.", "requires_confirmation": False},
            ]
            if restore_after:
                intent = f"stash my work in {dirty_f}, switch to {dst}, merge {src} into {dst}, and pop stash"
                steps.append({"cmd": "git stash pop", "explanation": "Reapply stashed modifications.", "requires_confirmation": False})
            else:
                intent = f"stash my local edits in {dirty_f}, switch to {dst}, and merge {src} into {dst}"
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "PLAN",
                "thought": f"Working tree has only '{dirty_f}' modified; stash it first, switch to '{dst}', and merge '{src}' with MUTATING_SAFE.",
                "plan": normalize_plan({
                    "root_cause": f"Uncommitted edits in '{dirty_f}' preserved in stash before switching to '{dst}' and merging '{src}'.",
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": steps,
                    "rollback_cmd": f"git switch {src} && git stash pop",
                    "confidence": 0.97,
                }),
            }

    # ~23% INSPECT -> PLAN / REPLY trajectories
    elif roll < 0.65:
        submode = rng.choice([
            "inspect_branch_diff_before_merge",
            "plan_after_merge_inspect_ahead",
            "inspect_diverged",
            "inspect_conflict_stages",
            "inspect_reflog",
            "plan_after_inspect",
        ])
        if submode == "inspect_branch_diff_before_merge":
            src = rng.choice(["develop", "staging", random_branch(rng)])
            dst = rng.choice(["main", "master"])
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {src} ({sha})",
                branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                tracking=f"origin/{src} (ahead 0, behind 0)",
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            user_content = format_user_prompt(
                fact_sheet,
                rng.choice([
                    f"check if {src} has new commits and merge {src} into {dst}",
                    f"compare {src} and {dst} before merging {src} into {dst}",
                ]),
            )
            asst_json = {
                "action": "INSPECT",
                "thought": f"Check commit divergence between '{dst}' and '{src}' before planning merge.",
                "inspect_cmds": [
                    f"git rev-list --left-right --count {dst}...{src}",
                    f"git log --oneline -n 5 {dst}..{src}",
                ],
            }
        elif submode == "plan_after_merge_inspect_ahead":
            src = rng.choice(["develop", random_branch(rng)])
            dst = rng.choice(["main", "master"])
            ahead_n = rng.randint(1, 4)
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {src} ({sha})",
                branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                recent_commits=[f"{sha} feat: ready for {dst}"],
            )
            obs = [
                (f"git rev-list --left-right --count {dst}...{src}", f"0\t{ahead_n}"),
                (f"git log --oneline -n 5 {dst}..{src}", f"{sha} feat: ready for {dst}"),
            ]
            user_content = format_user_prompt(
                fact_sheet,
                f"merge the {src} branch into {dst}",
                observations=obs,
            )
            asst_json = {
                "action": "PLAN",
                "thought": f"Inspection confirms '{src}' is {ahead_n} commit(s) ahead of '{dst}' and working tree is clean.",
                "plan": normalize_plan({
                    "root_cause": f"Branch '{src}' is {ahead_n} commit(s) ahead of '{dst}' with clean working tree.",
                    "risk_tier": "MUTATING_SAFE",
                    "execution_steps": [
                        {"cmd": f"git switch {dst}", "explanation": f"Switch to '{dst}'.", "requires_confirmation": False},
                        {"cmd": f"git merge {src}", "explanation": f"Merge '{src}' into '{dst}'.", "requires_confirmation": False},
                    ],
                    "rollback_cmd": f"git switch {src}",
                    "confidence": 0.97,
                }),
            }
        elif submode == "inspect_diverged":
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
        elif submode == "inspect_conflict_stages":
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
        elif submode == "inspect_reflog":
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
        else:  # plan_after_inspect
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

    # ~12% Direct REPLY (informational queries + already-up-to-date observations)
    elif roll < 0.77:
        reply_mode = rng.choice(["already_merged", "which_branch", "working_tree_status", "ahead_behind_status"])
        if reply_mode == "already_merged":
            src = rng.choice(["develop", random_branch(rng)])
            dst = rng.choice(["main", "master"])
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {src} ({sha})",
                branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            obs = [(f"git rev-list --left-right --count {dst}...{src}", "0\t0")]
            user_content = format_user_prompt(
                fact_sheet,
                f"merge the {src} branch into {dst}",
                observations=obs,
            )
            asst_json = {
                "action": "REPLY",
                "thought": f"rev-list shows 0 commits ahead/behind between '{dst}' and '{src}'; nothing to merge.",
                "reply": f"Branch '{dst}' is already up to date with '{src}' (0 unmerged commits).",
            }
        elif reply_mode == "which_branch":
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {branch} ({sha})",
                branches=[branch, "main", "develop"],
                recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
            )
            user_content = format_user_prompt(
                fact_sheet,
                rng.choice(["what branch am I on?", "which branch is currently checked out?"]),
            )
            asst_json = {
                "action": "REPLY",
                "thought": "HEAD branch and SHA are available directly in [REPO_STATE].",
                "reply": f"You are currently on branch '{branch}' at commit {sha} with a clean working tree.",
            }
        elif reply_mode == "working_tree_status":
            clean_case = rng.random() < 0.6
            if clean_case:
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    branches=[branch, "main"],
                )
                reply_txt = f"Your working tree on '{branch}' is completely clean (0 staged, 0 unstaged, 0 untracked files)."
            else:
                dirty_f = rng.choice(FILES)
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    unstaged="~1 -0",
                    unstaged_files=[f"M {dirty_f}"],
                    branches=[branch, "main"],
                )
                reply_txt = f"Branch '{branch}' has 1 unstaged modification ({dirty_f}), 0 staged changes, and 0 untracked files."
            user_content = format_user_prompt(
                fact_sheet,
                rng.choice(["do I have any uncommitted changes?", "is my working tree clean?"]),
            )
            asst_json = {
                "action": "REPLY",
                "thought": "Read working tree counts directly from [REPO_STATE].",
                "reply": reply_txt,
            }
        else:
            ahead_n = rng.randint(1, 5)
            behind_n = rng.randint(0, 3)
            fact_sheet = format_repo_state(
                head=f"ATTACHED to {branch} ({sha})",
                tracking=f"origin/{branch} (ahead {ahead_n}, behind {behind_n})",
                branches=[branch, "main", f"origin/{branch}"],
            )
            user_content = format_user_prompt(fact_sheet, "how does my branch compare to origin?")
            asst_json = {
                "action": "REPLY",
                "thought": "Tracking divergence counts are directly in [REPO_STATE].",
                "reply": f"Branch '{branch}' tracks 'origin/{branch}' and is {ahead_n} commit(s) ahead and {behind_n} commit(s) behind.",
            }

    # ~10% RESOLVE_CONFLICT (unmerged markers present and user wants 3-way semantic merge, not abort/post-edit continue)
    elif roll < 0.87:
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
            rng.choice([
                f"Combine both changes in {', '.join(conf_files)} so neither side's logic is lost and continue.",
                f"Resolve the conflict markers inside {', '.join(conf_files)} by merging both features.",
            ]),
        )
        asst_json = {
            "action": "RESOLVE_CONFLICT",
            "thought": f"Both sides introduced conflicting hunks in {', '.join(conf_files)} requiring 3-way semantic merge synthesis.",
            "conflict_files": conf_files,
        }

    # ~13% Genuine ASK_CLARIFICATION + Paired CLARIFICATION_QA Resolution Turns
    else:
        if rng.random() < 0.40:
            # Turn 1: genuine ambiguity -> ASK_CLARIFICATION (varied, intent-specific thoughts)
            dirty_file = rng.choice(FILES)
            ahead_n = rng.randint(2, 5)
            behind_n = rng.randint(1, 4)
            scenario = rng.choice([
                (
                    format_repo_state(
                        head=f"ATTACHED to {branch} ({sha})",
                        tracking=f"origin/{branch} (ahead {ahead_n}, behind {behind_n})",
                        branches=[branch, "main", f"origin/{branch}"],
                        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                    ),
                    "Sync my branch with remote",
                    f"Your branch has diverged ({ahead_n} ahead, {behind_n} behind). Should I rebase your local commits onto upstream (rewriting history) or merge origin into your branch?",
                    f"Branch '{branch}' has diverged from 'origin/{branch}'; clarify whether user prefers rebase or merge.",
                ),
                (
                    format_repo_state(
                        head=f"ATTACHED to {branch} ({sha})",
                        unstaged="~1 -0",
                        untracked=1,
                        unstaged_files=[f"M {dirty_file}"],
                        untracked_files=["notes.txt"],
                    ),
                    rng.choice(["Clean up my working directory", "clear out all my recent edits in this repo"]),
                    f"You have uncommitted edits in {dirty_file} and untracked files. Should I stash them safely (`git stash push -u`) or discard them permanently?",
                    f"Uncommitted edits in '{dirty_file}' and untracked 'notes.txt' exist; confirm stash vs. permanent discard.",
                ),
                (
                    format_repo_state(
                        head=f"ATTACHED to main ({sha})",
                        branches=["main", "develop", "feature/ui"],
                        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                    ),
                    "merge the branch into main",
                    "Which branch would you like to merge into main (for example, `develop` or `feature/ui`)?",
                    "USER_INTENT says 'the branch' without specifying a source branch name.",
                ),
                (
                    format_repo_state(
                        head=f"ATTACHED to {branch} ({sha})",
                        branches=[branch, "main", f"origin/{branch}"],
                        tracking=f"origin/{branch} (ahead 1, behind 0)",
                        recent_commits=[f"{sha} {rng.choice(COMMIT_SUMMARIES)}"],
                    ),
                    rng.choice(["undo my last commit", "take back the last commit"]),
                    f"Your working tree on '{branch}' is completely clean. Should I undo the last commit keeping edits staged (soft reset), keep edits unstaged, or create a safe revert commit?",
                    f"Working tree is clean (0 staged, 0 unstaged, 0 untracked) on '{branch}'; ask whether user prefers soft reset, mixed reset, or revert.",
                ),
            ])
            fact_sheet, intent, question, clar_thought = scenario
            user_content = format_user_prompt(fact_sheet, intent)
            asst_json = {
                "action": "ASK_CLARIFICATION",
                "thought": clar_thought,
                "question": question,
            }
        else:
            # Turn 2: CLARIFICATION_QA already answered -> must resolve to PLAN for confirmed mutations or REPLY for cancel/read-only (never re-ask, never fake past-tense REPLY!)
            clar_case = rng.choice([
                "clean_tree_correction",
                "clean_tree_correction",
                "dirty_merge_stash_confirmed",
                "sync_rebase_chosen",
                "cleanup_stash_chosen",
                "undo_soft_chosen",
                "cancel_noop",
            ])
            if clar_case == "clean_tree_correction":
                src = rng.choice(["develop", "staging", random_branch(rng)])
                dst = rng.choice(["main", "master"])
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {src} ({sha})",
                    branches=[src, dst, f"origin/{src}", f"origin/{dst}"],
                    tracking=f"origin/{src} (ahead 0, behind 0)",
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    f"merge the {src} branch into {dst}",
                    clarification=(
                        rng.choice([
                            f"You have uncommitted local changes on {src}. Should I stash them?",
                            "Should I stash your local changes before merging?",
                        ]),
                        rng.choice([
                            "there are no uncommitted changes",
                            "working tree is clean, go ahead and merge",
                        ]),
                    ),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": f"CLARIFICATION_QA confirmed clean working tree; execute PLAN to switch to '{dst}' and merge '{src}' (do not emit REPLY).",
                    "plan": normalize_plan({
                        "root_cause": f"Merge '{src}' into '{dst}' with clean working tree confirmed.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": f"git switch {dst}", "explanation": f"Switch to target branch '{dst}'.", "requires_confirmation": False},
                            {"cmd": f"git merge {src}", "explanation": f"Merge '{src}' into '{dst}'.", "requires_confirmation": False},
                        ],
                        "rollback_cmd": f"git switch {src}",
                        "confidence": 0.98,
                    }),
                }
            elif clar_case == "dirty_merge_stash_confirmed":
                dirty_file = rng.choice(["billing.py", "app.py", "src/lib.rs"])
                src = rng.choice(["develop", "feature/billing"])
                dst = "main"
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {src} ({sha})",
                    unstaged="~1 -0",
                    unstaged_files=[f"M {dirty_file}"],
                    branches=[src, dst, "feature/billing"],
                )
                merge_src = "feature/billing" if src == "develop" else src
                user_content = format_user_prompt(
                    fact_sheet,
                    f"merge {merge_src} into {dst}",
                    clarification=(
                        f"You have uncommitted changes in {dirty_file}. Should I stash them before switching to {dst} and merging {merge_src}?",
                        "yes, stash them first, merge, and pop my stash back",
                    ),
                )
                steps = [
                    {"cmd": f'git stash push -u -m "wip before merging {merge_src}"', "explanation": "Stash uncommitted edits", "requires_confirmation": False},
                    {"cmd": f"git switch {dst}", "explanation": f"Switch to {dst}", "requires_confirmation": False},
                    {"cmd": f"git merge {merge_src}", "explanation": f"Merge {merge_src} into {dst}", "requires_confirmation": False},
                ]
                if src == "develop" and merge_src != "develop":
                    steps.append({"cmd": "git switch develop", "explanation": "Return to develop", "requires_confirmation": False})
                steps.append({"cmd": "git stash pop", "explanation": "Restore stashed edits", "requires_confirmation": False})
                asst_json = {
                    "action": "PLAN",
                    "thought": f"User confirmed stashing '{dirty_file}', merging '{merge_src}' into '{dst}', and restoring stash; output execution PLAN.",
                    "plan": normalize_plan({
                        "root_cause": f"Stash edits in '{dirty_file}', merge '{merge_src}' into '{dst}', then pop stash.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": steps,
                        "rollback_cmd": f"git switch {src}",
                        "confidence": 0.96,
                    }),
                }
            elif clar_case == "sync_rebase_chosen":
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    tracking=f"origin/{branch} (ahead 3, behind 2)",
                    branches=[branch, "main", f"origin/{branch}"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    "Sync my branch with remote",
                    clarification=(
                        "Should I rebase your local commits onto upstream or merge origin into your branch?",
                        "rebase onto upstream",
                    ),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": "User clarified preference for rebase; output PLAN to replay local commits onto upstream.",
                    "plan": normalize_plan({
                        "root_cause": f"Sync diverged branch '{branch}' via rebase onto 'origin/{branch}'.",
                        "risk_tier": "HISTORY_REWRITE",
                        "execution_steps": [
                            {"cmd": f"git pull --rebase origin {branch}", "explanation": f"Rebase '{branch}' onto 'origin/{branch}'.", "requires_confirmation": True}
                        ],
                        "rollback_cmd": "git rebase --abort",
                        "confidence": 0.96,
                    }),
                }
            elif clar_case == "cleanup_stash_chosen":
                dirty_file = rng.choice(FILES)
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    unstaged="~1 -0",
                    untracked=1,
                    unstaged_files=[f"M {dirty_file}"],
                    untracked_files=["notes.txt"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    "Clean up my working directory",
                    clarification=(
                        "Should I stash them safely (`git stash push -u`) or discard them permanently?",
                        "stash them safely",
                    ),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": "User chose safe preservation via stash; output execution PLAN.",
                    "plan": normalize_plan({
                        "root_cause": "Preserve uncommitted modifications and untracked files in stash.",
                        "risk_tier": "MUTATING_SAFE",
                        "execution_steps": [
                            {"cmd": 'git stash push -u -m "tsugi: clean worktree stash"', "explanation": "Stash tracked and untracked changes safely.", "requires_confirmation": False}
                        ],
                        "rollback_cmd": "git stash pop",
                        "confidence": 0.98,
                    }),
                }
            elif clar_case == "undo_soft_chosen":
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    branches=[branch, "main"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    "undo my last commit",
                    clarification=(
                        "Should I undo the last commit keeping edits staged, keep edits unstaged, or create a revert commit?",
                        "keep edits staged (soft reset)",
                    ),
                )
                asst_json = {
                    "action": "PLAN",
                    "thought": "User selected soft reset after clarification; output HISTORY_REWRITE PLAN.",
                    "plan": normalize_plan({
                        "root_cause": f"Soft-reset last commit on '{branch}' keeping edits staged.",
                        "risk_tier": "HISTORY_REWRITE",
                        "execution_steps": [
                            {"cmd": "git reset --soft HEAD~1", "explanation": "Move HEAD back one commit keeping edits staged.", "requires_confirmation": True}
                        ],
                        "rollback_cmd": "git reset --soft ORIG_HEAD",
                        "confidence": 0.97,
                    }),
                }
            else:
                fact_sheet = format_repo_state(
                    head=f"ATTACHED to {branch} ({sha})",
                    branches=[branch, "main"],
                )
                user_content = format_user_prompt(
                    fact_sheet,
                    "Sync my branch with remote",
                    clarification=(
                        "Should I rebase or merge?",
                        "never mind, leave everything as is",
                    ),
                )
                asst_json = {
                    "action": "REPLY",
                    "thought": "User explicitly cancelled any repository mutations after clarification.",
                    "reply": "Cancelled — leaving your repository unchanged.",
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
    total_examples: int = 12000,
    seed: int = 42,
    plan_only: bool = False,
) -> None:
    """Generate high-diversity, multi-task schema-aligned ChatML training dataset."""
    rng = random.Random(seed)
    dataset = []
    seen_prompts = set()

    # Seed dataset with real fault-injected & everyday Git repository scenarios grounded against probe
    real_entries = generate_real_git_incidents(rng)
    for entry in real_entries:
        if len(dataset) >= total_examples:
            break
        prompt_key = entry["messages"][1]["content"]
        if prompt_key in seen_prompts:
            continue
        seen_prompts.add(prompt_key)
        entry["id"] = f"tsugi-train-{len(dataset):05d}"
        dataset.append(entry)

    # Target multi-task distribution (Agentic Step boosted to ~28% to match runtime default):
    # Task A (Single & multi-turn + everyday + enterprise resolution plans): ~30%
    # Task B (Atomic commit splitting plans): ~10%
    # Task C (Command explanations): ~8%
    # Task D (File-specific operations): ~14%
    # Task E (Bounded agentic INSPECT / RESOLVE_CONFLICT / ASK_CLARIFICATION / REPLY / PLAN): ~28%
    # Task F (3-way semantic conflict synthesis): ~10%

    for _ in range(total_examples * 4):
        if len(dataset) >= total_examples:
            break

        if plan_only:
            roll = 0.15 if rng.random() < 0.70 else 0.55
        else:
            roll = rng.random()
        if roll < 0.30:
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
        elif roll < 0.40:
            entry = generate_split_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        elif roll < 0.48:
            entry = generate_explain_task(rng)
            entry["id"] = f"tsugi-train-{len(dataset):05d}"
        elif roll < 0.62:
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
    import argparse

    parser = argparse.ArgumentParser(description="Generate tsugi ChatML training dataset")
    parser.add_argument("--total", type=int, default=12000, help="Total examples to generate")
    parser.add_argument("--seed", type=int, default=42, help="Random seed")
    parser.add_argument(
        "--out",
        type=str,
        default=str(Path(__file__).parent / "dataset" / "tsugi_train.jsonl"),
        help="Output JSONL path",
    )
    args = parser.parse_args()
    build_chatml_dataset(Path(args.out), total_examples=args.total, seed=args.seed)
