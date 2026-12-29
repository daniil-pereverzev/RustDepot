# RustDepot — AGENTS.md

Architectural contract for all agents (human and AI) working on RustDepot.
Read this before writing any code. The rules here exist to keep one coherent
system; do not create parallel implementations of anything listed as "single system".

## 1. Project

RustDepot is a self-hosted Telegram bot (long polling) that catalogs and
distributes files. It is a universal file catalog: the initial use case is
distributing neural-network materials, but the catalog structure, categories,
statuses and texts are fully configurable at runtime through the admin panel.
No external website, Mini App, web admin, PostgreSQL, Redis or other external
service is allowed.

- Package and binary name: `rustdepot` (lowercase).
- Public name: RustDepot.
- Source code and technical documentation: English.
- User-facing interface: localized (English, Ukrainian, Russian).

## 2. Tech stack (pinned, do not change without an ADR)

| Component | Choice | Notes |
|---|---|---|
| Language | Rust, edition 2024, rust-version 1.94 | stable toolchain |
| Async runtime | Tokio (multi-thread) | |
| Telegram framework | `telers` `=1.0.0-beta.13` (pinned), features `rustls-tls`, `serde`, `signal`; `telers-types`/`telers-methods` 10.5.1 | verified in source/tests for `icon_custom_emoji_id`, button `style`, `getStickerSet`, long polling, typed callback data, and Rich Messages (`SendRichMessage`, block photos/buttons/footer, `EditMessageText::rich_message`). Rich blocks require Bot API 10.2 and rich buttons 10.3; real-client behavior remains a manual live check. Beta status is a known risk: versions are pinned exactly and `Cargo.lock` is committed. |
| MTProto client (optional, feature `importer-telegram`) | `grammers-client`/`grammers-session` 0.12 (layer 233), `rpassword` 7 | dedicated user account for the Importer only; the main bot never uses MTProto. Session file in `DATA_DIR`, gitignored, never logged. Authorization via the terminal-only `import-auth` CLI (2FA supported, password never stored). |
| Database | SQLite via `sqlx` 0.9 (`sqlite` feature = bundled SQLite), WAL, foreign keys ON | runtime-checked queries (`sqlx::query*` + `FromRow`), NOT compile-time macros that need `DATABASE_URL`; dynamic SQL strings are wrapped in `AssertSqlSafe` only after a documented constant-fragment audit |
| Serialization | serde / serde_json | |
| Logging | tracing + tracing-subscriber (env-filter) | never log the bot token |
| Error handling | thiserror, single `AppError` | |
| Time | `std::time` + a small civil-from-days formatter (UTC), stored as INTEGER unix seconds; no date/time dependency | |
| TLS | rustls via telers/reqwest (aws-lc-rs provider) | release binaries are glibc-linked (`GLIBC >= 2.28`, built via `cargo-zigbuild` for `${TARGET}.2.28`, smoke-tested in `ghcr.io/pterodactyl/yolks:debian`), not static/musl |
| CI | GitHub Actions: fmt, clippy, check, test, cargo-deny, Linux+Windows builds | |

## 3. Architecture: modular monolith, layered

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
- `bot::*` holds Telegram-facing code: update handling, keyboards, rendering,
  navigation. Handlers must be thin: parse input, call one service, render.
- Business logic must NEVER live in handlers or keyboards; SQL must NEVER live
  outside `database::repositories`.

## 4. Module map and file ownership

```
src/
  main.rs                 entry point: config, logging, db init, dispatcher,
                          `import-auth` CLI subcommand (feature-gated)
  config.rs               env configuration (BOT_TOKEN, OWNER_ID, DATA_DIR, ...,
                          optional TELEGRAM_API_ID/HASH, MISTRAL_API_KEY;
                          secrets redacted in Debug, empty = not configured)
  error.rs                AppError + Result alias (single error system)
  domain/                 models: user, category, material, media file, status,
                          tag, custom emoji, dialog, audit entry, settings keys,
                          importer.rs (import domain models, pure logic)
  modules/                OPTIONAL MODULE SUBSYSTEM (see docs/modules.md)
    mod.rs                Module contract, states, context, status snapshot
    manager.rs            lifecycle orchestration, persisted enablement
                          (settings key module.<id>.enabled, absent = disabled),
                          panic/error isolation
    registry.rs           static built-in registration (feature-gated)
    importer/             first module (features importer / importer-ai /
                          importer-telegram; see docs/importer.md)
      mod.rs              lifecycle wiring (source connect, scheduler, runs)
      pipeline.rs         fetch → parse → attachments → draft; dedup
                          (per-message UNIQUE + cross-source content
                          fingerprint), restart resume, album grouping,
                          atomic per-group commits; cataloging defaults
                          (neutral title, empty
                          description, "Not tested" status, "Other" category,
                          allowlisted root families and recognized model
                          variants under existing roots; unknown/prompt-text
                          mentions never create categories) — missing metadata
                          never skips a material; AI output
                          never rewrites source text (drafts keep it verbatim);
                          clean imports auto-publish (importer.auto_publish,
                          default on) while rejected-attachment materials,
                          edited-source reimports and payload-less drafts
                          stay unpublished for review; a post's text is also
                          preserved as a .txt file when no TXT/MD attachment
                          exists
      runner.rs           run registry, per-source overlap guard, global
                          concurrency bound, cancel tokens
      scheduler.rs        per-source manual/interval/daily schedules
      uploader.rs         Bot-API re-upload bridge (bot-scoped file_id)
      sources/            ImportSource trait; telegram.rs (grammers MTProto),
                          session.rs (file-backed session, atomic writes)
      parsers/            template.rs (deterministic), ai.rs (structured
                          outputs + Rust-side validation), mod.rs (aliases)
      providers/          AiProvider trait; mistral.rs (HTTP, redacted)
      attachments.rs      SHA-256, TXT/MD extraction, ZIP inspection
      backup.rs           local reserve copies of imported originals
                          (DATA_DIR/importer/files, content-addressed)
      auth_cli.rs         interactive terminal-only authorization (2FA)
  database/
    mod.rs                pool creation (WAL, busy_timeout, foreign_keys),
                          migrate!, idempotent seed
    repositories/         one file per aggregate; SQL only
  services/               business rules + transactions; one file per area,
                          including assets.rs (bot-scoped file-id cache),
                          localization.rs (persistent per-locale overrides),
                          importer.rs (importer settings, AI budget, source
                          management; owner-gated writes)
  localization/           embedded locales, override mirror, fallback, placeholders
  bot/
    mod.rs                router assembly, localization initialization,
                          module start_all/stop_all
    app_state.rs          shared state, runtime fallbacks, per-asset/localization
                          locks, Arc<ModuleManager>
    branding.rs           embedded standard banners + content/bot-scoped cache keys
    callback.rs           THE callback codec (single system, see §5)
    keyboards.rs          THE keyboard builders (single system)
    keyboards/
      localization.rs     per-locale admin keyboards, built by the same `Kb`
      importer.rs         Modules/Importer admin keyboards (feature-gated)
    rendering.rs          THE message text builders + HTML escaping (single system)
    rendering/
      rich.rs             existing View/keyboard → Rich Message payload adapter
      localization.rs     admin localization views + classic footer fallback
    navigation.rs         THE edit-or-send / answer-callback / error mapping
                          helpers (single system), rich/classic transitions,
                          length checks and embedded-asset retry
    states.rs             admin/user dialog state machine (pure logic),
                          incl. importer dialog states
    handlers/
      user.rs             /start, catalog browsing, material card, file delivery,
                          search, latest, language selection
      admin.rs            /admin and admin callback dispatch, Modules list
      admin/
        localization.rs   per-locale edit/preview/toggle/reset actions
        importer.rs       owner-only Modules/Importer screens (feature-gated)
      dialogs.rs          free-text / document input routed by dialog state
assets/banners/           optimized PNGs embedded with `include_bytes!`
locales/                  en.json, uk.json, ru.json (flat key → text)
migrations/               SQLx migrations (0001_init.sql, ... 0007_material_content_fingerprint.sql)
tests/                    integration tests (temp DBs, mock Telegram API;
                          importer_pipeline.rs, importer_ui.rs feature-gated)
docs/                     architecture.md, importer.md, modules.md, guides
scripts/                  release-notes.py; cleanup_import_categories.py
                          (standalone explicit-ID category cleanup, dry-run
                          default) + their Python unittest suites
deploy/pterodactyl/       egg.json + deployment docs
.github/workflows/        ci.yml (incl. feature matrix), release.yml
```

Do not let individual files grow without bound: if a module exceeds ~700 lines,
split it by responsibility, not arbitrarily. Functions should do one thing.

## 5. Single systems (never duplicate these)

1. **Callback data**: one codec in `bot/callback.rs`. Format
   `rd.<action>.<arg1>.<arg2>...`, max 64 bytes enforced at pack time, strict
   parsing (unknown actions and malformed args are rejected, never trusted).
   All inline buttons in the bot use it; there is exactly one callback entry
   handler that dispatches on the parsed action.
2. **Keyboards**: all inline keyboards are built in `bot/keyboards.rs` and its
   responsibility-split submodules from domain data + localization. No handler
   constructs `InlineKeyboardButton` directly. Custom emoji ids and colored
   button styles are applied only here, with a plain-button fallback path.
   `rendering/rich.rs` converts these same keyboards to rich button blocks; it
   does not define a second keyboard or callback system.
3. **Rendering**: all user-visible message texts are built in
   `bot/rendering.rs` and its submodules from localization keys. No user-facing
   string literal in handlers. All dynamic user content is HTML-escaped in one
   place. The rich adapter accepts only the documented safe formatting subset,
   rejects nested links and unsupported entities, and returns `None` for
   classic fallback instead of silently dropping formatting.
4. **Navigation**: `bot/navigation.rs` owns "edit message if possible, else send
   new", callback-query answering, stale-callback handling and Telegram error
   mapping. Rich edits use `EditMessageText::rich_message`; undocumented
   rich↔classic conversions send one explicit new message. Classic photo→text
   navigation also sends a new message because caption edits cannot remove
   media. Classic text/caption limits are checked before HTTP. Bundled banner
   cache entries are bot-scoped; stale ids are evicted and retried once with
   embedded bytes, and per-asset locks are not held during flood backoff.
5. **Authorization**: default deny, re-checked from the database role on
   EVERY protected interaction, at two choke points (not only when opening
   /admin): (a) the single callback entry point `bot/handlers/mod.rs::on_callback`
   re-checks the role for every `a_*` action (owner-only subset included);
   (b) free-input dialog messages re-check the role against the persisted
   dialog state in `bot/handlers/dialogs.rs::authorize_dialog` on every
   text/photo/document input — a persisted dialog never outlives revoked
   privileges (denied input clears the dialog and is audit-logged).
   `services::admins::require_content_manager` / `require_owner` guard the
   admin-management service functions themselves.
6. **Errors**: `error::AppError` everywhere; `thiserror` only here.
7. **Localization**: `localization::Locales` only. `services::settings::locale_for`
   selects the effective user locale; string lookup then uses that locale's DB
   override → embedded locale JSON → English DB override → English JSON → key.
   Greeting/footer overrides are independent for EN/UK/RU and are written via
   `AppState` so SQLite and the in-memory mirror stay serialized and consistent.
8. **Dialog state**: `bot/states.rs` + `services::dialogs` (DB-persisted in the
   `dialogs` table so admin dialogs survive restarts). One state machine.
9. **Database access**: repositories only; multi-write operations run in a
   single SQLx transaction in the service layer.
10. **Optional modules**: one lifecycle contract in `src/modules/mod.rs`
    (states Disabled/Starting/Idle/Running/Stopping/Failed), static
    registration, persisted enablement (`module.<id>.enabled`, absent =
    disabled), serialized start/stop with error/panic isolation. A disabled
    module holds zero tasks/clients/scheduled runs; disabling releases
    everything while settings and progress persist. Modules orchestrate
    existing services/repositories — never duplicate catalog logic or SQL,
    never depend on `bot::handlers`. See `docs/modules.md`.

## 6. Data rules

- SQLite in WAL mode, `foreign_keys = ON`, `busy_timeout` set (5 s), pool sized
  modestly (SQLite allows one writer; reads scale).
- All migrations in `migrations/`, applied with `sqlx::migrate!` at startup.
  Migrations must be idempotent-safe and never edited after release; add new ones.
- Seed data (default categories, default statuses, default settings, owner from
  `OWNER_ID`) is inserted idempotently (`INSERT ... ON CONFLICT DO NOTHING` or
  equivalent) at every startup.
- Multi-table writes (e.g. create material + links + files + tags) are
  transactional. Unique constraints back idempotency (e.g.
  `UNIQUE(material_id, file_unique_id)`).
- Timestamps: INTEGER unix seconds UTC.
- Custom emoji ids are stored as TEXT.
- Files are stored as Telegram `file_id` / `file_unique_id` only; delivery
  never reads from disk. `file_id` is bound to the bot that received
  it — copying the SQLite file to another bot does NOT transfer files (documented
  limitation). Exception (owner-approved reserve): the Importer additionally
  writes a content-addressed local reserve copy of every ACCEPTED imported
  original under `DATA_DIR/importer/files` (`backup.rs`); it is a backup only,
  never a delivery source. Standard banners are embedded in the binary; their lazy upload
  cache keys include the numeric bot id and artwork hash. A stale cached id is
  evicted and retried with embedded bytes. Admin-uploaded files/banners still
  require manual re-upload when moving to a different bot.
- "Download" counter semantics: incremented after the bot successfully SENDS a
  file to the user (a sent file, not a confirmed client-side download). This is
  documented in README and in the code near the increment.

## 7. Security rules

- Never commit tokens, secrets, real databases or private materials. `.gitignore`
  covers `.env`, `data/`, `*.db*`.
- Authorization is checked at every protected action, server-side, from the
  database role — never trust callback payload claims about identity or role.
- The owner (from `OWNER_ID`) cannot be demoted or removed through the panel;
  admins cannot grant themselves or others owner rights.
- Callback payloads are untrusted input: strict parse, bounds-checked ids,
  ownership check for dialog-scoped actions (a dialog belongs to its admin).
- All SQL is parameterized. No string-built SQL with user input.
- All dynamic text in Telegram HTML messages is escaped (`&`, `<`, `>`).
  Localization formatting is whitelisted; nested links and unsupported named
  entities such as `&nbsp;` are rejected. URL values are canonicalized before
  storage and share one validator between rich and classic rendering.
- Classic messages are rejected before HTTP when their conservative raw-HTML
  UTF-16 length exceeds Telegram's 4,096 text or 1,024 caption limit (footer
  included). Do not truncate HTML blindly and do not send invalid requests.
- Callback data ≤ 64 bytes enforced at construction.
- Rate limiting: per-user fixed-window limiter in `bot/app_state.rs` applied to
  callbacks and dialog input.
- Errors are logged with context but never with tokens or file contents.
- Audit log records admin actions (who, action, target, time, result) without
  secrets or sensitive content.
- Hidden/unpublished materials are re-checked for visibility at every access,
  including stale buttons.

## 8. Localization rules

- Locale files: `locales/{en,uk,ru}.json`, flat objects `"key": "text"`,
  placeholders as `{name}`.
- `en.json` is the reference; every key used in code must exist in `en.json`.
  EN/UK/RU key sets must remain identical (tests and validation enforce this).
- Keys are grouped by prefix: `menu.*`, `cat.*`, `mat.*`, `search.*`, `admin.*`,
  `dialog.*`, `err.*`, `common.*`, `footer.*`.
- Greeting/footer content and enablement are per-locale overrides, not global
  settings. Admins can edit, preview, toggle and confirm restoration of embedded
  defaults independently for EN/UK/RU. Back/navigation cancels a pending edit.
  The main-menu title, rich menu and standard banners have global visibility toggles.
- No user-facing string literals in handlers/keyboards; admin-entered content
  (category names, material titles) is user content, not localization.

## 9. Testing rules

- Unit tests next to pure logic (codec, escaping, state machine, cycle
  detection, pagination, localization fallback).
- Integration tests in `tests/` use temporary database files (tempfile), never
  a working/production database, never real user data.
- Telegram API is replaced in tests by a local mock HTTP server (wiremock)
  pointed to via telers' `Reqwest::with_api_server`, and/or by feeding updates
  offline. Tests must assert real behavior (DB state, sent request payloads).
  Legacy integration setup explicitly selects classic mode; rich tests opt in
  and mock `sendRichMessage`, so a 404 fallback cannot make a test pass for the
  wrong reason. Cover rich JSON, rich callbacks, embedded multipart uploads,
  bot-scoped/stale cache behavior, classic fallback and length boundaries.
- Report honestly separates unit / integration / live-API tests. Never fabricate
  test results. Live Telegram checks require a real token and are marked as
  manual, including actual client rendering of Bot API 10.2/10.3 Rich Messages,
  footer links, custom emoji and same-message banner edits.

## 10. Git and delivery rules

- `Cargo.lock` is committed. Do not edit the lockfile by hand.
- Conventional commits. Do NOT `git push` or publish releases without the
  owner's explicit permission.
- `cargo fmt` and `cargo clippy --all-targets -- -D warnings` must pass before
  considering work done; `cargo test` must be green.
- Keep `README.md` and docs in sync with real behavior; document limitations
  instead of hiding them.

## 11. Releases

- Follow `docs/releasing.md` for release preparation, named releases, note
  style, local previews, and the owner-only tag/publish procedure.
- Generate descriptions with `scripts/release-notes.py`; its unit tests must
  pass. Release notes use commit subjects only: commit bodies and trailers
  (`Co-Authored-By:`, `Generated by Mistral Vibe.`, `Signed-off-by:`) stay in
  Git and must never be copied into release descriptions.
- Preserve the mandatory release footer verbatim and do not fabricate features,
  test results, performance figures, or compatibility claims.
- Never create a tag/release or edit an existing release (including the curated
  v0.1.0) without the owner's explicit permission.
