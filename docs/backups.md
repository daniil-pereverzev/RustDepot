# Backup and restore

RustDepot stores all persistent state in a single SQLite database: `rustdepot.db` inside `DATA_DIR` (default `./data`). The database runs in **WAL mode**, which affects how you must copy it.

## The WAL caveat

In WAL mode, committed transactions are first appended to a sidecar file, `rustdepot.db-wal`, and only later merged ("checkpointed") into the main `rustdepot.db` file. A shared-memory file `rustdepot.db-shm` accompanies them while the database is in use.

**Copying only `rustdepot.db` while the bot is running can produce an inconsistent or stale backup** — recent committed changes may still live exclusively in the WAL. Either stop the bot first and copy all three files, or use SQLite's online backup mechanism (below).

## Offline backup (preferred)

1. Stop the bot cleanly (SIGTERM; in Pterodactyl use the panel's stop button, with systemd `systemctl stop rustdepot`).
2. Copy the **entire** `DATA_DIR`, preserving ownership and permissions. Include:
   - `rustdepot.db`
   - `rustdepot.db-wal` (if present)
   - `rustdepot.db-shm` (if present)
3. Store the copy outside the server directory and test that it is readable.

After a clean shutdown SQLite normally checkpoints the WAL, but copying all present files as a set is the safe rule.

## Online backup (bot keeps running)

From an environment with the `sqlite3` CLI installed:

```bash
mkdir -p /safe/backup/location
sqlite3 /path/to/DATA_DIR/rustdepot.db ".backup '/safe/backup/location/rustdepot.db'"
```

`.backup` is WAL-aware and produces a single consistent database file — no sidecar files needed. Create the destination directory first and protect it with appropriate permissions. Do not substitute a plain file copy of the running database for this.

## Restore

1. Stop the bot.
2. Place the backup into `DATA_DIR` with ownership and permissions that allow the bot user to read and write it.
   - If restoring a **file-level copy**, restore `rustdepot.db` together with its `rustdepot.db-wal` / `rustdepot.db-shm` sidecars as a consistent set (or remove stale sidecars when restoring a single consistent `.backup` file over an old set — mixing a main file from one point in time with WAL files from another corrupts the database).
   - An online `.backup` produces a consistent database file on its own.
3. Start the bot and verify the restored catalog before resuming normal use (browse categories, open a material, check `/admin` statistics).

## Verification tips

```bash
# Integrity of a backup file:
sqlite3 /safe/backup/location/rustdepot.db "PRAGMA integrity_check;"
# Expected output: ok

# Quick row counts to compare against the live instance:
sqlite3 /safe/backup/location/rustdepot.db \
  "SELECT (SELECT COUNT(*) FROM materials), (SELECT COUNT(*) FROM categories), (SELECT COUNT(*) FROM users);"
```

Rehearse the restore procedure with a copy of real data before you need it. The deployment guide's checklist (`deploy/pterodactyl/README.md`, "Verification status") also asks for a rehearsed backup/restore.

## What is NOT backed up

- **Telegram `file_id` values are bound to the bot instance that received them.** The database stores only `file_id` / `file_unique_id` references — never file content. Restoring the database **on the same bot token** keeps all files working. Restoring it onto a **different bot** does not transfer files: material files and admin-uploaded banners must be re-uploaded through the admin panel. Embedded standard-banner cache keys are scoped by numeric bot id, so foreign cached ids are ignored and the embedded artwork is uploaded lazily again; a stale id for the same bot is evicted and retried automatically.
- The bot token itself (`BOT_TOKEN`) and other environment configuration are not in the database; keep them in your secret storage.
- In-memory state (the rate limiter, the process-wide custom-emoji fallback flag) is intentionally not persisted; it resets on restart.
