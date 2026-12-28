ALTER TABLE categories ADD COLUMN icon_manually_set INTEGER NOT NULL DEFAULT 0;
UPDATE categories SET icon_manually_set = 1
WHERE icon_emoji_id IS NOT NULL OR EXISTS (
    SELECT 1 FROM audit_log WHERE target = CAST(categories.id AS TEXT)
    AND action IN ('category.set_icon', 'emoji.assign_category') AND result = 'ok'
);
