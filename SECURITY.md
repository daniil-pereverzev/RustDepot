# Security Policy

## Supported versions

No releases have been published yet — releases appear only after the owner pushes a `v*` tag. Until the first release exists, the current state of the `main` branch is the only supported version. Once releases exist, only the latest published release is supported; older releases and arbitrary commits are not.

## Reporting a vulnerability

Report vulnerabilities **privately to the repository owner** (via the contact channel listed on the owner's GitHub profile). 

- **Do not open public issues** for security reports.
- **Never post secrets** — bot tokens, database files, `.env` contents, or user data — in issues, pull requests, discussions, or chat.
- Include a description of the issue, its potential impact, reproduction steps, and the affected version or commit.

## Security design summary

- **Roles and authorization.** Three roles: owner (from the `OWNER_ID` environment variable, authoritative at every startup), administrator, and user. Authorization is checked **from the database at every protected interaction**, not only when opening `/admin`: the single callback entry point re-checks the role per `a_*` action, and free-input dialog messages re-check the role against the persisted dialog state on every input (a demoted admin's open dialog is denied and cleared). The default is deny. Denied attempts are written to the audit log. The owner cannot be demoted through the panel, administrators cannot grant owner rights, and ownership changes only via `OWNER_ID`.
- **Callback validation.** Callback payloads are untrusted input. A single strict codec (`rd.<action>.<args>`) enforces a 64-byte total limit, at most 3 arguments, and arguments limited to `[A-Za-z0-9_-]`; malformed or foreign payloads are rejected, never trusted. Dialog-scoped actions verify that the dialog belongs to the acting admin.
- **Rate limiting.** A per-user fixed-window limiter (40 actions / 15 s, in-memory) is applied at the callback entry point, and Telegram `RetryAfter` responses are respected with one bounded retry.
- **SQL parameterization.** All SQL is parameterized (sqlx runtime-checked queries); no string-built SQL with user input. `LIKE` wildcards in search queries are escaped so input is matched literally.
- **HTML escaping.** All dynamic user content in Telegram HTML messages is escaped (`&`, `<`, `>`) in one place (`bot/rendering.rs`).
- **Audit logging.** Admin actions are recorded (who, action, target, time, result) without secrets or file contents.
- **Secret handling.** `BOT_TOKEN` is never logged and never included in error messages. `.gitignore` excludes `.env`, `data/`, and `*.db*`. No tokens, real databases, or private materials may be committed.
- **Visibility re-checks.** Hidden or unpublished materials are re-checked for visibility at every access, including stale buttons.
- **File handling.** Only Telegram `file_id` / `file_unique_id` values are stored; file content is never downloaded to the server disk.

## Known limitations

- **`file_id` binding.** Telegram `file_id`s are bound to the bot instance that received them; copying the SQLite database to a different bot does not transfer files.
- **Panel environment variables.** Environment variables set through a hosting panel (including `BOT_TOKEN`) are visible to users who can inspect the server environment. Restrict panel and host access accordingly.
- **Send-based download counter.** The download counter counts files successfully *sent* by the bot, not confirmed client-side downloads.
- **In-memory rate limiter.** The rate limiter resets on restart.
- **Pinned beta framework.** The Telegram framework `telers` is pinned to `=1.0.0-beta.13` (a beta); `Cargo.lock` is committed for reproducibility.

## Audit status

An independent read-only audit (a separate reviewer agent that did not author the code) was performed during development; its findings were fixed and re-verified (authorization re-check on dialog input, callback answers on all paths, page-number overflow clamping, rate-limit coverage, egg format corrections verified against panel/wings source). This is not a substitute for an external professional security review before handling sensitive data. The automated test suite covers authorization and input-validation paths (including denied admin actions and a demoted-admin dialog regression test), but tests are not a substitute for an independent audit.
