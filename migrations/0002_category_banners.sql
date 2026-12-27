-- Per-category banner image, stored as a Telegram file_id (TEXT).
-- NULL means the category uses the instance-wide banner from settings.
-- Added in 0002 so existing databases upgrade in place without data loss.
ALTER TABLE categories ADD COLUMN banner_file_id TEXT;
