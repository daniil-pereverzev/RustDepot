//! Parsing phase of the import pipeline: template/AI/auto mode selection,
//! AI consent and budget gates. The `impl Pipeline` block here is part of
//! the pipeline (split by responsibility, AGENTS.md file-size rule).

use super::Pipeline;
use super::group::GroupCtx;
use crate::database::repositories::categories::CategoryRepo;
use crate::database::repositories::statuses::StatusRepo;
use crate::domain::importer::ParsedMeta;
use crate::error::AppError;
use crate::modules::importer::parsers::AliasMap;
use crate::modules::importer::parsers::ai::{AiExtra, AiParser, CatalogContext};
use crate::modules::importer::parsers::template::TemplateParser;
use crate::modules::importer::providers::AiError;
use crate::modules::importer::sources::SourceMessage;
use crate::services::importer::{record_ai_usage, reserve_ai_request};

/// Which parser produced a [`ParsedMeta`]. The origin decides how the draft
/// description is built: template extraction is verbatim field content,
/// while AI output never rewrites the source text (the original post text
/// is kept in the draft instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MetaOrigin {
    Template,
    Ai,
}

/// Result of the parsing phase of one group.
pub(crate) enum ParseOutcome {
    /// Boxed to keep the enum small (ParsedMeta is large).
    Meta(Box<ParsedMeta>, MetaOrigin),
    /// Parsing is impossible right now for a reason that is NOT a property
    /// of the message content (AI not consented/configured, daily budget or
    /// request cap reached, provider unavailable/unauthorized/rate-limited).
    /// The group must NOT be terminally skipped: its rows stay pending and
    /// the run pauses, so the next run (after the budget resets, the provider
    /// recovers or the admin fixes the configuration) retries it
    /// automatically. Terminal skips are reserved for content-determined
    /// outcomes only.
    Defer(String),
    /// Retryable parser failure: invalid AI output (bad JSON/schema). The
    /// item fails with an attempt counted; after MAX_ITEM_ATTEMPTS it stays
    /// failed until an explicit admin retry. Provider UNAVAILABILITY is not
    /// here — it defers (see [`ParseOutcome::Defer`]).
    Failed(String),
    Cancelled,
}

impl Pipeline {
    pub(crate) async fn parse_group(
        &self,
        ctx: &GroupCtx<'_>,
        primary: &SourceMessage,
        extracted_texts: &[String],
        file_names: &[String],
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
        // An empty post gives the AI nothing to catalog; skip the (budget-
        // consuming) call and let neutral defaults apply at draft time.
        let has_post_text = !primary.text.trim().is_empty();

        match ctx.source.parser_mode() {
            crate::domain::importer::ParserMode::Template => ParseOutcome::Meta(
                Box::new(template.parse(&template_input)),
                MetaOrigin::Template,
            ),
            crate::domain::importer::ParserMode::Ai => {
                if !has_post_text {
                    return ParseOutcome::Meta(Box::default(), MetaOrigin::Template);
                }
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
                self.run_ai(ctx, &primary.text, file_names).await
            }
            crate::domain::importer::ParserMode::Auto => {
                let meta = template.parse(&template_input);
                if meta.is_complete() {
                    // Template succeeded: NO AI request is made.
                    return ParseOutcome::Meta(Box::new(meta), MetaOrigin::Template);
                }
                if !has_post_text || !ai_consented {
                    // Nothing for the AI to read, or AI deliberately off:
                    // the template result stands as final (neutral defaults
                    // fill the gaps at draft time — nothing is skipped).
                    return ParseOutcome::Meta(Box::new(meta), MetaOrigin::Template);
                }
                match self.run_ai(ctx, &primary.text, file_names).await {
                    ParseOutcome::Meta(ai_meta, origin) => {
                        if origin == MetaOrigin::Ai && ai_meta.has_catalog_data() {
                            ParseOutcome::Meta(ai_meta, origin)
                        } else {
                            // AI found nothing catalog-worthy: the template
                            // result stands.
                            ParseOutcome::Meta(Box::new(meta), MetaOrigin::Template)
                        }
                    }
                    // Budget/cap reached or the provider is unavailable:
                    // pause the run and retry when the cause is fixed, so
                    // the post gets its AI cataloging instead of importing
                    // immediately with template-only metadata.
                    ParseOutcome::Defer(reason) => ParseOutcome::Defer(reason),
                    ParseOutcome::Failed(err) => {
                        // Invalid AI output mid-run: the template result
                        // still stands (the bot and the template parser keep
                        // working). Provider UNAVAILABILITY never reaches
                        // this arm — it defers above.
                        tracing::warn!(%err, "ai parse failed in auto mode; using template result");
                        ParseOutcome::Meta(Box::new(meta), MetaOrigin::Template)
                    }
                    ParseOutcome::Cancelled => ParseOutcome::Cancelled,
                }
            }
        }
    }

    /// Snapshot of the existing catalog for the AI cataloger: category names
    /// with their parent family and the existing status names. Best-effort:
    /// a read failure degrades to an empty snapshot, never fails the run.
    async fn catalog_context(&self) -> CatalogContext {
        let mut context = CatalogContext::default();
        let Ok(mut conn) = self.pool.acquire().await else {
            return context;
        };
        if let Ok(categories) = CategoryRepo::list_all(&mut conn).await {
            let names: std::collections::HashMap<i64, &str> =
                categories.iter().map(|c| (c.id, c.name.as_str())).collect();
            context.categories = categories
                .iter()
                .map(|c| {
                    (
                        c.name.clone(),
                        c.parent_id
                            .and_then(|p| names.get(&p).map(|n| n.to_string())),
                    )
                })
                .collect();
        }
        if let Ok(statuses) = StatusRepo::list(&mut conn).await {
            context.statuses = statuses.iter().map(|s| s.name.clone()).collect();
        }
        context
    }

    /// One AI parse with an atomic budget reservation and usage accounting.
    /// The model receives only the post text, the attachment file names and
    /// the source chat/topic label plus the catalog snapshot — never
    /// attachment contents, never secrets.
    pub(crate) async fn run_ai(
        &self,
        ctx: &GroupCtx<'_>,
        text: &str,
        file_names: &[String],
    ) -> ParseOutcome {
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
        let catalog = self.catalog_context().await;
        let parser = AiParser::new(provider.as_ref(), ctx.settings.ai_model.clone());
        let extra = AiExtra {
            file_names: file_names.to_vec(),
            source_label: Some(ctx.source.display_name()),
        };
        match parser
            .parse_with_usage(text, &catalog, &extra, ctx.cancel)
            .await
        {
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
                ParseOutcome::Meta(Box::new(outcome.meta), MetaOrigin::Ai)
            }
            Err(AiError::Cancelled) => ParseOutcome::Cancelled,
            // Provider unavailability is NOT a content verdict: the group
            // defers (rows stay pending, the run pauses) and the next run
            // retries automatically once the provider recovers or the admin
            // fixes the configuration. Only invalid AI output is a
            // retryable item failure.
            Err(AiError::Unauthorized) => ParseOutcome::Defer("ai_unauthorized".to_string()),
            Err(AiError::RateLimited) => ParseOutcome::Defer("ai_rate_limited".to_string()),
            Err(AiError::Request(_)) => ParseOutcome::Defer("ai_provider_unavailable".to_string()),
            Err(AiError::NotConfigured) => ParseOutcome::Defer("ai_not_configured".to_string()),
            Err(err @ AiError::InvalidResponse(_)) => {
                // The request was already counted by the reservation; token
                // counts are unknown on error paths, so nothing more is added.
                ParseOutcome::Failed(format!("ai: {err}"))
            }
        }
    }
}
