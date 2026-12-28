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

CREATE UNIQUE INDEX IF NOT EXISTS idx_import_item_files_key
    ON import_item_files (item_id, source_message_id, attachment_index);
