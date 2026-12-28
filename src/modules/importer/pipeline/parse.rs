//! Parsing phase of the import pipeline: template/AI/auto mode selection,
//! AI consent and budget gates. The `impl Pipeline` block here is part of
//! the pipeline (split by responsibility, AGENTS.md file-size rule).

use super::Pipeline;
use super::group::GroupCtx;
use crate::domain::importer::ParsedMeta;
use crate::error::AppError;
use crate::modules::importer::parsers::AliasMap;
use crate::modules::importer::parsers::ai::AiParser;
use crate::modules::importer::parsers::template::TemplateParser;
use crate::modules::importer::providers::AiError;
use crate::modules::importer::sources::SourceMessage;
use crate::services::importer::{check_ai_budget, record_ai_usage};

/// Result of the parsing phase of one group.
pub(crate) enum ParseOutcome {
    /// Boxed to keep the enum small (ParsedMeta is large).
    Meta(Box<ParsedMeta>),
    /// Parser unavailable (no consent/configuration/budget): skip terminally.
    Unavailable(String),
    /// Retryable parser failure.
    Failed(String),
    Cancelled,
}

impl Pipeline {
    pub(crate) async fn parse_group(
        &self,
        ctx: &GroupCtx<'_>,
        primary: &SourceMessage,
        extracted_texts: &[String],
    ) -> ParseOutcome {
        let alias_map = AliasMap::from_settings_json(Some(&ctx.settings.template_aliases_json))
            .unwrap_or_default();
        let template = TemplateParser::new(alias_map);
        // Extracted TXT/MD text feeds the deterministic template parser only.
        let mut template_input = primary.text.clone();
        for text in extracted_texts {
            template_input.push_str("\n\n");
            template_input.push_str(text);
        }
        let ai_consented =
            ctx.source.allow_ai && ctx.settings.ai_enabled && self.ai_provider.is_some();

        match ctx.source.parser_mode() {
            crate::domain::importer::ParserMode::Template => {
                ParseOutcome::Meta(Box::new(template.parse(&template_input)))
            }
            crate::domain::importer::ParserMode::Ai => {
                if !ai_consented {
                    return ParseOutcome::Unavailable("ai_not_consented".to_string());
                }
                self.run_ai(ctx, &primary.text).await
            }
            crate::domain::importer::ParserMode::Auto => {
                let meta = template.parse(&template_input);
                if meta.is_complete() {
                    // Template succeeded: NO AI request is made.
                    return ParseOutcome::Meta(Box::new(meta));
                }
                if !ai_consented {
                    return ParseOutcome::Meta(Box::new(meta));
                }
                match self.run_ai(ctx, &primary.text).await {
                    ParseOutcome::Meta(ai_meta) if ai_meta.is_importable() => {
                        ParseOutcome::Meta(ai_meta)
                    }
                    ParseOutcome::Meta(_) | ParseOutcome::Unavailable(_) => {
                        ParseOutcome::Meta(Box::new(meta))
                    }
                    ParseOutcome::Failed(err) => {
                        // AI unavailable mid-run: the template result still
                        // stands (the bot and the template parser keep working).
                        tracing::warn!(%err, "ai parse failed in auto mode; using template result");
                        ParseOutcome::Meta(Box::new(meta))
                    }
                    ParseOutcome::Cancelled => ParseOutcome::Cancelled,
                }
            }
        }
    }

    /// One AI parse with budget gate and usage accounting. The model receives
    /// only the post text — never attachment contents, never secrets.
    pub(crate) async fn run_ai(&self, ctx: &GroupCtx<'_>, text: &str) -> ParseOutcome {
        let Some(provider) = &self.ai_provider else {
            return ParseOutcome::Unavailable("ai_not_configured".to_string());
        };
        if let Err(err) = check_ai_budget(&self.pool, ctx.settings).await {
            let reason = match err {
                AppError::Forbidden(reason) => reason,
                _ => "ai_budget_check_failed".to_string(),
            };
            return ParseOutcome::Unavailable(reason);
        }
        let parser = AiParser::new(provider.as_ref(), ctx.settings.ai_model.clone());
        match parser.parse_with_usage(text, ctx.cancel).await {
            Ok(outcome) => {
                if let Err(err) = record_ai_usage(
                    &self.pool,
                    ctx.settings,
                    outcome.prompt_tokens,
                    outcome.completion_tokens,
                )
                .await
                {
                    tracing::warn!(%err, "failed to record ai usage");
                }
                ParseOutcome::Meta(Box::new(outcome.meta))
            }
            Err(AiError::Cancelled) => ParseOutcome::Cancelled,
            Err(err) => {
                // The request still happened and counts against the daily
                // cap even when the response was unusable; token counts are
                // unknown on error paths, so only the request is counted.
                if let Err(usage_err) = record_ai_usage(&self.pool, ctx.settings, 0, 0).await {
                    tracing::warn!(%usage_err, "failed to record ai request");
                }
                ParseOutcome::Failed(format!("ai: {err}"))
            }
        }
    }
}
