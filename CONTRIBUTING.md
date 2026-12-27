# Contributing to RustDepot

Thank you for considering a contribution. RustDepot is maintained by its owner; the rules below exist to keep one coherent system. Read this file together with `AGENTS.md` before writing any code — `AGENTS.md` is the architectural contract and takes precedence in case of doubt.

## Development setup

- **Rust 1.94+**, stable toolchain (the crate uses edition 2024 with `rust-version = "1.94"`; sqlx 0.9 requires it).
- Git. `Cargo.lock` is committed — do not edit it by hand; use `--locked` for reproducible builds.
- No external services are needed to develop: the database is bundled SQLite, and tests replace the Telegram API with a local mock server.

Before considering work done, all of the following must pass:

```bash
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

`cargo-deny` is configured in `deny.toml` and runs in CI (`advisories licenses bans sources`).

## AGENTS.md is the architectural contract

`AGENTS.md` defines one coherent system. The rules that matter most for contributors:

- **Layered modular monolith, one dependency direction:** `bot::handlers → services → database::repositories → database`; `domain` is shared and depends on nothing. Business logic never lives in handlers or keyboards; SQL never lives outside `database::repositories`; multi-write operations run in a single transaction in the service layer.
- **Single systems — never duplicate them:**
  1. Callback data: one codec in `bot/callback.rs` (`rd.<action>.<args>`, ≤ 64 bytes, strict parsing).
  2. Keyboards: all built in `bot/keyboards.rs`; handlers never construct buttons directly.
  3. Rendering: all user-visible texts in `bot/rendering.rs` from localization keys; HTML escaping in one place.
  4. Navigation: `bot/navigation.rs` owns edit-or-send, callback answering, and Telegram error mapping.
  5. Authorization: `services::admins::require_content_manager` / `require_owner` at the start of every protected action; default deny.
  6. Errors: the single `error::AppError` type (`thiserror` only there).
  7. Localization: `localization::Locales` only, with the fallback chain user locale → instance default → `en` → key name.
  8. Dialog state: `bot/states.rs` + `services::dialogs`, persisted in the `dialogs` table so wizards survive restarts.
  9. Database access: repositories only.
- **Data rules:** SQLite in WAL mode with foreign keys ON and a 5 s busy timeout; migrations in `migrations/` applied at startup (never edit a released migration — add a new one); seed data inserted idempotently; timestamps are INTEGER unix seconds UTC; custom emoji ids stored as TEXT; files stored as Telegram `file_id`/`file_unique_id` only.
- **Stack changes** (framework, database, major dependencies) require an ADR and the owner's agreement — the stack is pinned deliberately (notably `telers =1.0.0-beta.13`).
- Keep files bounded: if a module exceeds ~700 lines, split it by responsibility.

## Commit conventions

- **Conventional commits** (for example `feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `chore:` followed by a short description).
- Keep commits focused; one logical change per commit.

## Tests

The suite currently contains **60 automated tests, all passing** (`cargo test`): 25 unit tests next to the pure logic they cover, plus 35 integration tests in `tests/` (15 service-level in `services.rs`, 6 database smoke tests in `db_smoke.rs`, 14 end-to-end handler tests in `bot_e2e.rs`).

- Unit tests sit next to the pure logic they cover (codec, escaping, state machine, cycle detection, pagination, localization fallback).
- Integration tests in `tests/` **must use temporary database files** (`tempfile`) — never a working or production database, never real user data.
- The Telegram API is replaced in tests by a **local mock HTTP server** (wiremock), pointed to via telers' `Reqwest::with_api_server`, and/or by feeding updates offline. Tests must assert real behavior: database state and sent request payloads.
- Live Telegram API checks require a real bot token and are **manual checklists**. Report honestly which of unit / integration / live-API tests were run; never fabricate test results.

## Git, pushes, and releases

- **Do NOT `git push` and do NOT publish releases without the owner's explicit permission.**
- Releases are cut by the owner pushing a `v*` tag; `.github/workflows/release.yml` then builds the Linux x86_64/aarch64 tarballs and publishes them. CI (`.github/workflows/ci.yml`) runs fmt, clippy, check, test, cargo-deny, and Linux+Windows builds on pushes and pull requests to `main`.

## Documentation

- Keep `README.md` and `docs/` **in sync with real behavior**; document limitations instead of hiding them.
- Source code and technical documentation are in English. User-facing strings live in `locales/{en,uk,ru}.json` (flat `"key": "text"` objects with `{placeholder}` interpolation); `en.json` is the reference — a test enforces that every key exists there and that uk/ru have key parity. No user-facing string literals in handlers or keyboards.
