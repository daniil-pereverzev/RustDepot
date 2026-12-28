# Modules: adding a new optional module

RustDepot's optional features live behind a uniform lifecycle contract
(`src/modules/mod.rs`). Modules are compiled in statically — no dynamic
library loading, no microservices, no DI framework. This guide describes how
to add one, using the Importer as the reference implementation.

## Contract

Every module implements `Module` (`src/modules/mod.rs`):

- `descriptor()` — stable id, localization keys for name/description, and
  whether managing it is owner-only.
- `state()` — one of `Disabled / Starting / Idle / Running / Stopping /
  Failed`. `Running` may be derived (the Importer reports `Running` while
  any import run is active).
- `start(ctx)` — idempotent: calling it while active must be a no-op, never
  a source of duplicate tasks or clients. On failure, leave the state
  `Failed` with a human-readable `last_error` and return `Err`.
- `stop()` — release **everything** the module owns: background tasks,
  network clients, scheduled runs, in-flight work (via cancellation).
  Settings and progress persist in SQLite and survive restarts.
- `last_error()` / `diagnostics()` — cheap, lock-safe status for the admin
  panel. **Never call back into methods that take the same lock** (the
  Importer once self-deadlocked here; keep diagnostics self-contained).
- `into_any()` — downcast support for typed access.

The `ModuleManager` (`src/modules/manager.rs`) serializes lifecycle
operations per module, persists the desired state in the `settings` table
(`module.<id>.enabled`, absent = disabled), isolates panics/errors so one
module can never take the bot down, and calls `start_all`/`stop_all` from
`bot::run`.

## Wiring checklist

1. **Cargo feature** in `Cargo.toml` (e.g. `mymodule = ["dep:some-crate"]`),
   optional dependencies only. Default features may include it; the minimal
   build (`--no-default-features`) must compile and test without it.
2. **Implementation** under `src/modules/mymodule/` (see the Importer's
   layout: `mod.rs` lifecycle, plus responsibility-split files).
3. **Registration** in `src/modules/registry.rs` behind
   `#[cfg(feature = "mymodule")]`.
4. **Domain/models** in `src/domain/` (pure data), **SQL** in
   `src/database/repositories/` (new migration in `migrations/` — never edit
   a released migration), **business rules** in `src/services/`.
5. **Admin UI**: a handler submodule under `src/bot/handlers/admin/`
   (delegated from `admin.rs::handle_action`), keyboards in
   `src/bot/keyboards/` (all buttons through `Kb` and the shared callback
   codec `rd.<action>.<args>`, ≤ 64 bytes, ≤ 3 args), texts from locale keys
   in all three `locales/*.json` files (identical key sets are tested).
6. **Authorization**: add owner-only actions to `OWNER_ACTIONS` in
   `src/bot/handlers/mod.rs`, re-check the role in the handler, in the
   service layer, and in `dialogs.rs::authorize_dialog` for any free-input
   dialog state.
7. **Tests**: unit tests next to pure logic; integration tests in `tests/`
   with temp databases and mock Telegram (wiremock) / mock external
   clients. Gate test files with `#![cfg(feature = "mymodule")]`.
8. **CI**: add the feature to the matrix in `.github/workflows/ci.yml`.
9. **Docs**: update `README.md`, `docs/architecture.md`, `AGENTS.md` and
   add a guide like `docs/importer.md`.

## Rules that keep the monolith coherent

- Modules orchestrate; they never duplicate catalog business logic or SQL.
  Reuse `services::*` (the Importer creates drafts through
  `services::materials::create_in_tx`, transaction-composable).
- A module may depend on `services`, `database`, `domain`, `config` and
  external client crates — never on `bot::handlers`.
- Secrets come from the environment, are redacted in `Debug`, and never
  appear in logs, errors, the database or callbacks.
- Disabling a module must leave zero background tasks (there is a test
  asserting the Tokio alive-task count does not move for a disabled module).
- Callback payloads are untrusted: strict parse, bounds-checked ids,
  ownership checks for dialog-scoped actions.
