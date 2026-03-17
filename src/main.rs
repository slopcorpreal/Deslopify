mod agents;
mod architect;
mod gatekeeper;
mod lsp_client;
mod scanner;
mod types;

use agents::Agents;
use anyhow::{Context, Result};
use architect::ArchitectEngine;
use clap::{Parser, Subcommand};
use gatekeeper::Gatekeeper;
use scanner::Scanner;
use std::path::PathBuf;
use types::TargetSnippet;

#[derive(Debug, Parser)]
#[command(
    name = "deslopify",
    about = "Hybrid static-analysis + AI refactoring tool"
)]
struct Cli {
    #[arg(long, default_value = "openai/gpt-4o-mini")]
    critic_model: String,

    #[arg(long, default_value = "anthropic/claude-3-5-sonnet-20241022")]
    fixer_model: String,

    #[arg(long, default_value = "openai/gpt-4o")]
    architect_model: String,

    #[arg(long, default_value = "npx tsc --noEmit")]
    verify_cmd: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    Scan {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    Run {
        #[arg(long, default_value = ".")]
        root: PathBuf,
    },
    Architect {
        #[arg(long, default_value = ".")]
        root: PathBuf,
        #[arg(long)]
        lsp_cmd: String,
        #[arg(long)]
        symbol_file: PathBuf,
        #[arg(long)]
        symbol_line: u32,
        #[arg(long)]
        symbol_character: u32,
        #[arg(long)]
        symbol_name: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Scan { root } => {
            let snippets = Scanner::scan_root(&root).context("scan failed")?;
            println!("Found {} candidate snippets", snippets.len());
            for snippet in snippets {
                println!(
                    "{}:{}-{}\n{}\n---",
                    snippet.file_path.display(),
                    snippet.line_start,
                    snippet.line_end,
                    snippet.source_text
                );
            }
        }
        Commands::Run { root } => {
            let agents = Agents::new(cli.critic_model, cli.fixer_model, cli.architect_model).await;
            let gatekeeper = Gatekeeper::new(cli.verify_cmd);
            let snippets = Scanner::scan_root(&root).context("scan failed")?;

            for snippet in snippets {
                process_snippet(&root, &agents, &gatekeeper, &snippet).await?;
            }
        }
        Commands::Architect {
            root,
            lsp_cmd,
            symbol_file,
            symbol_line,
            symbol_character,
            symbol_name,
        } => {
            let agents = Agents::new(cli.critic_model, cli.fixer_model, cli.architect_model).await;
            let gatekeeper = Gatekeeper::new(cli.verify_cmd);
            let architect = ArchitectEngine::new(&agents, &gatekeeper);
            architect
                .run(
                    &root,
                    &lsp_cmd,
                    &symbol_file,
                    symbol_line,
                    symbol_character,
                    &symbol_name,
                )
                .await?;
            println!("Architect plan completed successfully.");
        }
    }

    Ok(())
}

async fn process_snippet(
    workspace_root: &std::path::Path,
    agents: &Agents,
    gatekeeper: &Gatekeeper,
    snippet: &TargetSnippet,
) -> Result<()> {
    let verdict = agents.critic(snippet).await?;
    if !verdict.is_slop {
        return Ok(());
    }
    let explanation = verdict
        .explanation
        .as_deref()
        .unwrap_or("Potential slop detected by critic.");

    let mut previous_error: Option<String> = None;
    for _ in 0..gatekeeper.retries() {
        let replacement = agents
            .fixer(snippet, explanation, previous_error.as_deref())
            .await?;
        let original = gatekeeper.apply_snippet_patch(snippet, &replacement)?;

        match gatekeeper.run_verification(workspace_root) {
            Ok(_) => {
                println!(
                    "Refactor accepted for {}:{}-{}",
                    snippet.file_path.display(),
                    snippet.line_start,
                    snippet.line_end
                );
                return Ok(());
            }
            Err(err) => {
                gatekeeper.revert(snippet, &original)?;
                previous_error = Some(err.to_string());
            }
        }
    }

    gatekeeper.mark_failed(snippet)?;
    Ok(())
}
