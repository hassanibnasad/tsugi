# Tsugi (次) — Local-First Terminal Git Assistant

> A local-first, AI-powered Git diagnostic and resolution engine that runs on your machine.
> Zero API keys required. No cloud by default. No data leaves your laptop unless you explicitly configure hybrid escalation.

## Quick Start (From Scratch)

### 1. Prerequisites

- **Git** installed and on your `PATH`
- **Hardware**:
  - **Minimum**: 8 GB RAM, x86_64 or ARM64 CPU (no GPU required), **2.5 GB free disk** (for default `tsugi-1.5b-q8_0.gguf` + `Qwen3-0.6B` fallback + `llama.cpp` binaries)
  - **Recommended**: 16 GB RAM, modern multi-core CPU, **4 GB free disk**
- **Rust toolchain** (only needed if building from source): [rustup.rs](https://rustup.rs)

> You can use `tsugi diagnose`, Tier-0 deterministic fixes, `tsugi explain` (static patterns), `tsugi pr-ready`, `tsugi recover`, `tsugi log --analyze`, `tsugi guard`, and `tsugi undo` immediately after installing the binaries — **before downloading any AI model**.

---

### 2. Install `tsugi` and `git-tsugi`

Both `tsugi` and `git-tsugi` are installed together so you can run either `tsugi <command>` or `git tsugi <command>`.

#### Option A: One-line installer (recommended)

Automatically detects your OS/CPU, downloads the latest release and `.sha256` from GitHub, verifies the checksum, installs `tsugi` + `git-tsugi` into `~/.local/bin`, updates `PATH` without duplicates (skips download if already up to date), and asks whether to run `tsugi setup` (`[Y/n]`, skipped automatically in CI/non-interactive shells).

**Windows (PowerShell):**

```powershell
irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex
```

**Windows (Command Prompt / `cmd`):**

```cmd
powershell -NoProfile -ExecutionPolicy Bypass -Command "irm https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.ps1 | iex"
```

**macOS / Linux:**

```bash
curl -fsSL https://raw.githubusercontent.com/hassanibnasad/tsugi/main/install.sh | sh
```

Optional overrides:
- Pin a version: `$env:TSUGI_VERSION = "0.4.0"` (PowerShell) or `TSUGI_VERSION=0.4.0` (Unix)
- Custom install dir: `$env:TSUGI_INSTALL_DIR = "..."` or `TSUGI_INSTALL_DIR=...`
- Force reinstall: `$env:TSUGI_FORCE = "1"` or `TSUGI_FORCE=1`
- Control setup prompt: `TSUGI_RUN_SETUP=1` (always run) or `TSUGI_RUN_SETUP=0` (skip)
- Leave `PATH` untouched: `TSUGI_NO_MODIFY_PATH=1`

#### Option B: Package manager (Scoop, plus Homebrew/WinGet manifests)

**Windows (Scoop):**

```powershell
scoop bucket add tsugi https://github.com/hassanibnasad/tsugi
scoop install tsugi
```

*(Ready-to-submit manifests are also included at `packaging/homebrew/tsugi.rb` and `packaging/winget/manifests/h/hassanibnasad/tsugi/`.)*

#### Option C: Manual release download

Download the matching archive (and optional `.sha256`) from [GitHub Releases](https://github.com/hassanibnasad/tsugi/releases) and extract both binaries into a folder on your `PATH` (e.g. `~/.local/bin` or `%USERPROFILE%\.local\bin`):

| Platform | Archive |
|----------|---------|
| Windows (x86_64) | `tsugi-windows-x86_64.zip` |
| Linux (x86_64) | `tsugi-linux-x86_64.tar.gz` |
| macOS (Apple Silicon) | `tsugi-macos-arm64.tar.gz` |
| macOS (Intel) | `tsugi-macos-x86_64.tar.gz` |

#### Option D: Build from source

```bash
git clone https://github.com/hassanibnasad/tsugi.git
cd tsugi
cargo build --release
```

Copy both `target/release/tsugi` and `target/release/git-tsugi` (`.exe` on Windows) into a folder on your `PATH` (e.g. `~/.local/bin`).

Verify the installation:

```bash
tsugi --version
git tsugi --version
```

---

### 3. Run Zero-Touch AI Setup

Run the automated setup wizard once. It detects your OS/CPU physical core count, downloads `llama-server` and `llama-cli` (`b4800`, skipped if already found on `PATH`), fetches and SHA-256-verifies the default fine-tuned model (`tsugi-1.5b-q8_0.gguf`, ~1.65 GB) plus the `Qwen3-0.6B-Q4_K_M.gguf` low-memory fallback (~397 MB), and saves config under `~/.tsugi/`:

```bash
tsugi setup
tsugi status
```

Useful setup flags:

```bash
tsugi setup --stock                       # Use stock Qwen2.5-Coder-1.5B-Instruct (Q4_K_M, ~1.12 GB)
tsugi setup --finetuned                   # Explicitly select fine-tuned tsugi-1.5b-q8_0.gguf (~1.65 GB)
tsugi setup --skip-fallback               # Skip downloading the ~397 MB Qwen3-0.6B fallback
tsugi setup --model-path /path/to/m.gguf  # Use an existing local GGUF file
tsugi setup --skip-download               # Offline / CI setup without downloading binaries or models
```

---

### 4. Optional Integrations

#### Shell failure hints (prompts you to run `tsugi` whenever a `git` command fails)

Add the line for your shell to your profile:

```powershell
# PowerShell ($PROFILE)
tsugi init powershell | Out-String | Invoke-Expression
```

```bash
# Bash (~/.bashrc)
eval "$(tsugi init bash)"

# Zsh (~/.zshrc)
eval "$(tsugi init zsh)"
```

```fish
# Fish (~/.config/fish/config.fish)
tsugi init fish | source
```

#### Git Guard pre-operation snapshots (<15ms automatic safety checkpoints)

```bash
# Current repository only (.git/hooks/)
tsugi guard install
tsugi guard status

# Or globally via git core.hooksPath
tsugi guard install --global
```

To remove hooks later: `tsugi guard uninstall` (or `--global`).

---

### 5. Optional: Hybrid Model Escalation (Semantic Conflicts & Repair)

By default, Tsugi stays 100% offline. For complex semantic merges, multi-file conflicts, verification repair loops, or opt-in `--allow-edit` tasks, you can escalate only those tasks to a stronger local (e.g., Ollama) or cloud model (`OpenAiCompatible`, `Anthropic`, `Gemini`). **API keys are read from environment variables — never pass raw keys on the CLI.**

```bash
# Local Ollama (default: http://127.0.0.1:11434/v1, qwen2.5-coder:14b)
tsugi config set-escalation --preset ollama

# OpenAI (default: gpt-4o, reads OPENAI_API_KEY)
tsugi config set-escalation --preset openai --api-key-env OPENAI_API_KEY

# Anthropic (default: claude-sonnet-4-20250514, reads ANTHROPIC_API_KEY)
tsugi config set-escalation --preset anthropic --api-key-env ANTHROPIC_API_KEY

# Google Gemini (default: gemini-2.5-pro, reads GEMINI_API_KEY)
tsugi config set-escalation --preset gemini --api-key-env GEMINI_API_KEY

# Custom endpoint / model / explicit verification command override
tsugi config set-escalation \
  --base-url https://your-endpoint/v1 \
  --model your-model \
  --protocol openai_compatible \
  --api-key-env MY_API_KEY \
  --max-repair-iterations 3 \
  --verify-cmd "cargo test --workspace"
```

Verify or inspect your config (secrets are always redacted), or return to offline-only mode:

```bash
tsugi config test
tsugi config show
tsugi config clear-escalation
```

**Repository rules (escalated routes only):** If your repo root contains `TSUGI.md`, `AGENTS.md`, or `CLAUDE.md` (checked in that priority order), Tsugi loads it automatically into escalated prompts so resolutions follow project conventions.

---

### 6. Start Using Tsugi in Any Git Repo

```bash
cd /path/to/your-repo

# 1. Inspect repo state (read-only dry run — never modifies anything)
tsugi diagnose

# 2. Fix the detected issue (or describe it in plain English)
tsugi fix
tsugi fix "I messed up my rebase"

# 3. Undo the last mutating tsugi operation at any time
tsugi undo

# 4. Or launch the interactive co-pilot REPL (bare `tsugi` opens chat)
tsugi
```

---

## Daily Usage & Command Reference

### Core Commands

```bash
# Interactive conversational Git co-pilot (per-repo turns persisted in SQLite)
tsugi                                     # Bare invocation launches REPL
tsugi chat                                # Explicit REPL launch

# Diagnose (read-only) & Fix
tsugi diagnose                            # Human-readable diagnosis + Tier-0 preview
tsugi diagnose --json                     # Machine-readable RepoState JSON
tsugi fix                                 # Auto-detect and resolve from repo state
tsugi fix "abort my cherry-pick safely"   # Natural-language intent
tsugi fix --yes "unstage temp.log"        # Auto-confirm safe/read-only steps only
tsugi fix --yes --force-dangerous "reset hard HEAD~1"  # Explicit opt-in for dangerous/history-rewrite plans
tsugi fix --allow-edit "fix failing test after merge"  # Opt in to escalated non-Git file edits & test/build verify

# Rollback, history & snapshot maintenance
tsugi undo                                # Restore pre-fix state (HEAD, branch tips, working tree, untracked files, conflict state)
tsugi history                             # Recent operations for the current repo (default --limit 10)
tsugi history --limit 25
tsugi cleanup --days 30                   # Prune snapshot refs older than N days

# Commit hygiene, explanation & recovery
tsugi split --dry-run                     # Preview atomic commit clusters
tsugi split                               # Interactive review & progressive commit
tsugi explain "git rebase --onto main feat-a feat-b"
tsugi pr-ready                            # Audit branch vs main/master (conventional commits, WIP, secrets, linear history)
tsugi pr-ready --base develop
tsugi recover                             # Search reflog & dangling objects for lost commits
tsugi recover --limit 20
tsugi log --analyze                       # Conventional commits % & WIP detection (default --limit 30)

# System, daemon & config
tsugi status                              # Setup readiness, models, and CPU core tuning
tsugi daemon status                       # Local llama-server PID, health & endpoint
tsugi daemon stop                         # Stop auto-managed llama-server
tsugi config show                         # Show active escalation/verification config (redacted)
tsugi config test                         # Probe connectivity & auth for escalated endpoint
```

### Global Flags

| Flag | Description |
|------|-------------|
| `-C, --repo <PATH>` | Run against a repository path other than the current directory |
| `-v, --verbose` | Enable debug logging |
| `--yes` | Auto-confirm safe/read-only steps (refuses dangerous/history-rewrite plans unless `--force-dangerous` is set) |
| `--force-dangerous` | Allow `--yes` to auto-confirm `MutatingDangerous` and `HistoryRewrite` plans |
| `--json` | Output JSON where supported (e.g., `diagnose`, `config show`, `config test`, `split`, `fix`) |
| `--allow-edit` | Opt in to escalated non-Git file edits and test/build verification for this invocation |

### Built-in REPL Commands (`tsugi` / `tsugi chat`)

Inside an interactive session, type plain English requests or any built-in command:

| Command | Action |
|---------|--------|
| `edit <request>` / `/edit <request>` | Run permissioned non-Git file edit & verification via escalated model (requires escalation config) |
| `explain <cmd>` | Stream a plain-English explanation of a Git command |
| `split [--dry-run]` | Split uncommitted changes into atomic commits |
| `pr-ready` | Audit active branch before opening a PR |
| `recover` | Search for lost or dangling commits |
| `status` / `diagnose` | Show repository health summary |
| `undo` | Roll back the last mutating Tsugi operation |
| `clear` / `reset-chat` | Clear persisted chat turns for the current repository |
| `help` / `?` | Print command help |
| `exit` / `quit` / `q` | Exit the session |

### Local Data Directory (`~/.tsugi/`)

- `~/.tsugi/config.json` — model paths, escalation settings, and verification preferences
- `~/.tsugi/ledger.sqlite` — operation audit log, snapshot metadata, and persisted REPL session turns
- `~/.tsugi/models/` — downloaded GGUF models
- `~/.tsugi/bin/` — Tsugi-managed `llama-server` and `llama-cli` binaries (if not already on `PATH`)

---

## Architecture

Tsugi treats Git as a **deterministic state machine** and uses a specialized local model (1.5B parameters) strictly as a reasoning engine over pre-fetched repository state, constrained by grammar-enforced schemas and an automatic rollback layer.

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
Uses `libgit2` to inspect `.git/` state directories and produce a compact `RepoState` fact sheet in <10ms (HEAD topology, ongoing rebase/merge/cherry-pick/revert/bisect/mailbox, conflicts, tracking divergence, linked worktrees, submodules, shallow clone status, and large staged binaries).

### Layer 2: Tier-0 Fast-Path Engine (`tier0.rs`)
Pattern-matches 80+ canonical Git scenarios deterministically in <2ms **without invoking the LLM** (detached HEADs, diverged remotes, unpushed tracking, submodules, fast-forwards, stashes, and cleanup).

### Layer 3: Local Daemon, Hybrid Escalation & Read-Only Tools (`daemon.rs`, `engine.rs`, `backend_client.rs`, `read_tools.rs`, `inference_router.rs`)
- Runs an auto-managed, idle-timeout `llama-server` daemon via `mmap` with physical CPU core thread tuning (`sysinfo`), `q8_0` KV-cache quantization, `cache_prompt` prefix reuse, and automatic shutdown after 5 minutes of inactivity (falls back to `llama-cli` when needed).
- Enforces GBNF grammars (`tsugi_agent_step.gbnf`, `tsugi_agent_step_post_clarify.gbnf`, `tsugi_plan.gbnf`, `tsugi_split.gbnf`, `tsugi_merge.gbnf`).
- Optionally escalates semantic conflicts, multi-file merges, failed repairs, and `--allow-edit` tasks to `OpenAiCompatible`, `Anthropic`, or `Gemini` backends with SSE streaming, native tool-calling, dynamic context/step budgets, deterministic pre-resolution (whitespace/no-op relative to base, import order, and 11 canonical lockfiles: `Cargo.lock`, `package-lock.json`, `pnpm-lock.yaml`, `yarn.lock`, `bun.lock`, `bun.lockb`, `poetry.lock`, `Pipfile.lock`, `uv.lock`, `go.sum`, `Gemfile.lock`), monorepo targeted verification, and a bounded `2..=4` compile/test repair loop.
- Provides 6 bounded read-only inspection tools (`read_file`, `search_code`, `search_regex`, `list_files`, `git_show_commit`, `list_all_conflicts`) with path/ref validation and size/timeout caps.

### Layer 4: Guardrail + Snapshot + Ledger (`guardrail.rs`, `safety_vault.rs`, `ledger.rs`)
- **Guardrail**: Hard-blocks force-push/force-delete on protected branches (`main`, `master`, `release/*` unless `allow_protected_branch_rewrite: true` is configured), rewrites feature-branch `--force` to `--force-with-lease`, blocks non-`git` execution in standard Git mode, and requires `--yes --force-dangerous` before auto-confirming `MutatingDangerous` or `HistoryRewrite` plans.
- **SafetyVault**: Captures 3-parent shadow backups (plus conflict working trees, `MERGE_HEAD`/rebase metadata, unmerged index stages/modes, and branch tips) before every mutation for instant `tsugi undo`. Uses `git config` directly so snapshots work even in repositories without global `user.name`/`user.email`.
- **Ledger**: SQLite audit trail of operations, snapshots, and per-repo REPL conversation turns.

---

## Models

| Model | Quantization | Size on Disk | Role |
|-------|-------------|--------------|------|
| [hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b) (fine-tuned) | `Q8_0` GGUF (`tsugi-1.5b-q8_0.gguf`) | ~1.65 GB | Default Primary (≥ 1.2 GB free RAM) |
| Qwen2.5-Coder-1.5B-Instruct (`--stock`) | `Q4_K_M` | ~1.12 GB | Stock Primary option |
| Qwen3-0.6B | `Q4_K_M` | ~397 MB | Low-memory fallback (< 1.2 GB free RAM) |

---

## Phase 4: Real-Repo Conflict Mining & Build/Test Benchmark

```bash
# Mine real 2-parent conflicting merge commits (skips binaries, lockfile-only merges, and secrets)
python training/mine_merge_conflicts.py --repo /path/to/repo --emit-sft-jsonl training/dataset/real_merge_sft.jsonl

# Replay conflicts in ephemeral worktrees and score real build/test pass rate + zero data loss
python training/eval_merge_bench.py --dataset training/dataset/tsugi_real_conflicts.jsonl --gate --min-verify-pass 80
```

---

## Project Structure

```
tsugi/
├── Cargo.toml                         # Workspace root (version & dependencies)
├── CHANGELOG.md                       # Release history
├── MODEL_CARD.md                      # Model specifications, safety & benchmarks
├── install.ps1                        # One-line Windows PowerShell installer
├── install.sh                         # One-line macOS / Linux POSIX installer
├── bucket/tsugi.json                  # Scoop bucket manifest
├── packaging/                         # Homebrew formula & WinGet manifests
├── .github/workflows/                 # CI (Linux, Windows, macOS) & Release workflows
├── grammars/
│   ├── tsugi_agent_step.gbnf          # INSPECT / RESOLVE_CONFLICT / REPLY / PLAN grammar
│   ├── tsugi_agent_step_post_clarify.gbnf
│   ├── tsugi_merge.gbnf               # 3-way semantic code merge grammar
│   ├── tsugi_plan.gbnf                # Resolution plan grammar
│   └── tsugi_split.gbnf               # Atomic commit split grammar
├── crates/
│   ├── tsugi-core/                    # Core library (all 4 layers)
│   │   ├── src/
│   │   │   ├── lib.rs                 # Public module exports
│   │   │   ├── types.rs               # Shared types (RepoState, TsugiConfig, ReadOnlyToolCall)
│   │   │   ├── probe.rs               # Layer 1: libgit2 repository state probe
│   │   │   ├── conflict_facts.rs      # Canonical lockfile registry (11 lockfiles) & marker parser
│   │   │   ├── tier0.rs               # Layer 2: Deterministic fast-path (80+ patterns)
│   │   │   ├── tier0_split.rs         # Deterministic commit clustering
│   │   │   ├── daemon.rs              # Idle-timeout CPU-tuned llama-server manager
│   │   │   ├── engine.rs              # Local LLM inference bridge with KV prefix caching
│   │   │   ├── backend_client.rs      # Multi-protocol escalated client (OpenAI/Anthropic/Gemini, SSE)
│   │   │   ├── inference_router.rs    # Hybrid local vs escalated routing policy
│   │   │   ├── read_tools.rs          # 6 bounded read-only repo tools + repo rules loader
│   │   │   ├── merge_resolver/        # Transactional batch merge, deterministic rules, synthesis & repair
│   │   │   │   ├── mod.rs
│   │   │   │   ├── batch_tx.rs
│   │   │   │   ├── deterministic.rs
│   │   │   │   ├── synthesis.rs
│   │   │   │   ├── verify_and_lockfile.rs
│   │   │   │   └── tests.rs
│   │   │   ├── guardrail.rs           # Layer 4a: Safety policy & protected branch locks
│   │   │   ├── safety_vault.rs        # Layer 4b: 3-parent snapshots & atomic rollback
│   │   │   ├── ledger.rs              # SQLite audit log & persisted REPL session turns
│   │   │   ├── coordinator.rs         # Deep engine facade (TsugiEngine)
│   │   │   ├── config.rs              # Config persistence & SHA-256 asset constants
│   │   │   ├── executor.rs            # Bounded subprocess & chain-aware Git executor
│   │   │   ├── formatter.rs           # Terminal & conflict diff formatting
│   │   │   ├── explain.rs             # Static & contextual Git command explainer
│   │   │   ├── log_analysis.rs        # Commit graph intelligence analysis
│   │   │   └── split_inference.rs     # GBNF-constrained commit splitter
│   │   └── tests/                     # Integration & acceptance test suites
│   └── tsugi-cli/                     # CLI binaries (tsugi & git-tsugi)
│       └── src/
│           ├── lib.rs                 # Clap CLI parser & command routing
│           ├── workflow.rs            # Unified turn, conflict, edit & undo orchestration
│           ├── repl.rs                # Interactive co-pilot REPL session
│           ├── pr_check.rs            # Pre-PR readiness auditor
│           ├── recover.rs             # Reflog & fsck dangling object archaeology
│           ├── setup.rs               # Zero-touch automated installer
│           ├── downloader.rs          # Streaming downloader with SHA-256 verification
│           ├── guard.rs               # Git guard hooks (<15ms auto-snapshots)
│           ├── conflict_ui.rs         # Interactive conflict resolver UI
│           ├── split_ui.rs            # Progressive commit review UI
│           ├── shell.rs               # Shell failure integration hooks
│           ├── spinner.rs             # Terminal spinner helper
│           └── bin/                   # tsugi.rs & git-tsugi.rs entry points
├── scripts/
│   ├── bump_version.py                # SemVer & changelog parity checker/bumper
│   ├── test_bump_version.py
│   └── update_manifests.py            # Scoop / Homebrew / WinGet manifest generator & checker
└── training/                          # Synthetic/OSS dataset mining, training & eval pipelines
```

---

## Versioning & Releases

- CLI and core crates share `[workspace.package].version` in [Cargo.toml](Cargo.toml) (`tsugi --version`) and track release history in [CHANGELOG.md](CHANGELOG.md).
- Fine-tuned weights ([hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b)) are pinned by immutable SHA-256 digest in [crates/tsugi-core/src/config.rs](crates/tsugi-core/src/config.rs) and [MODEL_CARD.md](MODEL_CARD.md).
- To verify or bump versions before tagging (`vX.Y.Z`):

```bash
python scripts/bump_version.py --check
python scripts/bump_version.py 0.4.0
git tag -a v0.4.0 -m "Release v0.4.0" && git push origin v0.4.0
```

## License

Apache-2.0
