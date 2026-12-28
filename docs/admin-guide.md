# Administrator guide

This manual covers the `/admin` panel of RustDepot. All admin actions are role-gated and checked against the database at every step; denied attempts are written to the audit log.

## Roles

| Role | How it is assigned | Capabilities |
| --- | --- | --- |
| **Owner** | The `OWNER_ID` environment variable; authoritative at every startup | Everything, including administrator management and bot settings. Cannot be demoted through the panel. |
| **Administrator** | Granted by the owner via the panel | Content management (materials, categories, statuses, icons) and bot settings. Cannot manage administrators or grant owner rights. |
| **User** | Default for everyone else | No admin access. |

Changing `OWNER_ID` and restarting transfers ownership: the previous owner is demoted to administrator automatically. Sending `/admin` as a non-administrator answers with "Administrator rights required." and logs the denial.

## Opening the panel

Send `/admin` to the bot. The panel menu offers: Add material, Materials, Categories, Statuses, Icons, Administrators (owner only), Statistics, Action log, Settings, and a User menu switch. `/start` returns to the user menu; `/cancel` aborts any running dialog.

All lists are paginated; the page size is configurable in Settings (1–50, default 8).

## The material wizard (Add material)

An 8-step wizard. Its state is persisted in SQLite, so an interrupted wizard survives a bot restart — reopen `/admin` and continue. Use **Back** to go one step back, **Cancel** (or `/cancel`) to abort, and **Skip** where offered.

1. **Categories** — tap categories to select them (✓ = selected), then Done. At least one category is required.
2. **Files** — send documents or photos to attach them; the bot confirms each with the running total. Send `/done` when finished. At least one file is required; at most 10 files per material.
3. **Title** — free text, 1–200 characters.
4. **Description** — free text, 1–4000 characters.
5. **Version** — free text up to 60 characters, or Skip.
6. **Verification status** — choose one of the statuses, or "No status".
7. **Tags** — comma-separated, or Skip. At most 20 tags per material, each up to 40 characters; duplicates (case-insensitive) are removed.
8. **Preview** — shows the card exactly as users will see it. **Publish** creates the material and publishes it. If publishing fails, the material is saved as a draft and can be published later from the materials list.

## Material management

Open **Materials** for a paginated list of all materials (🟢 published, 🟡 draft). Opening a material shows its detail view with:

- **Edit title / description / version / tags** — same validation limits as the wizard. Enter `-` to clear the version.
- **Edit categories** — toggle the linked categories, then Done (at least one required).
- **Edit status** — set the material-wide verification status.
- **Per-category status** — status overrides per linked category. When a user opens the material from a specific category, the override for that category wins over the material-wide status; "— material default —" clears an override.
- **Add file** — send a document or photo to attach (max 10 files per material; identical files are de-duplicated by Telegram's `file_unique_id`).
- **Replace file** — the ✎ button next to a file asks for a new document/photo and swaps the Telegram `file_id` behind that attachment, keeping its position. Replacing with a file that is already attached as another row is rejected.
- **Delete file** — per-file button with confirmation.
- **Publish / Hide** — toggles `is_published`. Hidden materials immediately become invisible to users, including via old buttons.
- **Delete** — asks for confirmation ("This cannot be undone") and removes the material with its files, links, and tags.

## Category management

Open **Categories**. Each category shows: ID, parent, position, hidden flag, child count, and material count. Actions:

- **Add root category / Add subcategory** — name 1–100 characters, optional description up to 500 characters. Sibling names must be unique.
- **Edit name / description** — same limits. Enter `-` to clear the description.
- **Edit parent** — choose a new parent or "Root (no parent)". Cycles are prevented: a category cannot be its own parent or be moved into its own subtree.
- **Up / Down** — reorder among siblings (positions are normalized to 10, 20, 30, …).
- **Hide / Show** — hidden categories disappear from user navigation; materials linked only to hidden categories become invisible (visibility is re-checked on every access).
- **Icon** — assign a custom emoji from the registry (see [custom-emoji.md](custom-emoji.md)). The picker shows a five-per-row grid; every button carries the real `icon_custom_emoji_id` plus a short caption (the admin label, or the registry number `#N` when unlabeled, so entries sharing a fallback Unicode emoji stay distinguishable). Instead of the grid you can also **send the custom emoji itself into the chat** — Telegram authenticates the id in the message entity, so it is assigned immediately (and registered in the registry if its pack was never imported).
- **Set/Replace banner** — upload a photo that becomes this category's banner (stored as a Telegram `file_id`). **Clear banner** removes it. Priority is: category upload → matching embedded standard category artwork (when enabled) → instance-wide upload → text only. Rich navigation changes photo, text, buttons, and footer in one message with `EditMessageText::rich_message`; classic photo→photo navigation uses `editMessageMedia`. **Back** restores the previous screen. Classic photo→text navigation sends one new text message rather than leaving the old banner attached.
- **Delete** — shows a confirmation with the impact: "Children: N, material links: M. Materials are NOT deleted; children move up one level." On confirm, child categories are re-parented to the deleted category's parent and the material links are removed. **Materials themselves are never deleted by category deletion.**

Nesting depth is arbitrary.

## Verification statuses

Open **Statuses**. Five defaults are seeded on first run: Tested, Partially works, Not tested, Broken, Outdated (named in the instance default locale at seed time). Statuses are independent from publication state — a published material can carry any status.

- **Add status** — name 1–60 characters, unique.
- **Rename**, **Up / Down** (display order), **Icon** (custom emoji from the registry).
- **Delete** — if the status is in use, the confirmation shows the usage count; on confirm, references are cleared (materials and per-category links fall back to no status). Materials are not deleted.

## Custom emoji (Icons)

Open **Icons** to import sticker sets, browse the registry, label icons, and assign them to categories and statuses. The full procedure, including the `IconsEmoji_JABA` example, id verification, the Telegram Premium requirement, and troubleshooting, is in **[custom-emoji.md](custom-emoji.md)**. In short: Import sticker set → enter the set short name → the bot calls `getStickerSet` and stores the custom emoji ids → set labels → assign icons via the category/status **Icon** buttons (grid or by sending the emoji directly in chat). Registry lists use a five-per-row grid with real icons and `#N` captions. If Telegram rejects custom emoji, the bot automatically falls back to plain buttons process-wide until the next restart.

## Administrator management (owner only)

Open **Administrators**. The owner is listed separately with a crown. 

- **Add administrator** — enter the numeric Telegram user id. The user is provisioned even if they have never started the bot. Only the owner can do this; the owner account itself cannot be modified here.
- **Remove** — asks for confirmation and demotes the administrator to a plain user. The owner cannot be removed through the panel (change `OWNER_ID` instead).

## Settings

Open **Settings**:

- **Bot name** — 1–100 characters; shown in the main menu heading.
- **Localization** — configure the greeting and footer independently for **EN**, **UK**, and **RU**. Each language has its own edit, preview, enable/disable, and confirmed restore-default actions. Footer labels, link names, and HTTP(S) URLs are editable separately. Changing a user's language automatically selects that language's greeting and footer. Back or another localization navigation action cancels a pending free-input edit, so unrelated text cannot overwrite an older value.
- **Rich messages** — enable or disable the rich main-menu representation globally. Rich mode uses block photos, built-in button rows, and a real footer block. If Telegram rejects a rich request, the bot falls back to classic messages for the rest of the process; the persistent setting is not silently rewritten.
- **Standard banners** — enable or disable the embedded PromptDepot/category artwork globally. Admin-uploaded banners still take priority. Embedded PNGs are part of the executable, so a prebuilt binary needs no asset directory.
- **Banner** — upload a photo to use as the instance-wide fallback banner, or clear it. The banner is stored as a Telegram `file_id`, so it is bound to this bot instance.
- **Default locale** — `en`, `uk`, or `ru`; used for users who have not chosen a language and for seeded content names. Accepted aliases are normalized to these canonical codes.
- **Page size** — items per page in lists, 1–50 (default 8). The main menu keeps its own two-column layout and pagination rules.
- **User sections** — toggle the Search, Latest, and Language buttons in the user main menu independently.

### Localization formatting and delivery limits

Greetings support the same safe formatting subset in rich and classic modes: bold, code, validated HTTP(S) links, and supported blockquotes. Use `&amp;` for an ampersand in formatted text. Unsupported tags/entities (including `&nbsp;`), malformed ports, empty hosts, invalid IP literals, and nested links are rejected. Link names cannot contain their own anchor because the footer supplies the outer link. At startup, surrounding whitespace in legacy URL rows is removed in both SQLite and memory; invalid stored values are ignored in favor of the embedded defaults.

Classic delivery rejects content **before contacting Telegram** when its conservative raw-HTML UTF-16 length exceeds 4,096 units for a text message or 1,024 units for a photo caption; the appended classic footer counts toward that limit. Shorten over-limit admin content rather than expecting Telegram to accept it. Rich and classic mode transitions, and classic photo→text transitions, explicitly send one new message because Telegram does not document a safe in-place conversion for every case.

Default footer links are **Foxter** (`https://foxter.net`), **pereverzev** (`https://t.me/Zil6n`), and **RustDepot** (the project repository). They can be changed or disabled per language. Restoring defaults is destructive and requires confirmation; footer reset is transactional and does not reset the greeting.

## Statistics

Open **Statistics** for: total users, published materials, hidden materials, categories, files sent (the send-based download counter), and the top materials by downloads.

## Audit log

Open **Action log** for a paginated record of admin actions: time, user, action, target, and result (`ok` / `denied` / `error`). Denied access attempts are logged here as well. The log never contains secrets or file contents.
