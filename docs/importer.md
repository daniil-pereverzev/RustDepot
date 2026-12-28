# Importer module

The Importer is RustDepot's first optional module: it imports catalog
**drafts** from external sources into the existing catalog. The first source
type is **Telegram**, read through a dedicated MTProto user account
(grammers), because the Bot API cannot see channel history or forum topics.

Everything in this document describes implemented behavior. Live Telegram
login, real Mistral API calls and real Pterodactyl deployment are **manual
checks** — see [Verification](#verification) at the end.

## Contents

- [How it works](#how-it-works)
- [Enablement and cost while disabled](#enablement-and-cost-while-disabled)
- [Connecting a Telegram account](#connecting-a-telegram-account)
- [Configuring sources](#configuring-sources)
- [Parsers](#parsers)
- [AI provider (Mistral)](#ai-provider-mistral)
- [Attachments](#attachments)
- [Progress, deduplication and restarts](#progress-deduplication-and-restarts)
- [Schedules](#schedules)
- [Admin UI](#admin-ui)
- [Configuration reference](#configuration-reference)
- [Limitations](#limitations)
- [Verification](#verification)

## How it works

```
Telegram (MTProto user client)          Bot API (Telers)
        │                                    ▲
        ▼                                    │ re-upload
   ImportSource  ──▶  Pipeline  ──▶  AttachmentUploader ──┘
   (sources/)        (pipeline.rs)       (uploader.rs)
        │                  │
        │                  ├── TemplateParser (deterministic, local)
        │                  ├── AiParser ──▶ AiProvider (Mistral HTTP)
        │                  │      (parsers/, providers/)
        │                  ▼
        │          services::materials::create_in_tx
        │          (unpublished draft, one transaction)
        ▼
   SQLite: import_sources / import_items / import_item_files /
           import_runs / import_ai_usage   (migration 0004)
```

- The **main bot keeps using Telers/Bot API exclusively**. The MTProto client
  exists only to read history and forum topics the bot cannot see, and only
  for sources the owner explicitly configured.
- Both parsers produce the same `ParsedMeta` and share one pipeline; nothing
  after parsing is parser-specific.
- Imported materials are created through the existing
  `services::materials` business rules (validation, search index, audit) and
  always stay **unpublished drafts** for admin review.
- Telegram `file_id` values are bot-scoped, so downloaded attachments are
  re-uploaded through the Bot API to the storage chat (the owner's private
  chat by default) before the catalog can send them.

## Enablement and cost while disabled

The module is **disabled by default** (persisted flag
`module.importer.enabled` absent = disabled). While disabled:

- no background tasks, no network clients, no scheduled runs;
- `ModuleManager::start_all` skips it entirely — a test asserts the Tokio
  alive-task count does not change;
- the admin panel shows it under **Modules** with state `disabled`.

Cargo features (default = all three):

| Feature | Adds | Purpose |
| --- | --- | --- |
| `importer` | `sha2`, `zip`, `tokio-util` | module core, template parser, pipeline, attachments |
| `importer-ai` | `reqwest` (rustls) | Mistral HTTP provider |
| `importer-telegram` | `grammers-client`, `grammers-session`, `rpassword` | MTProto source + `import-auth` CLI |

A minimal build (`--no-default-features`) compiles and tests without any
 importer code; CI runs a feature matrix over all combinations.

### Measured cost (dev machine, Windows MSVC, debug profile)

- **Binary size** (plain `cargo build`): default features 46,078,464 bytes
  (43.9 MiB) vs `--no-default-features` 38,426,112 bytes (36.6 MiB) — the
  minimal build is ~7.3 MiB (~17%) smaller. Debug sizes include debuginfo;
  release sizes follow the same trend but are not measured here.
- **Startup time** (full `AppState` construction incl. fresh DB, migrations
  and seed, plus `start_all`; average of 5 runs): module disabled ≈ 52.3 ms,
  module enabled without Telegram credentials ≈ 53.4 ms — a ~1 ms delta,
  within noise; database setup dominates both.
- **Background tasks**: disabled module spawns **zero** tasks (asserted via
  Tokio alive-task metrics in `tests/importer_pipeline.rs`); enabled module
  runs exactly one sleeping scheduler task plus one task per active import
  run (bounded by the concurrency limit of 2).
- **Memory while disabled**: only the small module struct (pool handle,
  config `Arc`, two mutexes, an empty runtime slot) — no clients, no
  buffers, no session data. Idle RAM of the whole bot is dominated by the
  pre-existing catalog bot (see README real-world measurements).

## Connecting a Telegram account

Authorization happens **only in the terminal**, never in bot chat:

```sh
# on the server, with TELEGRAM_API_ID / TELEGRAM_API_HASH set:
rustdepot import-auth            # phone → code → (2FA password if enabled)
rustdepot import-auth --logout   # delete the session file
```

- Get `TELEGRAM_API_ID`/`TELEGRAM_API_HASH` from <https://my.telegram.org>.
- Use a **dedicated Telegram account** for the importer (recommended).
- The login code and 2FA password are typed into the terminal; the password
  input has echo disabled, is used once, and is **never stored**.
- The session file lives at `DATA_DIR/importer/telegram.session`
  (JSON, atomic tmp+rename writes, mode 0600 on Unix). It is gitignored
  (`*.session`, `*.session.*`), never logged, and never included in release
  archives. Treat it like a password: it grants full access to the account.
- If Telegram revokes the session, the module reports `failed` with a clear
  error; run `import-auth` again and re-enable the module.
- Empty or absent optional env vars mean "not configured" and never prevent
  startup (panels often export unfilled variables as empty strings).

## Configuring sources

Admin panel → **Modules** → **Importer** → **Sources** → **Add source**:

1. The chat picker lists the dialogs of the connected account (title,
   forum/channel marker, public @username link). Search by title/username is
   available; pagination is automatic. Telegram IDs are resolved
   automatically — no manual ID entry.
2. Pick a chat. For forums, pick a topic or "Whole chat".
3. Access is verified before the source is stored.

Each source has independent settings: parser mode, schedule, enabled flag,
AI consent (`allow_ai`), and an optional fallback category. **Check access**
re-verifies readability at any time; loss of membership or restricted
(protected) content surfaces as an error — restrictions are never bypassed.

## Parsers

| Mode | Behavior |
| --- | --- |
| `template` | Deterministic local parser only. No network, no keys. |
| `ai` | AI parser only; requires owner consent per source + instance AI enablement + configured provider + daily budget. |
| `auto` | Template first; AI only when the template result is incomplete. **A complete template result never triggers an AI request** (tested). If AI is unavailable or fails, the template result still stands. |

The template parser supports RU/UK/EN field names with common variants
(`Название`/`Назва`/`Title`, `Категория`/`Категорія`/`Category`,
`Модели`/`Моделі`/`Models`, …), any field order, multiline values, optional
fields, lists separated by commas/semicolons/newlines/bullets, Unicode and
emoji. The field-alias map is editable in the admin panel
(**Field aliases**, JSON, e.g. `{"title": ["Name", "Title"]}`); invalid maps
are rejected with a validation error. Missing values are never invented.

The AI parser sends **only the post text** (capped, wrapped as untrusted
data with injection warnings) to the provider with a strict JSON Schema
structuring the response; the answer is validated again in Rust. Attachment
contents are **never** sent to the model (tested). The source text is
treated as untrusted data throughout.

## AI provider (Mistral)

- Provider trait `AiProvider` (`providers/mod.rs`); Mistral is the first
  implementation (`providers/mistral.rs`). New providers plug in without
  touching the pipeline.
- Strict structured outputs (JSON Schema), 30 s timeout, bounded
  cancel-aware retries for 429/5xx/network with capped `Retry-After`.
- Cost controls: instance-wide enable switch, daily request cap, daily
  budget (estimated cents from configurable per-million-token prices),
  per-source `allow_ai` consent. Usage is accounted per UTC day in
  `import_ai_usage` and shown in the admin panel.
- The API key comes only from `MISTRAL_API_KEY`; `Debug` output is redacted
  and keys never appear in logs or errors.

## Attachments

- TXT/MD: text extracted in memory (capped) for the **template parser
  only**; invalid UTF-8 rejected.
- ZIP: inspected **without extraction** — Zip Slip paths, backslash/drive
  paths, symlinks and special entries, nested ZIPs, entry-count/size and
  compression-ratio bombs are rejected with a machine-readable reason.
- Everything is processed in memory with hard caps; **no temporary files are
  ever created** (nothing to clean up). Originals are never modified,
  content is never executed.
- Every processed file gets a SHA-256 and a safety verdict persisted in
  `import_item_files` (including rejected files, so the admin can see why
  something was skipped). At most 10 files per material (catalog limit).
- Rejected files are excluded from the draft; the rest of the post still
  imports.

## Progress, deduplication and restarts

- `UNIQUE(source_id, source_message_id)` on `import_items` is the
  idempotency backbone: re-imports never create duplicate materials.
- Albums (messages sharing a Telegram `grouped_id`) are buffered until
  complete — even across fetch batches and raw-scan boundaries — and
  imported as **one** material with all members' files; other members are
  marked `album_merged`. End-of-history comes from the source's explicit
  `has_more` flag, never from the number of topic-matching messages.
- Each group commits atomically: draft + item rows + high-water mark in one
  transaction. A crash before the commit repeats the group; a crash after it
  never repeats completed work.
- Attachment file records (SHA-256, safety verdict, uploaded bot
  `file_id`) are persisted **eagerly**, each in its own transaction, keyed
  by (item, source message, attachment index). A retry after a crash
  reuses already-uploaded references instead of uploading duplicates into
  the storage chat (tested). The remaining orphan window is the single
  upload HTTP call itself: a crash after Telegram accepted the upload but
  before the record commit can leave one unreferenced storage message.
- The high-water mark advances past everything scanned in a batch,
  including non-matching messages, so a dormant topic's history is not
  re-scanned every run. Safety: the advance happens only when no fetched
  message is still unregistered in the album buffer, and a group that
  fails **before** its rows were registered aborts the whole run (a later
  group's unconditional progress write could otherwise skip it permanently).
- On restart, the fetch window resumes at the oldest unprocessed message
  (`pending` or `failed` with attempts left, max 3 attempts), so interrupted
  imports continue without losing progress. Runs left `running` by a crash
  are marked `interrupted` at the next module start; a panicking run task
  is isolated, unregisters itself and marks its run row failed (tested).
- **Source edits never overwrite the catalog**: an imported item whose
  source content changed is flagged `source_edited` and the material —
  including manual admin edits — is left untouched (tested). The content
  hash covers every album member's text, not only the caption's.
- FloodWait is honored with bounded, cancel-aware backoff; access loss and
  session revocation fail the run with a recorded reason. Topic existence
  is verified at run start (`GetForumTopicsById`), so a deleted topic fails
  loudly instead of importing nothing forever.

## Schedules

Per source, independent: **manual**, **interval** (seconds, min 300, counted
from the previous run's finish), **daily** (HH:MM UTC). The scheduler is one
lightweight task per module instance (15 s tick); due runs launch through
the run controller which enforces one run per source and a global
concurrency bound (2). Manual runs work on any source; scheduled runs only
on enabled ones. Stopping the module cancels the scheduler (abort + awaited
termination) and all in-flight runs (grace period, then abort + awaited
termination); a stopping run keeps its registry entry until its task has
fully exited, so a concurrent start can never overlap with a dying run, and
concurrent stops wait for each other instead of reopening the source
(tested). Re-enabling starts exactly one new scheduler (tested).

## Admin UI

Owner-only throughout (entry-point action list, handler check, service
`require_owner`, and per-input dialog re-checks). **Modules** → **Importer**:

- overview: state, diagnostics, last error, enable/disable;
- **Telegram account**: connection status and account info;
- **Sources**: list, add (chat → topic wizard with search), card with parser
  mode, schedule, enable/AI-consent toggles, **Run import** / **Stop
  import**, **Check access**, delete (with confirmation);
- **Runs**: history with counters and triggers;
- **Drafts**: imported items opening the existing material card;
- **Errors**: items with notes/errors (`source_edited`, rejections, AI
  failures);
- **Retry**: a ↻ button on failed/skipped items (and on imported items
  whose material was deleted) resets the item to pending with a fresh
  attempt budget; items linked to a live material are never reset —
  delete the material first if a re-import is intended;
- **AI provider**: enable, model, budget, request cap, today's usage;
- **Field aliases**: view/edit/reset the template alias map;
- **Statistics**: source/run/item counters and AI usage.

## Configuration reference

| Variable | Required | Purpose |
| --- | --- | --- |
| `TELEGRAM_API_ID` | no | my.telegram.org app id for the MTProto client |
| `TELEGRAM_API_HASH` | no | my.telegram.org app hash (secret) |
| `MISTRAL_API_KEY` | no | Mistral API key for the AI parser (secret) |

Runtime settings (admin panel, stored in SQLite): AI enable/model/daily
budget/daily request cap, template alias map, storage chat id, max file
bytes, AI price assumptions. Secrets stay in the environment, never in the
database. The Pterodactyl egg exposes the three variables as optional.

## Limitations

- Telegram `file_id` values are bot-scoped: moving the database to another
  bot requires re-uploading files (pre-existing documented limitation;
  imported files are re-uploaded to the storage chat at import time).
- Source edits after import are flagged, not auto-applied (by design, to
  protect manual edits).
- Attachment content changes with identical name/mime/size are not
  detected by the cheap group content hash (per-file SHA-256 is recorded
  at import time); the upload-reuse path relies on the same hash, so such
  a replacement would reuse the previous file reference. The recorded
  size is re-checked against the current `max_file_bytes` on reuse.
- Daily schedules missed while the bot was off are skipped (next occurrence
  is scheduled); interval schedules catch up once after a restart.
- Forum "General" topic messages carry no explicit topic id; importing the
  whole chat includes them.
- The MTProto client reads only what the dedicated account can access;
  protected content restrictions are never bypassed.

## Verification

Automated (this repo): 250+ unit/integration tests with mock Telegram API
(wiremock), mock MTProto source, mock uploader and mock AI provider —
covering dedup, restart resume, albums across batches and raw-scan
boundaries, sparse topic filters, cancellation, archive attacks, AI
consent/invalid-JSON/no-call guarantees, upload reuse after a mid-group
failure, scheduling, overlap protection, stop/start races, concurrent
stops, panic isolation, owner-only authorization, the admin retry flow,
secret redaction, and the full existing suite with
`--no-default-features`. All five CI feature combinations compile and
test clean; `cargo deny` passes.

**Manual checks still required** (not claimed as done):

1. Real `import-auth` login with a dedicated account, incl. 2FA, session
   persistence across restarts, and revocation handling.
2. Real source import from a live channel/forum (history + new posts,
   FloodWait behavior, avatars, topic list).
3. Real Mistral API structured outputs, token usage and cost accuracy.
4. Real client rendering of the admin screens (Rich Messages, custom emoji).
5. Pterodactyl installation/auto-update with the updated egg (optional env
   vars) on a live server; GLIBC 2.28 release binaries are smoke-tested in
   CI, live ARM64 panel deployment remains unverified.
