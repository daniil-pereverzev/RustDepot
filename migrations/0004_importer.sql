-- Importer module: import sources, per-message progress and deduplication,
-- run history and AI usage accounting.
-- SQLite, WAL mode, foreign keys ON (set at connection time by the pool).
-- Timestamps are INTEGER unix seconds (UTC). Idempotent-safe: never edit
-- after release; add a new migration instead.

-- A configured import source: one Telegram chat (kind='telegram') and,
-- optionally, one forum topic inside it. topic_id NULL means the whole chat
-- (or the General topic). The unique index treats NULL topic as -1 so the
-- same chat+topic cannot be configured twice.
CREATE TABLE IF NOT EXISTS import_sources (
    id                   INTEGER PRIMARY KEY AUTOINCREMENT,
    kind                 TEXT NOT NULL DEFAULT 'telegram',
    chat_id              INTEGER NOT NULL,               -- telegram chat id (negative for channels)
    chat_title           TEXT NOT NULL DEFAULT '',
    chat_username        TEXT,                           -- public @username when available
    topic_id             INTEGER,                        -- forum topic id; NULL = whole chat
    topic_title          TEXT NOT NULL DEFAULT '',
    parser_mode          TEXT NOT NULL DEFAULT 'template'
                           CHECK (parser_mode IN ('template', 'ai', 'auto')),
    schedule_kind        TEXT NOT NULL DEFAULT 'manual'
                           CHECK (schedule_kind IN ('manual', 'interval', 'daily')),
    schedule_value       TEXT NOT NULL DEFAULT '',       -- interval seconds or "HH:MM" UTC
    enabled              INTEGER NOT NULL DEFAULT 1,
    allow_ai             INTEGER NOT NULL DEFAULT 0,     -- explicit owner consent per source
    fallback_category_id INTEGER REFERENCES categories (id) ON DELETE SET NULL,
    last_sync_at         INTEGER,
    last_message_id      INTEGER NOT NULL DEFAULT 0,     -- high-water mark of fetched messages;
                           -- retries of failed items are driven by import_items.status
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_import_sources_unique
    ON import_sources (kind, chat_id, COALESCE(topic_id, -1));
CREATE INDEX IF NOT EXISTS idx_import_sources_enabled
    ON import_sources (enabled);

-- One row per source message ever seen. UNIQUE(source_id, source_message_id)
-- is the idempotency backbone: re-imports never create duplicate materials.
CREATE TABLE IF NOT EXISTS import_items (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id         INTEGER NOT NULL REFERENCES import_sources (id) ON DELETE CASCADE,
    source_message_id INTEGER NOT NULL,
    message_date      INTEGER NOT NULL DEFAULT 0,
    content_sha256    TEXT NOT NULL DEFAULT '',          -- sha256 of normalized text + attachments
    status            TEXT NOT NULL DEFAULT 'pending'
                        CHECK (status IN ('pending', 'imported', 'skipped', 'failed')),
    material_id       INTEGER REFERENCES materials (id) ON DELETE SET NULL,
    error             TEXT NOT NULL DEFAULT '',          -- machine-readable reason key + details
    attempts          INTEGER NOT NULL DEFAULT 0,
    processed_at      INTEGER,
    created_at        INTEGER NOT NULL,
    UNIQUE (source_id, source_message_id)
);
CREATE INDEX IF NOT EXISTS idx_import_items_source_status
    ON import_items (source_id, status);
CREATE INDEX IF NOT EXISTS idx_import_items_material
    ON import_items (material_id);

-- Attachment processing record per item: hashes and safety verdicts are kept
-- even for rejected files so the admin can see why something was not imported.
CREATE TABLE IF NOT EXISTS import_item_files (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    item_id    INTEGER NOT NULL REFERENCES import_items (id) ON DELETE CASCADE,
    file_name  TEXT,
    mime_type  TEXT,
    size_bytes INTEGER,
    sha256     TEXT NOT NULL,
    kind       TEXT NOT NULL DEFAULT 'document',
    safety     TEXT NOT NULL DEFAULT 'ok',               -- ok | rejected:<reason>
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_import_item_files_item
    ON import_item_files (item_id);

-- Import run history. Runs left in 'running' by a crash are marked failed
-- with 'interrupted' at the next module start (crash recovery).
CREATE TABLE IF NOT EXISTS import_runs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    source_id     INTEGER NOT NULL REFERENCES import_sources (id) ON DELETE CASCADE,
    trigger_kind  TEXT NOT NULL DEFAULT 'manual'
                    CHECK (trigger_kind IN ('manual', 'schedule', 'startup')),
    status        TEXT NOT NULL DEFAULT 'running'
                    CHECK (status IN ('running', 'ok', 'failed', 'cancelled')),
    started_at    INTEGER NOT NULL,
    finished_at   INTEGER,
    fetched       INTEGER NOT NULL DEFAULT 0,
    imported      INTEGER NOT NULL DEFAULT 0,
    skipped       INTEGER NOT NULL DEFAULT 0,
    failed        INTEGER NOT NULL DEFAULT 0,
    error         TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_import_runs_source
    ON import_runs (source_id, started_at);

-- Daily AI provider usage for budget enforcement (UTC day granularity).
CREATE TABLE IF NOT EXISTS import_ai_usage (
    day               TEXT PRIMARY KEY,                  -- YYYY-MM-DD UTC
    requests          INTEGER NOT NULL DEFAULT 0,
    prompt_tokens     INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    cost_cents        INTEGER NOT NULL DEFAULT 0         -- estimated, see docs/importer.md
);
