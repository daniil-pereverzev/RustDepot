//! Importer domain models: pure data and pure logic. No SQL, no Telegram
//! types, no I/O. Row structs keep raw TEXT columns (forgiving reads); typed
//! accessors map them to enums with safe defaults.

use sqlx::FromRow;

use crate::domain::now_unix;

// ----- enums (stored as TEXT, see accessors on the row structs) -----

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParserMode {
    /// Only the deterministic template parser.
    Template,
    /// Only the (consented) AI parser.
    Ai,
    /// Template first; AI only when the template result is incomplete.
    Auto,
}

impl ParserMode {
    pub const ALL: [ParserMode; 3] = [ParserMode::Template, ParserMode::Ai, ParserMode::Auto];

    pub fn as_str(self) -> &'static str {
        match self {
            ParserMode::Template => "template",
            ParserMode::Ai => "ai",
            ParserMode::Auto => "auto",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "ai" => ParserMode::Ai,
            "auto" => ParserMode::Auto,
            _ => ParserMode::Template,
        }
    }

    pub fn uses_ai(self) -> bool {
        matches!(self, ParserMode::Ai | ParserMode::Auto)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScheduleKind {
    Manual,
    Interval,
    Daily,
}

impl ScheduleKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ScheduleKind::Manual => "manual",
            ScheduleKind::Interval => "interval",
            ScheduleKind::Daily => "daily",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "interval" => ScheduleKind::Interval,
            "daily" => ScheduleKind::Daily,
            _ => ScheduleKind::Manual,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemStatus {
    Pending,
    Imported,
    Skipped,
    Failed,
}

impl ItemStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ItemStatus::Pending => "pending",
            ItemStatus::Imported => "imported",
            ItemStatus::Skipped => "skipped",
            ItemStatus::Failed => "failed",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "imported" => ItemStatus::Imported,
            "skipped" => ItemStatus::Skipped,
            "failed" => ItemStatus::Failed,
            _ => ItemStatus::Pending,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    Ok,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Ok => "ok",
            RunStatus::Failed => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "ok" => RunStatus::Ok,
            "failed" => RunStatus::Failed,
            "cancelled" => RunStatus::Cancelled,
            _ => RunStatus::Running,
        }
    }

    pub fn is_finished(self) -> bool {
        !matches!(self, RunStatus::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunTrigger {
    Manual,
    Schedule,
    Startup,
}

impl RunTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            RunTrigger::Manual => "manual",
            RunTrigger::Schedule => "schedule",
            RunTrigger::Startup => "startup",
        }
    }

    pub fn from_db(raw: &str) -> Self {
        match raw {
            "schedule" => RunTrigger::Schedule,
            "startup" => RunTrigger::Startup,
            _ => RunTrigger::Manual,
        }
    }
}

// ----- schedule (pure logic) -----

pub const MIN_INTERVAL_SECS: u64 = 300;
pub const MAX_INTERVAL_SECS: u64 = 31 * 86_400;

/// A validated schedule value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScheduleValue {
    Manual,
    /// Every `secs` seconds, measured from the previous run's finish.
    Interval(u64),
    /// Every day at `minutes` after 00:00 UTC.
    Daily(u32),
}

impl ScheduleValue {
    /// Validate a raw (kind, value) pair from the database or admin input.
    pub fn parse(kind: ScheduleKind, raw: &str) -> Result<Self, String> {
        match kind {
            ScheduleKind::Manual => Ok(ScheduleValue::Manual),
            ScheduleKind::Interval => {
                let secs: u64 = raw
                    .trim()
                    .parse()
                    .map_err(|_| "interval must be a number of seconds".to_string())?;
                if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs) {
                    return Err(format!(
                        "interval must be {MIN_INTERVAL_SECS}..={MAX_INTERVAL_SECS} seconds"
                    ));
                }
                Ok(ScheduleValue::Interval(secs))
            }
            ScheduleKind::Daily => {
                let minutes = parse_hhmm(raw)?;
                Ok(ScheduleValue::Daily(minutes))
            }
        }
    }

    /// Canonical storage form of the value (empty for manual).
    pub fn raw_value(self) -> String {
        match self {
            ScheduleValue::Manual => String::new(),
            ScheduleValue::Interval(secs) => secs.to_string(),
            ScheduleValue::Daily(minutes) => {
                format!("{:02}:{:02}", minutes / 60, minutes % 60)
            }
        }
    }

    /// Whether a run is due at `now` given the last finished run (`None` =
    /// never ran). Manual schedules are never due. A scheduled source that
    /// has never finished a run is due IMMEDIATELY (the first import of a
    /// freshly added source must not wait for the schedule; the admin
    /// wizard also starts a run right away, this is the safety net).
    /// Interval counts from the last finish; daily fires at HH:MM UTC when
    /// no run has finished since that time today — a daily run missed while
    /// the bot was off fires late on the next tick after startup instead of
    /// being silently skipped.
    pub fn is_due(self, now: i64, last_finished: Option<i64>) -> bool {
        match self {
            ScheduleValue::Manual => false,
            ScheduleValue::Interval(secs) => match last_finished {
                None => true,
                Some(finished) => now >= finished.saturating_add(secs as i64),
            },
            ScheduleValue::Daily(minutes) => {
                let Some(finished) = last_finished else {
                    return true;
                };
                let day_start = now.div_euclid(86_400) * 86_400;
                let today_at = day_start + minutes as i64 * 60;
                now >= today_at && finished < today_at
            }
        }
    }
}

/// Parse `HH:MM` (UTC) into minutes after midnight. Strict: 00:00..=23:59.
pub fn parse_hhmm(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let (h, m) = trimmed
        .split_once(':')
        .ok_or_else(|| "expected HH:MM".to_string())?;
    let hours: u32 = h.parse().map_err(|_| "hour must be a number".to_string())?;
    let minutes: u32 = m
        .parse()
        .map_err(|_| "minute must be a number".to_string())?;
    if hours > 23 || minutes > 59 {
        return Err("time must be within 00:00..=23:59".to_string());
    }
    Ok(hours * 60 + minutes)
}

/// UTC day key (`YYYY-MM-DD`) for a unix timestamp, used by AI usage rows.
pub fn day_key(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Howard Hinnant's `civil_from_days`; proleptic Gregorian calendar.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

// ----- unified parser result -----

/// One catalog placement request: a mentioned category/model name and, when
/// known, the existing family it belongs to (e.g. "Gemini 4 Neon" with
/// parent "Gemini"). The pipeline resolves each request against the existing
/// catalog, creating the missing entry under the resolved parent when needed.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CategoryProposal {
    pub name: String,
    pub parent: Option<String>,
}

/// The single metadata format both parsers (template and AI) produce and the
/// single pipeline consumes. Missing values stay `None`/empty: nothing is
/// ever invented by the parsers; the pipeline fills neutral defaults
/// (title/category/status) at draft time instead of skipping the material.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParsedMeta {
    pub title: Option<String>,
    pub description: Option<String>,
    pub categories: Vec<String>,
    pub providers: Vec<String>,
    pub models: Vec<String>,
    /// Catalog placement proposals with an optional parent family. The AI
    /// parser fills these; the template parser only produces flat names.
    #[serde(default)]
    pub proposals: Vec<CategoryProposal>,
    /// Detected/declared language (ru/uk/en/...); informational.
    pub language: Option<String>,
    pub tags: Vec<String>,
    /// Status name as declared in the source; resolved against existing
    /// statuses by name, never created implicitly.
    pub declared_status: Option<String>,
    /// Verbatim quote from the source post that declares the status (AI
    /// parser only). The pipeline verifies the quote actually appears in the
    /// post text before applying the status, so a status is never attached
    /// without evidence — while still allowing cross-language semantic
    /// mapping (the quote is in the post's language, the status name in the
    /// catalog's). Template-extracted statuses are verbatim field values and
    /// need no separate evidence.
    #[serde(default)]
    pub status_evidence: Option<String>,
    /// "Usage" field; composed into the description paragraph-wise.
    pub usage: Option<String>,
    pub version: Option<String>,
}

/// Unicode-aware case-insensitive comparison for user content (Cyrillic
/// names included). `eq_ignore_ascii_case` is NOT sufficient for names.
pub fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl ParsedMeta {
    /// All catalog placement requests: AI proposals (with their parent
    /// family) first, then flat category/provider/model names without a
    /// parent, deduped case-insensitively by name (a proposal wins over a
    /// flat mention of the same name).
    pub fn category_requests(&self) -> Vec<CategoryProposal> {
        let mut out: Vec<CategoryProposal> = Vec::new();
        for proposal in &self.proposals {
            let name = proposal.name.trim();
            if name.is_empty() {
                continue;
            }
            if !out
                .iter()
                .any(|existing| eq_ignore_case(&existing.name, name))
            {
                out.push(CategoryProposal {
                    name: name.to_string(),
                    parent: proposal.parent.clone(),
                });
            }
        }
        for name in self
            .categories
            .iter()
            .chain(self.providers.iter())
            .chain(self.models.iter())
        {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            if !out
                .iter()
                .any(|existing| eq_ignore_case(&existing.name, name))
            {
                out.push(CategoryProposal {
                    name: name.to_string(),
                    parent: None,
                });
            }
        }
        out
    }

    /// All category-like names (requests), deduped case-insensitively, in
    /// stable order.
    pub fn category_names(&self) -> Vec<String> {
        self.category_requests()
            .into_iter()
            .map(|r| r.name)
            .collect()
    }

    /// Description actually stored on the material: the description field
    /// plus the usage field as extra paragraphs (real source content only).
    pub fn composed_description(&self) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if let Some(description) = self.description.as_deref().map(str::trim)
            && !description.is_empty()
        {
            parts.push(description);
        }
        if let Some(usage) = self.usage.as_deref().map(str::trim)
            && !usage.is_empty()
        {
            parts.push(usage);
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("\n\n"))
        }
    }

    /// Template success criterion for Auto mode: enough data was extracted
    /// that no AI request is needed (title + at least one category-like name).
    pub fn is_complete(&self) -> bool {
        self.title
            .as_deref()
            .map(str::trim)
            .is_some_and(|t| !t.is_empty())
            && !self.category_names().is_empty()
    }

    /// Whether the parser extracted any cataloging value at all (used in
    /// Auto mode to decide whether the AI result stands over the template
    /// result). Missing fields are filled with neutral defaults at draft
    /// time, so "no data" never means "skip the material".
    pub fn has_catalog_data(&self) -> bool {
        self.title
            .as_deref()
            .map(str::trim)
            .is_some_and(|t| !t.is_empty())
            || !self.category_names().is_empty()
            || !self.tags.is_empty()
            || self
                .declared_status
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty())
            || self
                .version
                .as_deref()
                .map(str::trim)
                .is_some_and(|v| !v.is_empty())
    }
}

// ----- neutral draft defaults (pure logic) -----

/// Catalog field limits mirrored from `services::materials` validation.
pub const TITLE_MAX_CHARS: usize = 200;
pub const DESCRIPTION_MAX_CHARS: usize = 4000;
pub const TAG_MAX_CHARS: usize = 40;
pub const VERSION_MAX_CHARS: usize = 60;

/// Truncate to at most `max` chars (Unicode-safe), appending '…' when cut.
pub fn cap_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Localized fallback names as [en, ru, uk] triplets — the same pattern the
/// database seed uses, so importer-created entries match seeded instances.
pub const UNTITLED_NAMES: [&str; 3] = ["Untitled", "Без названия", "Без назви"];
pub const OTHER_CATEGORY_NAMES: [&str; 3] = ["Other models", "Другие модели", "Інші моделі"];
pub const NOT_TESTED_STATUS_NAMES: [&str; 3] = ["Not tested", "Не протестировано", "Не тестовано"];

/// Case-insensitive name aliases matched against EXISTING catalog entries
/// before creating a fallback entry (instances may have renamed seeds).
pub const OTHER_CATEGORY_ALIASES: &[&str] = &[
    "other",
    "other models",
    "другие",
    "другие модели",
    "прочее",
    "інші",
    "інші моделі",
    "інше",
];
pub const NOT_TESTED_STATUS_ALIASES: &[&str] = &["not tested", "не протестировано", "не тестовано"];

/// Pick the name for the given locale from an [en, ru, uk] triplet.
pub fn pick_localized<'a>(locale: &str, names: &'a [&str; 3]) -> &'a str {
    match locale {
        "ru" => names[1],
        "uk" => names[2],
        _ => names[0],
    }
}

/// Neutral material title when the parsers extracted none: the first
/// non-empty line of the source text (real content, never invented), else
/// the first attachment file name, else a localized "Untitled".
pub fn neutral_title(text: &str, file_names: &[String], locale: &str) -> String {
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return cap_chars(trimmed, TITLE_MAX_CHARS);
        }
    }
    for name in file_names {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            return cap_chars(trimmed, TITLE_MAX_CHARS);
        }
    }
    pick_localized(locale, &UNTITLED_NAMES).to_string()
}

// ----- row structs -----

#[derive(Debug, Clone, FromRow)]
pub struct ImportSource {
    pub id: i64,
    pub kind: String,
    pub chat_id: i64,
    pub chat_title: String,
    pub chat_username: Option<String>,
    pub topic_id: Option<i64>,
    pub topic_title: String,
    pub parser_mode: String,
    pub schedule_kind: String,
    pub schedule_value: String,
    pub enabled: bool,
    pub allow_ai: bool,
    pub fallback_category_id: Option<i64>,
    pub last_sync_at: Option<i64>,
    pub last_message_id: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

impl ImportSource {
    pub fn parser_mode(&self) -> ParserMode {
        ParserMode::from_db(&self.parser_mode)
    }

    pub fn schedule_kind(&self) -> ScheduleKind {
        ScheduleKind::from_db(&self.schedule_kind)
    }

    /// Validated schedule; invalid stored values degrade to manual (safe).
    pub fn schedule(&self) -> ScheduleValue {
        ScheduleValue::parse(self.schedule_kind(), &self.schedule_value)
            .unwrap_or(ScheduleValue::Manual)
    }

    /// Human-readable source label for admin screens (not localized; names
    /// are user content).
    pub fn display_name(&self) -> String {
        let chat = if self.chat_title.is_empty() {
            self.chat_id.to_string()
        } else {
            self.chat_title.clone()
        };
        match (&self.topic_id, self.topic_title.is_empty()) {
            (Some(_), false) => format!("{chat} / {}", self.topic_title),
            (Some(id), true) => format!("{chat} / #{id}"),
            (None, _) => chat,
        }
    }
}

/// Mutable settings of a source, written as one unit from the admin panel.
#[derive(Debug, Clone)]
pub struct SourceSettings {
    pub parser_mode: ParserMode,
    pub schedule: ScheduleValue,
    pub enabled: bool,
    pub allow_ai: bool,
    pub fallback_category_id: Option<i64>,
}

#[derive(Debug, Clone, FromRow)]
pub struct ImportItem {
    pub id: i64,
    pub source_id: i64,
    pub source_message_id: i64,
    pub message_date: i64,
    pub content_sha256: String,
    pub status: String,
    pub material_id: Option<i64>,
    pub error: String,
    pub attempts: i64,
    pub processed_at: Option<i64>,
    pub created_at: i64,
    /// Source album id (Telegram grouped_id) when this message belongs to an
    /// album; NULL for single messages and rows written before migration 0006.
    /// Album members are one logical post: retries and reprocessing must
    /// always treat them as a whole, never as independent messages.
    pub grouped_id: Option<i64>,
}

impl ImportItem {
    pub fn status(&self) -> ItemStatus {
        ItemStatus::from_db(&self.status)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct ImportItemFile {
    pub id: i64,
    pub item_id: i64,
    /// Source message the attachment belonged to (album members included).
    pub source_message_id: i64,
    /// Attachment position within that message.
    pub attachment_index: i64,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub size_bytes: Option<i64>,
    pub sha256: String,
    pub kind: String,
    pub safety: String,
    /// Bot-scoped references after a successful re-upload (reuse on retry).
    pub file_id: Option<String>,
    pub file_unique_id: Option<String>,
    pub created_at: i64,
}

impl ImportItemFile {
    pub fn is_rejected(&self) -> bool {
        self.safety != "ok"
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct ImportRun {
    pub id: i64,
    pub source_id: i64,
    pub trigger_kind: String,
    pub status: String,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub fetched: i64,
    pub imported: i64,
    pub skipped: i64,
    pub failed: i64,
    pub error: String,
}

impl ImportRun {
    pub fn status(&self) -> RunStatus {
        RunStatus::from_db(&self.status)
    }

    pub fn trigger(&self) -> RunTrigger {
        RunTrigger::from_db(&self.trigger_kind)
    }
}

#[derive(Debug, Clone, FromRow)]
pub struct AiUsage {
    pub day: String,
    pub requests: i64,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub cost_cents: i64,
}

/// Counters of one finished run, written back to `import_runs`.
/// `already_done` is tracked per run for diagnostics without altering the
/// v0.4.0 `import_runs` table schema.
#[derive(Debug, Clone, Copy, Default)]
pub struct RunCounters {
    pub fetched: i64,
    pub imported: i64,
    pub skipped: i64,
    pub failed: i64,
    pub already_done: i64,
}

/// Current unix time helper re-exported for importer services.
pub fn importer_now() -> i64 {
    now_unix()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_mode_mapping() {
        assert_eq!(ParserMode::from_db("template"), ParserMode::Template);
        assert_eq!(ParserMode::from_db("ai"), ParserMode::Ai);
        assert_eq!(ParserMode::from_db("auto"), ParserMode::Auto);
        assert_eq!(ParserMode::from_db("garbage"), ParserMode::Template);
        assert!(!ParserMode::Template.uses_ai());
        assert!(ParserMode::Ai.uses_ai());
        assert!(ParserMode::Auto.uses_ai());
    }

    #[test]
    fn schedule_interval_validation() {
        assert_eq!(
            ScheduleValue::parse(ScheduleKind::Interval, "3600").unwrap(),
            ScheduleValue::Interval(3600)
        );
        assert!(ScheduleValue::parse(ScheduleKind::Interval, "60").is_err());
        assert!(ScheduleValue::parse(ScheduleKind::Interval, "99999999").is_err());
        assert!(ScheduleValue::parse(ScheduleKind::Interval, "abc").is_err());
        assert_eq!(
            ScheduleValue::Interval(3600).raw_value(),
            "3600".to_string()
        );
    }

    #[test]
    fn schedule_daily_validation() {
        assert_eq!(
            ScheduleValue::parse(ScheduleKind::Daily, "09:30").unwrap(),
            ScheduleValue::Daily(570)
        );
        assert_eq!(ScheduleValue::Daily(570).raw_value(), "09:30".to_string());
        assert!(ScheduleValue::parse(ScheduleKind::Daily, "24:00").is_err());
        assert!(ScheduleValue::parse(ScheduleKind::Daily, "9:60").is_err());
        assert!(ScheduleValue::parse(ScheduleKind::Daily, "9am").is_err());
        assert_eq!(parse_hhmm("00:00").unwrap(), 0);
        assert_eq!(parse_hhmm("23:59").unwrap(), 1439);
    }

    #[test]
    fn schedule_is_due() {
        let now = 1_700_000_000i64;
        // Manual is never due.
        assert!(!ScheduleValue::Manual.is_due(now, None));
        assert!(!ScheduleValue::Manual.is_due(now, Some(now - 10_000)));
        // Interval: never ran -> due immediately; otherwise counted from the
        // last finish.
        assert!(ScheduleValue::Interval(600).is_due(now, None));
        assert!(!ScheduleValue::Interval(600).is_due(now, Some(now - 599)));
        assert!(ScheduleValue::Interval(600).is_due(now, Some(now - 600)));
        assert!(ScheduleValue::Interval(600).is_due(now, Some(now - 10_000)));
        // Daily(600) = 10:00 UTC = 36_000 s after day start.
        let day = now.div_euclid(86_400) * 86_400;
        let ten_am = day + 36_000;
        // Never ran: due immediately, like interval.
        assert!(ScheduleValue::Daily(600).is_due(day + 60, None));
        // At/after 10:00 with no run since 10:00 today: due.
        assert!(ScheduleValue::Daily(600).is_due(ten_am, Some(ten_am - 86_400)));
        assert!(ScheduleValue::Daily(600).is_due(ten_am + 3_600, Some(ten_am - 1)));
        // Already ran today at/after 10:00: not due again.
        assert!(!ScheduleValue::Daily(600).is_due(ten_am + 3_600, Some(ten_am + 5)));
        // A run finished before 10:00 today does not block the 10:00 run.
        assert!(ScheduleValue::Daily(600).is_due(ten_am + 60, Some(ten_am - 3_600)));
        // Next day before 10:00: not due.
        assert!(!ScheduleValue::Daily(600).is_due(ten_am + 86_400 - 3_600, Some(ten_am)));
        // Missed while the bot was off: fires late on the next tick.
        assert!(ScheduleValue::Daily(600).is_due(ten_am + 7_200, Some(ten_am - 86_400)));
    }

    #[test]
    fn day_key_formats_utc_days() {
        assert_eq!(day_key(0), "1970-01-01");
        assert_eq!(day_key(86_400), "1970-01-02");
        assert_eq!(day_key(1_700_000_000), "2023-11-14");
        assert_eq!(day_key(-1), "1969-12-31");
    }

    #[test]
    fn parsed_meta_category_names_dedupes() {
        let meta = ParsedMeta {
            categories: vec!["ChatGPT".to_string(), "claude".to_string()],
            providers: vec!["Claude".to_string()],
            models: vec!["Gemini".to_string(), "  ".to_string()],
            ..Default::default()
        };
        assert_eq!(
            meta.category_names(),
            vec![
                "ChatGPT".to_string(),
                "claude".to_string(),
                "Gemini".to_string()
            ]
        );
    }

    #[test]
    fn category_requests_prefer_proposal_parents() {
        let meta = ParsedMeta {
            categories: vec!["Gemini 4 Neon".to_string(), "Claude".to_string()],
            proposals: vec![CategoryProposal {
                name: "gemini 4 neon".to_string(),
                parent: Some("Gemini".to_string()),
            }],
            ..Default::default()
        };
        let requests = meta.category_requests();
        assert_eq!(requests.len(), 2, "case-insensitive dedup by name");
        assert_eq!(requests[0].name, "gemini 4 neon");
        assert_eq!(requests[0].parent.as_deref(), Some("Gemini"));
        assert_eq!(requests[1].name, "Claude");
        assert_eq!(requests[1].parent, None);
    }

    #[test]
    fn parsed_meta_composed_description() {
        let mut meta = ParsedMeta::default();
        assert_eq!(meta.composed_description(), None);
        meta.description = Some("  Desc  ".to_string());
        assert_eq!(meta.composed_description().as_deref(), Some("Desc"));
        meta.usage = Some("Use it".to_string());
        assert_eq!(
            meta.composed_description().as_deref(),
            Some("Desc\n\nUse it")
        );
        meta.description = None;
        assert_eq!(meta.composed_description().as_deref(), Some("Use it"));
    }

    #[test]
    fn parsed_meta_completeness() {
        let mut meta = ParsedMeta::default();
        assert!(!meta.is_complete());
        assert!(!meta.has_catalog_data());
        meta.title = Some("T".to_string());
        assert!(!meta.is_complete(), "no category names yet");
        assert!(meta.has_catalog_data());
        meta.models = vec!["Claude".to_string()];
        assert!(meta.is_complete());
    }

    #[test]
    fn cap_chars_truncates_on_char_boundaries() {
        assert_eq!(cap_chars("short", 10), "short");
        let long = "x".repeat(50);
        let capped = cap_chars(&long, 10);
        assert_eq!(capped.chars().count(), 10);
        assert!(capped.ends_with('…'));
        // Multibyte-safe: Cyrillic chars count as one each.
        let cyrillic = "я".repeat(50);
        assert_eq!(cap_chars(&cyrillic, 5).chars().count(), 5);
        assert_eq!(cap_chars("", 5), "");
    }

    #[test]
    fn neutral_title_falls_back_through_real_content() {
        let files = vec!["prompt.txt".to_string()];
        // First non-empty line of the source text wins.
        assert_eq!(
            neutral_title("\n  First line  \nsecond", &files, "en"),
            "First line"
        );
        // No text: the first file name.
        assert_eq!(neutral_title("", &files, "en"), "prompt.txt");
        assert_eq!(neutral_title("   ", &[String::new()], "ru"), "Без названия");
        assert_eq!(neutral_title("", &[], "uk"), "Без назви");
        assert_eq!(neutral_title("", &[], "en"), "Untitled");
        // Long lines are capped to the catalog title limit.
        let long = "y".repeat(500);
        assert_eq!(
            neutral_title(&long, &[], "en").chars().count(),
            TITLE_MAX_CHARS
        );
    }

    #[test]
    fn pick_localized_selects_triplet() {
        assert_eq!(pick_localized("en", &OTHER_CATEGORY_NAMES), "Other models");
        assert_eq!(pick_localized("ru", &OTHER_CATEGORY_NAMES), "Другие модели");
        assert_eq!(pick_localized("uk", &OTHER_CATEGORY_NAMES), "Інші моделі");
        assert_eq!(pick_localized("de", &OTHER_CATEGORY_NAMES), "Other models");
    }

    #[test]
    fn source_display_name() {
        let mut source = ImportSource {
            id: 1,
            kind: "telegram".to_string(),
            chat_id: -100123,
            chat_title: "Channel".to_string(),
            chat_username: None,
            topic_id: None,
            topic_title: String::new(),
            parser_mode: "template".to_string(),
            schedule_kind: "manual".to_string(),
            schedule_value: String::new(),
            enabled: true,
            allow_ai: false,
            fallback_category_id: None,
            last_sync_at: None,
            last_message_id: 0,
            created_at: 0,
            updated_at: 0,
        };
        assert_eq!(source.display_name(), "Channel");
        source.topic_id = Some(5);
        source.topic_title = "Topic".to_string();
        assert_eq!(source.display_name(), "Channel / Topic");
        source.topic_title = String::new();
        assert_eq!(source.display_name(), "Channel / #5");
        assert_eq!(source.parser_mode(), ParserMode::Template);
        assert_eq!(source.schedule(), ScheduleValue::Manual);
    }
}
