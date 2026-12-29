-- Importer follow-up: content fingerprint for cross-source deduplication.
-- New migration only; never edit an applied one.
--
-- The fingerprint is a SHA-256 over the imported group's normalized source
-- text plus the SHA-256 of every accepted attachment (content-addressed, no
-- source message ids), stored on the MATERIAL the import produced. Before
-- creating a material the pipeline checks whether one with the same
-- fingerprint already exists (from any source): identical content is then
-- merged into the existing material instead of creating a duplicate.
-- Materials created by hand (admin dialog) keep the empty default and never
-- match. The column is not part of the domain Material struct on purpose:
-- it is written and read only through dedicated repository functions.

ALTER TABLE materials
    ADD COLUMN content_fingerprint TEXT NOT NULL DEFAULT '';

CREATE INDEX IF NOT EXISTS idx_materials_fingerprint
    ON materials (content_fingerprint);
