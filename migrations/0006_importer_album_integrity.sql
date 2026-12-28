-- Importer follow-up: album (grouped_id) integrity for import items.
-- New migration only; never edit an applied one.
-- Album members arrive as separate source messages sharing one grouped_id.
-- Persisting the group id on each item row lets the admin retry and the
-- pipeline reason about the album as ONE logical post: retrying a single
-- member can never split the album or create a duplicate material from a
-- subset of its messages.

ALTER TABLE import_items
    ADD COLUMN grouped_id INTEGER;   -- source album id; NULL = single message / legacy row

CREATE INDEX IF NOT EXISTS idx_import_items_album
    ON import_items (source_id, grouped_id);
