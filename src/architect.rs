use crate::{
    agents::Agents,
    gatekeeper::Gatekeeper,
    lsp_client::LspClient,
    types::{ArchitectAction, TargetSnippet},
};
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub struct ArchitectEngine<'a> {
    agents: &'a Agents,
    gatekeeper: &'a Gatekeeper,
}

impl<'a> ArchitectEngine<'a> {
    pub fn new(agents: &'a Agents, gatekeeper: &'a Gatekeeper) -> Self {
        Self { agents, gatekeeper }
    }

    pub async fn run(
        &self,
        workspace_root: &Path,
        lsp_cmd: &str,
        symbol_file: &Path,
        symbol_line: u32,
        symbol_character: u32,
        symbol_name: &str,
    ) -> Result<()> {
        let mut lsp = LspClient::start(lsp_cmd, workspace_root)
            .await
            .context("failed to start LSP client")?;
        let refs = lsp
            .find_references(symbol_file, symbol_line, symbol_character)
            .await
            .context("failed to fetch references")?;
        let ref_strings: Vec<String> = refs
            .iter()
            .map(|r| format!("{}:{}:{}", r.file.display(), r.line, r.character))
            .collect();

        let plan = self
            .agents
            .architect_plan(symbol_name, &ref_strings)
            .await
            .context("architect plan generation failed")?;
        self.execute_plan(workspace_root, plan).await
    }

    async fn execute_plan(&self, workspace_root: &Path, plan: Vec<ArchitectAction>) -> Result<()> {
        let mut backups = Vec::new();
        for action in &plan {
            if action.action != "modify" {
                continue;
            }
            let content = fs::read_to_string(&action.file).with_context(|| {
                format!("failed to read planned file {}", action.file.display())
            })?;
            backups.push((action.file.clone(), content.clone()));

            let pseudo_snippet = TargetSnippet {
                file_path: action.file.clone(),
                line_start: 1,
                line_end: content.lines().count().max(1),
                source_text: content,
            };
            let rewritten = self
                .agents
                .fixer(&pseudo_snippet, &action.description, None)
                .await
                .with_context(|| format!("failed to rewrite {}", action.file.display()))?;

            fs::write(&action.file, rewritten)
                .with_context(|| format!("failed to write {}", action.file.display()))?;
        }

        if let Err(err) = self.gatekeeper.run_verification(workspace_root) {
            for (file, content) in backups {
                let _ = fs::write(file, content);
            }
            return Err(err).context("architect plan verification failed and was reverted");
        }

        Ok(())
    }
}
