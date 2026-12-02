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

> **Pending GPU Retrain & Hugging Face Release**:
> The 200-sample multi-task Oracle calibration above passed `--all-tasks --sandbox --gate` (`100.0%` overall, `100.0%` zero data loss).
> Run the following on a CUDA GPU environment (Colab or local >=6 GB VRAM) to populate **Zero-Shot Base**, **Stage 1 SFT**, **Stage 2 GRPO**, and **GGUF (`tsugi-1.5b-q4_k_m.gguf`)** rows, pin `CUSTOM_FINETUNE_MODEL_SHA256` in `crates/tsugi-core/src/config.rs`, and publish to Hugging Face:
>
> ```bash
> python training/synthetic_generator.py
> python training/train_unsloth.py --mode all --sft-epochs 2 --grpo-steps 300
> python training/eval_bench.py --all-tasks --eval-ground-truth --benchmark-all --gguf-path ~/.tsugi/models/tsugi-1.5b-q4_k_m.gguf --sandbox --gate
> python training/publish_hf.py --pin-sha --push
> ```
