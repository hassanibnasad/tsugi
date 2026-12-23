# Tsugi (次) — Enterprise-Grade Terminal Git Assistant

> A local-first, AI-powered Git diagnostic and resolution engine that runs entirely on your machine.
> No API keys. No cloud. No data leaves your laptop.

## Architecture

Tsugi treats Git as a **deterministic state machine** (a Directed Acyclic Graph) and uses a specialized local model (1.5B parameters) strictly as a reasoning engine over pre-fetched repository state, constrained by grammar-enforced schemas and an automatic rollback layer.

```
┌──────────────────────────────────────────────────────────────────┐
│                        tsugi CLI Binary                          │
├──────────┬──────────┬────────────┬──────────────────────────────┤
│ Layer 1  │ Layer 2  │  Layer 3   │          Layer 4             │
│ Probe    │ Tier-0   │  LLM       │  Guardrail + Snapshot        │
│ (git2)   │ Fast-path│  Engine    │  + Ledger + Executor         │
│ <10ms    │ <2ms     │  ~0.4s     │  Policy + Rollback + Audit   │
└──────────┴──────────┴────────────┴──────────────────────────────┘
```

### Layer 1: Deterministic Context Collector (`probe.rs`)
Uses libgit2 to inspect `.git/` state directories and produce a compact `RepoState` fact sheet in <10ms. Probes HEAD topology, ongoing operations (rebase/merge/cherry-pick/revert/bisect/mailbox), conflicts, tracking divergence, linked worktrees, submodule states, shallow clone status, and large staged binaries. The LLM **never sees raw terminal output** — it only receives the structured fact sheet.

### Layer 2: Tier-0 Fast-Path Engine (`tier0.rs`)
Pattern-matches 80+ canonical Git scenarios deterministically in <2ms **without invoking the LLM**. Handles ~80-90% of common developer issues (detached HEADs, diverged remotes, unpushed tracking, submodules, fast-forwards, stashes, and cleanup) with zero memory overhead.

### Layer 3: CPU-Tuned Idle-Timeout Daemon, Hybrid Escalation & Read-Only Tools (`daemon.rs`, `engine.rs`, `backend_client.rs`, `read_tools.rs`)
Runs an auto-managed, idle-timeout `llama-server` daemon locally via `mmap` (zero `mlock` memory starvation), physical CPU core thread auto-tuning (`sysinfo`), `q8_0` KV-cache quantization, and `cache_prompt` prefix reuse across turns — shutting down cleanly after 5 minutes of inactivity so idle RAM returns to 0 MB. Uses GBNF grammar constraints (`tsugi_agent_step.gbnf`, `tsugi_agent_step_post_clarify.gbnf`, `tsugi_plan.gbnf`, `tsugi_split.gbnf`, `tsugi_merge.gbnf`) for bounded `INSPECT` -> `RESOLVE_CONFLICT` -> `REPLY` -> `PLAN` reasoning and falls back to `llama-cli` if needed.

For complex semantic conflicts, multi-file merges, and verification repairs, `tsugi` can optionally escalate to a stronger local or API model (`OpenAiCompatible`, `Anthropic`, `Gemini`) with native tool-calling (`read_file`, `search_code`, `git_show_commit`, `list_all_conflicts`), dynamic context/step budgets, deterministic lockfile/whitespace/import-order pre-resolution, batch apply, auto-detected repo verification (`cargo check`, `package.json`, `pytest`, `go test`), and a bounded `2..=4` compile-error repair loop — keeping `SafetyVault` snapshots, guardrails, and user confirmations local.

### Layer 4: Guardrail + Snapshot + Ledger (`guardrail.rs`, `safety_vault.rs`, `ledger.rs`)
- **Guardrail**: Hard-blocks force-push/force-delete on protected branches (`main`, `master`, `release/*` unless `allow_protected_branch_rewrite: true` is configured), rewrites feature-branch `--force` to `--force-with-lease`, blocks non-`git` execution, and requires `--yes --force-dangerous` before auto-confirming `MutatingDangerous` or `HistoryRewrite` plans.
- **Snapshot**: Creates zero-cost 3-parent shadow backups (plus conflict tree snapshots) before every mutation for instant `tsugi undo`.
- **Ledger**: SQLite audit trail of every operation for history, rollback safety, and DPO training data.

## Usage

```bash
# Interactive conversational Git co-pilot (conversational REPL session)
tsugi                                     # Bare invocation launches interactive REPL
tsugi chat                                # Explicit REPL session launch

# Explain any complex Git command or strategy in plain English
tsugi explain "git rebase --onto main feat-a feat-b"
tsugi explain "git push --force-with-lease"

# Pre-PR Readiness Audit (conventional commits, WIP commits, secret leaks, linear history)
tsugi pr-ready                            # Compare against main/master
tsugi pr-ready --base develop             # Compare against specific base branch

# Reflog & Dangling Object Archaeology (resurrect accidentally lost commits)
tsugi recover                             # Find lost commits & print recovery branch commands
tsugi recover --limit 20

# Commit Graph Intelligence Analysis
tsugi log --analyze                       # Audit conventional commits % & WIP detection

# Diagnose and fix the current Git issue (or interactive conflict resolution)
tsugi fix "I messed up my rebase"
tsugi fix                                 # Auto-detect from repo state

# Diagnose without executing (dry run)
tsugi diagnose

# Undo the last tsugi operation (restores pre-fix state)
tsugi undo

# Autonomously split messy working tree changes into atomic, logical commits
tsugi split --dry-run                     # Preview proposed commit clusters
tsugi split                               # Interactive review & progressive commit

# Automated zero-touch setup (downloads llama-server/llama-cli + fine-tuned tsugi-1.5b & Qwen3-0.6B fallback into ~/.tsugi/)
tsugi setup
tsugi setup --stock                       # Explicitly use stock Qwen2.5-Coder-1.5B-Instruct (Q4_K_M, ~1.12 GB)
tsugi setup --finetuned                   # Explicitly select fine-tuned tsugi-1.5b-q8_0.gguf (~1.65 GB)

# Check system readiness, CPU threading, and daemon status
tsugi status
tsugi daemon status
tsugi daemon stop

# Optional: configure hybrid model escalation for semantic conflicts & repair (never pass raw keys on CLI)
tsugi config set-escalation --preset ollama
tsugi config set-escalation --preset anthropic --api-key-env ANTHROPIC_API_KEY
tsugi config show
tsugi config test
tsugi config clear-escalation

# Non-interactive automation (safe commands vs explicit dangerous opt-in)
tsugi fix --yes "unstage temp.log"
tsugi fix --yes --force-dangerous "reset hard HEAD~1"

# Install fail-safe Git guard hooks (automatic <15ms snapshots before rebase/merge/checkout)
tsugi guard install
tsugi guard status

# Shell failure integration (prints hint when any git command exits non-zero)
tsugi init powershell | Out-String | Invoke-Expression    # PowerShell
eval "$(tsugi init bash)"                                 # Bash
eval "$(tsugi init zsh)"                                  # Zsh

# View operation history
tsugi history
```

## Hardware Requirements

| Component | Minimum | Recommended |
|-----------|---------|-------------|
| RAM | 8 GB | 16 GB |
| CPU | Intel Core i3 | Intel Core i5+ |
| Disk | 1 GB free | 2 GB free |
| GPU | Not required | Not required |

The primary fine-tuned model ([hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b)) uses ~1.65 GB on disk (~1.8–2.0 GB RAM during active inference with `mmap` + `q8_0` KV-cache quantization) and exits automatically after 5 minutes of idle time (the optional `--stock` `Q4_K_M` model uses ~1.12 GB on disk). When free RAM drops below 1.2 GB, `tsugi` automatically selects the `Qwen3-0.6B` (`Q4_K_M`, ~397 MB) low-memory fallback.

## Models

| Model | Quantization | Size / RAM | Role |
|-------|-------------|------------|------|
| [hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b) (fine-tuned) | `Q8_0` GGUF (`tsugi-1.5b-q8_0.gguf`) | ~1.65 GB | Default Primary (≥ 1.2 GB free RAM) |
| Qwen2.5-Coder-1.5B-Instruct (`--stock`) | `Q4_K_M` | ~1.12 GB | Stock Primary fallback |
| Qwen3-0.6B | `Q4_K_M` | ~397 MB | Low-memory fallback (< 1.2 GB free RAM) |

## Phase 4: Real-Repo Conflict Mining & Build/Test Benchmark

```bash
# Mine real 2-parent conflicting merge commits (skips binaries, lockfile-only merges, and secrets)
python training/mine_merge_conflicts.py --repo /path/to/repo --emit-sft-jsonl training/dataset/real_merge_sft.jsonl

# Replay conflicts in ephemeral worktrees and score real build/test pass rate + zero data loss
python training/eval_merge_bench.py --dataset training/dataset/tsugi_real_conflicts.jsonl --gate --min-verify-pass 80
```

## Building

```bash
# Prerequisites: Rust toolchain (rustup.rs)
cargo build --release

# The binary is at target/release/tsugi (or tsugi.exe on Windows)
# Copy to your PATH:
cp target/release/tsugi ~/.local/bin/
```

## Project Structure

```
tsugi/
├── Cargo.toml                    # Workspace root
├── MODEL_CARD.md                 # Model specifications, safety & benchmarks
├── .github/workflows/ci.yml      # Cross-platform CI (Windows, Linux, macOS)
├── grammars/
│   ├── tsugi_plan.gbnf           # GBNF grammar for resolution plans
│   ├── tsugi_agent_step.gbnf     # GBNF grammar for INSPECT / RESOLVE_CONFLICT / PLAN steps
│   ├── tsugi_merge.gbnf          # GBNF grammar for 3-way semantic code merges
│   └── tsugi_split.gbnf          # GBNF grammar for atomic commit splitting
├── crates/
│   ├── tsugi-core/               # Core library (all 4 layers)
│   │   └── src/
│   │       ├── lib.rs            # Module declarations
│   │       ├── types.rs          # Shared type definitions (RepoState, ConflictHunk, AgentDecision, TsugiConfig)
│   │       ├── probe.rs          # Layer 1: Advanced Git state probe (hunks, stage blobs, submodules)
│   │       ├── tier0.rs          # Layer 2: Deterministic fast-path (80+ canonical patterns)
│   │       ├── daemon.rs         # Layer 3a: Idle-timeout CPU-tuned llama-server daemon manager
│   │       ├── engine.rs         # Layer 3b: LLM inference bridge with KV prefix caching
│   │       ├── merge_resolver.rs # 3-way semantic conflict synthesizer with diff preview & verify guard
│   │       ├── guardrail.rs      # Layer 4a: Safety policy engine & protected branch locks
│   │       ├── safety_vault.rs   # Layer 4b: Unified 3-parent snapshot & audit ledger
│   │       ├── coordinator.rs    # Deep engine facade (plan_agentic & execute_with_recovery)
│   │       ├── config.rs         # Configuration & SHA-256 asset resolution
│   │       ├── executor.rs       # Chain-aware Git command executor & observers
│   │       ├── formatter.rs      # ANSI terminal & conflict diff formatter
│   │       ├── explain.rs        # Static & contextual Git command explainer
│   │       ├── log_analysis.rs   # Commit graph intelligence analysis
│   │       ├── split_inference.rs# GBNF-constrained commit splitter
│   │       └── tier0_split.rs    # Repo-agnostic deterministic commit clustering
│   └── tsugi-cli/                # CLI binary
│       └── src/
│           ├── lib.rs            # Clap CLI parser & command routing
│           ├── repl.rs           # Conversational REPL Co-Pilot session
│           ├── pr_check.rs       # Pre-PR readiness auditor
│           ├── recover.rs        # Reflog & fsck dangling object archaeology
│           ├── setup.rs          # Zero-touch automated installer
│           ├── downloader.rs     # Streaming downloader with SHA-256 verification
│           ├── guard.rs          # Git guard hooks (<15ms auto-snapshots)
│           ├── conflict_ui.rs    # Interactive 3-choice conflict resolver
│           ├── split_ui.rs       # Progressive commit review & UI
│           ├── shell.rs          # Shell failure integration hooks
│           └── bin/              # tsugi & git-tsugi entry points
└── README.md
```

## Versioning & Releases

- CLI and core crates share `[workspace.package].version` in [Cargo.toml](Cargo.toml) (`tsugi --version`) and track release history in [CHANGELOG.md](CHANGELOG.md).
- Hugging Face fine-tuned weights ([hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b)) are pinned by immutable SHA-256 digest in `crates/tsugi-core/src/config.rs` and [MODEL_CARD.md](MODEL_CARD.md).
- To verify or bump versions cleanly before tagging (`vX.Y.Z`):

```bash
python scripts/bump_version.py --check
python scripts/bump_version.py 0.2.0
git tag -a v0.2.0 -m "Release v0.2.0" && git push origin v0.2.0
```

## License

Apache-2.0
