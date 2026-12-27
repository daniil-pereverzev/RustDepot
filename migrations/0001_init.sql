-- RustDepot initial schema.
-- SQLite, WAL mode, foreign keys ON (set at connection time by the pool).
-- Timestamps are INTEGER unix seconds (UTC).

CREATE TABLE IF NOT EXISTS users (
    id           INTEGER PRIMARY KEY,              -- telegram user id
    username     TEXT,
    first_name   TEXT,
    locale       TEXT,                             -- user-chosen locale (en/uk/ru); NULL = instance default
    role         TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('owner', 'admin', 'user')),
    is_blocked   INTEGER NOT NULL DEFAULT 0,
    created_at   INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL
);

-- Hierarchical categories (adjacency list). Cycles are prevented by the
-- service layer (a category cannot be its own ancestor).
CREATE TABLE IF NOT EXISTS categories (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    parent_id     INTEGER REFERENCES categories (id) ON DELETE RESTRICT,
    name          TEXT NOT NULL,
    description   TEXT NOT NULL DEFAULT '',
    icon_emoji_id TEXT,                            -- telegram custom emoji id, stored as TEXT
    position      INTEGER NOT NULL DEFAULT 0,
    is_hidden     INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_categories_parent_name
    ON categories (COALESCE(parent_id, 0), name);
CREATE INDEX IF NOT EXISTS idx_categories_parent_position
    ON categories (parent_id, position);

-- Verification statuses (independent from publication state).
CREATE TABLE IF NOT EXISTS statuses (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    name          TEXT NOT NULL UNIQUE,
    icon_emoji_id TEXT,
    position      INTEGER NOT NULL DEFAULT 0,
    created_at    INTEGER NOT NULL
);

-- Materials. is_published is the publication state; status_id is the
-- verification status. They are deliberately separate concepts.
CREATE TABLE IF NOT EXISTS materials (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    title        TEXT NOT NULL,
    description  TEXT NOT NULL DEFAULT '',
    version      TEXT,
    status_id    INTEGER REFERENCES statuses (id) ON DELETE SET NULL,
    is_published INTEGER NOT NULL DEFAULT 0,
    published_at INTEGER,
    downloads    INTEGER NOT NULL DEFAULT 0,       -- files SENT by the bot (see services)
    search_index TEXT NOT NULL DEFAULT '',         -- lowercased title+description+tags+categories
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_materials_published
    ON materials (is_published, published_at);

-- Material <-> category links. status_id optionally overrides the material
-- verification status for this specific category context.
CREATE TABLE IF NOT EXISTS material_categories (
    material_id INTEGER NOT NULL REFERENCES materials (id) ON DELETE CASCADE,
    category_id INTEGER NOT NULL REFERENCES categories (id) ON DELETE CASCADE,
    status_id   INTEGER REFERENCES statuses (id) ON DELETE SET NULL,
    PRIMARY KEY (material_id, category_id)
);
CREATE INDEX IF NOT EXISTS idx_material_categories_category
    ON material_categories (category_id);

-- Attached files. Only telegram file_id/file_unique_id are stored; file
-- content is never downloaded to the server. file_id is bound to the bot
-- instance that received it (documented limitation).
CREATE TABLE IF NOT EXISTS media_files (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    material_id    INTEGER NOT NULL REFERENCES materials (id) ON DELETE CASCADE,
    file_id        TEXT NOT NULL,
    file_unique_id TEXT NOT NULL,
    file_name      TEXT,
    mime_type      TEXT,
    size_bytes     INTEGER,
    kind           TEXT NOT NULL DEFAULT 'document',  -- document|photo|video|audio|...
    position       INTEGER NOT NULL DEFAULT 0,
    created_at     INTEGER NOT NULL,
    UNIQUE (material_id, file_unique_id)
);
CREATE INDEX IF NOT EXISTS idx_media_files_material
    ON media_files (material_id, position);

-- Tags for search.
CREATE TABLE IF NOT EXISTS tags (
    id   INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE
);
CREATE TABLE IF NOT EXISTS material_tags (
    material_id INTEGER NOT NULL REFERENCES materials (id) ON DELETE CASCADE,
    tag_id      INTEGER NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
    PRIMARY KEY (material_id, tag_id)
);

-- Custom emoji registry (imported from sticker sets via getStickerSet).
CREATE TABLE IF NOT EXISTS custom_emoji (
    custom_emoji_id TEXT PRIMARY KEY,
    set_name        TEXT NOT NULL,
    fallback_emoji  TEXT,
    label           TEXT NOT NULL DEFAULT '',
    position        INTEGER NOT NULL DEFAULT 0,
    created_at      INTEGER NOT NULL
);

-- Instance settings (key-value). Known keys are defined in domain::settings.
CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

-- Persistent dialogs (admin wizards, user search input). Survives restarts.
CREATE TABLE IF NOT EXISTS dialogs (
    user_id    INTEGER PRIMARY KEY REFERENCES users (id) ON DELETE CASCADE,
    state      TEXT NOT NULL,
    data       TEXT NOT NULL DEFAULT '{}',
    updated_at INTEGER NOT NULL
);

-- Download events: one row per file SENT by the bot to a user.
-- Semantics: a "download" is a successful send by the bot, NOT a confirmed
-- client-side download (telegram provides no such confirmation).
CREATE TABLE IF NOT EXISTS download_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    material_id   INTEGER NOT NULL REFERENCES materials (id) ON DELETE CASCADE,
    media_file_id INTEGER REFERENCES media_files (id) ON DELETE SET NULL,
    user_id       INTEGER NOT NULL,
    sent_at       INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_download_events_material
    ON download_events (material_id);
CREATE INDEX IF NOT EXISTS idx_download_events_sent_at
    ON download_events (sent_at);

-- Administrative audit log. Never stores secrets or file contents.
CREATE TABLE IF NOT EXISTS audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL,
    action     TEXT NOT NULL,
    target     TEXT NOT NULL DEFAULT '',
    result     TEXT NOT NULL DEFAULT 'ok',           -- ok|denied|error
    details    TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_audit_log_created_at
    ON audit_log (created_at);
