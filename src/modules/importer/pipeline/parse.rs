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
use crate::services::importer::{record_ai_usage, reserve_ai_request};

/// Result of the parsing phase of one group.
pub(crate) enum ParseOutcome {
    /// Boxed to keep the enum small (ParsedMeta is large).
    Meta(Box<ParsedMeta>),
    /// Parsing is impossible right now for a reason that is NOT a property
    /// of the message content (AI not consented/configured, daily budget or
    /// request cap reached). The group must NOT be terminally skipped: its
    /// rows stay pending and the run pauses, so the next run (after the
    /// budget resets or the admin fixes the configuration) retries it
    /// automatically. Terminal skips are reserved for content-determined
    /// outcomes only.
    Defer(String),
    /// Retryable parser failure (provider error, invalid response).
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
                if !ctx.source.allow_ai {
                    // Per-source consent not granted: defer so the publication
                    // imports once the owner allows AI on this source.
                    return ParseOutcome::Defer("ai_not_consented".to_string());
                }
                if !ctx.settings.ai_enabled {
                    // Instance-wide AI switch is off (Modules -> Importer ->
                    // AI provider): distinct from per-source consent.
                    return ParseOutcome::Defer("ai_disabled".to_string());
                }
                if self.ai_provider.is_none() {
                    return ParseOutcome::Defer("ai_not_configured".to_string());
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
                    // AI deliberately off: the template result stands as final.
                    return ParseOutcome::Meta(Box::new(meta));
                }
                match self.run_ai(ctx, &primary.text).await {
                    ParseOutcome::Meta(ai_meta) if ai_meta.is_importable() => {
                        ParseOutcome::Meta(ai_meta)
                    }
                    ParseOutcome::Meta(_) => ParseOutcome::Meta(Box::new(meta)),
                    // Budget/cap reached: do NOT fall back to a possibly
                    // incomplete template result that would be terminally
                    // skipped — pause the run and retry when the budget resets.
                    ParseOutcome::Defer(reason) => ParseOutcome::Defer(reason),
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

    /// One AI parse with an atomic budget reservation and usage accounting.
    /// The model receives only the post text — never attachment contents,
    /// never secrets.
    pub(crate) async fn run_ai(&self, ctx: &GroupCtx<'_>, text: &str) -> ParseOutcome {
        let Some(provider) = &self.ai_provider else {
            return ParseOutcome::Defer("ai_not_configured".to_string());
        };
        // The reservation counts the request atomically against both daily
        // caps BEFORE the provider call, so concurrent runs cannot overshoot
        // and error paths cannot lose the count.
        if let Err(err) = reserve_ai_request(&self.pool, ctx.settings).await {
            let reason = match err {
                AppError::Forbidden(reason) => reason,
                _ => "ai_budget_check_failed".to_string(),
            };
            return ParseOutcome::Defer(reason);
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
                // The request was already counted by the reservation; token
                // counts are unknown on error paths, so nothing more is added.
                ParseOutcome::Failed(format!("ai: {err}"))
            }
        }
    }
}
