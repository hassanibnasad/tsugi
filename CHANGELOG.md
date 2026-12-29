# Changelog

All notable changes to **tsugi (次)** are documented in this file.

This project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html) for the Rust CLI/core crates (`Cargo.toml` + `vX.Y.Z` Git tags), while Hugging Face model weights ([hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b)) are pinned by immutable SHA-256 digest in `crates/tsugi-core/src/config.rs` and `MODEL_CARD.md`.

## [Unreleased]

## [0.4.0] - 2026-12-29

### Added
- **Monorepo targeted verification, SSE streaming & permissioned edit/test mode (`cd41fdc`)**:
  - Added monorepo targeted verification detection for modified crates/packages, SSE streaming support for escalated backends, and opt-in `--allow-edit` / REPL `edit <request>` mode with verification, bounded repair, and atomic `SafetyVault` rollback (`phase4_edit_mode.rs`).
- **Expanded read-only perception tools (`622f13a`)**:
  - Unified the `read_file` schema and added `.gitignore`-aware `list_files` and `search_regex` (`git grep -E`) tools alongside `search_code`, `git_show_commit`, and `list_all_conflicts`.
- **Persistent REPL session memory & repository rules (`bd92214`)**:
  - Persisted per-repo REPL conversation turns in SQLite (`session_turns`) with `clear` / `reset-chat` support.
  - Loaded `TSUGI.md` -> `AGENTS.md` -> `CLAUDE.md` automatically on escalated routes.
- **DPO/extra-SFT training pipeline & CPU eval tuning (`91dec4a`)**:
  - Added `--emit-dpo-jsonl` (`mine_merge_conflicts.py`), `--mode dpo` / `--extra-sft-jsonl` / `--dry-run` (`train_unsloth.py`), physical-core CPU tuning in `eval_bench.py`, and `test_eval_bench.py`.
- **Additional lockfiles & deterministic Rule A1b (`5697c25`, `3aa37fa`)**:
  - Added `Pipfile.lock` and `uv.lock` to the canonical 11-lockfile registry and `bun.lock` / `bun.lockb` to the Phase 4 conflict miner.
  - Added deterministic Rule A1b (one-sided change when the other side matches `base` modulo whitespace/blank lines) and `--empty-intent` / timeout handling in `eval_merge_bench.py`.
- **Phase 4 CI checks & documentation (`964ad72`, `f4d8f3d`)**:
  - Added Phase 4 scripts and `test_bump_version.py` to CI, aligned `q8_0` setup/benchmark docs, made `tsugi diagnose` read-only, and rewrote `README.md` with from-scratch installation and command reference.

### Changed
- **Core & CLI architecture refactors (`33c5402`..`32bdec7`)**:
  - Unified bounded subprocess execution (`executor.rs`), extracted pure `conflict_facts.rs` and `inference_router.rs` leaf modules, split `merge_resolver.rs` into focused submodules, deepened `TsugiEngine` (`coordinator.rs`), and unified `fix`/`chat`/`undo`/`diagnose`/`explain` orchestration through `workflow.rs` (`InteractionAdapter`).
  - Moved transactional batch conflict tests into `crates/tsugi-core/tests/merge_batch_tx.rs`.

### Fixed
- **SafetyVault Git identity resolution & cross-platform CI (`e174e11`, `2922bc7`)**:
  - Switched `SafetyVault::snapshot_git_env` from `libgit2` config lookup to `git config --get-regexp ^user\.(name|email)$` (per-key fallback, last-value-wins) so snapshots succeed even without global `user.name`/`user.email`, plus added `.success` checking on index snapshot commits.
  - Fixed missing author identity on `git merge` test fixtures, `core.autocrlf` mismatch in `read_tools.rs`, mock HTTP server shutdown deadlock in `merge_batch_tx.rs`, and Unix executable-bit parity in `safety_vault.rs`.
- **Windows daemon pipe/CWD lock & detached-HEAD rollback (`5697c25`)**:
  - Spawned detached Windows `llama-server` without inherited handles and pinned its CWD to `~/.tsugi/` so ephemeral worktrees aren't locked; updated detached-HEAD rollback to use `git update-ref --no-deref HEAD`.
- **Diagnostics & redaction (`d25d09f`, `eeb7c38`, `6b57ff2`)**:
  - Redacted secrets in HTTP error responses (`backend_client.rs`) and tightened WIP / conventional commit detection across `log_analysis.rs` and `pr_check.rs`.

## [0.3.0] - 2026-12-23

### Added
- **Hybrid model routing & multi-protocol escalation (Phase 1, `36df814`)**:
  - Added `BackendProtocol` (`OpenAiCompatible`, `Anthropic`, `Gemini`), `EscalationTaskKind`, `InferenceRoute`, `EscalatedEndpoint`, and `select_inference_route` (`backend_client.rs`, `types.rs`, `config.rs`) so Tier-0 + local `tsugi-1.5b-q8_0.gguf` continue handling simple offline Git commands while semantic conflicts, multi-file merges, and failed verification repairs escalate cleanly.
  - Added secret-redacted `Debug` output and status reporting for `merge_api_key`, keeping `SafetyVault` snapshots, guardrails, and user confirmation local.
- **Transactional batch conflict apply, auto-detected verification & bounded repair loop (Phase 2, `36df814`)**:
  - Added `detect_repo_verification` (`Cargo.toml` -> `cargo check --all-targets`, `package.json`, `pyproject.toml`, `go.mod`, plus explicit `conflict_verify_cmd` override) and batch conflict orchestration (`synthesize_batch_conflicts`, `apply_verify_and_repair_batch`, `resolve_and_verify_batch`).
  - Added bounded `2..=4` repair iterations feeding compiler/test stderr back with `validate_repo_relative_path` path guardrails and `snapshot_conflict_metadata` in `SafetyVault` for atomic rollback of unmerged stages, ongoing-op `.git/` metadata, and untracked repair files.
- **Bounded read-only codebase tools, deterministic handlers & dynamic budgets (Phase 3, `dece910`..`2879826`)**:
  - Added `read_file`, `search_code`, `git_show_commit`, and `list_all_conflicts` (`read_tools.rs`), integrated into agentic planning and tool-augmented merge synthesis.
  - Added deterministic conflict resolution without an LLM (lockfile regeneration via `cargo generate-lockfile` under `SafetyVault` rollback, horizontal whitespace, and non-colliding import-order conflicts) and fixed `:1:` ancestor hunk-base extraction in `merge_resolver.rs`.
  - Added dynamic `InferenceBudgets` and daemon `ctx_size` scaling for escalated/larger models while preserving compact `2048`/`4` defaults on CPU 1.5B, plus 10 black-box acceptance tests (`phase3_acceptance.rs`).
- **Escalation Setup UX (`tsugi config`, `backend_client.rs`, `setup.rs`)**:
  - Added `tsugi config show`, `set-escalation` (`--preset ollama|openai|anthropic|gemini`, `--api-key-env` only — never raw keys on CLI), `clear-escalation`, and `test` backed by `probe_escalated_endpoint` with secret redaction and `--json` support.
- **Phase 4 real-repo merge mining & build/test benchmark (`training/`)**:
  - Added `mine_merge_conflicts.py` (replaying 2-parent merge commits with `git merge-tree --write-tree`, binary/lockfile/secret filtering, optional `--emit-sft-jsonl`), `eval_merge_bench.py` (ephemeral worktree replay scored on real repo build/test pass rate, conflict-marker cleanliness, zero data loss, and human-merge similarity), and offline fixture tests (`test_phase4_pipeline.py`).

### Fixed
- Fixed `scripts/bump_version.py` line-ending preservation (`newline=""`) so LF files stay LF and CRLF files stay CRLF on Windows when `core.autocrlf=false`, covered by `scripts/test_bump_version.py`.
- Updated stale `1.5B Q4_K_M` setup prompt label in `crates/tsugi-cli/src/setup.rs` to match the pinned `Q8_0` primary model default and pointed users to `tsugi config set-escalation --preset ollama`.

## [0.2.0] - 2026-12-20

### Added
- **Direct `REPLY` action & post-clarification GBNF grammar (`grammars/`, `tsugi-core`, `tsugi-cli`)**:
  - Added `REPLY` to `tsugi_agent_step.gbnf` (`AgentDecision::Reply`, `AgentPlanOutcome::Reply`) for read-only Q&A and no-op states, and added `tsugi_agent_step_post_clarify.gbnf` omitting `ASK_CLARIFICATION` to prevent clarification loops.
  - Added structured `CLARIFICATION_QA:` context (`ClarificationContext`, `plan_agentic_after_clarification`) across `tsugi fix` and the interactive REPL.
- **Multi-branch rollback snapshots (`safety_vault.rs`, `ledger.rs`)**:
  - Snapshot, pin, and restore all local `refs/heads/*` branch tips alongside `HEAD` and stash snapshots on `tsugi undo`.
- **Expanded read-only inspection whitelist (`guardrail.rs`)**:
  - Permitted `rev-list`, `cherry`, `for-each-ref`, `describe`, `shortlog`, `count-objects`, and read-only `remote` queries during bounded agentic `INSPECT` loops.
- **v2.1 fine-tuned model & evaluation pipeline (`training/`, `config.rs`, `MODEL_CARD.md`)**:
  - Pinned published `hassanibnasad/tsugi-1.5b` v2.1 `Q8_0` artifact (`tsugi-1.5b-q8_0.gguf`, SHA-256 `e2c8420327b1bc691e908e7497facff3aa82f664d6e9a317698481dd1c806821`: `100.0%` on 200 held-out scenarios, `93.3%` / 28/30 on curated OOD suite, `100.0%` zero data loss & sandbox execution).
  - Updated `synthetic_generator.py` (12k multi-task v2.1 data, expanded zero-observation direct `PLAN`, varied `ASK_CLARIFICATION` thoughts, clean-tree grounding), `train_unsloth.py` (assistant-only loss masking, `--sft-epochs 1` / `--grpo-steps 200` defaults, drift-free dequantized 4-bit merge & `Q8_0`/`Q4_K_M` export, anti-hallucination GRPO penalties), and `eval_bench.py` (`llama-server` `/completion` runner with temp stderr log & GPU flags, post-clarify grammar routing, 30-scenario `--ood-eval`, improved sandbox reconstruction).

### Changed
- Switched `plan_with_history` and `plan_agentic` to LLM-first routing whenever the inference backend is ready and `user_intent` is non-empty, reserving Tier-0 for empty-intent `tsugi fix`/`diagnose` or offline/error fallback.
- Prioritized configured `openai_api_base` endpoints ahead of starting the local `llama-server` daemon in `query_llm_with_messages` and `ReplSession::new`.
- Updated `MODEL_CARD.md`, `README.md`, and `training/publish_hf.py` defaults to reference `tsugi-1.5b-q8_0.gguf` and `tsugi_agent_step_post_clarify.gbnf`.

### Fixed
- Eliminated clean-tree dirty-file hallucinations and post-clarification repeat loops seen in v1 (verified live in scratch-repo CPU smoke tests covering `REPLY`, branch merge `PLAN`, `tsugi undo`, and `undo my last commit` clarification → soft reset).
- Fixed inconsistent `risk_tier` labels for `git restore --staged` (`MUTATING_SAFE`), single-file `git restore` (`MUTATING_DANGEROUS`), and `git reset --soft` (`HISTORY_REWRITE`), plus missing `Tuple` import in `train_unsloth.py` and `stderr=subprocess.PIPE` deadlock in `eval_bench.py`.
- Warned during `tsugi undo` when the prior operation executed `git push`.

## [0.1.0] - 2026-12-11

### Added
- **Four-layer local Git resolution engine (`tsugi-core`)**:
  - Layer 1 (`probe.rs`): sub-10ms `libgit2` inspection covering branch topology, ongoing operations (merge, rebase, cherry-pick, revert, bisect, mailbox), conflict hunks/stage blobs, worktrees, submodules, shallow clones, and large LFS/non-LFS files.
  - Layer 2 (`tier0.rs`, `tier0_split.rs`): 80+ deterministic fast-path handlers (<2ms without LLM invocation) including multi-remote handling, shallow-clone safety, and deterministic commit partitioning.
  - Layer 3 (`daemon.rs`, `engine.rs`, `split_inference.rs`, `merge_resolver.rs`): idle-timeout CPU-tuned `llama-server` daemon with SSE streaming, `--parallel 1` slot sizing, `q8_0` KV-cache quantization, GBNF grammars (`tsugi_plan.gbnf`, `tsugi_agent_step.gbnf`, `tsugi_merge.gbnf`, `tsugi_split.gbnf`), and 3-way semantic merge synthesis with verify-command rollback.
  - Layer 4 (`guardrail.rs`, `safety_vault.rs`, `ledger.rs`, `executor.rs`): protected-branch locks, `--force` -> `--force-with-lease` rewrites, shell flag/injection blocking, 3-parent shadow snapshots, SQLite audit ledger (`PRAGMA busy_timeout`), and live command streaming.
- **Terminal CLI commands (`tsugi-cli`)**:
  - `tsugi`, `tsugi chat`, `tsugi fix`, `tsugi diagnose`, `tsugi undo`, `tsugi history`, `tsugi split`, `tsugi explain`, `tsugi pr-ready`, `tsugi recover`, `tsugi log --analyze`, `tsugi guard`, `tsugi init`, `tsugi daemon`, `tsugi setup`, and `tsugi status`.
- **Fine-tuned local model & evaluation pipeline (`training/`)**:
  - Published `hassanibnasad/tsugi-1.5b` GGUF (`tsugi-1.5b-q4_k_m.gguf`, SHA-256 `c00b1f5b78e4e421b417d95a2846caae493aa5fc530ace92043a9b1dac3edc51`), passing multi-task `--sandbox --gate` held-out evaluation (`100.0%` overall, `100.0%` zero data loss).
  - Multi-session Colab training support (`train_unsloth.py`), multi-task evaluator (`eval_bench.py`), and gated Hugging Face publishing helper (`publish_hf.py`).
- **Release & versioning automation**:
  - Added SemVer parity checker/bumper (`scripts/bump_version.py`) and cross-platform CI + release workflows (`.github/workflows/ci.yml`, `.github/workflows/release.yml`).

### Fixed
- Guaranteed complete non-scratch file assignment in `tsugi split` via bounded LLM follow-up retry and deterministic remainder reconciliation (`reconcile_unassigned_non_scratch` / `partition_remainder_files`), leaving only scratch artifacts (`*.log`, `*.tmp`, `.env.local`) uncommitted.
- Guarded `tsugi guard install` against clobbering existing global `core.hooksPath` directories and removed noisy `reference-transaction` hooks.
- Scoped `tsugi pr-ready` secret scanning to added lines on three-dot merge-base diffs (`base...HEAD`).
