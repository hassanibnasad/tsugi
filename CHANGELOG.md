# Changelog

All notable changes to **tsugi (次)** are documented in this file.

This project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html) for the Rust CLI/core crates (`Cargo.toml` + `vX.Y.Z` Git tags), while Hugging Face model weights ([hassanibnasad/tsugi-1.5b](https://huggingface.co/hassanibnasad/tsugi-1.5b)) are pinned by immutable SHA-256 digest in `crates/tsugi-core/src/config.rs` and `MODEL_CARD.md`.

## [Unreleased]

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
