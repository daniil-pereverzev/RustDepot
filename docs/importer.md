# Importer module

The Importer is RustDepot's first optional module: it imports catalog
**materials** from external sources into the existing catalog. The first source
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
- [Cataloging: drafts from unstructured posts](#cataloging-drafts-from-unstructured-posts)
- [AI provider (Mistral)](#ai-provider-mistral)
- [Attachments](#attachments)
- [Progress, deduplication and restarts](#progress-deduplication-and-restarts)
- [Schedules](#schedules)
- [Admin UI](#admin-ui)
- [Configuration reference](#configuration-reference)
- [One-time category cleanup](#one-time-category-cleanup)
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
        │          (one transaction; auto-published when clean)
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
  `services::materials` business rules (validation, search index, audit).
  **Clean imports are published automatically** (`importer.auto_publish`,
  default on, owner toggle in the overview); materials with rejected
  attachments, edited-source re-imports and payload-less drafts always stay
  **unpublished for admin review** — the review queue for potentially
  dangerous materials is preserved.
- Telegram `file_id` values are bot-scoped, so downloaded attachments are
  re-uploaded through the Bot API to the storage chat (the owner's private
  chat by default) before the catalog can send them. Every accepted original
  additionally keeps a **local reserve copy** under
  `DATA_DIR/importer/files` (content-addressed by SHA-256); delivery still
  uses Telegram `file_id` only, never the disk copy.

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
rustdepot import-auth --logout   # revoke the session server-side, then delete the file
```

- Get `TELEGRAM_API_ID`/`TELEGRAM_API_HASH` from <https://my.telegram.org>.
- Use a **dedicated Telegram account** for the importer (recommended).
- The login code and 2FA password are typed into the terminal; the password
  input has echo disabled, is used once, and is **never stored**.
- `--logout` first asks Telegram to revoke the authorization
  (`auth.logOut`, best effort — a network failure only warns), then removes
  the local session file. Stop the bot/module before logging out so no
  running client recreates the session.
- The session file lives at `DATA_DIR/importer/telegram.session`
  (JSON, atomic tmp+rename writes with a unique tmp name per flush, so
  concurrent grammers mutations can never corrupt it; mode 0600 on Unix). It
  is gitignored (`*.session`, `*.session.*`), never logged, and never
  included in release archives. Treat it like a password: it grants full
  access to the account.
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
| `auto` | Template first; AI only when the template result is incomplete. **A complete template result never triggers an AI request** (tested). Invalid AI output falls back to the template result; provider unavailability (network/5xx/429/auth) pauses the run and retries automatically (see [Progress](#progress-deduplication-and-restarts)). |

The template parser supports RU/UK/EN field names with common variants
(`Название`/`Назва`/`Title`, `Категория`/`Категорія`/`Category`,
`Модели`/`Моделі`/`Models`, …), any field order, multiline values, optional
fields, lists separated by commas/semicolons/newlines/bullets, Unicode and
emoji. The field-alias map is editable in the admin panel
(**Field aliases**, JSON, e.g. `{"title": ["Name", "Title"]}`); invalid maps
are rejected with a validation error. Missing values are never invented.

The AI parser acts as a **cataloger**, not a rewriter. It sends **only the
post text** (capped, wrapped as untrusted data with injection warnings and
neutralized closing delimiters), the **attachment file names** (metadata
only, never contents), the **source chat/topic label** and a bounded
**snapshot of the existing catalog** (category names with their parent
family, existing status names) to the provider with a strict JSON Schema;
the answer is validated again in Rust. The model maps the post onto existing
entries, extracts available metadata (title, language, tags, version,
declared status) and proposes missing **model variants** as
`category_proposals` — each with a `parent` family name taken from the
existing catalog (e.g. `"Gemini 4 Neon"` with parent `"Gemini"`). Roles,
personas, prompt instructions, quotes, source labels and arbitrary post lines
are explicitly forbidden as proposal names; unknown affiliation produces an
empty proposal array, never a new root family. The model never invents
characteristics, compatibility claims or test results, and its output never
rewrites the source text. A declared status must come with a
`status_evidence` quote that Rust verifies against the post text (case-
insensitive, whitespace-collapsed) before the status is applied — so
cross-language semantic mapping keeps working (the quote is in the post's
language, the status name in the catalog's) while a status without
verifiable evidence falls back to *Not tested*. Attachment contents are
**never** sent to the model (tested). The source text is treated as
untrusted data throughout; an empty post text never triggers an AI call.

## Cataloging: drafts from unstructured posts

The importer's job is to **catalog** material, not to filter it. Missing
metadata never skips a post — neutral defaults fill every gap at draft
time (all rules below are covered by integration tests):

- **Title**: the parsed/AI title when present; otherwise the first
  non-empty line of the source text, else the first attachment file name,
  else a localized "Untitled" (instance default locale).
- **Description**: template-mode extraction is verbatim field content (for
  unstructured posts the preamble IS the original text); a post with fields
  but no description keeps an **empty** description. AI-mode drafts keep
  the **original post text verbatim** — AI output never rewrites source
  content, so the admin reviews exactly what the source said. Descriptions
  are capped at the catalog limit of 4000 chars (longer texts are cut with
  a `…` marker).
- **Original text as a file**: when a post has text but no TXT/MD
  attachment, the FULL original text (unlike the capped description) is
  re-uploaded as a `.txt` file and attached to the material, so users can
  download the exact prompt. Skipped when a TXT/MD attachment already
  exists or the material's file cap (10) is reached.
- **Status**: an explicitly declared status is matched against existing
  statuses by name; anything absent, unrecognized or lacking verifiable
  evidence falls back to the neutral **"Not tested"** status (found by
  alias across EN/RU/UK, recreated localized only if an instance deleted
  it). Arbitrary source text never mints new statuses — no invented
  verification results.
- **Categories**: an exact existing category is reused case-insensitively.
  A canonical allowlisted root family may be created/recreated; a missing
  variant is created **only** as a conservative numeric/edition variant of a
  recognized AI-model root family that already exists in the catalog
  ("Gemini 4 Neon" and "ChatGPT4" → children of their existing families;
  leading list/Markdown/emoji decorations are stripped first, and versions
  remain siblings under the root). AI parent hints may select an existing
  recognized root but never create one. Arbitrary root families,
  prompt/persona lines and arbitrary parent categories are never created.
  A rejected or unknown mention creates nothing and the material uses
  **"Other"**; the source fallback applies
  only when no category/model was mentioned at all. Allowed creation is
  bounded (10 new categories per group) and commits atomically with the
  draft — a rolled-back group leaves no orphan categories.
- **Empty messages** (no text and no attachments) are the only
  content-based skip, recorded as `empty_content`. Protected `noforwards`
  content is still never redistributed (`protected_content`).
- **Publication**: clean imports are **published automatically** in the same
  transaction (`importer.auto_publish`, default **on**, owner toggle in the
  importer overview). The review queue for potentially dangerous materials
  is preserved: any rejected attachment, an edited-source re-import, or a
  payload-less draft (no file and no description) keeps the material
  unpublished. Publishing requires at least one category and a payload — a
  file **or** a non-empty description — so text-only prompt materials are
  publishable while empty cards are not.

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
  only**; invalid UTF-8 rejected. The **original file is preserved
  unchanged** — it is re-uploaded to the storage chat and attached to the
  material like any other file (the extraction never replaces the original).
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
  imports — but the material then **stays unpublished** for admin review
  even when auto-publish is on.
- **Local reserve copies**: every ACCEPTED original is additionally written
  to `DATA_DIR/importer/files/<sha256>__<sanitized name>` (atomic tmp+rename,
  content-addressed, idempotent on re-import). Telegram remains the only
  delivery mechanism; the disk copy is a reserve/backup only and is never
  served. Rejected files are never written to disk. Attachment bytes
  transit through the server's RAM for inspection and re-upload (nothing is
  executed, no temporary files are created) — the "never downloaded to the
  server" wording in the 0001 migration comment refers to disk storage,
  which remains true apart from this explicit reserve store.

## Progress, deduplication and restarts

- `UNIQUE(source_id, source_message_id)` on `import_items` is the
  idempotency backbone: re-imports never create duplicate materials.
- **Cross-source dedup**: every imported material stores a content
  fingerprint (migration 0007) — SHA-256 over the normalized original text
  plus the SHA-256 of every accepted attachment (no source message ids, no
  file names). Before creating a material the pipeline checks (inside the
  commit transaction) whether one with the same fingerprint already exists
  from ANY source, including the same one: identical content is then merged
  into the existing material instead of creating a duplicate — the item is
  marked `skipped` with reason `duplicate_content` and a link to the
  existing material (visible on the Errors screen, opens its card). Different
  prompts of one model stay independent materials (the text differs).
  Limitation: attachments are downloaded and uploaded before the check, so
  a duplicate can leave one unreferenced storage-chat message (same class
  as the orphan window below).
- Albums (messages sharing a Telegram `grouped_id`) are buffered until
  complete — even across fetch batches and raw-scan boundaries — and
  imported as **one** material with all members' files; other members are
  marked `album_merged`. End-of-history comes from the source's explicit
  `has_more` flag, never from the number of topic-matching messages.
- **Album integrity** (migration 0006 persists `grouped_id` on every item
  row): the admin retry of an album member resets the **whole album**, never
  a single member; retrying a member of an already-imported album is
  refused. The pipeline additionally guards every group: if any album member
  already produced a material, the group is never processed into a second
  one — a lone reprocessed member (partial/legacy reset, or a late member
  arriving after the high-water mark) is marked `album_merged` instead of
  creating a duplicate material from a subset of the album (tested).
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
- Migration 0005 backfills legacy attachment rows (written before
  per-message keys existed) with distinct synthetic negative message ids
  before creating the composite UNIQUE index, so it applies cleanly on a
  populated 0004 database — an item with two attachments previously
  collided on the default key and blocked startup (tested with a real
  populated 0004 database). 0005 was corrected **before** the v0.4.0
  release; a database that already applied the earlier 0005 revision (only
  possible with an empty `import_item_files`, since the old revision failed
  on populated ones) must delete its `0005` row from `_sqlx_migrations`
  before starting the fixed build (sqlx checksum validation).
- The high-water mark advances past everything scanned in a batch,
  including non-matching messages, so a dormant topic's history is not
  re-scanned every run. Safety: the advance happens only when no fetched
  message is still unregistered in the album buffer, and a group that
  fails **before** its rows were registered aborts the whole run (a later
  group's unconditional progress write could otherwise skip it permanently).
- **Protected content is never redistributed**: messages the source marks
  `noforwards` (the chat restricts saving/forwarding) are skipped with the
  recorded reason `protected_content` before any download or upload
  happens — the whole group is skipped, nothing enters the catalog
  (tested). Restrictions are never bypassed.
- On restart, the fetch window resumes at the oldest unprocessed message
  (`pending` or `failed` with attempts left, max 3 attempts), so interrupted
  imports continue without losing progress. Runs left `running` by a crash
  are marked `interrupted` at the next module start; a panicking run task
  is isolated, unregisters itself and marks its run row failed (tested).
  **Startup resume**: at every module start, each enabled source with
  unprocessed items immediately gets a run with trigger `startup` — no
  manual click or schedule wait is needed after a restart (tested).
- **Source edits create a new draft version**: when a re-fetch shows that
  an imported message's content changed, the group is reset and reprocessed
  into a NEW material; the previous material — including manual admin
  edits — is left untouched, and the new version always stays unpublished
  for review (auto-publish never applies to re-imports). Detection happens
  only when the message is re-fetched (a manual **Rescan history**);
  steady-state runs never re-read imported messages. A partial album
  re-fetch is never mistaken for an edit (completeness check). The old
  `source_edited` flag-only behavior was replaced by this versioning
  (owner decision).
- FloodWait is honored in full: the requested wait elapses in cancel-aware
  slices before the retry (an early retry inside the flood window is never
  attempted); access loss and session revocation fail the run with a
  recorded reason. Grammers' built-in `AutoSleep` retry policy is disabled
  (`NoRetries`) so the library never retries invisibly inside a call; instead
  every retry goes through the pipeline's bounded, cancel-aware policy, and a
  shared flood gate on the MTProto client holds back ALL concurrent calls
  (parallel runs, admin UI) until the penalty window elapses — no
  synchronized retry avalanche. Transient network errors are retried with a
  bounded exponential backoff (2s, 4s, 8s, capped) instead of failing the run
  instantly. Topic existence is verified at run start
  (`GetForumTopicsById`), so a deleted topic fails loudly instead of
  importing nothing forever.
- **Temporary AI unavailability is not a content verdict**: missing owner
  consent, a disabled/unconfigured provider, an exhausted daily budget or
  request cap, and provider errors defer the group — its rows stay
  `pending`, the run pauses with a recorded reason (`Cancelled` status) and
  the high-water mark does not advance past it, so the next run retries
  automatically once the cause is fixed (tested). Only content properties
  fail or skip an item terminally: invalid AI output after retries, protected
  content, or a genuinely empty message (no text, no attachments). Missing
  metadata is never a skip reason — neutral defaults fill it (see
  [Cataloging](#cataloging-drafts-from-unstructured-posts)).
- **AI budget accounting is atomic**: a request is reserved with one
  conditional `INSERT ... ON CONFLICT ... DO UPDATE ... WHERE` (request cap
  and estimated cost checked in the same statement), so concurrent runs
  cannot overspend the daily cap; actual token usage is added afterwards and
  the stored cost is recomputed from the accumulated totals (tested with
  concurrent reservers).

## Schedules

Per source, independent: **manual**, **interval** (seconds, min 300, counted
from the previous run's finish), **daily** (HH:MM UTC). The scheduler is one
lightweight task per module instance (15 s tick); due runs launch through
the run controller which enforces one run per source and a global
concurrency bound (2). Due rules: manual sources are never auto-launched; a
scheduled source that has **never finished a run is due immediately** (the
first import must not wait a full interval — adding a source also starts a
run right away from the admin wizard); interval counts from the last
finish; daily fires at HH:MM UTC when no run has finished since that time
today, so a daily run missed while the bot was off fires late on the next
tick after startup instead of being silently skipped. Manual runs work on
any source; scheduled runs only on enabled ones. Stopping the module
cancels the scheduler (abort + awaited termination) and all in-flight runs
(grace period, then abort + awaited termination); a stopping run keeps its
registry entry until its task has fully exited, so a concurrent start can
never overlap with a dying run, and concurrent stops wait for each other
instead of reopening the source (tests). Termination is owned by a
dedicated reaper task holding the run handle: dropping a stop request
mid-wait cannot detach a run task, a force-aborted run is marked `failed`
with the interrupt reason (no stale `running` rows), and a stopped
controller never accepts new runs — the module start builds a fresh one
(tested). Re-enabling starts exactly one new scheduler (tested).

## Admin UI

Owner-only throughout (entry-point action list, handler check, service
`require_owner`, and per-input dialog re-checks). **Modules** → **Importer**:

- overview: state, diagnostics, last error, enable/disable, **Auto-publish**
  toggle (default on; clean imports publish automatically, flagged materials
  always stay drafts);
- **Telegram account**: connection status and account info;
- **Sources**: list, add (chat → topic wizard with search; the first import
  run starts immediately), card with parser mode, schedule, enable/AI-consent
  toggles, **Run import** / **Stop import**, **Check access**, delete (with
  confirmation);
- **Runs**: history with counters and triggers (manual / schedule / startup);
- **Drafts**: imported items opening the existing material card;
- **Errors**: items with notes/errors (`duplicate_content`, rejections, AI
  failures, deferred reasons);
- **Retry**: a ↻ button on failed/skipped items (and on imported items
  whose material was deleted) resets the item to pending with a fresh
  attempt budget; items linked to a live material are never reset —
  delete the material first if a re-import is intended. For album members
  the retry is **album-scoped**: the whole album resets together, and
  retrying a member of an imported album is refused (see album integrity
  above);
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
bytes, AI price assumptions, auto-publish toggle. Secrets stay in the
environment, never in the database. The Pterodactyl egg exposes the three
variables as optional.

## One-time category cleanup

`scripts/cleanup_import_categories.py` removes categories that were already
created erroneously by older importer versions. It is a **standalone Python
3.10+ standard-library script**: the installed bot does not need to be
updated, reinstalled or given a new subcommand. Run it on a machine with
access to the database file, and **stop the bot before `--apply`**.

```bash
# Read-only inventory; no category is selected automatically.
python scripts/cleanup_import_categories.py --db /data/rustdepot.db --list

# Dry-run (the default): review exact ids, links, children and fallbacks.
python scripts/cleanup_import_categories.py --db /data/rustdepot.db \
  --category-id 41 --category-id 42

# Apply only the reviewed explicit ids; creates a timestamped backup first.
python scripts/cleanup_import_categories.py --db /data/rustdepot.db \
  --category-id 41 --category-id 42 --apply
```

For the supplied Pterodactyl egg, the default database path is
`/home/container/data/rustdepot.db` unless `DATA_DIR` is overridden. A running
container console can be used for `--list` and dry-run only when Python 3.10+
is available. Stop the bot before `--apply`; because stopping the server normally
stops its container, run the write operation from a Wings/SSH host shell against
the host data directory reported by `docker inspect`, not from the stopped
panel console. Without host access, use a downloaded copy for review only and
arrange host access for the apply step.

Safety rules:

- Only explicit `--category-id` values are deleted; heuristics never select a
  category. Seeded model families and "Other" are protected. Use `--other-id`
  if several root "Other" aliases exist.
- The destination must be an existing root "Other"/"Другие" category. If it is
  absent, the command aborts instead of leaving materials uncategorized.
- Material links and `import_sources.fallback_category_id` move to "Other".
  Existing destination links win; otherwise a per-link status override is
  preserved only when all non-NULL source overrides agree — conflicting
  verification results become NULL rather than picking a silent winner.
- Materials, media files, tags, download events, audit rows and all importer
  tables (`import_items`, `import_item_files`, `import_runs`, AI usage) are
  never deleted. Their row counts and unrelated links are verified before
  COMMIT; any mismatch rolls back. `search_index` is rebuilt only for
  affected materials.
- Selected parents require `--reparent-children`; their children move under
  "Other" and are never deleted implicitly. A consistent backup is created
  before writing (use `--backup PATH` to choose its location).

The script's tests build the real migration schema and cover dry-run,
protected categories, missing destination, link deduplication, status
conflicts, child reparenting, exact file/history preservation and rollback.

## Limitations

- Telegram `file_id` values are bot-scoped: moving the database to another
  bot requires re-uploading files (pre-existing documented limitation;
  imported files are re-uploaded to the storage chat at import time). The
  local reserve copies under `DATA_DIR/importer/files` survive such moves
  (content-addressed by SHA-256) but are never served directly — re-import
  or manual re-upload is still required. The reserve directory is not
  garbage-collected automatically; deleting a material does not delete its
  reserve copies.
- Source edits after import create a new unpublished draft version on the
  next **Rescan history** (the previous material is never touched);
  detection requires the re-fetch, steady-state runs never re-read imported
  messages, and a partial album re-fetch is never treated as an edit.
- Attachment content changes with identical name/mime/size are not
  detected by the cheap group content hash (per-file SHA-256 is recorded
  at import time); the upload-reuse path relies on the same hash, so such
  a replacement would reuse the previous file reference. The recorded
  size is re-checked against the current `max_file_bytes` on reuse.
- Schedules catch up after downtime: a daily run missed while the bot was
  off fires late on the next tick after startup; a never-run scheduled
  source is due immediately; interval schedules count from the last finish.
- Cross-source dedup checks the content fingerprint inside the commit
  transaction, after attachments were downloaded and uploaded — a duplicate
  can therefore leave one unreferenced message in the storage chat (the
  same documented orphan class as a crash between upload and record commit).
- Forum "General" topic messages carry no explicit topic id; importing the
  whole chat includes them.
- The MTProto client reads only what the dedicated account can access;
  protected content restrictions are never bypassed.
- Draft descriptions are capped at the catalog's 4000-character limit;
  longer source texts are cut with a `…` marker (single Telegram posts are
  at most 4096 chars, so the loss is bounded; album captions joined together
  can exceed it). The full original always remains in the source chat and,
  when no TXT/MD attachment exists, in the attached `.txt` file and the
  local reserve copy.
- Allowed model-variant creation is bounded at 10 per imported group; beyond
  the cap, unresolved mentions use "Other" (the source fallback is used only
  when no mention was made). Unrecognized root families are not auto-created;
  canonical allowlisted roots may be recreated. Families outside
  `MODEL_FAMILY_ALIASES` need an allowlist update before their variants can be
  auto-created; manually created exact categories are still reused.
  The AI catalog snapshot sent to the provider lists at most 100 categories
  (names truncated to 60 chars).
- A draft card whose description approaches the 4000-character catalog limit
  can exceed Telegram's 4096 UTF-16 message limit when opened (title, status
  and footer lines add to it) — a pre-existing catalog-wide constraint that
  applies to hand-created materials too; shorten the description during
  review.

## Verification

Automated (this repo): 300+ unit/integration tests with mock Telegram API
(wiremock), mock MTProto source, mock uploader and mock AI provider —
covering dedup, restart resume, albums across batches and raw-scan
boundaries, sparse topic filters, cancellation, archive attacks, AI
consent/invalid-JSON/no-call guarantees, upload reuse after a mid-group
failure, scheduling, overlap protection, stop/start races, concurrent
stops, panic isolation, owner-only authorization, the admin retry flow,
secret redaction, TXT/MD original preservation, protected-content skips,
album-integrity guards (member retry, partial reset, late members),
atomic AI budget reservation, full FloodWait waits, concurrent session
flushes, populated-database migrations, egg schema conformance, prompt-text
category-creation regressions in both Template and AI modes, recognized-model
hierarchy preservation, and the full existing suite with
`--no-default-features`. The standalone cleanup script has separate Python
tests against the real migration schema. All five CI feature combinations
compile and test clean; `cargo deny` passes.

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
