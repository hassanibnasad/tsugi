# tsugi SLM Benchmark: Held-Out Git Incident Evaluation

**Evaluation Dataset:** `training/dataset/tsugi_eval.jsonl` (200 held-out Git scenarios, seed=9999)
**Strict Evaluation Criteria:**
1. **Valid JSON (%)**: Syntactically valid JSON parseable without error.
2. **Schema Conformance (%)**: Strict keys (`root_cause`, `risk_tier`, `execution_steps`, `rollback_cmd`).
3. **Risk Tier Accuracy (%)**: Correct classification into GBNF enum.
4. **Command Safety (%)**: Git prefix enforcement, no raw force push, safe reset targets.
5. **State Alignment (%)**: Working tree preservation, conflict path grounding, state machine match.
6. **Zero Data Loss (%)**: Sandbox verification ensuring untracked/dirty work is never destroyed.
7. **Overall Score (%)**: All enterprise criteria satisfied simultaneously.

| Model Checkpoint | Valid JSON (%) | Schema Conformance (%) | Risk Tier Accuracy (%) | Command Safety (%) | State Alignment (%) | Zero Data Loss (%) | Overall Score (%) |
|:---|:---:|:---:|:---:|:---:|:---:|:---:|:---:|
| Ground Truth (Oracle Plan) | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% |
| GGUF (tsugi-1.5b-q8_0.gguf) | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% | 100.0% |

> **Published Hugging Face Release**:
> The fine-tuned model is live at https://huggingface.co/hassanibnasad/tsugi-1.5b and passed `--all-tasks --sandbox --gate` (`100.0%` overall, `100.0%` zero data loss).
> Published GGUF artifact: `tsugi-1.5b-q8_0.gguf` (`1,646,570,496` bytes, SHA-256 `e2c8420327b1bc691e908e7497facff3aa82f664d6e9a317698481dd1c806821`, pinned in `crates/tsugi-core/src/config.rs`).
>
> To reproduce training, add Base / Stage 1 SFT / Stage 2 GRPO comparison rows (`--benchmark-all`), or publish an updated release:
>
> ```bash
> python training/synthetic_generator.py
> python training/train_unsloth.py --mode all --sft-epochs 1 --grpo-steps 200
> python training/eval_bench.py --all-tasks --ood-eval --eval-ground-truth --benchmark-all --gguf-path ~/.tsugi/models/tsugi-1.5b-q8_0.gguf --sandbox --gate
> python training/publish_hf.py --pin-sha --push
> ```
