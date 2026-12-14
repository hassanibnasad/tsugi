#!/usr/bin/env python3
"""
tsugi (次) Hugging Face Model Release & Verification Helper.

Verifies that a quantized GGUF model passes the held-out sandbox release gate,
computes its SHA-256 digest, optionally pins `CUSTOM_FINETUNE_MODEL_SHA256` in
`crates/tsugi-core/src/config.rs` and `MODEL_CARD.md`, stages the Hugging Face
repository bundle (GGUF, optional LoRA adapter, GBNF grammars, README.md), and
uploads it to Hugging Face Hub.
"""

import argparse
import hashlib
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Optional

SCRIPT_DIR = Path(__file__).resolve().parent
REPO_ROOT = SCRIPT_DIR.parent
DEFAULT_REPO_ID = "hassanibnasad/tsugi-1.5b"
DEFAULT_GGUF_NAME = "tsugi-1.5b-q4_k_m.gguf"


def compute_sha256(file_path: Path) -> str:
    """Compute lowercase hexadecimal SHA-256 digest of a model file."""
    hasher = hashlib.sha256()
    with file_path.open("rb") as f:
        for chunk in iter(lambda: f.read(4 * 1024 * 1024), b""):
            hasher.update(chunk)
    return hasher.hexdigest()


def discover_lora_dir(explicit: Optional[str]) -> Optional[Path]:
    """Locate saved LoRA adapter directory if present."""
    if explicit:
        p = Path(explicit).expanduser()
        return p if p.is_dir() else None
    for cand in [
        Path("/content/drive/MyDrive/tsugi/checkpoints/tsugi_qwen_lora"),
        REPO_ROOT / "tsugi_checkpoints" / "tsugi_qwen_lora",
        SCRIPT_DIR / "tsugi_checkpoints" / "tsugi_qwen_lora",
    ]:
        if cand.is_dir():
            return cand
    return None


def run_release_gate(
    gguf_path: Path,
    llama_cli: str,
    output_md: Path,
    llama_server: Optional[str] = None,
) -> None:
    """Execute eval_bench.py --all-tasks --ood-eval --sandbox --gate against the candidate GGUF."""
    cmd = [
        sys.executable,
        str(SCRIPT_DIR / "eval_bench.py"),
        "--all-tasks",
        "--ood-eval",
        "--eval-ground-truth",
        "--gguf-path",
        str(gguf_path),
        "--llama-cli",
        llama_cli,
        "--sandbox",
        "--gate",
        "--output-md",
        str(output_md),
    ]
    if llama_server:
        cmd.extend(["--llama-server", llama_server])
    print(f"[*] Running release gate verification: {' '.join(cmd)}")
    proc = subprocess.run(cmd, cwd=str(REPO_ROOT))
    if proc.returncode != 0:
        raise RuntimeError(
            f"Release gate failed (exit code {proc.returncode}). Refusing to publish unverified model."
        )


def _update_model_card_sha(card_text: str, gguf_name: str, sha256_hex: str) -> str:
    """Update the Fine-Tuned SHA-256 bullet in MODEL_CARD.md text."""
    return re.sub(
        r"- \*\*Fine-Tuned `tsugi-1\.5b[^`]*\.gguf` SHA-256:\*\* .*",
        f"- **Fine-Tuned `{gguf_name}` SHA-256:** `{sha256_hex}`",
        card_text,
        count=1,
    )


def pin_sha256_in_repo(sha256_hex: str, gguf_name: str = DEFAULT_GGUF_NAME) -> None:
    """Update CUSTOM_FINETUNE_* constants in config.rs and SHA-256 line in MODEL_CARD.md."""
    config_rs = REPO_ROOT / "crates" / "tsugi-core" / "src" / "config.rs"
    text = config_rs.read_text(encoding="utf-8")

    updated, sha_count = re.subn(
        r'pub const CUSTOM_FINETUNE_MODEL_SHA256: Option<&str> = .*?;',
        f'pub const CUSTOM_FINETUNE_MODEL_SHA256: Option<&str> = Some("{sha256_hex}");',
        text,
        count=1,
        flags=re.DOTALL,
    )
    if sha_count != 1:
        raise RuntimeError(f"Could not locate CUSTOM_FINETUNE_MODEL_SHA256 in {config_rs}")

    updated, _ = re.subn(
        r'(pub const CUSTOM_FINETUNE_MODEL_URL: &str =\s*")[^"]*/resolve/main/[^"]+(";)',
        rf'\g<1>https://huggingface.co/{DEFAULT_REPO_ID}/resolve/main/{gguf_name}\g<2>',
        updated,
        count=1,
        flags=re.DOTALL,
    )
    updated, _ = re.subn(
        r'pub const CUSTOM_FINETUNE_MODEL_FILENAME: &str = ".*?";',
        f'pub const CUSTOM_FINETUNE_MODEL_FILENAME: &str = "{gguf_name}";',
        updated,
        count=1,
    )
    config_rs.write_text(updated, encoding="utf-8")
    print(f"[+] Pinned CUSTOM_FINETUNE_MODEL_* ({gguf_name}) in {config_rs}")

    model_card = REPO_ROOT / "MODEL_CARD.md"
    if model_card.exists():
        mc_text = model_card.read_text(encoding="utf-8")
        mc_updated = _update_model_card_sha(mc_text, gguf_name, sha256_hex)
        model_card.write_text(mc_updated, encoding="utf-8")
        print(f"[+] Updated SHA-256 in {model_card}")


def stage_hf_bundle(
    stage_dir: Path,
    gguf_path: Path,
    sha256_hex: str,
    lora_dir: Optional[Path],
    model_card_path: Path,
    bench_md_path: Path,
) -> None:
    """Assemble Hugging Face model repository directory contents."""
    gguf_name = gguf_path.name
    dest_gguf = stage_dir / gguf_name
    shutil.copy2(gguf_path, dest_gguf)

    # Copy grammars for downstream llama.cpp users
    grammars_src = REPO_ROOT / "grammars"
    if grammars_src.is_dir():
        shutil.copytree(grammars_src, stage_dir / "grammars", dirs_exist_ok=True)

    # Copy LoRA adapters if available
    if lora_dir is not None and lora_dir.is_dir():
        shutil.copytree(lora_dir, stage_dir / "lora", dirs_exist_ok=True)
        print(f"[+] Included LoRA adapter directory: {lora_dir}")

    # Compose HF README.md from MODEL_CARD.md + YAML frontmatter + benchmark table
    card_body = model_card_path.read_text(encoding="utf-8") if model_card_path.exists() else "# Tsugi 1.5B\n"
    card_body = _update_model_card_sha(card_body, gguf_name, sha256_hex)
    if bench_md_path.exists():
        bench_text = bench_md_path.read_text(encoding="utf-8").strip()
        card_body = card_body.rstrip() + "\n\n---\n\n" + bench_text + "\n"

    frontmatter = (
        "---\n"
        "language:\n"
        "- en\n"
        "license: apache-2.0\n"
        "base_model: Qwen/Qwen2.5-Coder-1.5B-Instruct\n"
        "tags:\n"
        "- git\n"
        "- cli\n"
        "- gguf\n"
        "- qwen2.5-coder\n"
        "- grpo\n"
        "- tsugi\n"
        "---\n\n"
    )
    (stage_dir / "README.md").write_text(frontmatter + card_body, encoding="utf-8")
    (stage_dir / f"{gguf_name}.sha256").write_text(
        f"{sha256_hex}  {gguf_name}\n", encoding="utf-8"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description="Publish verified Tsugi GGUF model to Hugging Face Hub")
    parser.add_argument("--repo-id", default=DEFAULT_REPO_ID, help="Hugging Face model repository ID")
    parser.add_argument(
        "--gguf-path",
        default=str(Path.home() / ".tsugi" / "models" / DEFAULT_GGUF_NAME),
        help="Path to exported tsugi-1.5b-q4_k_m.gguf",
    )
    parser.add_argument("--lora-dir", default=None, help="Optional LoRA adapter directory to include under lora/")
    parser.add_argument("--llama-server", default=None, help="Optional llama-server binary for gate evaluation")
    parser.add_argument("--llama-cli", default="llama-cli", help="llama-cli binary (or sibling lookup for llama-server)")
    parser.add_argument(
        "--eval-report",
        default=str(SCRIPT_DIR / "benchmark_results.md"),
        help="Benchmark markdown path",
    )
    parser.add_argument("--skip-gate", action="store_true", help="Skip re-running eval_bench.py --gate")
    parser.add_argument(
        "--pin-sha",
        action="store_true",
        help="Pin the GGUF filename & SHA-256 in config.rs and MODEL_CARD.md",
    )
    parser.add_argument("--push", action="store_true", help="Upload staged bundle to Hugging Face Hub")
    parser.add_argument("--dry-run", action="store_true", help="Stage bundle and print manifest without uploading")
    args = parser.parse_args()

    gguf_path = Path(args.gguf_path).expanduser().resolve()
    if not gguf_path.is_file():
        print(f"[!] GGUF file not found: {gguf_path}")
        print("    Run staged GPU training first:")
        print("      python training/train_unsloth.py --mode sft --sft-epochs 1 --no-export-gguf")
        print("      python training/train_unsloth.py --mode grpo --resume-lora <sft_lora> --grpo-steps 300 --no-export-gguf")
        print("      python training/train_unsloth.py --mode export --resume-lora <tsugi_qwen_lora>")
        sys.exit(1)

    bench_md = Path(args.eval_report)
    if not args.skip_gate:
        run_release_gate(gguf_path, args.llama_cli, bench_md, llama_server=args.llama_server)

    sha256_hex = compute_sha256(gguf_path)
    size_mb = gguf_path.stat().st_size / (1024 * 1024)
    print(f"[*] Verified GGUF: {gguf_path.name} ({size_mb:.1f} MB)")
    print(f"[*] SHA-256:       {sha256_hex}")

    if args.pin_sha:
        pin_sha256_in_repo(sha256_hex, gguf_name=gguf_path.name)

    lora_dir = discover_lora_dir(args.lora_dir)
    with tempfile.TemporaryDirectory(prefix="tsugi_hf_stage_") as tmp:
        stage_dir = Path(tmp)
        stage_hf_bundle(
            stage_dir=stage_dir,
            gguf_path=gguf_path,
            sha256_hex=sha256_hex,
            lora_dir=lora_dir,
            model_card_path=REPO_ROOT / "MODEL_CARD.md",
            bench_md_path=bench_md,
        )
        print("[*] Staged Hugging Face bundle:")
        for p in sorted(stage_dir.rglob("*")):
            if p.is_file():
                print(f"    - {p.relative_to(stage_dir)} ({p.stat().st_size} bytes)")

        if args.dry_run or not args.push:
            print("[i] Dry-run / staging complete. Pass --push (with HF_TOKEN or `huggingface-cli login`) to upload.")
            return

        try:
            from huggingface_hub import HfApi
        except ImportError:
            print("[!] huggingface_hub not installed. Run: pip install huggingface_hub")
            sys.exit(1)

        api = HfApi()
        api.create_repo(repo_id=args.repo_id, repo_type="model", exist_ok=True)
        api.upload_folder(
            folder_path=str(stage_dir),
            repo_id=args.repo_id,
            repo_type="model",
            commit_message=f"Publish verified {gguf_path.name} (sha256:{sha256_hex[:12]})",
        )
        print(f"[+] Published to https://huggingface.co/{args.repo_id}")


if __name__ == "__main__":
    main()
