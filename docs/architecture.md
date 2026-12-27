# Architecture

This document describes the RustDepot codebase as it is implemented. The authoritative contract is `AGENTS.md`; this file explains the same rules with pointers into the code.

## Overview: layered modular monolith

RustDepot is a single binary — a modular monolith with strict layering. There is no external website, web admin, PostgreSQL, Redis, or other external service. The bot talks to Telegram over long polling and stores everything in one SQLite database.

Dependency rule (strict, one direction only):

```
bot::handlers → services → database::repositories → database (pool, migrations)
bot::handlers → bot::keyboards / bot::rendering / bot::navigation / localization
domain        ← used by every layer, depends on nothing
config, error, localization ← used by every layer
```

- `domain` holds data models only (no SQL, no Telegram types, no I/O).
- `database::repositories` holds SQL only (no business rules, no Telegram types).
- `services` holds business rules and transactions (no Telegram types, no HTML).
- `bot::*` holds Telegram-facing code. Handlers are thin: parse input, call one service, render.

Business logic never lives in handlers or keyboards; SQL never lives outside `database::repositories`.

## Module map

```
src/
  main.rs                 entry point: config, logging, db init, migrations, seed, dispatcher
  config.rs               env configuration (BOT_TOKEN, OWNER_ID, DATA_DIR, DEFAULT_LOCALE)
  error.rs                AppError + Result alias (single error system)
  domain/                 models: user, category, material, media file, status, tag,
                          custom emoji, dialog, audit entry, settings keys
  database/
    mod.rs                pool creation (WAL, busy_timeout, foreign_keys), migrate!, idempotent seed
    repositories/         one file per aggregate; SQL only
  services/               business rules + transactions; one file per area
                          (admins, audit, catalog, categories, dialogs, emoji,
                          materials, settings, stats, statuses)
  localization/           locale loading, lookup with fallback, placeholders
  bot/
    mod.rs                router assembly, long-polling run loop
    app_state.rs          shared state (pool, config, locales, rate limiter, emoji-enabled flag)
    callback.rs           THE callback codec (single system)
    keyboards.rs          THE keyboard builders (single system)
    rendering.rs          THE message text builders + HTML escaping (single system)
    navigation.rs         THE edit-or-send / answer-callback / error mapping helpers
    states.rs             admin/user dialog state machine (pure logic)
    context.rs            per-update context: user upsert, locale resolution (identity choke point)
    handlers/
      mod.rs              the single callback entry point: parse, rate-limit, authorize, dispatch
      user.rs             /start, catalog browsing, material card, file delivery, search, latest, language
      admin.rs            /admin and all admin callback actions
      dialogs.rs          free-text / document / photo input routed by dialog state
locales/                  en.json, uk.json, ru.json (flat key → text)
migrations/               SQLx migrations (0001_init.sql)
tests/                    integration tests (temp DBs, mock Telegram API)
deploy/pterodactyl/       egg.json + install.sh/start.sh + deployment docs
.github/workflows/        ci.yml, release.yml
```

Startup sequence (`src/main.rs`): load `Config` from the environment → open the pool → apply migrations (`sqlx::migrate!`) → run the idempotent seed → start long polling. Logging is `tracing` with an env filter (`RUST_LOG`, default `info`).

## Single-system rules

These systems exist exactly once; never create parallel implementations.

1. **Callback codec** (`bot/callback.rs`). Format `rd.<action>.<arg1>.<arg2>...`. Total length ≤ 64 bytes, enforced at pack time. Action: 1–24 chars of `[a-z0-9_]`. At most 3 args, each 1–40 chars of `[A-Za-z0-9_-]`. Parsing is strict: unknown actions, malformed args, foreign prefixes, and over-long data are rejected (`None`), never trusted. There is exactly one callback entry handler (`bot/handlers/mod.rs::on_callback`) that parses, rate-limits, authorizes, answers the query, and dispatches on the parsed action.
2. **Keyboards** (`bot/keyboards.rs`). All inline keyboards are built here from domain data + localization. No handler constructs `InlineKeyboardButton` directly. Custom emoji ids and colored button styles are applied only here, with a plain-button fallback path.
3. **Rendering** (`bot/rendering.rs`). All user-visible message texts are built here from localization keys; no user-facing string literals in handlers. All dynamic user content is HTML-escaped in one place (`escape_html`: `&`, `<`, `>`).
4. **Navigation** (`bot/navigation.rs`). Owns "edit message if possible, else send new", callback-query answering, stale-callback handling, and Telegram error mapping: "message is not modified" counts as success; uneditable messages fall back to a new message; `RetryAfter` is respected with one bounded retry (sleep `retry_after + 1` s); custom-emoji rejections disable icons process-wide and retry once with plain buttons (`strip_icons`).
5. **Authorization** (default deny, two choke points). (a) The single callback entry point (`bot/handlers/mod.rs::on_callback`) re-checks the database role for every `a_*` action and gates the owner-only subset (`a_admins`, `a_aadd`, `a_adel`, `a_adel_yes`) on the owner role; denials are audit-logged. (b) Free-input dialog messages re-check the role against the persisted dialog state on every text/photo/document input (`bot/handlers/dialogs.rs::authorize_dialog`) — a persisted dialog never outlives revoked privileges; denied input clears the dialog, notifies the user, and is audit-logged. `services::admins::require_content_manager(...)` / `require_owner(...)` additionally guard the admin-management service functions themselves. Unknown or blocked users resolve to the plain user role.
6. **Errors** (`error.rs`). A single `AppError` enum (`Config`, `Db`, `Migration`, `NotFound`, `Validation`, `Forbidden`, `Conflict`, `Dialog`, `Telegram`, `Internal`); `thiserror` is used only here.
7. **Localization** (`localization/mod.rs`). `Locales` only. Lookup fallback chain: user locale → instance default → `en` → the key name itself. Locale files are embedded at compile time; placeholders use `{name}` substitution. Effective per-user locale: the user's choice if set, else the instance default (`services::settings::locale_for`).
8. **Dialog state** (`bot/states.rs` + `services::dialogs`). One state machine, persisted in the `dialogs` table (JSON payload per user) so admin wizards survive restarts. States include search input, the material wizard, field edits, category/status editing, emoji import/labeling, icon picking, admin promotion, settings editing, and banner upload. `bot/states.rs` is pure logic: no Telegram types, no SQL.
9. **Database access** (`database/repositories/`). Repositories only; multi-write operations (e.g. create material + links + files + tags) run in a single SQLx transaction in the service layer.

## Database schema overview

SQLite in WAL mode, `foreign_keys = ON`, `busy_timeout = 5 s`, pool of at most 5 connections (`database/mod.rs`). Timestamps are INTEGER unix seconds (UTC). Schema: `migrations/0001_init.sql`, applied at startup with `sqlx::migrate!`.

| Table | Purpose | Key relationships |
| --- | --- | --- |
| `users` | Telegram users and roles | `id` = Telegram user id (PK); `role` CHECK (`owner`/`admin`/`user`); `locale` NULL = instance default; `is_blocked` |
| `categories` | Hierarchical categories (adjacency list) | `parent_id` → `categories(id)` ON DELETE RESTRICT; `icon_emoji_id` TEXT; `is_hidden`, `position`; unique sibling name index on `(COALESCE(parent_id,0), name)` |
| `statuses` | Verification statuses (independent from publication state) | `name` UNIQUE; `icon_emoji_id` TEXT; `position` |
| `materials` | Catalog items | `status_id` → `statuses(id)` ON DELETE SET NULL; `is_published`, `published_at`; `downloads` counter; `search_index` (maintained lowercase corpus) |
| `material_categories` | Material ↔ category links | PK `(material_id, category_id)`, both ON DELETE CASCADE; `status_id` → `statuses(id)` ON DELETE SET NULL — per-category status override |
| `media_files` | Attached files (Telegram ids only) | `material_id` → `materials(id)` ON DELETE CASCADE; `UNIQUE(material_id, file_unique_id)`; `kind` (document/photo/...); `position` |
| `tags` / `material_tags` | Search tags | `tags.name` UNIQUE COLLATE NOCASE; link table PK `(material_id, tag_id)`, CASCADE both sides |
| `custom_emoji` | Custom emoji registry | `custom_emoji_id` TEXT PK; `set_name`, `fallback_emoji`, `label`, `position` |
| `settings` | Instance settings (key-value) | `key` TEXT PK; known keys defined in `domain::settings` |
| `dialogs` | Persistent dialog state | `user_id` PK → `users(id)` ON DELETE CASCADE; `state` TEXT, `data` JSON |
| `download_events` | One row per file sent by the bot | `material_id` → `materials(id)` ON DELETE CASCADE; `media_file_id` → `media_files(id)` ON DELETE SET NULL; `user_id`, `sent_at` |
| `audit_log` | Admin action log | standalone: `user_id`, `action`, `target`, `result` (`ok`/`denied`/`error`), `details`, `created_at` |

Publication state (`materials.is_published`) and verification status (`status_id`) are deliberately separate concepts.

## Visibility rules

A material is visible to users if and only if:

1. `is_published = 1`, **and**
2. it has at least one link in `material_categories` to a category with `is_hidden = 0` (the `VISIBLE_LINK` SQL fragment in `database/repositories/materials.rs`).

This is re-checked on **every access**, including stale buttons: the material card returns "unavailable" when the check fails, file delivery refuses to send, and category views reject hidden categories. Hiding a category or unpublishing a material therefore takes effect immediately, even for messages users already have on screen.

## Search index maintenance

- `materials.search_index` is a maintained, lowercased corpus of title + description + version + tag names + category names (`services::catalog::build_search_index`).
- It is rebuilt **inside the same transaction** whenever the material's content, categories, or tags change (create, content update, category set, tag set — see `catalog::rebuild_search_index` call sites in `services/materials.rs`).
- Queries are normalized first: trimmed, whitespace-collapsed, lowercased with Unicode-aware case folding, capped at 100 characters (`normalize_query`); then `LIKE` wildcards (`%`, `_`, `\`) are escaped (`escape_like`).
- Matching is a substring match: `search_index LIKE '%' || ? || '%' ESCAPE '\'`, restricted to visible materials. This is deliberately simple substring search, not ranked full-text search.

## Download recording

The download counter is incremented **only after the bot successfully sends a file** to the user (`services::materials::record_file_sent`, called from file delivery after the Telegram send succeeds). One `download_events` row is inserted and `materials.downloads` is incremented in a single transaction. Semantics: a "download" is a file *sent by the bot*, not a confirmed client-side download — Telegram provides no such confirmation.

## Idempotent seeding

At every startup (`database::seed`):

- Default settings are inserted with `ON CONFLICT DO NOTHING` (bot name, description, banner, default locale, page size 8, emoji pack, section toggles) — existing values are never overwritten.
- One-time content seed, guarded by the `seeded_content_v1` settings marker: five verification statuses (Tested, Partially works, Not tested, Broken, Outdated) and eleven root categories (ChatGPT, Claude, Gemini, GLM, DeepSeek, Qwen, Mistral, Grok, Kimi, Llama, "Other models"), with names taken in the instance default locale at first seed. Admin deletions never cause re-seeding.
- The owner from `OWNER_ID` is upserted on every start (see below).

## Ownership transfer semantics

`OWNER_ID` is authoritative at every startup. In the seed transaction:

1. Every user with `role = 'owner'` whose id differs from `OWNER_ID` is demoted to `admin`.
2. The `OWNER_ID` user is inserted or updated to `role = 'owner'`.

Changing `OWNER_ID` therefore transfers ownership and demotes the previous owner to administrator. The owner cannot be demoted or removed through the admin panel, and administrators cannot grant owner rights — ownership changes only through the environment variable and a restart.
