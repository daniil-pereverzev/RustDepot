<p align="center">
  <img src="docs/assets/rustdepot.png" width="100%" alt="RustDepot — a tiny crab running a Telegram file depot">
</p>

<p align="center">
  <strong>Drop files into Telegram. Give your community a searchable catalog.</strong><br>
  Host the bot yourself and manage the whole collection from the same chat.
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> ·
  <a href="#pterodactyl">Pterodactyl</a> ·
  <a href="docs/admin-guide.md">Admin guide</a> ·
  <a href="docs/assets/banners">Banners</a> ·
  <a href="https://github.com/daniil-pereverzev/RustDepot/releases">Releases</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Rust-1.94%2B-fc8d16?style=flat-square&amp;logo=rust" alt="Rust 1.94+">
  <img src="https://img.shields.io/badge/Telegram-Bot_API-338abd?style=flat-square&amp;logo=telegram" alt="Telegram Bot API">
  <img src="https://img.shields.io/badge/SQLite-WAL-52669b?style=flat-square&amp;logo=sqlite" alt="SQLite WAL">
  <a href="LICENSE"><img src="https://img.shields.io/badge/License-MIT-c66a37?style=flat-square" alt="MIT license"></a>
</p>

## ✨ Inside the depot

**Publish once, file it in several places.** Say you have a prompt pack for Claude and Gemini. Upload the files once, list the pack under both models, and mark it *Tested* for Claude and *Untested* for Gemini. Update either status from `/admin`.

| For your community · `/start` | For your team · `/admin` |
| --- | --- |
| Browse categories or search by tag, title and version | Attach several files, preview the card and publish |
| Check compatibility before requesting a file | Replace files and change verification labels |
| Find new releases in **Latest** | Customize the banner and [button icons](docs/custom-emoji.md) |
| Switch between English, Українська and Русский | Resume an unfinished upload after a restart |

Telegram delivers the files. SQLite keeps the catalog, settings and file references on your server. The bot uses outbound HTTPS only. You can run it without a domain or an open inbound port.

On startup, RustDepot uses **IconsEmoji_JABA** from the emoji registry or fetches it from Telegram if needed. Known categories receive matching logos, and interface controls use the same pack. Manual icons and explicit clears take priority. If the pack is unavailable, the bot uses Unicode fallbacks. Admins can also import it through the emoji registry.

## Rich menu, branding, and languages

The main menu supports Telegram Rich Messages: an embedded PromptDepot banner, localized greeting, two-column category buttons with custom emoji, built-in rich button rows, and centered sponsor and developer credits with clickable names. Navigation edits the same rich message, including banner changes. Standard category artwork is embedded in the executable, so prebuilt binaries do not need an `assets` directory.

Greetings and footers are configured independently for **English, Українська, and Русский** in `/admin` → **Settings** → **Localization**, with preview, enable/disable, and confirmed restore-default actions. Settings also control the main-menu title (hidden by default), Rich Messages and standard banners. The rich footer uses centered text with clickable credits. Classic Telegram messages display both linked lines with standard left alignment. Unsupported clients or rejected rich requests use the established classic interface automatically.

Rich blocks require **Telegram Bot API 10.2+** and rich buttons **10.3+**. Mock HTTP tests verify request serialization and fallback, but actual client rendering still requires a manual check with a real bot token and a supporting Telegram client; no live-client compatibility is claimed here.

## Optional modules: Importer

RustDepot has an optional module subsystem (`/admin` → **Modules**, owner-only). The first module, **Importer**, imports catalog materials from external sources — currently Telegram channels/forums read through a dedicated MTProto user account — using a deterministic template parser or an optional Mistral AI parser that acts as a cataloger (it maps posts onto the existing catalog and proposes missing entries, never rewriting source text). Unstructured posts are cataloged with neutral defaults — a raw prompt without any formatting is a full material, recognized model families and conservative variants reuse the existing hierarchy, unknown statuses become *Not tested*, and unknown or prompt-text category mentions land in *Other* without creating categories. Clean imports are published automatically by default (`importer.auto_publish`, owner toggle); materials with rejected attachments, edited-source re-imports and payload-less drafts stay unpublished for admin review. Identical content imported from any source is merged into the existing material, a source edit creates a new draft version without touching the previous material, and each imported original additionally keeps a local reserve copy under `DATA_DIR/importer/files`. Deduplication, restart resume, per-source schedules, safe ZIP/TXT/MD handling and SHA-256 tracking are built in.

The Importer is **disabled by default** and costs nothing while disabled (no tasks, no clients). It needs no new mandatory environment variables; `TELEGRAM_API_ID`, `TELEGRAM_API_HASH` and `MISTRAL_API_KEY` are optional. Telegram account authorization happens only in the terminal (`rustdepot import-auth`), never in bot chat.

See the [Importer guide](docs/importer.md) and [module development guide](docs/modules.md). Minimal builds without any module: `cargo build --no-default-features`.

## Quick start

Create a bot with [@BotFather](https://t.me/BotFather) using `/newbot`. Have your own numeric Telegram user ID handy for `OWNER_ID`.

With **Rust 1.94+** installed, clone the repository.

```sh
git clone https://github.com/daniil-pereverzev/RustDepot.git
cd RustDepot
```

Copy `.env.example` to `.env` with `Copy-Item .env.example .env` in PowerShell or `cp .env.example .env` in Bash.

Open `.env` and set these two values. Keep the file private.

```dotenv
BOT_TOKEN=your_botfather_token
OWNER_ID=your_numeric_telegram_id
```

```sh
cargo run --release --locked
```

Open your bot in Telegram. Send **`/start`** to see the catalog, then **`/admin`** to publish your first file. The bot creates its database in `./data` on first launch.

## Pterodactyl

[**View the Egg**](deploy/pterodactyl/egg.json) · [Installation guide](deploy/pterodactyl/README.md) · [Linux builds](https://github.com/daniil-pereverzev/RustDepot/releases)

Import the Egg, create a server and set `BOT_TOKEN` and `OWNER_ID`. The installer fetches the prebuilt binary for **x86-64** or **ARM64**. Use the included `ghcr.io/pterodactyl/yolks:debian` image (GLIBC >= 2.28); Alpine/musl images are not compatible.

With `AUTO_UPDATE=1` and `APP_VERSION=latest`, the startup script checks for updates **when you restart the server**. Set `APP_VERSION` to a release tag to pin a version.

> [!NOTE]
> The Pterodactyl Egg has been verified on a live **x86_64** server with **RustDepot v0.3.7** and `ghcr.io/pterodactyl/yolks:debian` (installation and startup, GLIBC 2.28 compatibility, SQLite initialization, Telegram long polling, clean `SIGTERM` shutdown and restart). Automated release CI checks GLIBC `<= 2.28` and smoke-tests both `x86_64` and `ARM64` binaries in the same Yolks image; live **ARM64** panel deployment remains unverified. See [real-world deployment](deploy/pterodactyl/README.md#real-world-deployment) and [verification status](deploy/pterodactyl/README.md#verification-status) for details.

### Real-world deployment

Observed on a live **RustDepot v0.3.7** instance (`x86_64`, Pterodactyl 1.x / Docker, `ghcr.io/pterodactyl/yolks:debian`, host CPU: AMD Ryzen 9 7950X):

- **Idle RAM:** ~4.13 MiB · **Idle CPU:** 0.00% (observed) · **Disk:** ~29.12 MiB · **Status:** successfully tested

These are point-in-time measurements from a running server, not a synthetic benchmark or guaranteed system requirements. The Ryzen 9 7950X is only the test host CPU, not a requirement.

<details>
<summary><strong>Configuration and backups</strong></summary>

| Variable | Default | Purpose |
| --- | --- | --- |
| `DATA_DIR` | `./data` | Persistent directory for `rustdepot.db` |
| `DEFAULT_LOCALE` | `en` | Initial language · `en`, `uk` or `ru` |
| `RUST_LOG` | `info` | Log verbosity |
| `TELEGRAM_API_ID` | — | Optional: MTProto app id for the Importer |
| `TELEGRAM_API_HASH` | — | Optional: MTProto app hash (secret) |
| `MISTRAL_API_KEY` | — | Optional: Mistral key for the Importer's AI parser |

Use the [backup guide](docs/backups.md) to copy a running database safely. Telegram file references belong to the bot that received them. Restoring the catalog under a different bot won't transfer its files.

</details>

<p align="center">
  <img src="docs/assets/dispatch.svg" width="440" alt="">
</p>

<p align="center">
  <a href="https://t.me/Zil6n"><img src="docs/assets/pereverzev.svg" width="198" alt="Made by pereverzev"></a>
</p>

<p align="center">
  <a href="https://github.com/daniil-pereverzev"><img src="https://img.shields.io/badge/GitHub-pereverzev-009393?style=flat-square&amp;logo=github&amp;logoColor=white" alt="GitHub · pereverzev"></a>
  <a href="https://t.me/Zil6n"><img src="https://img.shields.io/badge/Telegram-@Zil6n-238ac1?style=flat-square&amp;logo=telegram&amp;logoColor=white" alt="Telegram · @Zil6n"></a>
</p>

<p align="center">
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/importer.md">Importer</a> ·
  <a href="docs/modules.md">Modules</a> ·
  <a href="CONTRIBUTING.md">Contributing</a> ·
  <a href="SECURITY.md">Security</a>
  <br>
  <sub>Copyright © 2026 pereverzev · <a href="LICENSE">MIT License</a></sub>
</p>
