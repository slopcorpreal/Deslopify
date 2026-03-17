use crate::types::{ArchitectAction, CriticVerdict, TargetSnippet};
use anyhow::{Context, Result};
use llmg_core::{
    provider::{Provider, ProviderRegistry, RoutingProvider},
    types::{ChatCompletionRequest, Message},
};
use rig::{
    OneOrMany,
    agent::AgentBuilder,
    completion::{
        AssistantContent, CompletionError, CompletionModel, CompletionResponse, Prompt, Usage,
    },
    streaming::StreamingCompletionResponse,
};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct LlmgCompletionModel {
    client: RoutingProvider,
    model: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LlmgStreamResponse;

impl rig::completion::GetTokenUsage for LlmgStreamResponse {
    fn token_usage(&self) -> Option<Usage> {
        None
    }
}

impl CompletionModel for LlmgCompletionModel {
    type Response = llmg_core::types::ChatCompletionResponse;
    type StreamingResponse = LlmgStreamResponse;
    type Client = RoutingProvider;

    fn make(client: &Self::Client, model: impl Into<String>) -> Self {
        Self {
            client: client.clone(),
            model: model.into(),
        }
    }

    async fn completion(
        &self,
        request: rig::completion::CompletionRequest,
    ) -> std::result::Result<CompletionResponse<Self::Response>, CompletionError> {
        let messages = rig_to_llmg_messages(&request)?;
        let req = ChatCompletionRequest {
            model: self.model.clone(),
            messages,
            temperature: request.temperature.map(|t| t as f32),
            max_tokens: request.max_tokens.map(|v| v as u32),
            stream: Some(false),
            top_p: None,
            frequency_penalty: None,
            presence_penalty: None,
            stop: None,
            user: None,
            tools: None,
            tool_choice: None,
        };

        let raw = self
            .client
            .chat_completion(req)
            .await
            .map_err(|e| CompletionError::ProviderError(e.to_string()))?;

        let content = raw
            .choices
            .first()
            .and_then(|choice| match &choice.message {
                Message::Assistant { content, .. } => content.clone(),
                _ => None,
            })
            .unwrap_or_default();

        let usage = raw
            .usage
            .as_ref()
            .map(|u| Usage {
                input_tokens: u.prompt_tokens as u64,
                output_tokens: u.completion_tokens as u64,
                total_tokens: u.total_tokens as u64,
                cached_input_tokens: 0,
            })
            .unwrap_or_default();

        Ok(CompletionResponse {
            choice: OneOrMany::one(AssistantContent::text(content)),
            usage,
            raw_response: raw,
            message_id: None,
        })
    }

    async fn stream(
        &self,
        _request: rig::completion::CompletionRequest,
    ) -> std::result::Result<StreamingCompletionResponse<Self::StreamingResponse>, CompletionError>
    {
        Err(CompletionError::ProviderError(
            "streaming is not implemented for LlmgCompletionModel".to_string(),
        ))
    }
}

trait RoutingProviderRigExt {
    fn agent(&self, model: &str) -> AgentBuilder<LlmgCompletionModel>;
}

impl RoutingProviderRigExt for RoutingProvider {
    fn agent(&self, model: &str) -> AgentBuilder<LlmgCompletionModel> {
        AgentBuilder::new(LlmgCompletionModel::make(self, model))
    }
}

pub struct Agents {
    client: RoutingProvider,
    critic_model: String,
    fixer_model: String,
    architect_model: String,
}

impl Agents {
    pub async fn new(
        critic_model: impl Into<String>,
        fixer_model: impl Into<String>,
        architect_model: impl Into<String>,
    ) -> Self {
        let mut registry = ProviderRegistry::new();
        llmg_providers::utils::register_all_from_env(&mut registry).await;
        let client = RoutingProvider::new(registry);

        Self {
            client,
            critic_model: critic_model.into(),
            fixer_model: fixer_model.into(),
            architect_model: architect_model.into(),
        }
    }

    pub async fn critic(&self, snippet: &TargetSnippet) -> Result<CriticVerdict> {
        let critic_agent = self
            .client
            .agent(&self.critic_model)
            .preamble("Does this snippet contain artificial delays, unhandled errors, or AI placeholder text? Answer ONLY with YES or NO, followed by a 1-sentence explanation if YES.")
            .build();

        let prompt = format!(
            "File: {}\nLines: {}-{}\nSnippet:\n{}",
            snippet.file_path.display(),
            snippet.line_start,
            snippet.line_end,
            snippet.source_text
        );

        let response = critic_agent
            .prompt(prompt)
            .await
            .context("critic prompt failed")?;
        let normalized = response.trim();
        if normalized.to_ascii_uppercase().starts_with("YES") {
            let explanation = normalized
                .split_once(' ')
                .map(|(_, tail)| tail.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| Some("LLM critic flagged the snippet as slop.".to_string()));

            Ok(CriticVerdict {
                is_slop: true,
                explanation,
            })
        } else {
            Ok(CriticVerdict {
                is_slop: false,
                explanation: None,
            })
        }
    }

    pub async fn fixer(
        &self,
        snippet: &TargetSnippet,
        explanation: &str,
        previous_error: Option<&str>,
    ) -> Result<String> {
        let fixer_agent = self
            .client
            .agent(&self.fixer_model)
            .preamble("Refactor this code to fix the following issue. Output ONLY the raw refactored code block. Do not change surrounding business logic.")
            .build();

        let mut prompt = format!(
            "Issue: {explanation}\nOriginal snippet:\n{}",
            snippet.source_text
        );
        if let Some(error) = previous_error {
            prompt.push_str("\nThe previous attempt failed verification with this error:\n");
            prompt.push_str(error);
        }

        let response = fixer_agent
            .prompt(prompt)
            .await
            .context("fixer prompt failed")?;
        Ok(extract_code_block(&response))
    }

    pub async fn architect_plan(
        &self,
        symbol: &str,
        references: &[String],
    ) -> Result<Vec<ArchitectAction>> {
        let architect_agent = self
            .client
            .agent(&self.architect_model)
            .preamble("Generate a JSON array plan for multi-file refactor with schema [{\"action\":\"modify\",\"file\":\"path\",\"description\":\"...\"}]. Output ONLY JSON.")
            .build();

        let prompt = format!(
            "Symbol: {symbol}\nReferences:\n{}\nGenerate the execution plan JSON.",
            references.join("\n")
        );

        let response = architect_agent
            .prompt(prompt)
            .await
            .context("architect prompt failed")?;
        let json = extract_code_block(&response);
        let actions: Vec<ArchitectAction> = serde_json::from_str(&json)
            .with_context(|| format!("failed to parse architect JSON: {json}"))?;
        Ok(actions)
    }
}

fn rig_to_llmg_messages(
    request: &rig::completion::CompletionRequest,
) -> std::result::Result<Vec<Message>, CompletionError> {
    let mut out = Vec::new();
    if let Some(preamble) = &request.preamble {
        out.push(Message::System {
            content: preamble.clone(),
            name: None,
        });
    }

    for msg in request.chat_history.iter().cloned() {
        match msg {
            rig::completion::Message::System { content } => out.push(Message::System {
                content,
                name: None,
            }),
            rig::completion::Message::User { content } => {
                let mut text = String::new();
                for item in content.iter() {
                    if let rig::completion::message::UserContent::Text(t) = item {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t.text());
                    }
                }
                if !text.is_empty() {
                    out.push(Message::User {
                        content: text,
                        name: None,
                    });
                }
            }
            rig::completion::Message::Assistant { content, .. } => {
                let mut text = String::new();
                for item in content.iter() {
                    if let rig::completion::AssistantContent::Text(t) = item {
                        if !text.is_empty() {
                            text.push('\n');
                        }
                        text.push_str(t.text());
                    }
                }
                out.push(Message::Assistant {
                    content: if text.is_empty() { None } else { Some(text) },
                    refusal: None,
                    tool_calls: None,
                });
            }
        }
    }

    if out.is_empty() {
        return Err(CompletionError::RequestError(
            "completion request did not contain any messages".into(),
        ));
    }

    Ok(out)
}

fn extract_code_block(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.starts_with("```") {
        return trimmed.to_string();
    }

    let lines: Vec<&str> = trimmed.lines().collect();
    if lines.len() < 3 {
        return trimmed.to_string();
    }

    let end_idx = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with("```"))
        .unwrap_or(lines.len());

    if 1 >= end_idx {
        return trimmed.to_string();
    }

    lines[1..end_idx].join("\n").trim().to_string()
}
