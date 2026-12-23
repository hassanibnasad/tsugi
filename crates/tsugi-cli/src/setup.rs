//! # Zero-Touch Automated Setup Wizard
//!
//! Automatically inspects hardware, downloads llama-cli, fetches and verifies
//! the GGUF model, compiles GBNF grammars, and configures tsugi without manual steps.

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use anyhow::Result;
use colored::Colorize;

use tsugi_core::{
    config::{
        self, bin_dir, check_setup, get_llama_release_info, load_config, models_dir,
        save_config, SetupStatus, CUSTOM_FINETUNE_MODEL_FILENAME, CUSTOM_FINETUNE_MODEL_SHA256,
        CUSTOM_FINETUNE_MODEL_URL, DEFAULT_FALLBACK_MODEL_FILENAME, DEFAULT_FALLBACK_MODEL_SHA256,
        DEFAULT_FALLBACK_MODEL_URL, DEFAULT_STOCK_MODEL_FILENAME, DEFAULT_STOCK_MODEL_SHA256,
        DEFAULT_STOCK_MODEL_URL, LLAMA_CPP_RELEASE_TAG,
    },
    engine, formatter,
};

use crate::downloader::{download_file, extract_archive};

/// Options for configuring the setup wizard.
#[derive(Debug, Default, Clone)]
pub struct SetupOptions {
    pub skip_download: bool,
    pub model_path: Option<PathBuf>,
    pub model_url: Option<String>,
    pub use_finetuned: bool,
    pub use_stock: bool,
    pub skip_fallback: bool,
}

/// Execute the full automated setup wizard.
pub fn run_setup(options: SetupOptions) -> Result<()> {
    formatter::print_banner();

    println!("\n  {}", "Zero-Touch Automated Setup".white().bold());
    println!("  {}", "───────────────────────────".dimmed());

    // 1. Hardware and environment detection
    println!("\n  {} Inspecting environment...", "1.".cyan().bold());
    let os_name = std::env::consts::OS;
    let arch_name = std::env::consts::ARCH;
    let phys_cores = tsugi_core::types::optimal_cpu_threads();
    println!(
        "     · OS / Arch / Cores: {} / {} / {} physical core(s)",
        os_name.white().bold(),
        arch_name.white().bold(),
        phys_cores
    );

    let bin_path = bin_dir();
    let models_path = models_dir();
    fs::create_dir_all(&bin_path)?;
    fs::create_dir_all(&models_path)?;

    let mut config = load_config().unwrap_or_default();

    // 2. Resolve or install llama-cli & llama-server
    println!("\n  {} Verifying inference engine (llama-server & llama-cli)...", "2.".cyan().bold());
    let current_cli = engine::find_llama_cli_with_config(Some(&config));
    let current_server = engine::find_llama_server_with_config(Some(&config));

    if let Ok(ref path) = current_cli {
        println!(
            "     {} Found existing llama-cli: {}",
            "✔".green(),
            path.display().to_string().cyan()
        );
        config.llama_cli_path = Some(path.clone());
    }
    if let Ok(ref path) = current_server {
        println!(
            "     {} Found existing llama-server: {}",
            "✔".green(),
            path.display().to_string().cyan()
        );
        config.llama_server_path = Some(path.clone());
    }

    if (current_cli.is_err() || current_server.is_err()) && options.skip_download {
        println!(
            "     {} Skipping llama.cpp download (--skip-download specified)",
            "ℹ".yellow()
        );
    } else if current_cli.is_err() || current_server.is_err() {
        println!("     · Missing llama.cpp binary. Downloading pre-built release...");
        if let Some(release_info) = get_llama_release_info(LLAMA_CPP_RELEASE_TAG) {
            let archive_dest = bin_path.join(&release_info.archive_name);
            download_file(
                &release_info.url,
                &archive_dest,
                release_info.expected_sha256,
                &format!("llama.cpp ({})", LLAMA_CPP_RELEASE_TAG),
            )?;

            println!("     · Extracting binaries into {}...", bin_path.display());
            extract_archive(&archive_dest, &bin_path, release_info.is_zip)?;
            let _ = fs::remove_file(&archive_dest);

            if let Some(cli_bin) = engine::find_binary_recursive(&bin_path, &[release_info.binary_name], 4) {
                println!(
                    "     {} Installed llama-cli: {}",
                    "✔".green().bold(),
                    cli_bin.display().to_string().cyan()
                );
                config.llama_cli_path = Some(cli_bin);
            }
            if let Some(srv_bin) = engine::find_binary_recursive(&bin_path, &[release_info.server_binary_name], 4) {
                println!(
                    "     {} Installed llama-server: {}",
                    "✔".green().bold(),
                    srv_bin.display().to_string().cyan()
                );
                config.llama_server_path = Some(srv_bin);
            }
        } else {
            println!(
                "     {} Pre-built binary not packaged for {}/{}",
                "⚠".yellow(),
                os_name,
                arch_name
            );
            println!("       Please install via your package manager (e.g. `brew install llama.cpp`)");
        }
    }

    // 3. Resolve or download the Primary GGUF model
    let prefer_finetuned =
        options.use_finetuned || (!options.use_stock && CUSTOM_FINETUNE_MODEL_SHA256.is_some());
    let quant_label = if prefer_finetuned { "Q8_0" } else { "Q4_K_M" };
    println!("\n  {} Configuring primary language model (1.5B {quant_label})...", "3.".cyan().bold());

    if let Some(custom_path) = options.model_path {
        if !custom_path.exists() {
            anyhow::bail!("Specified model path does not exist: {}", custom_path.display());
        }
        println!(
            "     {} Using user-provided model: {}",
            "✔".green(),
            custom_path.display().to_string().cyan()
        );
        config.primary_model_path = Some(custom_path);
        config.use_few_shot_examples = false;
    } else if prefer_finetuned {
        let target_model_file = models_path.join(CUSTOM_FINETUNE_MODEL_FILENAME);
        let download_url = options.model_url.as_deref().unwrap_or(CUSTOM_FINETUNE_MODEL_URL);
        let verify_hash = if options.model_url.is_none() {
            CUSTOM_FINETUNE_MODEL_SHA256
        } else {
            None
        };
        if target_model_file.exists() && fs::metadata(&target_model_file)?.len() > 10_000_000 {
            println!(
                "     {} Fine-tuned model already present: {}",
                "✔".green(),
                target_model_file.display().to_string().cyan()
            );
            config.primary_model_path = Some(target_model_file);
        } else if options.skip_download {
            println!(
                "     {} Skipping fine-tuned model download (--skip-download specified)",
                "ℹ".yellow()
            );
            config.primary_model_path = Some(target_model_file);
        } else {
            println!("     · Downloading fine-tuned tsugi-1.5b GGUF (~1.65 GB)...");
            download_file(
                download_url,
                &target_model_file,
                verify_hash,
                "tsugi Fine-Tuned GGUF",
            )?;
            config.primary_model_path = Some(target_model_file);
        }
        config.use_few_shot_examples = false;
    } else {
        let target_model_file = models_path.join(DEFAULT_STOCK_MODEL_FILENAME);
        if target_model_file.exists() && fs::metadata(&target_model_file)?.len() > 10_000_000 {
            println!(
                "     {} Model file already present: {}",
                "✔".green(),
                target_model_file.display().to_string().cyan()
            );
            config.primary_model_path = Some(target_model_file);
        } else if options.skip_download {
            println!(
                "     {} Skipping model download (--skip-download specified)",
                "ℹ".yellow()
            );
            config.primary_model_path = Some(target_model_file);
        } else {
            let download_url = options.model_url.as_deref().unwrap_or(DEFAULT_STOCK_MODEL_URL);
            let verify_hash = if options.model_url.is_none() {
                Some(DEFAULT_STOCK_MODEL_SHA256)
            } else {
                None
            };

            println!("     · Downloading Qwen2.5-Coder-1.5B-Instruct (~1.1 GB)...");
            download_file(
                download_url,
                &target_model_file,
                verify_hash,
                "Qwen2.5-Coder-1.5B GGUF",
            )?;
            config.primary_model_path = Some(target_model_file);
        }
        // Stock base model benefits from few-shot examples; custom URL assumes fine-tuned prompt alignment
        config.use_few_shot_examples = options.model_url.is_none();
    }

    // 3b. Resolve or download the low-memory fallback GGUF (Qwen3-0.6B)
    println!("\n  {} Configuring low-memory fallback model (Qwen3-0.6B)...", "4.".cyan().bold());
    let fallback_file = models_path.join(DEFAULT_FALLBACK_MODEL_FILENAME);
    if fallback_file.exists() && fs::metadata(&fallback_file)?.len() > 10_000_000 {
        println!(
            "     {} Fallback model already present: {}",
            "✔".green(),
            fallback_file.display().to_string().cyan()
        );
        config.fallback_model_path = Some(fallback_file);
    } else if options.skip_download || options.skip_fallback {
        println!(
            "     {} Skipping fallback model download",
            "ℹ".yellow()
        );
    } else {
        println!("     · Downloading Qwen3-0.6B-Q4_K_M (~397 MB) for <1.2 GB RAM fallback...");
        download_file(
            DEFAULT_FALLBACK_MODEL_URL,
            &fallback_file,
            DEFAULT_FALLBACK_MODEL_SHA256,
            "Qwen3-0.6B Fallback GGUF",
        )?;
        config.fallback_model_path = Some(fallback_file);
    }

    // 5. Grammar and configuration persistence
    println!("\n  {} Finalizing grammars & config...", "5.".cyan().bold());
    let grammar_path = config::config_dir().join("tsugi_plan.gbnf");
    engine::ensure_grammar_file(&grammar_path)?;
    engine::ensure_grammar_content(
        &config::config_dir().join("tsugi_agent_step.gbnf"),
        engine::TSUGI_AGENT_STEP_GBNF,
    )?;
    engine::ensure_grammar_content(
        &config::config_dir().join("tsugi_merge.gbnf"),
        engine::TSUGI_MERGE_GBNF,
    )?;
    tsugi_core::split_inference::ensure_split_grammar_file(
        &tsugi_core::split_inference::default_split_grammar_path(),
    )?;
    config.grammar_path = Some(grammar_path);

    save_config(&config)?;
    println!("     {} Configuration saved successfully.", "✔".green().bold());

    // 6. Final status check
    println!("\n  {}", "Verification".white().bold());
    println!("  {}", "────────────".dimmed());
    match check_setup() {
        SetupStatus::Ready {
            primary_model,
            fallback_model,
            has_llama_cli,
            has_llama_server,
            ..
        } => {
            println!("\n  {} {}", "✔".green().bold(), "tsugi is 100% configured and ready!".green().bold());
            if let Some(m) = primary_model {
                println!("    · Primary:   {}", m.display().to_string().cyan());
            }
            if let Some(f) = fallback_model {
                println!("    · Fallback:  {}", f.display().to_string().cyan());
            }
            println!(
                "    · Daemon:    {}",
                if has_llama_server {
                    "llama-server active (idle-timeout KV-cached)".green().to_string()
                } else if has_llama_cli {
                    "llama-cli fallback".yellow().to_string()
                } else {
                    "pending".yellow().to_string()
                }
            );
            if let Some(ref merge_base) = config.merge_api_base
                && !merge_base.trim().is_empty()
            {
                let proto = tsugi_core::backend_client::infer_protocol(
                    merge_base,
                    config.merge_protocol,
                );
                let model = config
                    .merge_model
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("default");
                println!(
                    "    · Escalation: {} ({:?}, model: {}) [preserved]",
                    merge_base.cyan(),
                    proto,
                    model
                );
            } else {
                println!(
                    "    · Escalation: {}",
                    "not configured (100% offline; run `tsugi config set-escalation --preset ollama` for semantic merge/repair escalation)".dimmed()
                );
            }
            println!("\n  Try running {} inside any Git repository to test.", "tsugi diagnose".white().bold());
        }
        _ => {
            println!(
                "\n  {} Setup completed with missing components. Run {} for details.",
                "⚠".yellow(),
                "tsugi status".white().bold()
            );
        }
    }

    Ok(())
}

/// Check if the model is ready, and if missing, prompt the user for lazy on-demand download.
pub fn ensure_model_lazy() -> Result<bool> {
    match check_setup() {
        SetupStatus::Ready { .. } => Ok(true),
        SetupStatus::MissingModel | SetupStatus::MissingLlamaCli | SetupStatus::NoConfig => {
            println!(
                "\n  {} {}",
                "⚠".yellow().bold(),
                "tsugi needs the local AI model to resolve this complex scenario.".yellow()
            );
            println!("    The model runs 100% locally on your machine with zero data leaving your laptop.");
            print!("    Download and configure now automatically? [Y/n]: ");
            io::stdout().flush().ok();

            let mut input = String::new();
            io::stdin().read_line(&mut input)?;
            let trimmed = input.trim().to_lowercase();
            if trimmed.is_empty() || trimmed == "y" || trimmed == "yes" {
                run_setup(SetupOptions::default())?;
                Ok(true)
            } else {
                println!("  {} Download cancelled. Falling back to deterministic Tier-0 resolution.", "✖".red());
                Ok(false)
            }
        }
    }
}
