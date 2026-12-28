# RustDepot deployment

RustDepot is a self-hosted Telegram file catalog bot written in Rust. It uses Telegram **long polling**, so it needs outbound HTTPS access only: no inbound application port, domain, or HTTPS server is required.

The release binary is glibc-linked (`GLIBC >= 2.28`, built via `cargo-zigbuild` targeting `${TARGET}.2.28` so it runs on Debian 10+ including `ghcr.io/pterodactyl/yolks:debian`, Debian 12+, Ubuntu 22.04+, and newer). TLS is provided by rustls/aws-lc-rs and SQLite is bundled into the binary. Release CI checks the maximum required GLIBC symbol version (`<= 2.28`) and smoke-tests both architectures inside `ghcr.io/pterodactyl/yolks:debian`. **Alpine/musl images are not compatible.** The egg offers the official Debian Yolks runtime image, which includes Bash for the one-line startup command and glibc for the release binary.

## References consulted and licenses

These sources were used for format and lifecycle research. No third-party script is copied wholesale. Generic patterns from the MIT-licensed egg collection are independently implemented here with credit to their authors.

| Reference | URL | License and use |
| --- | --- | --- |
| Pterodactyl installation-script documentation | https://docs.pterodactyl.io/v2/guides/egg-creation/egg-install-script and https://docs.pterodactyl.io/v1/guides/egg-creation/egg-install-script | Technical reference only. The `pterodactyl/documentation` repository is marked private in `package.json`, and no explicit root license file was present when consulted; no documentation text is copied. Repository: https://github.com/pterodactyl/documentation |
| Pterodactyl startup/configuration and variable documentation | https://docs.pterodactyl.io/v1/guides/egg-creation/egg-config-parser and https://docs.pterodactyl.io/v1/guides/egg-creation/egg-variables | Same documentation license status as above; technical reference only. |
| Panel egg export example | https://github.com/pterodactyl/panel/blob/1.0-develop/database/Seeders/eggs/minecraft/egg-paper.json | Panel code is MIT-licensed; see https://github.com/pterodactyl/panel/blob/1.0-develop/LICENSE.md. Used as a reference for the Pterodactyl egg export structure. |
| Wings stop/signal implementation | https://github.com/pterodactyl/wings/blob/develop/environment/docker/power.go | Wings is MIT-licensed; see https://github.com/pterodactyl/wings/blob/develop/LICENSE. Used to research SIGTERM handling. |
| `parkervcp/eggs` collection (redirects to `pelican-eggs/eggs`) | https://github.com/parkervcp/eggs and https://github.com/parkervcp/eggs/blob/master/LICENSE | MIT, copyright Michael Parker and contributors. |
| Generic Rust egg | https://github.com/parkervcp/eggs/blob/master/generic/rust/egg-rust-generic.json | MIT collection license above. Its Cargo compilation pattern was reviewed and intentionally not used. |
| Generic Go and Python eggs | https://github.com/parkervcp/eggs/blob/master/generic/golang/egg-golang-generic.json and https://github.com/parkervcp/eggs/blob/master/generic/python/egg-python-generic.json | MIT collection license above. Reviewed for prebuilt-binary startup, inline Bash, variables, and Debian Yolks usage. |
| PicoClaw Telegram egg | https://github.com/fikmds/PicoClaw-Egg-Pterodactyl | MIT; see the repository's `LICENSE`. Reviewed for Telegram-specific startup and installer patterns; no wholesale code copied. |
| SandyGram/AyuGram deployment example | https://github.com/StrangerSparky/SandyGram and https://github.com/StrangerSparky/SandyGram/tree/master/deploy/pterodactyl | The repository license is GPLv3 with the Telegram Desktop OpenSSL exception; see its `LICENSE`. Consulted only; no code copied. |
| Yolks images | https://github.com/parkervcp/yolks, https://github.com/parkervcp/yolks/blob/master/oses/debian/Dockerfile, and https://github.com/parkervcp/yolks/blob/master/oses/ubuntu/Dockerfile | MIT; see https://github.com/parkervcp/yolks/blob/master/LICENSE.md. Dockerfiles are also labeled `org.opencontainers.image.licenses=MIT`. |
| Debian `bookworm-slim` package reference | https://github.com/docker-library/repo-info/blob/master/repos/debian/local/bookworm-slim.md | Apache-2.0; see https://github.com/docker-library/repo-info/blob/master/LICENSE. Used for base-package research only. |

## Import and first run

1. Ensure a release exists (for example, `v0.3.7` or the latest stable release) with both architecture tarballs and their `.tar.gz.sha256` files. When deploying from a fork, publish a tag and wait for the tag-triggered release workflow to finish. The egg does not compile Rust on the server.
2. In the Pterodactyl admin area, open the nest/egg management page, choose **Import Egg**, and select `egg.json`.
3. Create a server with the imported **RustDepot** egg. Select **Debian 12 (Bookworm) — recommended** (`ghcr.io/pterodactyl/yolks:debian`) as the runtime image. Do not select an Alpine image: the binary is glibc-linked, not musl/static.
4. Fill in `BOT_TOKEN` and `OWNER_ID`. Review `GITHUB_REPOSITORY`, `AUTO_UPDATE`, `APP_VERSION`, and `DATA_DIR` using the table below. No application allocation is used by long polling.
5. Run the panel installation action and inspect its console output. A successful installation verifies the tarball with `sha256sum -c`, installs `rustdepot`, `start.sh`, and the actual release tag in `.rustdepot-version`.
6. Start the server. The Egg runs `bash /home/container/start.sh`. With the default `AUTO_UPDATE=1` and `APP_VERSION=latest`, startup resolves the latest stable tag and ensures that tag is installed before launching the bot.

### Application assets and Telegram compatibility

Standard PromptDepot/category banners are embedded in the release executable. You do **not** need to upload `assets/`, `docs/assets/`, or any other artwork directory to the server. Both Linux release archives also contain the MIT `LICENSE`; the installer intentionally extracts only the `rustdepot` executable and leaves the data directory untouched.

Rich Messages use Bot API **10.2** blocks and **10.3** rich buttons. A supporting bot account/client is required for that representation; otherwise the bot uses its classic interface. Localization overrides, embedded-artwork cache entries, and settings remain in `DATA_DIR`. Embedded-artwork cache keys include the numeric bot id, so restoring under another bot does not reuse the old bot's cached ids—the standard artwork is uploaded lazily again. Admin-uploaded material files and banners still require manual re-upload under a different bot.

The installation container is `debian:bookworm-slim`; missing utilities are installed there with `apt-get`. Packages installed in a temporary installation container do **not** persist into the runtime container. For that reason, the runtime images are Yolks images whose Dockerfiles provide Bash, curl, tar, CA certificates, and a glibc userland; the Debian base provides gzip and coreutils (`sha256sum`).

An operator can inspect the selected runtime image directly on a Docker host:

```bash
docker run --rm --entrypoint bash ghcr.io/pterodactyl/yolks:debian \
  -c 'command -v bash curl tar gzip sha256sum; ldd --version'
```

### Panel install and runtime paths

Pterodactyl Wings runs the installation script in a temporary install container while the runtime working directory is `/home/container`. After validating `DATA_DIR`/`PANEL_SPOOL` and verifying the release SHA-256, the Egg installer decodes the Base64-embedded, synchronized `start.sh` into a temp directory, atomically installs `rustdepot`, `.rustdepot-version`, and `start.sh` under `/home/container`, and then atomically stages all three files into the `/mnt/server` spool when it exists.
- It refuses to use `DATA_DIR`, or a directory inside `DATA_DIR`, as either an installation workspace or panel spool. It never deletes or copies the data directory.

Egg installation and startup have been verified on a live `x86_64` Pterodactyl server with `v0.3.7`; see **Verification status** below for what has been tested on real hardware versus automated CI.

## Variables

| Variable | Default | Used by | Meaning |
| --- | --- | --- | --- |
| `BOT_TOKEN` | empty, required | Bot | Telegram token from `@BotFather`. Treat it as sensitive. Panel environment variables are not truly secret from users who can inspect the server environment, so restrict panel and host access. |
| `OWNER_ID` | empty, required | Bot | Numeric Telegram user ID of the owner. |
| `GITHUB_REPOSITORY` | `daniil-pereverzev/RustDepot` | Deployment scripts | `owner/repository` used to construct every GitHub API and release URL. Change it for a fork. |
| `AUTO_UPDATE` | `1` | Deployment scripts | `1` enables the start-time ensure-installed check. `0` disables **all** start-time network update logic. |
| `APP_VERSION` | `latest` | Deployment scripts | `latest` tracks the latest stable release. An exact tag such as `v0.1.0` pins that tag. |
| `DATA_DIR` | `./data` | Bot; guarded by scripts | Persistent location of `rustdepot.db` and other bot data. Relative paths resolve from the application working directory (`/home/container` in the egg). |
| `RUST_LOG` | `info` | Bot | Log filter passed to the Rust tracing subscriber. |
| `DEFAULT_LOCALE` | `en` | Bot | Default locale: `en`, `uk`, or `ru`. |
| `TELEGRAM_API_ID` | empty, optional | Importer module (MTProto) | my.telegram.org app id for the importer's dedicated Telegram account. Empty = MTProto import disabled; the bot works without it. |
| `TELEGRAM_API_HASH` | empty, optional | Importer module (MTProto) | my.telegram.org app hash paired with `TELEGRAM_API_ID` (secret). Empty = MTProto import disabled. |
| `MISTRAL_API_KEY` | empty, optional | Importer AI parser | Mistral API key for the optional AI parser (secret). Empty = AI parsing disabled. |

`GITHUB_REPOSITORY`, `AUTO_UPDATE`, and `APP_VERSION` are deployment-script settings only; the bot itself does not read them. The three importer variables are optional: the egg declares them with empty defaults and `nullable|...` rules so a server without the importer imports and starts cleanly.

### Exact version semantics

- **`AUTO_UPDATE=1`, `APP_VERSION=latest`:** every start queries `https://api.github.com/repos/<GITHUB_REPOSITORY>/releases/latest`, reads `tag_name`, and compares that tag string with `.rustdepot-version`. If the executable is present and the tag matches, no download occurs. Otherwise the selected release is downloaded and verified.
- **`AUTO_UPDATE=1`, `APP_VERSION=vX.Y.Z`:** every start ensures that exact tag is installed. If the state file contains a different tag, the pinned release is downloaded even if this is a downgrade. This is how version pinning works.
- **`AUTO_UPDATE=0`:** startup performs no update API request or release download and runs the existing executable. If `rustdepot` is missing or not executable, startup prints a clear error and exits `1`.
- During installation, `latest` uses `/releases/latest/download/` and also queries the API so the state file records the actual tag, not the word `latest`. A pinned version uses `/releases/download/<tag>/`.

Version comparison is a tag-string comparison, not semantic-version ordering.

## Start-time update mechanism

Updates happen **only** in the Egg-installed `start.sh` or the standalone `start.sh`, immediately before `exec ./rustdepot`. The Egg startup field is exactly `bash /home/container/start.sh`. The Telegram bot never manages its own updates. There is no Pterodactyl API integration, background update loop, supervisor process, or automatic restart logic.

For an available update, the scripts:

1. Detect `x86_64` as `x86_64-unknown-linux-gnu` and `aarch64`/`arm64` as `aarch64-unknown-linux-gnu`; other architectures are rejected.
2. Download `rustdepot-<target>.tar.gz` and `rustdepot-<target>.tar.gz.sha256` into a temporary directory **under the application directory**, keeping the temporary files on the same filesystem.
3. Run `sha256sum -c` against the downloaded checksum before extraction.
4. Extract only the archive-root file named `rustdepot` and mark it executable.
5. Atomically replace the executable with `mv -f` (same-filesystem rename), then update `.rustdepot-version` the same way.

If the API is unreachable, a download fails, the checksum does not match, extraction fails, or replacement fails, the scripts print a warning to stdout and leave the previous executable in place. Startup then runs that previous executable. If no runnable previous executable exists, startup cannot perform a fallback and exits `1` with an error.

The final command is always:

```bash
exec ./rustdepot
```

`exec` replaces the shell with the bot, so the panel's configured stop signal reaches the Rust process rather than remaining with a wrapper shell. Immediately before `exec`, the script prints the marker line `RUSTDEPOT_READY`, which the egg's `config.startup.done` matcher uses so the panel marks the server as running (see the format notes below). Install and update workspaces are rejected when they would be inside `DATA_DIR`; the default `./data` directory is never cleaned or overwritten.

## Egg format notes (verified against panel/wings source)

These were checked directly against the Pterodactyl Panel `1.0-develop` source
(`app/Services/Eggs/Sharing/EggImporterService.php`, `app/Services/Eggs/EggParserService.php`,
`app/Services/Eggs/Sharing/EggExporterService.php`, `app/Models/Egg.php`,
`app/Services/Eggs/EggConfigurationService.php`) and Wings `develop`
(`server/listeners.go`, `environment/docker/power.go`, `remote/types.go`), plus the
official eggs in `pterodactyl/game-eggs` and `pelican-eggs/eggs`:

- **`meta.version` is mandatory.** `EggParserService::handle()` rejects any import
  whose `meta.version` is not `PTDL_v1`/`PTDL_v2` ("not in a format that can be
  recognized"). This egg carries `"meta": {"version": "PTDL_v2", "update_url": null}`.
  PTDL_v2 is upstream Pterodactyl's own export version (`Egg::EXPORT_VERSION`), not a
  Pelican-only marker.
- **`author` must be email-shaped** (`'author' => 'required|string|email'` in
  `app/Models/Egg.php`, enforced on every model save). This egg uses the repository
  owner's GitHub noreply address; change it to your own contact address if you fork.
- **`config.files` / `config.startup` / `config.logs` are JSON-encoded strings, not
  objects.** The model columns are `string|null` with a `nullable|json` validation rule
  (Laravel's `json` rule requires a valid JSON *string*), the exporter emits the raw
  column values, and the panel `json_decode`s them at runtime. Every official egg uses
  strings; this egg matches.
- **No top-level `uuid`.** The importer always generates a fresh UUID
  (`Uuid::uuid4()`) and never reads one from the file; official eggs omit it.
- **`config.stop` needs the `^` prefix to be a signal.** The panel converts a stop
  value without `^` into a console *command* (written to the process stdin), and only
  `^X` into a signal. This egg uses `"^SIGTERM"` so Wings delivers SIGTERM to the bot
  for graceful shutdown (SQLite WAL checkpoint) instead of typing "SIGTERM" into stdin.
- **`config.startup.done` drives the running status.** Wings transitions a server from
  "starting" to "running" only when a console line matches a `done` matcher
  (`server/listeners.go::onConsoleOutput`); with an empty `done` the panel would show
  "Starting" indefinitely. The startup script therefore prints `RUSTDEPOT_READY`
  immediately before `exec ./rustdepot`, and `config.startup` is the JSON string
  `{"done": "RUSTDEPOT_READY", "strip_ansi": true}`.
- **Variable objects carry exactly the `egg_variables` columns.** The panel importer
  force-creates each variable with the JSON keys verbatim as table columns, so any
  extra key breaks the import. The keys are `name`, `description`, `env_variable`,
  `default_value`, `user_viewable`, `user_editable`, `rules`, `field_type` — there is
  **no `required` key** (that column was dropped from the panel schema in 2017);
  optionality is expressed with `nullable` in `rules`. `user_viewable`/
  `user_editable` must be explicit booleans: the model defaults missing attributes
  to 0, which would hide the variable in the panel UI. `tests/egg_schema.rs` pins
  this key set.

## Running without the RustDepot egg

### Plain Linux server

Requirements: Linux x86_64 or ARM64, a glibc system, Bash, curl, CA certificates, tar, gzip, and coreutils. Rust and Cargo are not required.

```bash
cd /path/to/rustdepot
chmod +x install.sh start.sh

# Optional: INSTALL_DIR defaults to the current directory.
# Optional: GITHUB_REPOSITORY=your-owner/your-fork
APP_VERSION=latest ./install.sh

# Replace both placeholders with real values in your private shell/environment.
export BOT_TOKEN='INSERT_TOKEN_FROM_BOTFATHER'
export OWNER_ID='INSERT_NUMERIC_TELEGRAM_USER_ID'
export DATA_DIR=./data
export RUST_LOG=info
export DEFAULT_LOCALE=en
export AUTO_UPDATE=1
export APP_VERSION=latest
./start.sh
```

`install.sh` is idempotent: it replaces `rustdepot`, `.rustdepot-version`, and the adjacent `start.sh`. Set `INSTALL_DIR` to choose another destination. Do not set `INSTALL_DIR` to `DATA_DIR` or to a directory inside it.

For a generic Bash egg, place `install.sh` and `start.sh` in the server directory, use `bash ./install.sh` as the installation command and `bash ./start.sh` as the startup command, and provide the same environment variables. The generic runtime image must already contain the tools listed above because installation-container packages do not persist.

### systemd example

This example assumes the binary and `start.sh` are in `/opt/rustdepot`, data is in `/var/lib/rustdepot`, and secrets are in `/etc/rustdepot.env` (mode `0600`). The service user needs write access to both the application directory for updates and the data directory. If the application directory is read-only, set `AUTO_UPDATE=0`.

```ini
[Unit]
Description=RustDepot Telegram bot
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User=rustdepot
Group=rustdepot
WorkingDirectory=/opt/rustdepot
EnvironmentFile=/etc/rustdepot.env
Environment=GITHUB_REPOSITORY=daniil-pereverzev/RustDepot
Environment=AUTO_UPDATE=1
Environment=APP_VERSION=latest
Environment=DATA_DIR=/var/lib/rustdepot
Environment=RUST_LOG=info
Environment=DEFAULT_LOCALE=en
ExecStart=/opt/rustdepot/start.sh
KillSignal=SIGTERM
TimeoutStopSec=30
Restart=no

[Install]
WantedBy=multi-user.target
```

`/etc/rustdepot.env` should contain at least:

```dotenv
BOT_TOKEN=INSERT_TOKEN_FROM_BOTFATHER
OWNER_ID=INSERT_NUMERIC_TELEGRAM_USER_ID
```

Because `start.sh` ends in `exec ./rustdepot`, systemd tracks the bot as the main process and `KillSignal=SIGTERM` reaches it directly. `Restart=no` is intentional; the deployment scripts do not add auto-restart behavior.

### Plain Docker example

Run `install.sh` first so the current directory contains `rustdepot` and `start.sh`. Export `BOT_TOKEN` and `OWNER_ID` in the shell, create `./data`, and then run:

```bash
docker run -d --name rustdepot \
  --user "$(id -u):$(id -g)" \
  --workdir /opt/rustdepot \
  --entrypoint bash \
  -e BOT_TOKEN \
  -e OWNER_ID \
  -e GITHUB_REPOSITORY=daniil-pereverzev/RustDepot \
  -e AUTO_UPDATE=1 \
  -e APP_VERSION=latest \
  -e DATA_DIR=/data \
  -e RUST_LOG=info \
  -e DEFAULT_LOCALE=en \
  -v "$PWD:/opt/rustdepot" \
  -v "$PWD/data:/data" \
  ghcr.io/pterodactyl/yolks:debian \
  /opt/rustdepot/start.sh
```

No `-p` port publishing is needed. The bind-mounted application directory must be writable by the specified user when `AUTO_UPDATE=1`. `docker stop rustdepot` sends SIGTERM to the process that replaced the startup shell.

## Backup and restore

The SQLite database is `rustdepot.db` inside `DATA_DIR`.

### Preferred backup: stop first

1. Stop the bot cleanly with SIGTERM.
2. Copy the **entire** `DATA_DIR`, preserving ownership and permissions. Include `rustdepot.db` and, when present, `rustdepot.db-wal` and `rustdepot.db-shm`.
3. Store the copy outside the server directory and test that it is readable.

### Online backup with SQLite

If the bot cannot be stopped, use SQLite's WAL-aware online backup mechanism from an environment with the `sqlite3` CLI installed:

```bash
sqlite3 /path/to/DATA_DIR/rustdepot.db ".backup '/safe/backup/location/rustdepot.db'"
```

Create the backup destination first and protect it with appropriate permissions. Do not assume that copying only the main database file while the bot is running produces a consistent backup; WAL content may not yet be checkpointed.

### Restore

1. Stop the bot.
2. Restore the backup into `DATA_DIR` with ownership and permissions that allow the bot user to read and write it.
3. If restoring a file-level copy, restore the database and its WAL/SHM sidecar files as a consistent set. An online `.backup` produces a consistent database file on its own.
4. Start the bot and verify the restored catalog before resuming normal use.

## Real-world deployment

Measurements recorded on a live server running **RustDepot `v0.3.7`**:

| Metric | Value |
| --- | --- |
| CPU | AMD Ryzen 9 7950X |
| Architecture | `x86_64` |
| Environment | Pterodactyl 1.x / Docker |
| Runtime | `ghcr.io/pterodactyl/yolks:debian` |
| Idle RAM usage | ~4.13 MiB |
| Idle CPU usage | 0.00% (observed) |
| Disk usage | ~29.12 MiB |
| Deployment status | Successfully tested |

These are real-world measurements from a running server, **not** a synthetic benchmark or guaranteed system requirements. Actual resource usage depends on catalog size, active traffic, and SQLite state; the AMD Ryzen 9 7950X is simply the host CPU used for this test and is **not** required to run the bot.

## Verification status

### Live Pterodactyl deployment (`x86_64`)

The Egg (`egg.json`) has been verified on a real Pterodactyl server with **RustDepot `v0.3.7`** and **`ghcr.io/pterodactyl/yolks:debian`** on `x86_64`:

- [x] Release binary installation and startup via the Egg.
- [x] Compatibility with `GLIBC 2.28`.
- [x] SQLite database initialization.
- [x] Telegram long polling startup (outbound HTTPS only, no inbound application port).
- [x] Graceful shutdown on `SIGTERM` and clean restart.
- [x] Idle memory usage measured at approximately **4.13 MiB RAM**.

### Automated release CI (`x86_64` and `ARM64`)

On every release tag, `.github/workflows/release.yml` automatically verifies both Linux targets (`x86_64-unknown-linux-gnu` on `ubuntu-22.04` and `aarch64-unknown-linux-gnu` on `ubuntu-22.04-arm`):

- Builds with `cargo zigbuild --release --locked --target "${TARGET}.2.28"`.
- Checks the maximum required `GLIBC_*` symbol version with `readelf -V` and fails if it exceeds `2.28`.
- Packages `rustdepot` and `LICENSE` into `.tar.gz` with a matching `.sha256` checksum.
- Runs a container smoke test in `ghcr.io/pterodactyl/yolks:debian` verifying `ldd` linking, SQLite database creation, and startup reaching the bot runtime.

### Remaining manual checks

The following scenarios were not part of the `x86_64` `v0.3.7` live server check or require separate operator validation:

- [ ] Real Pterodactyl panel deployment on **ARM64** hardware (automated CI currently smoke-tests `aarch64` in `ghcr.io/pterodactyl/yolks:debian`, not inside a live ARM64 panel/Wings node).
- [ ] `AUTO_UPDATE=0` offline startup (no network request; missing binary exits with the documented error).
- [ ] `APP_VERSION=latest` upgrade to a newer stable release, pinned `APP_VERSION=vX.Y.Z` retention/downgrade, and preservation of `DATA_DIR` across upgrades.
- [ ] Fallback to the previous working binary on GitHub API failure, download failure, or corrupted checksum.
- [ ] Rehearsing backup and restore with a copy of real data, stale embedded-banner `file_id` eviction, and cross-bot restore behavior.
- [ ] With a supporting Telegram client, verifying actual Rich Message rendering (embedded banner upload, two-column rich buttons, custom emoji, localized greeting/footer links, language switching, and same-message banner edits) and classic fallback.
- [ ] Validating the standalone `systemd` and plain Docker examples in the target environment.
