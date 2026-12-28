-- Importer follow-up: eager attachment file records with bot file references.
-- Added as a NEW migration (never edit an applied one): databases that
-- already applied 0004 receive these columns via ALTER TABLE.
-- Records are written eagerly (outside the group transaction) and keyed by
-- (item, source message, attachment index) so a retry after a crash reuses
-- already-uploaded bot file references instead of uploading duplicates.

ALTER TABLE import_item_files
    ADD COLUMN source_message_id INTEGER NOT NULL DEFAULT 0;  -- message the attachment belonged to
ALTER TABLE import_item_files
    ADD COLUMN attachment_index INTEGER NOT NULL DEFAULT 0;   -- position within that message
ALTER TABLE import_item_files
    ADD COLUMN file_id TEXT;                                   -- bot-scoped reference after re-upload
ALTER TABLE import_item_files
    ADD COLUMN file_unique_id TEXT;

-- Backfill rows written by pre-0005 builds before creating the unique index.
-- Every legacy row received the column defaults (0, 0), so an item with two
-- or more attachments would collide on (item_id, 0, 0) and the index creation
-- would fail, blocking startup on any populated 0004 database. Legacy rows
-- predate per-message keys and their real message id is not recoverable, so
-- each gets a distinct synthetic key derived from its row id. Negative values
-- can never collide with real Telegram message ids (always positive), so
-- legacy rows simply never match the reuse lookup and are re-uploaded once
-- on the next processing of their item; the safety verdicts stay visible.
UPDATE import_item_files
SET source_message_id = -id
WHERE source_message_id = 0;

CREATE UNIQUE INDEX IF NOT EXISTS idx_import_item_files_key
    ON import_item_files (item_id, source_message_id, attachment_index);
